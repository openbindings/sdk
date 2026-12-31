import {
  objectMembers,
  isScanFailure,
  checkClosed,
  checkJson,
  kindOf,
  closedMembers,
} from "./exact-json.js";
import { Json, scannedJson } from "./json.js";
import {
  bindingKeyAllowed,
  candidatesMember,
  challengeErrors,
  challengeEnvelope,
  diagnosticCode,
  errorEnvelope,
  errorRule,
  uniqueContextMembers,
  unresolved,
} from "./routing.js";

/** Local, value-free evidence. It never enters a frame or a portable error. */
export type BoundaryFailureKind =
  | "invalid-limits"
  | "invalid-request"
  | "invalid-carrier"
  | "unpaired-string"
  | "terminal-resource-limit"
  | "output-resource-limit"
  | "frame-resource-limit"
  | "challenge-after-output"
  | "reserved-provider-code"
  | "provider-exception"
  | "invalid-outcome"
  | "invalid-value"
  | "selected-binding-late"
  | "frame-protocol"
  | "outer-transport-loss";

/**
 * Local, value-free refusal evidence. It is not an InvocationError, never
 * enters a frame and never reaches a peer. A host may build one as a plain
 * object, for example to refuse a document in `ServeOptions.admit`.
 */
export interface BoundaryFailure {
  /** Which local check refused. Evidence for the host only, never a portable error code. */
  readonly kind: BoundaryFailureKind;
  /** JSON Pointer into the refused carrier, or "" for the whole exchange. */
  readonly pointer: string;
}

export function failure(
  kind: BoundaryFailureKind,
  pointer = "",
): BoundaryFailure {
  return Object.freeze({ kind, pointer });
}

/**
 * Structural check for an object with `kind` and `pointer` members. It is not
 * a brand check, so any object of that shape passes and its origin is unproven.
 */
export function isBoundaryFailure(value: unknown): value is BoundaryFailure {
  return (
    typeof value === "object" &&
    value !== null &&
    "kind" in value &&
    "pointer" in value
  );
}

const LONE_SURROGATE =
  /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/;

export function hasLoneSurrogate(value: string): boolean {
  return LONE_SURROGATE.test(value);
}

/** A selected key or binding-invoker key. Operation addresses are resolved separately. */
export function validBindingKey(key: unknown): key is string {
  return (
    typeof key === "string" &&
    bindingKeyAllowed[Number(key.length === 0)] &&
    !hasLoneSurrogate(key)
  );
}

// Only classify the already scanned token. An empty JSON string has
// exactly one spelling, and member values exclude outer whitespace.
function challengeFact(
  field: string | undefined,
): keyof typeof challengeErrors {
  if (field === undefined) return "Missing";
  switch (kindOf(field)) {
    case "object":
      return "Object";
    case "string":
      return field === '""' ? "EmptyString" : "Text";
    default:
      return "Other";
  }
}

/** The shared `{message, schema}` challenge. Neither a trust verdict nor permission to disclose. */
export class ContextChallenge {
  readonly #genuine = true;
  /** The exact challenge object, relayed unchanged as CONTEXT_REQUIRED data. Its `schema` describes the context asked for and grants nothing. */
  readonly value: Json;
  /** Producer's words for a person; display only. */
  readonly message: string;

  private constructor(value: Json, message: string) {
    this.value = value;
    this.message = message;
    Object.freeze(this);
  }

  /** Whether `value` was made by `parse`, not an object posing as a challenge. */
  static is(value: unknown): value is ContextChallenge {
    return typeof value === "object" && value !== null && #genuine in value;
  }

  /**
   * Admit a closed object with a nonempty string `message` and an object
   * `schema` and no other member. Anything else is an `invalid-carrier`
   * BoundaryFailure, whose pointer starts at the challenge. It never evaluates the schema.
   * SDK initialization and engine failures still throw.
   */
  static parse(value: Json): ContextChallenge | BoundaryFailure {
    if (!Json.is(value)) return failure("invalid-carrier", "");
    const members = closedMembers(value.text, challengeEnvelope);
    if (!members) return failure("invalid-carrier", "");
    const [message, schema] = challengeEnvelope.closed;
    const raw = members.get(message);
    const pointer =
      challengeErrors[challengeFact(raw)][challengeFact(members.get(schema))];
    if (pointer !== null) return failure("invalid-carrier", pointer);
    const text = JSON.parse(raw!) as string;
    return new ContextChallenge(value, text);
  }

