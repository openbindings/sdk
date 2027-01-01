/**
 * Serve any OperationInvoker behind a frame exchange: the remote half of
 * transparent delegation. A Workers `fetch` handler or WebSocket listener
 * adapts its connection to FrameServerEnd and calls `serveOperationInvoker`.
 */
import { canTransferInterface } from "./exact-json.js";
import { observeAbort } from "../abort.js";
import {
  Invocation,
  invocationLimits,
  limitOverrides,
  type InvocationLimits,
  type OutputEvent,
} from "./channel.js";
import {
  unlessAborted,
  type FrameServerEnd,
  type PreflightCarrier,
} from "./carrier.js";
import type { InterfaceView } from "./document.js";
import {
  InvocationError,
  failure,
  isBoundaryFailure,
  type BoundaryFailure,
} from "./errors.js";
import {
  decodeInputFrame,
  frameError,
  decodeOpenInput,
  encodeOutputFrame,
  encodePreflightResult,
  FRAME_SLACK,
  type OpenInput,
} from "./frames.js";
import { utf8Exceeds } from "./json.js";
import {
  inputDisposition,
  openingFailure,
  replaceTerminal,
} from "./routing.js";
import {
  admitRequest,
  snapshotPreflight,
  type OperationInvoker,
  type OperationPreflight,
  type OperationRequest,
} from "./operation.js";

/** Serving host configuration, read once per exchange or per preflight carrier. */
export interface ServeOptions {
  /**
   * Required. Admit the peer's exact interface text, typically by validating it
   * and returning `interfaceView(proof)`. A returned BoundaryFailure refuses the
   * peer's document (ERR_FRAME_PROTOCOL); a throw, or an `admit` that is not a
   * function, is this host's ERR_EXECUTION_FAILED. The view stays the host's:
   * nothing here disposes it, and it is used until the exchange or preflight ends.
   */
  readonly admit: (text: string) => InterfaceView | BoundaryFailure;
  /**
   * Limits layered over the served invoker's own for every exchange. Preflight
   * ignores them. Limits that are unreadable or invalid (a zero capacity, say)
   * are this host's ERR_EXECUTION_FAILED on every exchange, never the peer's.
   */
  readonly limits?: Partial<InvocationLimits>;
}

type Admit = (text: string) => InterfaceView | BoundaryFailure;

/**
 * Host configuration, read once so the frame bound and the limits handed to the
 * invoker come from the same reading. Undefined if it cannot be read, which
 * this host reports as its own ERR_EXECUTION_FAILED on every exchange.
 */
function readConfig(
  options: ServeOptions,
  withLimits: boolean,
): { admit: Admit; limits: Partial<InvocationLimits> | undefined } | undefined {
  try {
    // There is no default admission: a host that supplies none fails its own exchanges.
    const read: unknown = options.admit;
    if (typeof read !== "function") return undefined;
    const admit = read as Admit;
    // Preflight passes no limits on, so it does not read them.
    const limits = withLimits ? options.limits : undefined;
    if (limits === undefined) return { admit, limits: undefined };
    const overrides = limitOverrides(limits);
    // Values are checked here, by the same per-member rule the invoker applies, so
    // an invalid one is this host's failure and not a refusal blamed on the peer.
    return isBoundaryFailure(overrides) ||
      isBoundaryFailure(invocationLimits(overrides))
      ? undefined
      : { admit, limits: overrides };
  } catch {
    return undefined;
  }
}

/**
 * A refusal by `admit` is the peer's document; undefined if `admit` throws,
 * which is this host's failure (ERR_EXECUTION_FAILED), like unreadable configuration.
 */
function request(
  open: OpenInput,
  admit: Admit,
): OperationRequest | BoundaryFailure | undefined {
  let view: InterfaceView | BoundaryFailure;
  try {
    const transferable = canTransferInterface(open.interfaceText);
    if (transferable === undefined) return undefined;
    if (!transferable) return failure("invalid-request", "/interface");
    view = admit(open.interfaceText);
    if (isBoundaryFailure(view)) return view;
  } catch {
    return undefined;
  }
  return { interface: view, address: open.address, context: open.context };
}

const terminal = (event: OutputEvent): boolean =>
  event.kind === "complete" || event.kind === "error";

type Read = () => Promise<string | undefined>;
type Write = (frame: string) => Promise<"accepted" | "closed">;

/** Read an invoker's admission once; a value that is not a lifecycle Invocation is no attempt. */
function admitted(invoke: () => unknown): Invocation | "refused" | undefined {
  try {
    const admission = invoke();
    if (typeof admission !== "object" || admission === null) return undefined;
    const { status, value } = admission as {
      status?: unknown;
      value?: unknown;
    };
    if (status === "refused") return "refused";
    return status === "admitted" && Invocation.is(value) ? value : undefined;
  } catch {
    return undefined;
  }
}

