/**
 * Transparent delegation: an OperationInvoker that relays one attempt to a
 * remote operation invoker over a FrameCarrier, using the pinned
 * invokeOperation frames. It selects nothing, validates no operation value and
 * never retries. The local lifecycle (channel.ts) still bounds every handoff.
 */
import {
  errorOutcome,
  observeAbort,
  Invocation,
  limitOverrides,
  type AttemptScope,
  type InvocationLimits,
  type Outcome,
  type OutputEvent,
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
 * Local evidence, readable through `control.diagnostic()`. It is live while the
 * attempt is unsettled and frozen once it settles. `written` values were
 * accepted by the carrier before settlement; `unwritten` are the other values
 * this hop received (refused, rejected, still in flight, or never written).
 * Whether the remote provider received any of them is not observable through
 * the frame contract.
 */
export interface RemoteInputEvidence {
  /** Tag that identifies this evidence among provider diagnostics. */
  readonly kind: "remote-input-evidence";
  /** Values the carrier accepted before settlement. Acceptance is not remote delivery. */
  written: number;
  /** Values this hop received that the carrier had not accepted by settlement. None of them is resent. */
  unwritten: number;
  /** What a rejecting carrier reported when the outer exchange failed. May hold private data. */
  cause?: unknown;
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
 * Failures of operation lookup and selection themselves. Neither can follow a
 * selection, so they are admissible only on a first frame that names no binding.
 */
const SELECTION_FAILURE_CODES = new Set([
  "ERR_OPERATION_NOT_FOUND",
  "ERR_BINDING_SELECTION_REQUIRED",
]);

const selectionFailure = (event: OutputEvent): boolean =>
  event.kind === "error" && SELECTION_FAILURE_CODES.has(event.error.code);

/**
 * Whether a remotely named binding is one this request could select: it is in
 * the interface and matches the explicit binding, or belongs to the addressed
 * operation and, with a selection, is listed in it.
 */
function consistent(request: OperationRequest, binding: string): boolean {
  const record = request.interface.binding(binding);
  if (record === undefined) return false;
  const address = request.address;
  if (address.kind === "binding") return address.binding === binding;
  if (
    record.operation !== request.interface.operationIdentifiedBy(address.name)
  )
    return false;
  return address.selection === undefined || address.selection.includes(binding);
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
      return;
    }
    let result: "accepted" | "closed" = "closed";
    try {
      result = await write(encodeInput(value));
    } finally {
      count(result);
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
  let carrier: FrameCarrier;
  try {
    carrier = await connect(signal);
  } catch (cause) {
    io.reportDiagnostic(cause);
    return lost();
  }
  const evidence: RemoteInputEvidence = {
    kind: "remote-input-evidence",
    written: 0,
    unwritten: 0,
  };
  let sealed = false;
  const seal = (): void => {
    if (sealed) return;
    sealed = true;
    // Every received value the carrier had not accepted by settlement is unwritten, including one in flight.
    evidence.unwritten = io.received - evidence.written;
    Object.freeze(evidence);
  };
  const count = (result: "accepted" | "closed"): void => {
    if (sealed) return;
    if (result === "accepted") evidence.written++;
    else evidence.unwritten++;
  };
  io.reportDiagnostic(evidence);
  // `signal` aborts exactly when the attempt settles: the evidence is fixed from then on.
  if (signal.aborted) seal();
  else signal.addEventListener("abort", seal, { once: true });
  // One controller bounds the exchange. Local settlement or cancellation, an outer
  // failure and this hop's own terminal all end it; there is no cancel frame.
  const exchange = new AbortController();
  const release = (): void => {
    if (exchange.signal.aborted) return;
    exchange.abort();
    try {
      carrier.abort();
    } catch {
      // Nothing to retry: the exchange is over for this hop either way.
    }
  };
  if (signal.aborted) {
    release();
    return errorOutcome(InvocationError.cancelled());
  }
  signal.addEventListener("abort", release, { once: true });
  // Nothing reaches the carrier once this hop released it, and no write or read outlives the
  // release, even when a carrier honors neither the signal nor abort(). Each wait subscribes
  // to the release on its own and unsubscribes when it settles, so nothing accumulates per frame.
  const write: Write = (frame) =>
    unlessAborted(exchange.signal, "closed" as const, () =>
      carrier.write(frame, exchange.signal),
    );
  const read = (): Promise<string | undefined> =>
    unlessAborted(exchange.signal, undefined, () =>
      carrier.read(exchange.signal),
    );
  const fail = (cause: unknown): void => {
    // Rejections after settlement or release are expected and carry no evidence.
    if (exchange.signal.aborted) return;
    if (!sealed) evidence.cause = cause;
    release();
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
    for (let first = true; ; first = false) {
      const text = await read();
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
      // Checked before the name is adopted, so a refused frame never fixes the attempt's identity.
      if (selectionFailure(event) && (!first || binding !== undefined)) {
        return protocol(failure("frame-protocol", "/error/code"));
      }
      if (binding !== undefined) {
        if (
          !first ||
          !consistent(request, binding) ||
          !scope.selectBinding(binding)
        ) {
          return protocol(failure("frame-protocol", "/binding"));
        }
      } else if (first && event.kind !== "error") {
        // A value, closure or completion follows a selection, which the first frame must name.
        // An attempt that ends before selecting names none, so an unnamed first error of any
        // code, a valid challenge included, is relayed as it came and selects nothing here.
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
          // The terminal is decided; ending input and releasing below cannot turn it into cancellation or loss.
          try {
            carrier.end();
          } catch {
            // Released below either way.
          }
          return event;
      }
    }
  } catch (cause) {
    // A carrier that rejects instead of reporting closure lost the outer exchange.
    // (After local settlement, rejections land here too; that outcome is ignored.)
    fail(cause);
    return lost();
  } finally {
    signal.removeEventListener("abort", release);
    release();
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
  const local = new AbortController();
  const onAbort = (): void => {
    let reason: unknown;
    try {
      reason = external?.reason;
    } catch {
      // An unreadable reason still cancels, with the default reason.
    }
    local.abort(reason);
  };
  let detach: (() => void) | undefined;
  try {
    // A signal that throws here, after admission, is ERR_EXECUTION_FAILED before any carrier work.
    if (external?.aborted) return fail(InvocationError.cancelled());
    if (external) detach = observeAbort(external, onAbort);
    if (local.signal.aborted) return fail(InvocationError.cancelled());
    const abandoned = new Promise<"abandoned">((resolve) => {
      local.signal.addEventListener("abort", () => resolve("abandoned"), {
        once: true,
      });
    });
    let reply: unknown;
    try {
      reply = await Promise.race([carrier(input, local.signal), abandoned]);
    } catch {
      // The carrier failed instead of answering: an outer delivery failure, not a remote result.
      return fail(
        local.signal.aborted
          ? InvocationError.cancelled()
          : InvocationError.transportClosed(),
      );
    }
    if (reply === "abandoned") return fail(InvocationError.cancelled());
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
        error.code === "CONTEXT_REQUIRED"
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
      local.signal.aborted
        ? InvocationError.cancelled()
        : InvocationError.executionFailed(),
    );
  } finally {
    try {
      detach?.();
    } catch {
      // As at settlement: the caller's listener is not ours to keep, and the answer stands.
    }
    local.abort();
  }
}
