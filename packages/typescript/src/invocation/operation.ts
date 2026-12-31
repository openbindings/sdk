/**
 * Binding invocation, operation addressing and caller-owned binding selection,
 * following crates/openbindings-invocation/src/{binding,operation}.rs.
 */
import {
  errorOutcome,
  preflightLifetime,
  refreshOwner,
  refused as refusedHandoff,
  Invocation,
  invocationLimits,
  limitOverrides,
  snapshotOutcome,
  type InvocationLimits,
  type Outcome,
  type ProviderIo,
} from "./channel.js";
import { checkJson, uniqueMember } from "./exact-json.js";
import type { BindingRecord, InterfaceView } from "./document.js";
import {
  bindingKeyAllowed,
  bindingStop,
  candidatesMember,
  checkKinds,
  forbiddenReport,
  permitsAdvice,
  permitsReported,
  preflightStop,
  providerRefusal,
  start,
  step,
  supportAction,
  selectionAllowed,
  unresolved,
  unusableAdvice,
} from "./routing.js";
import {
  Context,
  ContextChallenge,
  failure,
  hasLoneSurrogate,
  InvocationError,
  isBoundaryFailure,
  type BoundaryFailure,
} from "./errors.js";
import { utf8Exceeds } from "./json.js";

/** One binding to invoke. Admitted by value: providers receive a frozen copy. */
export interface BindingRequest {
  /** The caller's view; see InterfaceView for its lifetime. */
  readonly interface: InterfaceView;
  /** Nonempty key of a binding in `interface`. */
  readonly binding: string;
  /** Opaque attempt context made by `Context.parse`, or undefined. */
  readonly context: Context | undefined;
}

/**
 * How an operation request names its target: one explicit binding, or an
 * operation key or alias with an optional ordered, nonempty `selection` of
 * binding keys the caller accepts.
 */
export type OperationAddress =
  | {
      /** Explicit addressing, which bypasses selection and routing knowledge. */
      readonly kind: "binding";
      /** Key of the one binding to invoke. An absent key ends the attempt ERR_BINDING_NOT_FOUND. */
      readonly binding: string;
    }
  | {
      /** Addressing by operation, with the binding chosen by the invoker. */
      readonly kind: "operation";
      /** Operation key or alias in the flat namespace. An unknown name ends the attempt ERR_OPERATION_NOT_FOUND. */
      readonly name: string;
      /**
       * Binding keys of the operation the caller accepts, in preference order.
       * The first supported key wins. Without it, more than one supported
       * binding ends the attempt ERR_BINDING_SELECTION_REQUIRED.
       */
      readonly selection?: readonly string[];
    };

/** One operation call. Admitted by value: later mutation reaches neither selection nor frames. */
export interface OperationRequest {
  /** The caller's view; see InterfaceView for its lifetime. */
  readonly interface: InterfaceView;
  /** Explicit binding or operation address. */
  readonly address: OperationAddress;
  /** Opaque attempt context made by `Context.parse`, or undefined. */
  readonly context: Context | undefined;
}

/** A binding preflight answer: a challenge, null for no prediction, or inability to answer. */
export type PreflightAnswer =
  | {
      /** An advisory answer. It promises nothing about a later invocation. */
      readonly kind: "answer";
      /** The challenge an invocation is predicted to raise, or null for no prediction, which does not mean no context is needed. */
      readonly challenge: ContextChallenge | null;
    }
  | {
      /** No answer could be given. The preflight is over and nothing retries it. */
      readonly kind: "error";
      /** Why no answer was given. Never CONTEXT_REQUIRED, which the checked preflight turns into ERR_EXECUTION_FAILED. */
      readonly error: InvocationError;
    };

/** An operation preflight answer naming the binding it concerns, or inability to answer. */
export type OperationPreflight =
  | {
      /** An advisory answer for the selected binding. It promises nothing about a later invocation. */
      readonly kind: "answer";
      /** The binding the answer concerns. A later invocation selects again and may choose another. */
      readonly binding: string;
      /** The challenge an invocation is predicted to raise, or null for no prediction, which does not mean no context is needed. */
      readonly challenge: ContextChallenge | null;
    }
  | {
      /** No answer, including lookup and selection failures. Nothing retries it. */
      readonly kind: "error";
      /** Why no answer was given, for example ERR_BINDING_SELECTION_REQUIRED. Never CONTEXT_REQUIRED. */
      readonly error: InvocationError;
    };