/**
 * Run one exchange. Malformed frames and a document `admit` refuses are
 * reported as ERR_FRAME_PROTOCOL (serving policy). Everything that goes wrong
 * here after a valid open frame was decoded and admitted is this host's
 * ERR_EXECUTION_FAILED, never the peer's: unusable host configuration or
 * limits, an `admit` callback or invoker that throws, an invoker that refuses
 * the request, or one that returns no lifecycle Invocation. A rejected carrier
 * read, or undefined while input is still open, is ERR_TRANSPORT_CLOSED; aborting
 * `end.signal` says that the exchange is gone, cancels the attempt and writes no
 * further frame. Resolves once the exchange is over: a terminal frame is written,
 * the carrier closes or fails, or `end.signal` aborts. Nothing ends it on garbage
 * collection, so a host must abort `end.signal` when its connection goes away:
 * an attempt waiting on a carrier that neither answers nor aborts stays pending
 * with it. On return any admitted attempt is settled and `end.end()` was called.
 */
export async function serveOperationInvoker(
  invoker: OperationInvoker,
  end: FrameServerEnd,
  options: ServeOptions,
): Promise<void> {
  const config = readConfig(options, true);
  // Every carrier wait is bounded by the exchange's lifetime and by this adapter's own exit.
  // Each wait subscribes to that lifetime on its own and unsubscribes when it settles, so
  // nothing accumulates per frame while the exchange stays open.
  const lifetime = new AbortController();
  const stop = (): void => lifetime.abort();
  const signal = end.signal;
  const detach = observeAbort(signal, stop);
  // Hosts without dependent signals can miss a stopped event. Recheck
  // the owning signal at handoffs, including a previously pending read.
  const gone = (): boolean => {
    if (signal.aborted) stop();
    return lifetime.signal.aborted;
  };
  const read: Read = () =>
    gone()
      ? Promise.resolve(undefined)
      : unlessAborted(lifetime.signal, undefined, () => end.read());
  const write: Write = async (frame) => {
    if (gone()) return "closed";
    try {
      return await unlessAborted(lifetime.signal, "closed" as const, () =>
        end.write(frame),
      );
    } catch {
      // A carrier that rejects a write has lost the exchange.
      return "closed";
    }
  };
  const refuse = async (error: InvocationError): Promise<void> => {
    await write(encodeOutputFrame({ kind: "error", error }, undefined));
  };
  try {
    let first: string | undefined;
    try {
      first = await read();
    } catch {
      // Lost before any attempt existed: there is nothing to settle.
      return;
    }
    if (first === undefined || gone()) return;
    // The open frame carries the whole interface, which no invocation limit bounds.
    let frame;
    try {
      frame = decodeInputFrame(first);
    } catch {
      // The local engine failed before the request could be admitted.
      return await refuse(InvocationError.of(openingFailure.host));
    }
    if (isBoundaryFailure(frame)) return await refuse(frameError(frame));
    if (frame.kind !== "open")
      return await refuse(InvocationError.of(openingFailure.invalid));
    // Unreadable host configuration is this host's failure, not the peer's.
    if (config === undefined)
      return await refuse(InvocationError.of(openingFailure.host));
    const admittedRequest = request(frame.input, config.admit);
    if (admittedRequest === undefined)
      return await refuse(InvocationError.of(openingFailure.host));
    if (isBoundaryFailure(admittedRequest))
      return await refuse(InvocationError.of(openingFailure.invalid));
    if (gone()) return;
    const invokeOptions =
      config.limits === undefined
        ? { signal }
        : { signal, limits: config.limits };
    const call = admitted(() => invoker.invoke(admittedRequest, invokeOptions));
    // The open frame decoded and its document was admitted, so a refusal is this host's
    // (its limits or invoker), not evidence that the peer broke the frame contract.
    if (call === "refused" || call === undefined)
      return await refuse(InvocationError.of(openingFailure.host));
    // An invalid value here was already refused by the invoker's admission above.
    const maxValueBytes = config.limits?.maxValueBytes;
    await relay(
      call,
      read,
      write,
      signal,
      typeof maxValueBytes === "number"
        ? FRAME_SLACK + maxValueBytes
        : undefined,
    );
  } finally {
    detach();
    stop();
    try {
      end.end();
    } catch {
      // The exchange is over for this adapter either way.
    }
  }
}

