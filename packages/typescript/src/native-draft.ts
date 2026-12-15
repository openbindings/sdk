/** Explicit registration and chain inspection under the same document rules. */
import type * as wasm from "./wasm/core/openbindings_wasm.js";
import { wasm as bridge, requireReady } from "./runtime.js";
import { SdkError, decode, sdkCall, wasmCall } from "./diagnostics.js";
import type { SourceLocation } from "./diagnostics.js";
import { isUint8Array, optionEntries, scalar } from "./json.js";
import type { SchemaOrigin, ValueProblemDetails } from "./schema.js";
import type { ExactInput } from "./json.js";
import { Managed, adopt, freeRaw, handle } from "./ownership.js";
import { reportLimits } from "./report-limits.js";
import { adoptConformant } from "./document.js";
import type {
  Conformance,
  ConformantDocument,
  Evidence,
  VersionRefusal,
} from "./document.js";

/** Exact specification revision applied by assessNativeDraft. */
export const NATIVE_DRAFT_REVISION = "7f9d9b6980325d4ad90e7696ff857af7a2d15cf2";

/** A fixed native registration. Omit unavailable URIs. These are separate from ExternalSchemas. */
export type NativeDraftResource = {
  /** Exact absolute URI with no fragment. */
  readonly uri: string;
} & (
  | {
      /** The complete representation, even when empty or malformed. */
      readonly document: ExactInput;
      /** Mutually exclusive with document. */
      readonly absent?: never;
    }
  | {
      /** Positive evidence that the resource does not exist. */
      readonly absent: true;
      /** Mutually exclusive with absent. */
      readonly document?: never;
    }
);

/** Nonnegative 32-bit draft allowances. Limits on findings affect presentation only. */
export interface NativeDraftLimits {
  /** Maximum number of registrations including confirmed absences. */
  maxResources: number;
  /** Aggregate UTF-8 URI and representation bytes excluding the consumer. */
  maxResourceBytes: number;
  /** Maximum attempted reference lookups. */
  maxHops: number;
  /** Total UTF-8 bytes of followed reference strings. */
  maxReferenceBytes: number;
  /** Aggregate selected subtree token and defining URI bytes, charged on each hop. */
  maxWorkBytes: number;
  /** Maximum retained explanatory findings. */
  maxFindings: number;
  /** Aggregate generated pointer and URI bytes in findings. */
  maxPointerBytes: number;
}

/** Explicitly supplied local representations and assessment budgets. No fetching. */
export interface NativeDraftOptions {
  /** Ordered registrations. Duplicate or malformed admitted URIs throw SdkError. */
  resources?: readonly NativeDraftResource[];
  /** Omitted entries use nativeDraftLimits(). A set above either registration limit is unavailable as a whole. */
  limits?: Partial<NativeDraftLimits>;
}

/** A retained explanation. The evidence map and contradiction flag remain authoritative. */
export interface NativeDraftFinding {
  /** Rule ID or null when no single rule is identified. */
  readonly rule: string | null;
  /** Evidence at this occurrence. */
  readonly status: Evidence;
  /** Diagnostic category. */
  readonly code: string;
  /** Human-readable explanation. */
  readonly message: string;
  /** Failed keyword in the derived schema, when available. */
  readonly keyword: string | null;
  /** Its physical location in the schema. */
  readonly schema: SchemaOrigin | null;
  /** Fixed schema facts, independent of rejected input. */
  readonly details: ValueProblemDetails | null;
  /** Physical resource URI, null for the consumer or no physical site. */
  readonly uri: string | null;
  /** Original coordinates when available. */
  readonly location: Readonly<SourceLocation> | null;
}

/** Detached immutable assessment for the local draft. No pinned release identity is implied. */
export interface NativeDraftReport {
  /** Only conformant allows proof acquisition. */
  readonly conclusion: Conformance;
  /** Per-rule evidence including OBI-15 and OBI-16. */
  readonly evidence: Readonly<Record<string, Evidence>>;
  /** False if evidence is missing, even when known facts prove invalidity. */
  readonly complete: boolean;
  /** Whether combined requirements establish an impossibility. */
  readonly contradiction: boolean;
  /** Retained explanations, independent of per-rule evidence. */
  readonly findings: readonly NativeDraftFinding[];
  /** Whether retention budgets omitted explanations. */
  readonly findingsTruncated: boolean;
}

/** Consumer keys, never aliases. Example chains start in the selected operation. */
export type NativeDraftEntry =
  | {
      /** Consumer map containing the entry. */
      readonly kind: "operation" | "source" | "binding" | "dependency";
      /** Entry key in the selected consumer map. */
      readonly key: string;
    }
  | {
      /** An example in a selected operation. */
      readonly kind: "example";
      /** Consumer operation key. */
      readonly operation: string;
      /** Example key in the selected operation. */
      readonly key: string;
    };

/** One detached occurrence in the original physical document. */
export interface NativeDraftSite {
  /** Exact registered URI or null for the consumer. */
  readonly uri: string | null;
  /** Physical pointer and UTF-8 coordinates. */
  readonly location: Readonly<SourceLocation>;
}

