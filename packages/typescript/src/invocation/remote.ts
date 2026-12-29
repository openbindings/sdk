/**
 * Transparent delegation: an OperationInvoker that relays one attempt to a
 * remote operation invoker over a FrameCarrier, using the pinned
 * invokeOperation frames. It selects nothing, validates no operation value and
 * never retries. The local lifecycle (channel.ts) still bounds every handoff.
 */
import {
  errorOutcome,
  preflightLifetime,
  refreshOwner,
  Invocation,
  limitOverrides,
  type AttemptScope,
  type InvocationLimits,
  type Outcome,
  type ProviderIo,
} from "./channel.js";
import {
  unlessAborted,
  type Connect,
  type FrameCarrier,
  type PreflightCarrier,
} from "./carrier.js";
import {
  ContextChallenge,
  failure,
  InvocationError,
  isBoundaryFailure,
  type BoundaryFailure,
} from "./errors.js";
import { checkJson, kindOf, tokenText } from "./exact-json.js";
import {
  bindingBytes,
  CLOSE_FRAME,
  decodeOutputFrame,
  decodePreflightResult,
  encodeInput,
  encodeOpen,
  encodeOpenInput,
  FRAME_SLACK,
} from "./frames.js";
import { forbiddenReport, permitsReported, responseStep } from "./routing.js";
import { utf8Exceeds } from "./json.js";
import {
  admitOptions,
  admitRequest,
  type Admission,
  type InvokeOptions,
  type OperationInvoker,
  type OperationPreflight,
  type OperationRequest,
} from "./operation.js";

/**
 * Local evidence, readable through `control.diagnostic()`. The frozen view reflects
 * live counts until settlement, then retains the final counts. `written` values were
 * accepted by the carrier before settlement; `unwritten` are the other values
 * this hop received (refused, rejected, still in flight, or never written).
 * Whether the remote provider received any of them is not observable through
 * the frame contract.
 */
export interface RemoteInputEvidence {
  /** Tag that identifies this evidence among provider diagnostics. */
  readonly kind: "remote-input-evidence";
  /** Values the carrier accepted before settlement. Acceptance is not remote delivery. */
  readonly written: number;
  /** Values this hop received that the carrier had not accepted by settlement. None of them is resent. */
  readonly unwritten: number;
  /** What a rejecting carrier reported when the outer exchange failed. May hold private data. */
  readonly cause?: unknown;
  /** True for a rejected carrier operation even when it rejected with undefined. */
  readonly hasCause?: boolean;
}

interface InputCounts {
  written: number;
  unwritten: number;
  cause?: unknown;
}

// Keep the live view separate from the relay closure. Retaining it should
// retain only the counts and any reported cause, never an entire exchange.
function inputEvidence(counts: InputCounts): RemoteInputEvidence {
  const view: RemoteInputEvidence = {
    kind: "remote-input-evidence",
    get written() {
      return counts.written;
    },
    get unwritten() {
      return counts.unwritten;
    },
  };
  // Causes may hold private data. Inspect them directly, outside enumeration.
  Object.defineProperties(view, {
    cause: { get: () => counts.cause },
    hasCause: { get: () => Object.hasOwn(counts, "cause") },
  });
  return Object.freeze(view);
}

/** Carriers and default limits of a RemoteOperationInvoker, read once at construction. */
export interface RemoteOptions {
  /** Opens one exchange per attempt, on its first output read. Never called again for that attempt. */
  readonly connect: Connect;
  /** Unary preflight carrier. Without one, every preflight is ERR_EXECUTION_FAILED. */
  readonly preflight?: PreflightCarrier;
  /** Limits applied to every call before per-call overrides. */
  readonly limits?: Partial<InvocationLimits>;
}

/**
 * Whether a remotely named binding is one this request could select: it is in
 * the interface and matches the explicit binding, or belongs to the addressed
 * operation. An ordered selection must contain it and every listed binding
 * must belong to that operation. Only the peer knows what it can act on.
 */
function consistent(request: OperationRequest, binding: string): boolean {
  const record = request.interface.binding(binding);
  const address = request.address;
  const direct = address.kind === "binding";
  const key = direct ? address.binding : address.name;
  const selection = direct ? undefined : address.selection;
  let index = 0;
  return permitsReported((probe) => {
    switch (probe) {
      case "Known":
        return record !== undefined;
      case "Direct":
        return direct;
      case "SameKey":
        return key === binding;
      case "Belongs":
        return (
          record!.operation === request.interface.operationIdentifiedBy(key)
        );
      case "Ordered":
        return selection !== undefined;
      case "Listed":
        return selection!.includes(binding);
      case "Advance":
        return index < selection!.length;
      case "Candidate":
        return (
          request.interface.binding(selection![index++])?.operation ===
          record!.operation
        );
    }
  });
}