/** A kind implementation. Hooks are called only through the checked functions below. */
export interface BindingInvoker {
  /** CONTEXT_REQUIRED precedes every output and effect; ERR_REFUSED precedes effects. */
  handleInvoke(
    request: BindingRequest,
    io: ProviderIo,
    signal: AbortSignal,
  ): Promise<Outcome>;
  /** Advisory only: never consume input, emit output or dispatch the operation. */
  handlePreflight(
    request: BindingRequest,
    signal: AbortSignal,
  ): Promise<PreflightAnswer>;
}

/** Optional native routing knowledge; not a portable kind-description query. */
export interface CanActOnKind {
  /** Whether this provider can act on bindings whose source has `kind`. Must not throw or block. */
  canActOn(kind: string): boolean;
}

/** Per-call options, read once at admission. */
export interface InvokeOptions {
  /** Cancels the attempt (ERR_CANCELLED) when aborted. Must be an AbortSignal of this realm. */
  readonly signal?: AbortSignal;
  /** Overrides layered over the invoker's own limits and the defaults. */
  readonly limits?: Partial<InvocationLimits>;
}

/** Local admission, separate from every invocation terminal. */
export type Admission<T> =
  | {
      /** Admitted locally. Lookup, selection and provider failures arrive later as the attempt's terminal. */
      readonly status: "admitted";
      /** The admitted Invocation or pending preflight. An Invocation does no work until its output is read. */
      readonly value: T;
    }
  | {
      /** Refused locally before any provider, carrier or network work. Nothing started and nothing retries it. */
      readonly status: "refused";
      /** Value-free evidence of the refusal. It is not an InvocationError and never reaches a peer. */
      readonly failure: BoundaryFailure;
    };

/** Invokes operations by address. Local (DefaultOperationInvoker) or delegated (RemoteOperationInvoker). */
export interface OperationInvoker {
  /** Admit one lazy attempt, or refuse it locally. Lookup and selection failures are the attempt's terminal. */
  invoke(
    request: OperationRequest,
    options?: InvokeOptions,
  ): Admission<Invocation>;
  /** Admit one advisory preflight. It never consumes input, emits output or dispatches the operation. */
  preflight(
    request: OperationRequest,
    options?: InvokeOptions,
  ): Admission<Promise<OperationPreflight>>;
}

function admitted<T>(value: T): Admission<T> {
  return { status: "admitted", value };
}
function refused<T>(reason: BoundaryFailure): Admission<T> {
  return { status: "refused", failure: reason };
}

/** Observe supplied keys without sorting, deduplicating or resolving them. */
export function admittedSelection(keys: readonly string[]): boolean {
  const empty = keys.length === 0;
  const blank = !empty && keys.some((key) => key.length === 0);
  return selectionAllowed[(empty ? 2 : 0) + (blank ? 1 : 0)] === true;
}

/**
 * Address shape only (Rust `OperationRequest::admit`); missing names stay terminals.
 * Names are Unicode scalar strings, so a lone surrogate (escaped or not) is refused.
 */
export function admitAddress(
  address: OperationAddress,
): BoundaryFailure | undefined {
  if (address.kind === "binding") {
    return hasLoneSurrogate(address.binding)
      ? failure("unpaired-string", "/binding")
      : undefined;
  }
  if (hasLoneSurrogate(address.name))
    return failure("unpaired-string", "/operation");
  if (address.selection !== undefined) {
    if (!admittedSelection(address.selection)) {
      return failure("invalid-request", "/selection");
    }
    const at = address.selection.findIndex((key) => hasLoneSurrogate(key));
    if (at >= 0) return failure("unpaired-string", `/selection/${at}`);
  }
  return undefined;
}

/** Per-call options as admitted: limits combined and checked, and the caller's signal. */
export interface AdmittedOptions {
  readonly limits: InvocationLimits;
  readonly signal: AbortSignal | undefined;
}

/**
 * Admit per-call options by value, layered over an invoker's own overrides
 * (already read by `limitOverrides`, possibly into a refusal). Each member is
 * read once. Unreadable or invalid limits are `invalid-limits`; options that
 * are not an object, or a signal that is not an AbortSignal of this realm whose
 * `aborted` reads as a boolean, `invalid-request`. That one read is a brand
 * check: an object made from `AbortSignal.prototype` or a throwing `aborted`
 * accessor is refused here instead of throwing from invoke or preflight.
 * Nothing here throws, so every entry point refuses instead.
 */