/** Per-use chain. Site lookup borrows the assessment or proof that returned it. */
export interface NativeDraftChain {
  /** Number of physical sites including the original occurrence. */
  readonly length: number;
  /** Why selection stopped, or null on successful selection. */
  readonly stop: {
    /** Proven violation or missing evidence. */
    readonly kind: "invalid" | "incomplete";
    /** Detailed stop reason. */
    readonly code: string;
  } | null;
  /** Resolve one zero-based index while the owner is live. Returns frozen metadata or undefined past the end. */
  site(index: number): NativeDraftSite | undefined;
}

/** Version applicability precedes model assessment. Dispose the assessed branch's owner. */
export type NativeDraftResult =
  | {
      /** An assessment including partial or negative evidence. */
      status: "assessed";
      /** Independent owner for the snapshot. */
      assessment: NativeDraftAssessment;
    }
  | {
      /** This declaration is outside the draft's line. */
      status: "version-refused";
      /** Declared and supported version information. */
      refusal: Readonly<VersionRefusal>;
    };

/** Fresh frozen defaults from the loaded Rust implementation. */
export function nativeDraftLimits(): Readonly<NativeDraftLimits> {
  requireReady();
  const [
    maxResources,
    maxResourceBytes,
    maxHops,
    maxReferenceBytes,
    maxWorkBytes,
    maxFindings,
    maxPointerBytes,
  ] = sdkCall(() => bridge.nativeDraftLimits());
  return Object.freeze({
    maxResources,
    maxResourceBytes,
    maxHops,
    maxReferenceBytes,
    maxWorkBytes,
    maxFindings,
    maxPointerBytes,
  });
}

function frozen<T>(value: T): T {
  if (value && typeof value === "object") {
    for (const child of Object.values(value)) frozen(child);
    Object.freeze(value);
  }
  return value;
}

type ChainOwner = wasm.WasmNativeAssessment | wasm.WasmConformantDocument;

/** @internal */
export function nativeChain(
  raw: () => ChainOwner,
  entry: NativeDraftEntry,
): NativeDraftChain | undefined {
  const { kind, key } = entry;
  const op = kind === "example" ? scalar(entry.operation) : "";
  scalar(kind);
  scalar(key);
  const read = (index?: number) =>
    sdkCall(() => raw().nativeChain(kind, key, op, index));
  const info = decode<Omit<NativeDraftChain, "site"> | null>(read());
  if (!info) return undefined;
  return frozen({
    ...info,
    site(index: number) {
      if (!Number.isSafeInteger(index) || index < 0 || index > 0xffffffff)
        throw new RangeError("Expected an unsigned 32-bit chain index.");
      return frozen(decode<NativeDraftSite | null>(read(index))) ?? undefined;
    },
  });
}

function assessed(owner: NativeDraftAssessment): wasm.WasmNativeAssessment {
  const raw = handle<wasm.WasmNativeAssessment>(owner);
  if (!(raw instanceof bridge.WasmNativeAssessment))
    throw new TypeError("Expected a draft assessment.");
  return raw;
}

const token = Symbol("native draft assessment");

/** One immutable draft snapshot. Dispose independently of documents, proofs and schema owners. */
export class NativeDraftAssessment extends Managed {
  private constructor(
    raw: wasm.WasmNativeAssessment,
    key: symbol,
    /** Detached, deeply frozen evidence. Remains readable after disposal. */
    readonly report: NativeDraftReport,
  ) {
    if (key !== token) throw new TypeError("Use assessNativeDraft().");
    super(raw);
    Object.freeze(this);
  }

  /** @internal */
  static fromRaw(raw: wasm.WasmNativeAssessment): NativeDraftResult {
    let transferred = false;
    try {
      const result = frozen(
        decode<
          | Extract<NativeDraftResult, { status: "version-refused" }>
          | { status: "assessed"; report: NativeDraftReport }
        >(wasmCall(() => raw.report())),
      );
      if (result.status === "version-refused") return result;
      const assessment = new NativeDraftAssessment(raw, token, result.report);
      transferred = true;
      return { status: "assessed", assessment };
    } finally {
      if (!transferred) freeRaw(raw);
    }
  }

  /** Copy the original consumer bytes, including malformed input. */
  toBytes(): Uint8Array {
    return sdkCall(() => assessed(this).toBytes());
  }

  /** Estimated Rust snapshot storage including native resources. Excludes JS copies, allocator overhead and Wasm capacity. */
  retainedBytes(): number {
    return sdkCall(() => assessed(this).retainedBytes());
  }

  /** Borrow a chain for a known entry, even on a partial assessment. */
  chain(entry: NativeDraftEntry): NativeDraftChain | undefined {
    return nativeChain(() => assessed(this), entry);
  }

  /** Acquire a fresh independent proof, or undefined if conformance was not established. */
  conformant(): ConformantDocument | undefined {
    const proof = sdkCall(() => assessed(this).conformant());
    return proof && adopt(proof, adoptConformant);
  }
}