/** Every key `consistent` could accept, to bound the binding member of a frame. */
function candidateKeys(request: OperationRequest): readonly string[] {
  const address = request.address;
  if (address.kind === "binding") return [address.binding];
  if (address.selection !== undefined) return address.selection;
  const operation = request.interface.operationIdentifiedBy(address.name);
  return operation === undefined
    ? []
    : request.interface
        .operationBindings(operation)
        .map((record) => record.key);
}

/**
 * Admit a request for delegation by value. Its interface text is spliced into
 * the open frame unchanged but for surrounding JSON whitespace, so it must be
 * exactly one JSON object.
 */
function admitRemote(
  request: OperationRequest,
):
  | { readonly request: OperationRequest; readonly interfaceText: string }
  | BoundaryFailure {
  const admitted = admitRequest(request);
  if (isBoundaryFailure(admitted)) return admitted;
  let text: unknown;
  try {
    text = admitted.interface.text;
  } catch {
    text = undefined;
  }
  if (
    typeof text !== "string" ||
    checkJson(text, "top") !== undefined ||
    kindOf(text) !== "object"
  ) {
    return failure("invalid-request", "/interface");
  }
  return { request: admitted, interfaceText: tokenText(text) };
}

type Write = (frame: string) => Promise<"accepted" | "closed">;

async function pumpInput(
  io: ProviderIo,
  write: Write,
  count: (result: "accepted" | "closed") => void,
): Promise<void> {
  for (;;) {
    const value = await io.receive();
    if (value === undefined) {
      // Half-close, never cancellation. Optional once the exchange has ended.
      await write(CLOSE_FRAME);
      refreshOwner(io);
      return;
    }
    let result: "accepted" | "closed" = "closed";
    try {
      result = await write(encodeInput(value));
    } finally {
      count(result);
      refreshOwner(io);
    }
    if (result === "closed") return;
  }
}

