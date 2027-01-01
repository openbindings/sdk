/** Transient Rust exact JSON checks. All values remain slices of the original host text. */
import { requireReady, wasm } from "../runtime.js";
import { wasmCall } from "../diagnostics.js";
import { defaultJsonDepth } from "./routing.js";

/** The transport carries the interface document by value, without resources. */
export function canTransferInterface(text: string): boolean | undefined {
  requireReady();
  return wasmCall(() => wasm.canTransferInterface(text));
}

/** The JSON type of an invocation value, determined without converting its number text. */
export type JsonKind =
  | "null"
  | "boolean"
  | "number"
  | "string"
  | "array"
  | "object";

/** Which objects must not repeat a decoded member name. */
export type Duplicates = "none" | "top" | "all";

/** Why JSON text was not admitted, and where. It carries no part of the text. */
export interface ScanFailure {
  /**
   * `syntax` for malformed text, `duplicate-member` for a repeated member name
   * where one is refused, `depth-limit` past MAX_DEPTH nesting, and
   * `unpaired-surrogate` for a raw lone surrogate inside a string.
   */
  readonly reason:
    | "syntax"
    | "duplicate-member"
    | "depth-limit"
    | "unpaired-surrogate";
  /** UTF-16 offset into the scanned text of the first code unit that does not fit. */
  readonly offset: number;
}

/**
 * Container nesting one value admits, its root container included, as the SDK
 * counts `JsonLimits.maxDepth` (default 10,000): 10,000 nested arrays are
 * admitted and 10,001 are not. A frame or error object wrapping a value is an
 * envelope and spends none of it.
 */
export const MAX_DEPTH = defaultJsonDepth;

/** JSON's insignificant whitespace; other spaces, such as U+00A0 or U+FEFF, are not. */
const isSpace = (c: number): boolean =>
  c === 0x20 || c === 0x0a || c === 0x0d || c === 0x09;

export function isScanFailure(value: unknown): value is ScanFailure {
  return (
    typeof value === "object" &&
    value !== null &&
    "reason" in value &&
    "offset" in value &&
    !("kind" in value)
  );
}

// Raw lone code units cannot cross the scalar Wasm ABI without replacement.
// Escaped units remain ordinary source text and are decoded in Rust.
function scan(
  text: string,
  duplicates: Duplicates,
  depth: number,
  mode: 0 | 1 | 2 | 3,
  envelopes: readonly string[] = [],
): Uint32Array | ScanFailure {
  requireReady();
  const lone = /[\uD800-\uDFFF]/u.exec(text);
  // A raw control cannot be legal here. Let Rust identify an earlier
  // failure and whether this code unit occurred inside a string.
  const source = lone ? text.slice(0, lone.index) + "\0" : text;
  const metadata = wasmCall(() =>
    wasm.scanInvocationJson(
      source,
      depth,
      { none: 0, top: 1, all: 2 }[duplicates],
      mode,
      [...envelopes],
    ),
  );
  if (metadata[0] === 0) return metadata;
  if (metadata[0] === 4 && lone && lone.index === metadata[1])
    return { reason: "unpaired-surrogate", offset: lone.index };
  return {
    reason:
      metadata[0] === 2
        ? "depth-limit"
        : metadata[0] === 3
          ? "duplicate-member"
          : "syntax",
    offset: metadata[1]!,
  };
}

// Names arrive decoded, including escaped lone units. Limit spread arguments
// independently of key length. Values never round-trip through JS numbers.
function* members(
  text: string,
  data: Uint32Array,
  i = 1,
  limit = data.length,
): Generator<[string, string]> {
  while (i < limit) {
    const start = data[i++]!;
    const end = data[i++]!;
    const length = data[i++]!;
    const until = i + length;
    let key = "";
    while (i < until) {
      const next = Math.min(until, i + 4096);
      key += String.fromCharCode(...data.subarray(i, next));
      i = next;
    }
    yield [key, text.slice(start, end)];
  }
}

/** Check one complete JSON text, nested at most maxDepth containers deep. */
export function checkJson(
  text: string,
  duplicates: Duplicates,
  maxDepth = MAX_DEPTH,
): ScanFailure | undefined {
  const result = scan(text, duplicates, maxDepth, 0);
  return isScanFailure(result) ? result : undefined;
}

/** The exact value of a single top-level occurrence. Other names may repeat. */
export function uniqueMember(text: string, name: string): string | undefined {
  const result = scan(text, "none", MAX_DEPTH, 1);
  if (isScanFailure(result)) return undefined;
  let found: string | undefined;
  for (const [key, value] of members(text, result)) {
    if (key !== name) continue;
    if (found !== undefined) return undefined;
    found = value;
  }
  return found;
}

/**
 * Read a JSON object's members as exact raw value slices. The object is an
 * envelope: it never repeats a member name, and each member value is a value of
 * its own, bounded by MAX_DEPTH from its own root, so wrapping costs it no depth.
 * A member named in `envelopes` whose value is an object is an envelope the same
 * way, one level down. Other nested values follow `nested`.
 */
export function objectMembers(
  text: string,
  nested: Duplicates = "none",
  envelopes: readonly string[] = [],
): Map<string, string> | ScanFailure {
  const result = scan(
    text,
    nested === "all" ? "all" : "top",
    MAX_DEPTH,
    2,
    envelopes,
  );
  return isScanFailure(result) ? result : new Map(members(text, result));
}

/** Project both envelopes from one parse, even for a very deep error or open input. */
export function frameMembers(
  text: string,
  inner: string,
):
  | ScanFailure
  | {
      outer: Map<string, string>;
      child: Map<string, string> | undefined;
    } {
  const data = scan(text, "top", MAX_DEPTH, 3, [inner]);
  if (isScanFailure(data)) return data;
  const split = data[1]!;
  return {
    outer: new Map(members(text, data, 2, split || data.length)),
    child: split ? new Map(members(text, data, split)) : undefined,
  };
}

/** Scan a closed envelope with unique outer names. Its values remain opaque. */
export function closedMembers(
  text: string,
  rule: { readonly closed: readonly string[] },
): Map<string, string> | undefined {
  const result = scanClosedMembers(text, rule);
  return isScanFailure(result) ? undefined : result;
}

/** A frame receiver needs to distinguish a local scan limit from a malformed request. */
export function scanClosedMembers(
  text: string,
  rule: { readonly closed: readonly string[] },
): Map<string, string> | ScanFailure | undefined {
  const members = objectMembers(text);
  if (isScanFailure(members)) return members;
  return checkClosed(members, rule);
}

export function checkClosed(
  members: Map<string, string> | undefined,
  rule: { readonly closed: readonly string[] },
) {
  if (!members) return undefined;
  for (const name of members.keys()) {
    if (!rule.closed.includes(name)) return undefined;
  }
  return members;
}

/** A scanned JSON text without its surrounding JSON whitespace: the exact token text, as the SDK reports it. */
export function tokenText(text: string): string {
  let start = 0;
  let end = text.length;
  while (start < end && isSpace(text.charCodeAt(start))) start++;
  while (end > start && isSpace(text.charCodeAt(end - 1))) end--;
  return start === 0 && end === text.length ? text : text.slice(start, end);
}

/** Kind of an already scanned JSON text. */
export function kindOf(text: string): JsonKind {
  let i = 0;
  while (i < text.length && isSpace(text.charCodeAt(i))) i++;
  switch (text[i]) {
    case "{":
      return "object";
    case "[":
      return "array";
    case '"':
      return "string";
    case "t":
    case "f":
      return "boolean";
    case "n":
      return "null";
    default:
      return "number";
  }
}