const invalidResource = "invalid-native-resource";

function invalid(): never {
  throw new SdkError(
    invalidResource,
    "Expected a URI and exactly one of document or absent: true.",
  );
}

// Pin the actual byte range. Ignore shadowed properties on typed arrays,
// and keep resizable buffers from growing between preflight and transfer.
const typedArray = Object.getPrototypeOf(Uint8Array.prototype);
function input(value: unknown): ExactInput {
  if (typeof value === "string") return scalar(value);
  if (!isUint8Array(value)) throw new TypeError("Expected text or Uint8Array.");
  const field = (name: string) =>
    Object.getOwnPropertyDescriptor(typedArray, name)!.get!.call(value);
  return new Uint8Array(
    field("buffer"),
    field("byteOffset"),
    field("byteLength"),
  );
}

// Count UTF-8 before encoding. scalar() already rejected unpaired units.
function byteLength(data: ExactInput, remaining: number): number {
  if (typeof data !== "string" || data.length > remaining) return data.length;
  let size = 0;
  for (let i = 0; i < data.length && size <= remaining; i++) {
    const c = data.charCodeAt(i);
    if (c < 0x80) size++;
    else if (c < 0x800) size += 2;
    else if (c < 0xd800 || c > 0xdfff) size += 3;
    else {
      i++;
      size += 4;
    }
  }
  return size;
}

function bytes(data: ExactInput): Uint8Array {
  if (byteLength(data, 0x7fffffff) > 0x7fffffff)
    throw new RangeError("Input exceeds a Wasm32 byte slice.");
  return typeof data === "string" ? new TextEncoder().encode(data) : data;
}

function preflight(resources: unknown, limits: NativeDraftLimits) {
  if (!Array.isArray(resources)) invalid();
  const count = resources.length;
  if (count > limits.maxResources) return undefined;
  const set: NativeDraftResource[] = [];
  let remaining = limits.maxResourceBytes;
  for (let i = 0; i < count; i++) {
    const item = Object.getOwnPropertyDescriptor(resources, i);
    if (!item || !("value" in item)) invalid();
    const entries = optionEntries(
      item.value,
      "Native resource",
      invalidResource,
    );
    const r = Object.fromEntries(entries);
    if (
      entries.length !== 2 ||
      !Object.hasOwn(r, "uri") ||
      typeof r.uri !== "string"
    )
      invalid();
    const uri = scalar(r.uri);
    const uriLength = byteLength(uri, remaining);
    if (uriLength > 0x7fffffff)
      throw new RangeError("URI exceeds a Wasm32 byte slice.");
    remaining -= uriLength;
    if (remaining < 0) return undefined;
    if (Object.hasOwn(r, "document")) {
      if (typeof r.document !== "string" && !isUint8Array(r.document))
        invalid();
      const document = input(r.document);
      remaining -= byteLength(document, remaining);
      if (remaining < 0) return undefined;
      set.push({ uri, document });
    } else if (Object.hasOwn(r, "absent") && r.absent === true) {
      set.push({ uri, absent: true });
    } else invalid();
  }
  return set;
}

/** @internal */
export function assessWith(
  options: NativeDraftOptions,
  run: (raw: wasm.WasmNativeInput) => wasm.WasmNativeAssessment,
): NativeDraftResult {
  requireReady();
  let resources: unknown = [],
    overrides: unknown;
  for (const [key, value] of optionEntries(
    options,
    "Native draft options",
    "invalid-native-options",
  )) {
    if (key === "resources") resources = value === undefined ? [] : value;
    else if (key === "limits") overrides = value;
    else
      throw new SdkError(
        "invalid-native-options",
        "Unknown native draft option.",
      );
  }
  const limits = reportLimits(
    nativeDraftLimits(),
    overrides,
    "invalid-native-limits",
  );
  const set = preflight(resources, limits);
  const values = new Uint32Array([
    limits.maxResources,
    limits.maxResourceBytes,
    limits.maxHops,
    limits.maxReferenceBytes,
    limits.maxWorkBytes,
    limits.maxFindings,
    limits.maxPointerBytes,
  ]);
  const raw = sdkCall(() => new bridge.WasmNativeInput(values, !set));
  try {
    for (const r of set ?? []) {
      if (r.absent) sdkCall(() => raw.absent(r.uri));
      else sdkCall(() => raw.present(r.uri, bytes(r.document)));
    }
    return NativeDraftAssessment.fromRaw(sdkCall(() => run(raw)));
  } finally {
    freeRaw(raw);
  }
}

/** Assess exact consumer bytes or scalar text against a fixed local native-reference snapshot. This explicitly selects the unreleased draft. Configuration errors throw SdkError. Bound consumer size before calling because even rejected input remains available. */
export function assessNativeDraft(
  consumer: ExactInput,
  options: NativeDraftOptions = {},
): NativeDraftResult {
  requireReady();
  const data = input(consumer);
  return assessWith(options, (raw) => raw.assess(bytes(data)));
}