async function relay(
  connect: Connect,
  open: string,
  request: OperationRequest,
  limits: InvocationLimits,
  io: ProviderIo,
  signal: AbortSignal,
  scope: AttemptScope,
): Promise<Outcome> {
  const lost = (): Outcome => {
    // The inner outcome is unknown: the outer exchange ended before a terminal frame.
    scope.recordFinding(failure("outer-transport-loss"));
    return errorOutcome(InvocationError.transportClosed());
  };
  const counts: InputCounts = { written: 0, unwritten: 0 };
  const evidence = inputEvidence(counts);
  let sealed = false;
  const seal = (): void => {
    if (sealed) return;
    sealed = true;
    // Every received value the carrier had not accepted by settlement is unwritten, including one in flight.
    counts.unwritten = io.received - counts.written;
  };
  const count = (result: "accepted" | "closed"): void => {
    if (sealed) return;
    if (result === "accepted") counts.written++;
    else counts.unwritten++;
  };
  // A connector may stop propagation even during event capture. Notify
  // it on its own signal, keeping the attempt's settlement private.
  const connection = new AbortController();
  let endInput: (() => void) | undefined;
  let releaseConnected: (() => void) | undefined;
  signal.addEventListener(
    "abort",
    () => {
      seal();
      // The attempt has published its outcome. Carrier callbacks may now
      // observe it or re-enter cancellation without changing it.
      endInput?.();
      connection.abort(signal.reason);
      releaseConnected?.();
    },
    { once: true },
  );
  let carrier: FrameCarrier;
  try {
    carrier = await connect(connection.signal);
  } catch (cause) {
    io.reportDiagnostic(cause);
    return lost();
  }
  io.reportDiagnostic(evidence);
  // Use a private backup if the carrier stops the abort event.
  // Local settlement or cancellation, an outer
  // failure and this hop's own terminal all end it; there is no cancel frame.
  const exchange = new AbortController();
  const waits = new AbortController();
  const release = (): void => {
    if (exchange.signal.aborted) return;
    exchange.abort();
    waits.abort();
    try {
      carrier.abort();
    } catch {
      // Nothing to retry: the exchange is over for this hop either way.
    }
  };
  refreshOwner(io);
  if (signal.aborted) {
    seal();
    release();
    return errorOutcome(InvocationError.cancelled());
  }
  releaseConnected = release;
  // Nothing reaches the carrier once this hop released it, and no write or read outlives the
  // release, even when a carrier honors neither the signal nor abort(). Each wait subscribes
  // to the release on its own and unsubscribes when it settles, so nothing accumulates per frame.
  const write: Write = (frame) => {
    refreshOwner(io);
    return unlessAborted(
      exchange.signal,
      "closed" as const,
      () => carrier.write(frame, exchange.signal),
      waits.signal,
    );
  };
  const read = (): Promise<string | undefined> => {
    refreshOwner(io);
    return unlessAborted(
      exchange.signal,
      undefined,
      () => carrier.read(exchange.signal),
      waits.signal,
    );
  };
  const fail = (cause: unknown): void => {
    // Rejections after settlement or release are expected and carry no evidence.
    if (waits.signal.aborted) return;
    if (!sealed) counts.cause = cause;
    // Wake a pending read on write failure without releasing the carrier yet.
    waits.abort();
  };
  const protocol = (finding: BoundaryFailure): Outcome => {
    scope.recordFinding(finding);
    return errorOutcome(InvocationError.frameProtocol());
  };
  try {
    // With a value policy, no admissible frame is larger: a bigger one is refused before parsing.
    // Without one, an output frame may carry any value and only the carrier bounds it.
    const maxFrame =
      limits.maxValueBytes === undefined
        ? undefined
        : FRAME_SLACK +
          bindingBytes(candidateKeys(request)) +
          Math.max(limits.maxValueBytes, limits.maxErrorBytes);
    if ((await write(open)) !== "accepted") return lost();
    // A failed input write is an outer failure: it releases the exchange and so ends a pending read.
    pumpInput(io, write, count).catch(fail);
    for (let selected = false; ; ) {
      const text = await read();
      refreshOwner(io);
      if (signal.aborted) return errorOutcome(InvocationError.cancelled());
      if (text === undefined) return lost();
      if (
        maxFrame !== undefined &&
        typeof text === "string" &&
        utf8Exceeds(text, maxFrame)
      ) {
        scope.recordFinding(failure("frame-resource-limit"));
        return errorOutcome(InvocationError.executionFailed());
      }
      const frame = decodeOutputFrame(text);
      if (isBoundaryFailure(frame)) return protocol(frame);
      const { binding, event } = frame;
      const [probe, yes, no] = responseStep(
        event.kind === "error" ? event.error.code : undefined,
        selected,
        binding !== undefined,
      );
      const action =
        probe && (binding === undefined || !consistent(request, binding))
          ? no
          : yes;
      switch (action) {
        case "Bind":
          if (binding === undefined || !scope.selectBinding(binding))
            return protocol(failure("frame-protocol", "/binding"));
          selected = true;
          break;
        case "Relay":
          break;
        case "RejectCode":
          return protocol(failure("frame-protocol", "/error/code"));
        case "RejectBinding":
          return protocol(failure("frame-protocol", "/binding"));
      }
      switch (event.kind) {
        case "output":
          await io.send(event.value);
          break;
        case "input-closed":
          io.closeInput();
          break;
        default:
          endInput = () => {
            try {
              carrier.end();
            } catch {
              // The exchange is released either way.
            }
          };
          return event;
      }
    }
  } catch (cause) {
    // A carrier that rejects instead of reporting closure lost the outer exchange.
    // (After local settlement, rejections land here too; that outcome is ignored.)
    fail(cause);
    return lost();
  } finally {
    // Stop the pump here. Settlement owns all host-visible cleanup.
    waits.abort();
  }
}

/**
 * Delegates each admitted call to a remote operation invoker. The request's
 * interface text, address and context travel unchanged; the remote selects
 * the binding. One attempt is one exchange and is never replayed. Needs no
 * SDK initialization.
 *
 * Cleanup is explicit: JavaScript has no drop, and garbage collection releases
 * nothing. An attempt connects on its first output read and holds its exchange
 * until it settles. Read output to its terminal, or call `output.abandon()`
 * (or `control.cancel()`) to end it early; aborting the call's signal does the
 * same. An attempt whose output is never read never connects. A preflight
 * waits as long as its carrier does unless the call's signal aborts it.
 */
export class RemoteOperationInvoker implements OperationInvoker {
  readonly #connect: Connect;
  readonly #preflight: PreflightCarrier | undefined;
  /** Read once at construction; a refusal here refuses every call. */
  readonly #limits: Partial<InvocationLimits> | BoundaryFailure;

  /**
   * Each option is read once, here. A carrier member whose read throws behaves
   * like a carrier that throws that cause when used (outer loss), and unreadable
   * limits refuse every call; construction itself never throws.
   */
  constructor(options: RemoteOptions) {
    let connect: Connect;
    let preflight: PreflightCarrier | undefined;
    let limits: Partial<InvocationLimits> | BoundaryFailure;
    try {
      connect = options.connect;
    } catch (cause) {
      connect = () => {
        throw cause;
      };
    }
    try {
      preflight = options.preflight;
    } catch (cause) {
      preflight = () => Promise.reject(cause);
    }
    try {
      limits = limitOverrides(options.limits);
    } catch {
      limits = failure("invalid-limits");
    }
    this.#connect = connect;
    this.#preflight = preflight;
    this.#limits = limits;
  }