  /** Redacted description that shows neither message nor schema, so logging it discloses nothing. */
  toString(): string {
    return "ContextChallenge(<redacted>)";
  }
}

/**
 * Opaque context for one attempt. It may hold secrets: it is carried by value,
 * never logged, and never used as a storage key by this prototype.
 */
export class Context {
  readonly #genuine = true;
  /**
   * The exact context object as parsed. It may hold secrets. Read it only to
   * hand it to a provider or encode it into a frame, never to log or key
   * storage. It is attempt input, not carrier authority.
   */
  readonly value: Json;

  private constructor(value: Json) {
    this.value = value;
    Object.freeze(this);
  }

  /** Whether `value` was made by `parse`, so its text may be spliced into a frame. */
  static is(value: unknown): value is Context {
    return typeof value === "object" && value !== null && #genuine in value;
  }

  /** An object, refusing any object anywhere in it that repeats a member name. */
  static parse(value: Json): Context | BoundaryFailure {
    if (!Json.is(value) || value.kind !== "object")
      return failure("invalid-request", "/context");
    if (uniqueContextMembers && checkJson(value.text, "all") !== undefined)
      return failure("invalid-request", "/context");
    return new Context(value);
  }

  /** Redacted description, so logging a Context never discloses its value. */
  toString(): string {
    return "Context(<redacted>)";
  }
}

/** Portable unsuccessful completion: a code and optional exact data, absence distinct from null. */
export class InvocationError {
  readonly #genuine = true;
  /** Nonempty portable code. Governed codes come from the factories below, and any other code is the operation's own. */
  readonly code: string;
  /** Exact error data, or undefined when absent, which is distinct from JSON null. For CONTEXT_REQUIRED it is the challenge. May hold private data. */
  readonly data: Json | undefined;

  /** Frozen, and only with admitted Json data, so `toText` is stable and never splices unchecked text. */
  private constructor(code: string, data: Json | undefined) {
    if (data !== undefined && !Json.is(data))
      throw Object.assign(
        new TypeError("error data is not an admitted Json value"),
        { code: "invalid-value" },
      );
    this.code = code;
    this.data = data;
    Object.freeze(this);
  }

  /** Whether `value` was made here, not an object posing as an error. */
  static is(value: unknown): value is InvocationError {
    return typeof value === "object" && value !== null && #genuine in value;
  }

  /** Check a nonempty scalar-value code and, for CONTEXT_REQUIRED, its challenge. */
  static create(code: string, data?: Json): InvocationError | BoundaryFailure {
    if (typeof code !== "string") return failure("invalid-carrier", "/code");
    const rule = errorRule(code);
    if (rule === "Empty") return failure("invalid-carrier", "/code");
    if (hasLoneSurrogate(code)) return failure("unpaired-string", "/code");
    if (data !== undefined && !Json.is(data))
      return failure("invalid-carrier", "/data");
    if (rule === "Challenge") {
      if (data === undefined) return failure("invalid-carrier", "/data");
      const challenge = ContextChallenge.parse(data);
      if (isBoundaryFailure(challenge))
        return failure(challenge.kind, `/data${challenge.pointer}`);
    }
    return new InvocationError(code, data);
  }

  /** Test and example convenience: construct or throw TypeError. */
  static of(code: string, data?: Json): InvocationError {
    const error = InvocationError.create(code, data);
    if (error instanceof InvocationError) return error;
    throw Object.assign(new TypeError("invalid invocation error"), {
      code: error.kind,
    });
  }

  /** Read a closed `{code, data?}` object without collapsing duplicate members; `data` keeps the whole MAX_DEPTH. */
  static fromText(text: string): InvocationError | BoundaryFailure {
    const members = objectMembers(text);
    return errorFromMembers(isScanFailure(members) ? undefined : members);
  }