async function relay(
  call: Invocation,
  read: Read,
  write: Write,
  lost: AbortSignal,
  maxFrame: number | undefined,
): Promise<void> {
  // Set only when this adapter's own stop settled the attempt, so a terminal that already won is never replaced.
  let replacement: InvocationError | undefined;
  const fail = (error: InvocationError): void => {
    if (call.control.outcome() !== undefined) return;
    replacement = error;
    call.control.cancel();
  };
  // The Rust table decides what a read means before and after either
  // side closes input. This adapter owns the read, wake-up and stop.
  const discard = (issue: keyof typeof inputDisposition): boolean => {
    const action = inputDisposition[issue][Number(call.input.isClosed)];
    if (action === "Discard") return true;
    if (action !== "Stop") fail(InvocationError.of(action));
    return false;
  };
  const inbound = async (): Promise<void> => {
    for (;;) {
      let text: string | undefined;
      try {
        text = await read();
      } catch {
        if (lost.aborted) return call.control.cancel();
        // A read failure on a live exchange indicates transport loss.
        discard("ReadFailed");
        return;
      }
      // After settlement no further frame is acted on, and reading stops.
      if (call.control.outcome() !== undefined) return;
      if (lost.aborted) return call.control.cancel();
      if (text === undefined) {
        // Undefined is no evidence that the caller finished: a dead peer's connection can end like a finished
        // one, and a carrier that saw the caller finish returned a close frame. After either closure it says nothing.
        discard("End");
        return;
      }
      if (
        maxFrame !== undefined &&
        typeof text === "string" &&
        utf8Exceeds(text, maxFrame)
      ) {
        // Refused unparsed. After either closure it could only be late input, which is dropped.
        if (discard("OverLimit")) continue;
        return;
      }
      const next = decodeInputFrame(text);
      // After either closure, a text the frame scanner refuses as a whole is dropped, as a late value is.
      if (isBoundaryFailure(next)) {
        if (
          discard(
            next.pointer !== ""
              ? "BadMember"
              : next.kind === "frame-resource-limit"
                ? "OverLimit"
                : "BadText",
          )
        )
          continue;
        return;
      }
      if (next.kind === "open") {
        discard("SecondOpen");
        return;
      }
      if (next.kind === "close") {
        call.input.close();
      } else if ((await call.input.send(next.value)) === "too-large") {
        // No frame refuses one value, and dropping it would hide the loss: fail the attempt (serving policy).
        discard("ValueTooLarge");
        return;
      }
      // A value after either closure is discarded, and that is not an error (binding-invoker).
    }
  };
  // Anything else that fails while relaying input is this host's own failure.
  inbound().catch(() => fail(InvocationError.executionFailed()));

  try {
    for (;;) {
      // The connection may have gone away during a pending write. Reading
      // another output would allow the provider to resume doing work.
      if (lost.aborted) return;
      const next = await call.output.next();
      if (next === undefined) return;
      const event = replaceTerminal(
        replacement !== undefined,
        terminal(next.event),
      )
        ? { kind: "error" as const, error: replacement! }
        : next.event;
      if (
        (await write(encodeOutputFrame(event, next.binding))) === "closed" ||
        terminal(event)
      )
        return;
    }
  } finally {
    // Release: cancels only an unsettled attempt and drops output nobody will read.
    call.output.abandon();
  }
}

/**
 * Serve preflightOperation as a unary PreflightCarrier. `options` is read once,
 * here; malformed input and a document `admit` refuses are ERR_FRAME_PROTOCOL.
 * Host failures after that, an invoker refusal included, are ERR_EXECUTION_FAILED.
 */
export function servePreflight(
  invoker: OperationInvoker,
  options: ServeOptions,
): PreflightCarrier {
  const config = readConfig(options, false);
  return async (input, signal) => {
    const protocol = {
      kind: "error",
      text: InvocationError.of(openingFailure.invalid).toText(),
    } as const;
    const failed = {
      kind: "error",
      text: InvocationError.of(openingFailure.host).toText(),
    } as const;
    let open;
    try {
      open = decodeOpenInput(input);
    } catch {
      return failed;
    }
    if (isBoundaryFailure(open))
      return { kind: "error", text: frameError(open).toText() };
    if (config === undefined) return failed;
    const admittedRequest = request(open, config.admit);
    if (admittedRequest === undefined) return failed;
    if (isBoundaryFailure(admittedRequest)) return protocol;
    let result: OperationPreflight | undefined;
    try {
      // Keep the admitted address and view independently of the object passed
      // to a custom invoker, including the entries in an ordered selection.
      const original = admitRequest(admittedRequest);
      if (isBoundaryFailure(original)) return protocol;
      const admission = invoker.preflight(admittedRequest, { signal });
      // Read once, like every other value this adapter relays.
      const { status, value } = admission as {
        status?: unknown;
        value?: unknown;
      };
      // The input decoded and its document was admitted: a refusal is this host's, not the peer's.
      if (status !== "admitted") return failed;
      result = snapshotPreflight(original, await value);
    } catch {
      // A rejecting invoker is this host's execution failure, not a lost carrier.
      return failed;
    }
    if (result === undefined) return failed;
    return result.kind === "error"
      ? { kind: "error", text: result.error.toText() }
      : {
          kind: "result",
          text: encodePreflightResult(
            result.binding,
            result.challenge?.value ?? null,
          ),
        };
  };
}