export function admitOptions(
  options: unknown,
  base: Partial<InvocationLimits> | BoundaryFailure = {},
): AdmittedOptions | BoundaryFailure {
  if (isBoundaryFailure(base)) return base;
  let limits: unknown;
  let signal: unknown;
  if (options !== undefined) {
    if (typeof options !== "object" || options === null)
      return failure("invalid-request");
    try {
      limits = (options as { limits?: unknown }).limits;
    } catch {
      return failure("invalid-limits");
    }
    try {
      signal = (options as { signal?: unknown }).signal;
    } catch {
      return failure("invalid-request");
    }
  }
  const call = limitOverrides(limits);
  if (isBoundaryFailure(call)) return call;
  const combined = invocationLimits({ ...base, ...call });
  if (isBoundaryFailure(combined)) return combined;
  if (signal !== undefined) {
    try {
      if (
        !(signal instanceof AbortSignal) ||
        typeof signal.aborted !== "boolean"
      )
        return failure("invalid-request");
    } catch {
      // A throwing proxy trap or accessor is no signal.
      return failure("invalid-request");
    }
  }
  return Object.freeze({
    limits: combined,
    signal: signal as AbortSignal | undefined,
  });
}

/** The one context rule for every entry point: absent, or made by `Context.parse`. */
function admitContext(context: unknown): BoundaryFailure | undefined {
  return context === undefined || Context.is(context)
    ? undefined
    : failure("invalid-request", "/context");
}

/** A frozen copy of an address, read once; undefined if it is not address-shaped. */
function copyAddress(address: OperationAddress): OperationAddress | undefined {
  try {
    const { kind, binding, name, selection } = address as {
      kind?: unknown;
      binding?: unknown;
      name?: unknown;
      selection?: unknown;
    };
    if (kind === "binding")
      return typeof binding === "string"
        ? Object.freeze({ kind, binding })
        : undefined;
    if (kind !== "operation" || typeof name !== "string") return undefined;
    if (selection === undefined) return Object.freeze({ kind, name });
    if (!Array.isArray(selection)) return undefined;
    const keys: unknown[] = Array.from(selection);
    if (!keys.every((key) => typeof key === "string")) return undefined;
    return Object.freeze({
      kind,
      name,
      selection: Object.freeze(keys as string[]),
    });
  } catch {
    return undefined;
  }
}

/**
 * Admit a request by value: the address and context are read once into a
 * frozen request, so selection, identity checks and frame encoding all see
 * the same request. The context must be one `Context.parse` made.
 */
export function admitRequest(
  request: OperationRequest,
): OperationRequest | BoundaryFailure {
  let parts: OperationRequest;
  try {
    const { interface: view, address, context } = request;
    parts = { interface: view, address, context };
  } catch {
    return failure("invalid-request");
  }
  const address = copyAddress(parts.address);
  if (address === undefined) return failure("invalid-request");
  const shape = admitAddress(address);
  if (shape !== undefined) return shape;
  const context = admitContext(parts.context);
  if (context !== undefined) return context;
  return Object.freeze({
    interface: parts.interface,
    address,
    context: parts.context,
  });
}

/**
 * Refuse an interface without the functions this call reads. Without them the
 * call would throw, or fail as if the provider had been at work.
 */
function admitView(
  view: unknown,
  reads: readonly (keyof InterfaceView)[],
): BoundaryFailure | undefined {
  try {
    if (
      reads.every((name) => typeof (view as InterfaceView)[name] === "function")
    )
      return undefined;
  } catch {
    // Neither undefined, null nor a throwing accessor is an interface.
  }
  return failure("invalid-request", "/interface");
}

/**
 * `admitRequest` for an invoker, which reads the interface as well: a local one
 * to select, a remote one to check the binding and the errors that come back.
 */
export function admitCall(
  request: OperationRequest,
): OperationRequest | BoundaryFailure {
  const admitted = admitRequest(request);
  if (isBoundaryFailure(admitted)) return admitted;
  const { address } = admitted;
  const refusal = admitView(
    admitted.interface,
    address.kind === "binding"
      ? ["binding"]
      : address.selection === undefined
        ? ["operationIdentifiedBy", "operationBindings", "binding"]
        : ["operationIdentifiedBy", "binding"],
  );
  return refusal ?? admitted;
}