  /**
   * CONTEXT_REQUIRED carrying a challenge made by `ContextChallenge.parse`. It
   * asks the caller for context before any output or effect and is not
   * authority to resolve credentials. Nothing retries with new context
   * automatically. Throws TypeError code `invalid-value` for any other challenge.
   */
  static challenge(challenge: ContextChallenge): InvocationError {
    if (!ContextChallenge.is(challenge))
      throw Object.assign(new TypeError("not a parsed challenge"), {
        code: "invalid-value",
      });
    return new InvocationError("CONTEXT_REQUIRED", challenge.value);
  }
  /**
   * ERR_REFUSED with optional exact reason data, for a provider that declines
   * before any effect. Nothing retries it. Throws TypeError code
   * `invalid-value` when `reason` is not an admitted Json.
   */
  static refused(reason?: Json): InvocationError {
    return new InvocationError("ERR_REFUSED", reason);
  }
  /** ERR_CANCELLED, the terminal of a cancelled or abandoned attempt. It claims no rollback or external stop, and nothing retries it. */
  static cancelled(): InvocationError {
    return new InvocationError("ERR_CANCELLED", undefined);
  }
  /**
   * ERR_EXECUTION_FAILED, a provider, host or boundary failure. Any details
   * stay local in `control.boundaryFailure()` and `control.diagnostic()`.
   * Effects may already have happened, so it is never retried implicitly.
   */
  static executionFailed(): InvocationError {
    return new InvocationError("ERR_EXECUTION_FAILED", undefined);
  }
  /**
   * ERR_TRANSPORT_CLOSED, the outer exchange ended before a terminal arrived.
   * The remote outcome is unknown and the attempt is never replayed. Trying
   * again is a new attempt and the caller's choice.
   */
  static transportClosed(): InvocationError {
    return new InvocationError("ERR_TRANSPORT_CLOSED", undefined);
  }
  /** ERR_FRAME_PROTOCOL reports that the caller or peer violated the frame protocol. */
  static frameProtocol(): InvocationError {
    return new InvocationError("ERR_FRAME_PROTOCOL", undefined);
  }
  /** ERR_BINDING_NOT_FOUND, the addressed binding is absent, outside the operation, or no accepted candidate is supported. */
  static bindingNotFound(): InvocationError {
    return new InvocationError("ERR_BINDING_NOT_FOUND", undefined);
  }
  /**
   * ERR_OPERATION_NOT_FOUND, no operation key or alias equals the addressed
   * name. Reserved for operation invokers, so a binding invoker that returns
   * it ends ERR_EXECUTION_FAILED instead.
   */
  static operationNotFound(): InvocationError {
    return new InvocationError("ERR_OPERATION_NOT_FOUND", undefined);
  }
  /**
   * ERR_BINDING_SELECTION_REQUIRED, with data whose `candidates` array lists
   * every supported binding key in candidate order. Nothing chooses for the
   * caller, and a call with a selection or explicit binding is a new attempt.
   * Reserved for operation invokers, like `operationNotFound`.
   */
  static selectionRequired(candidates: readonly string[]): InvocationError {
    return new InvocationError(
      unresolved.Ambiguous,
      Json.of(JSON.stringify({ [candidatesMember]: candidates })),
    );
  }

  /** The validated challenge of CONTEXT_REQUIRED; not permission to resolve credentials. */
  contextRequired(): ContextChallenge | undefined {
    if (errorRule(this.code) !== "Challenge" || this.data === undefined)
      return undefined;
    const challenge = ContextChallenge.parse(this.data);
    return challenge instanceof ContextChallenge ? challenge : undefined;
  }

  /** Exact portable encoding; `data` is omitted only when absent. */
  toText(): string {
    const code = JSON.stringify(this.code);
    return this.data === undefined
      ? `{"code":${code}}`
      : `{"code":${code},"data":${this.data.text}}`;
  }

  /** Value-free: governed codes only, never application codes or data. */
  toString(): string {
    return `InvocationError(${diagnosticCode(this.code)})`;
  }
}

/** Provider-side rejection after the attempt settled. Its result is ignored. */
export class SettledError extends Error {
  /** The settling terminal error, or ERR_CANCELLED after a successful completion. It reports the settled result, not a new failure. */
  readonly error: InvocationError;

  /** Wrap the terminal error that settled the attempt. It checks nothing about `error`, so it proves no lifecycle origin. */
  constructor(error: InvocationError) {
    super("invocation already settled");
    this.name = "SettledError";
    this.error = error;
  }
}

/** @internal Only receive exact slices projected by the Rust scanner. */
export function errorFromMembers(
  fields: Map<string, string> | undefined,
): InvocationError | BoundaryFailure {
  const members = checkClosed(fields, errorEnvelope);
  if (!members) return failure("invalid-carrier", "");
  const code = members.get("code");
  if (code === undefined || kindOf(code) !== "string")
    return failure("invalid-carrier", "/code");
  const data = members.get("data");
  return InvocationError.create(
    JSON.parse(code) as string,
    data === undefined ? undefined : scannedJson(data),
  );
}