  invoke(
    request: OperationRequest,
    options?: InvokeOptions,
  ): Admission<Invocation> {
    const call = admitOptions(options, this.#limits);
    if (isBoundaryFailure(call)) return { status: "refused", failure: call };
    const admitted = admitRemote(request);
    if (isBoundaryFailure(admitted))
      return { status: "refused", failure: admitted };
    const { request: admittedRequest, interfaceText } = admitted;
    const open = encodeOpen({
      interfaceText,
      address: admittedRequest.address,
      context: admittedRequest.context,
    });
    const connect = this.#connect;
    const limits = call.limits;
    return {
      status: "admitted",
      value: Invocation.create(limits, call.signal, (io, signal, scope) =>
        relay(connect, open, admittedRequest, limits, io, signal, scope),
      ),
    };
  }

  preflight(
    request: OperationRequest,
    options?: InvokeOptions,
  ): Admission<Promise<OperationPreflight>> {
    const call = admitOptions(options, this.#limits);
    if (isBoundaryFailure(call)) return { status: "refused", failure: call };
    const admitted = admitRemote(request);
    if (isBoundaryFailure(admitted))
      return { status: "refused", failure: admitted };
    const { request: admittedRequest, interfaceText } = admitted;
    const input = encodeOpenInput({
      interfaceText,
      address: admittedRequest.address,
      context: admittedRequest.context,
    });
    return {
      status: "admitted",
      value: remotePreflight(
        this.#preflight,
        input,
        admittedRequest,
        call.limits,
        call.signal,
      ),
    };
  }
}

async function remotePreflight(
  carrier: PreflightCarrier | undefined,
  input: string,
  request: OperationRequest,
  limits: InvocationLimits,
  external: AbortSignal | undefined,
): Promise<OperationPreflight> {
  const fail = (error: InvocationError): OperationPreflight => ({
    kind: "error",
    error,
  });
  if (carrier === undefined) return fail(InvocationError.executionFailed());
  const lifetime = preflightLifetime(external, "abandoned" as const);
  try {
    // A signal that throws here, after admission, is ERR_EXECUTION_FAILED before any carrier work.
    if (external?.aborted) return fail(InvocationError.cancelled());
    lifetime.listen();
    if (lifetime.signal.aborted) return fail(InvocationError.cancelled());
    let reply: unknown;
    try {
      reply = await lifetime.wait((signal) => carrier(input, signal));
    } catch {
      // The carrier failed instead of answering: an outer delivery failure, not a remote result.
      return fail(
        lifetime.signal.aborted || lifetime.missed()
          ? InvocationError.cancelled()
          : InvocationError.transportClosed(),
      );
    }
    if (reply === "abandoned" || lifetime.missed())
      return fail(InvocationError.cancelled());
    // Read once: nothing below re-reads the carrier's reply.
    const { kind, text } = reply as { kind?: unknown; text?: unknown };
    if (kind === "lost") return fail(InvocationError.transportClosed());
    if (typeof text !== "string" || (kind !== "error" && kind !== "result"))
      return fail(InvocationError.executionFailed());
    if (kind === "error") {
      if (utf8Exceeds(text, limits.maxErrorBytes))
        return fail(InvocationError.executionFailed());
      const error = InvocationError.fromText(text);
      // A challenge belongs only to a successful advisory result.
      if (
        !(error instanceof InvocationError) ||
        forbiddenReport("operationPreflight", error.code)
      )
        return fail(InvocationError.executionFailed());
      return fail(error);
    }
    // Bounded before parsing; the challenge itself is held to the error budget below.
    if (
      utf8Exceeds(
        text,
        FRAME_SLACK +
          bindingBytes(candidateKeys(request)) +
          limits.maxErrorBytes,
      )
    ) {
      return fail(InvocationError.executionFailed());
    }
    const result = decodePreflightResult(text);
    if (isBoundaryFailure(result) || !consistent(request, result.binding))
      return fail(InvocationError.executionFailed());
    if (result.challenge === null)
      return { kind: "answer", binding: result.binding, challenge: null };
    const challenge = ContextChallenge.parse(result.challenge);
    if (
      isBoundaryFailure(challenge) ||
      utf8Exceeds(result.challenge.text, limits.maxErrorBytes)
    ) {
      return fail(InvocationError.executionFailed());
    }
    return { kind: "answer", binding: result.binding, challenge };
  } catch {
    return fail(
      lifetime.signal.aborted
        ? InvocationError.cancelled()
        : InvocationError.executionFailed(),
    );
  } finally {
    lifetime.dispose();
  }
}