function admitBindingKey(key: unknown): BoundaryFailure | undefined {
  if (typeof key !== "string" || !bindingKeyAllowed[Number(key.length === 0)])
    return failure("invalid-request", "/binding");
  return hasLoneSurrogate(key)
    ? failure("unpaired-string", "/binding")
    : undefined;
}

/**
 * Admit a binding request by value, as `admitRequest` does for operations:
 * each member is read once into the frozen request the provider receives,
 * so later mutation or getter answers reach neither checks nor provider.
 */
function admitBindingRequest(
  request: BindingRequest,
): BindingRequest | BoundaryFailure {
  let parts: { interface: unknown; binding: unknown; context: unknown };
  try {
    const { interface: view, binding, context } = request;
    parts = { interface: view, binding, context };
  } catch {
    return failure("invalid-request");
  }
  const key = admitBindingKey(parts.binding);
  if (key !== undefined) return key;
  const context = admitContext(parts.context);
  if (context !== undefined) return context;
  const view = admitView(parts.interface, ["binding"]);
  if (view !== undefined) return view;
  return Object.freeze({
    interface: parts.interface as InterfaceView,
    binding: parts.binding as string,
    context: parts.context as Context | undefined,
  });
}

/** Read a binding preflight answer once into a frozen copy, or undefined if it is not one. */
function snapshotAnswer(value: unknown): PreflightAnswer | undefined {
  try {
    if (typeof value !== "object" || value === null) return undefined;
    const { kind } = value as { kind?: unknown };
    if (kind === "error") {
      const { error } = value as { error?: unknown };
      return InvocationError.is(error)
        ? Object.freeze({ kind, error })
        : undefined;
    }
    if (kind !== "answer") return undefined;
    const { challenge } = value as { challenge?: unknown };
    return challenge === null || ContextChallenge.is(challenge)
      ? Object.freeze({ kind, challenge })
      : undefined;
  } catch {
    return undefined;
  }
}

/** Supply one row or one set membership observation when requested by the
 * generated program. An ordered check uses the original keys, including repeats. */
function scanKinds(
  rule: Parameters<typeof checkKinds>[0],
  view: InterfaceView,
  operation: string,
  selection: readonly string[] | undefined,
  hasKey: (key: string) => boolean,
  hasKind: (kind: string) => boolean,
): boolean {
  let rows: readonly BindingRecord[] | undefined;
  let at = 0;
  let listed: string | undefined;
  let row: BindingRecord | undefined;
  return checkKinds(rule, (fact) => {
    switch (fact) {
      case "NextBinding":
        rows ??= view.operationBindings(operation);
        if (at >= rows.length) return false;
        row = rows[at++];
        if (row === undefined) throw new TypeError("Missing binding record");
        return true;
      case "NextListed":
        if (at >= selection!.length) return false;
        listed = selection![at++];
        if (listed === undefined) return false;
        row = view.binding(listed);
        return true;
      case "Key":
        return hasKey(listed ?? row!.key);
      case "Kind":
        return row !== undefined && hasKind(row.kind);
    }
  });
}

/**
 * Whether a reported binding is one this request could select: it is in
 * the interface and matches the explicit binding, or belongs to the addressed
 * operation. An ordered selection must contain it and every listed binding
 * must belong to that operation. Only the provider knows what it can act on.
 */
export function consistent(
  request: OperationRequest,
  binding: string,
): boolean {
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
      case "SoleForKind":
      case "FirstForKind":
        return scanKinds(
          probe,
          request.interface,
          record!.operation,
          selection,
          (key) => key === binding,
          (kind) => kind === record!.kind,
        );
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

/** Check selection errors against the request. Keep admissible errors and data intact. */
export function consistentAdvice(
  request: OperationRequest,
  error: InvocationError,
): boolean {
  const address = request.address;
  let operation: string | undefined;
  let keys: string[] = [];
  return permitsAdvice(error.code, (fact) => {
    switch (fact) {
      case "OperationAddress":
        return address.kind === "operation";
      case "UnknownName":
        return (
          address.kind === "operation" &&
          request.interface.operationIdentifiedBy(address.name) === undefined
        );
      case "NoSelection":
        return address.kind === "operation" && address.selection === undefined;
      case "Identified":
        if (address.kind !== "operation") return false;
        operation = request.interface.operationIdentifiedBy(address.name);
        return operation !== undefined;
      case "MultipleKeys": {
        if (error.data === undefined) return false;
        const raw = uniqueMember(error.data.text, candidatesMember);
        if (raw === undefined || checkJson(raw, "none", 1)) return false;
        const parsed: unknown = JSON.parse(raw);
        if (
          !Array.isArray(parsed) ||
          !parsed.every((key) => typeof key === "string")
        )
          return false;
        keys = parsed;
        return keys.length > 1;
      }
      case "Distinct":
        return new Set(keys).size === keys.length;
      case "WholeKinds": {
        const reported = new Set(keys);
        const kinds = new Set(
          keys.map((k) => request.interface.binding(k)!.kind),
        );
        return scanKinds(
          fact,
          request.interface,
          operation!,
          undefined,
          (key) => reported.has(key),
          (kind) => kinds.has(kind),
        );
      }
      case "AllBelong":
        return keys.every(
          (key) => request.interface.binding(key)?.operation === operation,
        );
    }
  });
}

/** Read an operation preflight result once into a frozen copy, or undefined if it is not one. */
export function snapshotPreflight(
  request: OperationRequest,
  value: unknown,
): OperationPreflight | undefined {
  try {
    if (typeof value !== "object" || value === null) return undefined;
    const { kind } = value as { kind?: unknown };
    if (kind === "error") {
      const { error } = value as { error?: unknown };
      return InvocationError.is(error) &&
        !forbiddenReport("operationPreflight", error.code) &&
        consistentAdvice(request, error)
        ? Object.freeze({ kind, error })
        : undefined;
    }
    if (kind !== "answer") return undefined;
    const { binding, challenge } = value as {
      binding?: unknown;
      challenge?: unknown;
    };
    if (
      typeof binding !== "string" ||
      isBoundaryFailure(admitBindingKey(binding)) ||
      !consistent(request, binding)
    )
      return undefined;
    return challenge === null || ContextChallenge.is(challenge)
      ? Object.freeze({ kind, binding, challenge })
      : undefined;
  } catch {
    return undefined;
  }
}

/** Resolve an address using only the document and routing knowledge. */
export function select(
  view: InterfaceView,
  address: OperationAddress,
  router: CanActOnKind,
): { readonly binding: string } | InvocationError {
  // Snapshot once before asking the host. It can re-enter selection.
  const direct = address.kind === "binding";
  const key = direct ? address.binding : address.name;
  const selection = direct ? undefined : address.selection;
  const keys = selection === undefined ? undefined : [...selection];
  const saved: BindingRecord[] = [];
  const support = new Map<string, boolean>();
  let operation: string | undefined;
  let current: BindingRecord | undefined;
  let candidates: Iterator<BindingRecord> | undefined;
  let index = 0;
  let state = start;
  for (;;) {
    const [action, yes, no] = step(state);
    let observed = true;
    switch (action) {
      case "Direct":
        observed = direct;
        break;
      case "Lookup":
        current = view.binding(key);
        observed = current !== undefined;
        break;
      case "Identify":
        operation = view.operationIdentifiedBy(key);
        observed = operation !== undefined;
        break;
      case "Ordered":
        observed = keys !== undefined;
        break;
      case "Advance":
        observed = index < keys!.length;
        current = observed ? view.binding(keys![index++]) : undefined;
        break;
      case "Belongs":
        observed = current?.operation === operation;
        break;
      case "Rewind":
        index = 0;
        break;
      case "SupportsKindOnce": {
        const kind = current!.kind;
        if (supportAction(support.has(kind)) === "QueryAndStore")
          support.set(kind, router.canActOn(kind));
        observed = support.get(kind)!;
        break;
      }
      case "Candidates":
        candidates = view.operationBindings(operation!)[Symbol.iterator]();
        break;
      case "Next": {
        const item = candidates!.next();
        observed = !item.done;
        current = item.value;
        break;
      }
      case "Save":
        saved.push(current!);
        break;
      case "Empty":
        observed = saved.length === 0;
        break;
      case "Single":
        observed = saved.length === 1;
        break;
      case "Choose":
        return { binding: current!.key };
      case "Sole":
        return { binding: saved[0].key };
      case "Ambiguous":
        return InvocationError.selectionRequired(saved.map((b) => b.key));
      case "Unknown":
      case "Missing":
        return InvocationError.of(unresolved[action]);
      default: {
        const unknown: never = action;
        throw new Error(String(unknown));
      }
    }
    state = observed ? yes : no;
  }
}

function admitProviderOutcome(
  value: unknown,
  io: ProviderIo,
  record: (finding: BoundaryFailure) => void,
): Outcome {
  // Read once. A value that is not an Outcome is refused here and never handed back:
  // the lifecycle would read it again, and a getter could then answer a reserved code or success.
  const outcome = snapshotOutcome(value);
  if (outcome === undefined) {
    io.reportDiagnostic(value);
    record(failure("invalid-outcome"));
    return errorOutcome(InvocationError.executionFailed());
  }
  const action =
    outcome.kind === "error" ? providerRefusal(outcome.error.code) : undefined;
  if (action !== undefined) {
    const refusal = refusedHandoff(action);
    record(refusal.finding);
    return refusal.outcome;
  }
  return outcome;
}

function attempt(
  provider: BindingInvoker,
  limits: InvocationLimits,
  resolved: BindingRequest | InvocationError,
  signal: AbortSignal | undefined,
  selected?: string,
): Invocation {
  return Invocation.create(
    limits,
    signal,
    async (io, local, scope) => {
      // Selection failures belong to the invocation and are not provider codes.
      if (resolved instanceof InvocationError) return errorOutcome(resolved);
      const stop = bindingStop(
        resolved.interface.binding(resolved.binding) !== undefined,
      );
      if (stop !== undefined) return errorOutcome(InvocationError.of(stop));
      // The view and the provider are host objects. Either lookup can
      // synchronously cancel this call. Respect the already settled result
      // before entering the next host callback.
      refreshOwner(io);
      if (local.aborted) return errorOutcome(InvocationError.cancelled());
      const invoke = provider.handleInvoke;
      refreshOwner(io);
      if (local.aborted) return errorOutcome(InvocationError.cancelled());
      const outcome: unknown = await Reflect.apply(invoke, provider, [
        resolved,
        io,
        local,
      ]);
      return admitProviderOutcome(outcome, io, (finding) =>
        scope.recordFinding(finding),
      );
    },
    selected,
  );
}

/** Checked binding invocation (Rust `BindingInvokerExt::invoke_with_limits`). */
export function invokeBinding(
  provider: BindingInvoker,
  request: BindingRequest,
  options?: InvokeOptions,
): Admission<Invocation> {
  const call = admitOptions(options);
  if (isBoundaryFailure(call)) return refused(call);
  const admittedRequest = admitBindingRequest(request);
  if (isBoundaryFailure(admittedRequest)) return refused(admittedRequest);
  return admitted(attempt(provider, call.limits, admittedRequest, call.signal));
}

async function runPreflight(
  provider: BindingInvoker,
  limits: InvocationLimits,
  request: BindingRequest | InvocationError,
  external: AbortSignal | undefined,
): Promise<PreflightAnswer> {
  const abandoned = Symbol("abandoned");
  const lifetime = preflightLifetime(external, abandoned);
  const fail = (code: string): PreflightAnswer => ({
    kind: "error",
    error: InvocationError.of(code),
  });
  try {
    // A signal that throws here, after admission, is ERR_EXECUTION_FAILED before any provider work.
    const withdrawn = external?.aborted === true;
    const oversized =
      !withdrawn &&
      request instanceof InvocationError &&
      utf8Exceeds(request.toText(), limits.maxErrorBytes);
    const stop = preflightStop(withdrawn, oversized);
    if (stop !== undefined) return fail(stop);
    if (request instanceof InvocationError)
      return { kind: "error", error: request };
    const missing = bindingStop(
      request.interface.binding(request.binding) !== undefined,
    );
    if (missing !== undefined) return fail(missing);
    lifetime.listen();
    const interrupted = preflightStop(lifetime.signal.aborted);
    if (interrupted !== undefined) return fail(interrupted);
    // Read once: later checks never re-read a provider getter.
    let reply: unknown;
    try {
      reply = await lifetime.wait<unknown>((signal) => {
        const advise = provider.handlePreflight;
        if (signal.aborted || lifetime.missed())
          return Promise.resolve(abandoned);
        return Reflect.apply(advise, provider, [request, signal]);
      });
    } catch {
      reply = undefined;
    }
    const interruptedReply = reply === abandoned || lifetime.missed();
    const answer = interruptedReply ? undefined : snapshotAnswer(reply);
    const excluded =
      answer?.kind === "error" &&
      forbiddenReport("bindingPreflight", answer.error.code);
    const encoded = excluded
      ? undefined
      : answer?.kind === "error"
        ? answer.error.toText()
        : answer?.challenge?.value.text;
    const tooLarge =
      encoded !== undefined && utf8Exceeds(encoded, limits.maxErrorBytes);
    const replacement = preflightStop(interruptedReply, tooLarge, excluded);
    if (replacement !== undefined) return fail(replacement);
    return answer ?? fail(unusableAdvice);
  } catch {
    return fail(unusableAdvice);
  } finally {
    lifetime.dispose();
  }
}

/** Checked binding preflight. `null` is no prediction, not a promise. */
export function preflightBinding(
  provider: BindingInvoker,
  request: BindingRequest,
  options?: InvokeOptions,
): Admission<Promise<PreflightAnswer>> {
  const call = admitOptions(options);
  if (isBoundaryFailure(call)) return refused(call);
  const admittedRequest = admitBindingRequest(request);
  if (isBoundaryFailure(admittedRequest)) return refused(admittedRequest);
  return admitted(
    runPreflight(provider, call.limits, admittedRequest, call.signal),
  );
}

/** Operation invoker over one binding invoker with routing knowledge. */
export class DefaultOperationInvoker implements OperationInvoker {
  readonly #provider: BindingInvoker & CanActOnKind;
  /** Read once at construction; a refusal here refuses every call. */
  readonly #limits: Partial<InvocationLimits> | BoundaryFailure;

  /**
   * Construction never throws. If the limits object or its members cannot be
   * read, every call refuses with `invalid-limits`. Otherwise each call can
   * override individual limits before the resulting values are checked.
   */
  constructor(
    provider: BindingInvoker & CanActOnKind,
    limits?: Partial<InvocationLimits>,
  ) {
    this.#provider = provider;
    this.#limits = limitOverrides(limits);
  }

  /**
   * Select without context, schema work or provider work other than canActOn.
   * Capture the address before consulting the view or provider. Unlike
   * invoke and preflight, this performs no request admission, and an ambiguous
   * choice lists every candidate however long the list, past `maxErrorBytes`.
   */
  select(request: OperationRequest):
    | {
        /** Key of the selected binding. It reserves nothing, since invoke and preflight select again. */
        readonly binding: string;
      }
    | InvocationError {
    return select(request.interface, request.address, this.#provider);
  }

  #resolve(request: OperationRequest): BindingRequest | InvocationError {
    const selected = this.select(request);
    if (selected instanceof InvocationError) return selected;
    return Object.freeze({
      interface: request.interface,
      binding: selected.binding,
      context: request.context,
    });
  }

  invoke(
    request: OperationRequest,
    options?: InvokeOptions,
  ): Admission<Invocation> {
    const call = admitOptions(options, this.#limits);
    if (isBoundaryFailure(call)) return refused(call);
    const admittedRequest = admitCall(request);
    if (isBoundaryFailure(admittedRequest)) return refused(admittedRequest);
    const resolved = this.#resolve(admittedRequest);
    // The selection is fixed at construction, before an already-aborted signal settles the attempt.
    const selected =
      resolved instanceof InvocationError ? undefined : resolved.binding;
    return admitted(
      attempt(this.#provider, call.limits, resolved, call.signal, selected),
    );
  }

  preflight(
    request: OperationRequest,
    options?: InvokeOptions,
  ): Admission<Promise<OperationPreflight>> {
    const call = admitOptions(options, this.#limits);
    if (isBoundaryFailure(call)) return refused(call);
    const admittedRequest = admitCall(request);
    if (isBoundaryFailure(admittedRequest)) return refused(admittedRequest);
    const resolved = this.#resolve(admittedRequest);
    return admitted(
      runPreflight(this.#provider, call.limits, resolved, call.signal).then(
        (answer): OperationPreflight => {
          if (answer.kind === "error") return answer;
          if (resolved instanceof InvocationError)
            return { kind: "error", error: resolved };
          return {
            kind: "answer",
            binding: resolved.binding,
            challenge: answer.challenge,
          };
        },
      ),
    );
  }
}
