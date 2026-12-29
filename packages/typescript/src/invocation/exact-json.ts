/**
 * Minimal exact JSON scanning. It checks syntax and returns raw member slices;
 * it never converts numbers, so token spellings such as 9007199254740993 survive.
 * It is iterative: nesting costs one small heap record per open container, never host stack.
 */

import { defaultJsonDepth } from "./routing.js";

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

const NUMBER = /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;
/** As much of a number as the text has. It ends where a number breaks off. */
const NUMBER_START = /-?(?:(?:0|[1-9][0-9]*)(?:(?:\.[0-9]+)?[eE][+-]?|\.)?)?/y;
const HEX4 = /^[0-9a-fA-F]{4}$/;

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

/** One open container. */
interface Open {
  /** Code unit that closes it: `}` or `]`. */
  readonly close: number;
  /** Nesting within the value it belongs to, that value's root container counted as 1. */
  readonly level: number;
  /** An envelope object: each member value is a value of its own, nested from its own root. */
  readonly envelope: boolean;
  readonly seen: Set<string> | undefined;
  /** The member whose value is being scanned, and where that value starts. */
  key: string;
  at: number;
}

interface ScanOptions {
  readonly duplicates: Duplicates;
  readonly maxDepth: number;
  /** Read one unique member of an ordinary value without making it an envelope. */
  readonly member?: { readonly name: string; raw?: string };
  /** Collect the root object's members; the root is then an envelope. */
  readonly members?: Map<string, string>;
  /** Root members whose object values are envelopes too. */
  readonly envelopes?: readonly string[];
}

function scan(
  text: string,
  { duplicates, maxDepth, member, members, envelopes = [] }: ScanOptions,
): ScanFailure | undefined {
  let i = 0;
  let number = 0;
  const fail = (reason: ScanFailure["reason"], offset = i): never => {
    throw { reason, offset } satisfies ScanFailure;
  };
  // Runs only for refused text: a number can break off after a part that is a number.
  const misplaced = (): never => {
    NUMBER_START.lastIndex = number;
    NUMBER_START.test(text);
    return fail("syntax", Math.max(i, NUMBER_START.lastIndex));
  };
  const ws = (): void => {
    while (i < text.length && isSpace(text.charCodeAt(i))) i++;
  };
  const string = (): void => {
    i++;
    for (;;) {
      if (i >= text.length) fail("syntax");
      const c = text.charCodeAt(i);
      if (c === 0x22) {
        i++;
        return;
      }
      if (c < 0x20) fail("syntax");
      if (c === 0x5c) {
        const e = text[i + 1];
        if (e === "u") {
          if (!HEX4.test(text.slice(i + 2, i + 6)))
            fail("syntax", i + 2 + text.slice(i + 2).search(/[^0-9a-fA-F]|$/));
          i += 6;
        } else if (e !== undefined && '"\\/bfnrt'.includes(e)) {
          i += 2;
        } else {
          fail("syntax", i + 1);
        }
      } else if (c >= 0xd800 && c <= 0xdbff) {
        const next = text.charCodeAt(i + 1);
        if (!(next >= 0xdc00 && next <= 0xdfff)) fail("unpaired-surrogate");
        i += 2;
      } else if (c >= 0xdc00 && c <= 0xdfff) {
        fail("unpaired-surrogate");
      } else {
        i++;
      }
    }
  };
  // A member name and its colon, leaving `i` where the member's value starts.
  const name = (open: Open): void => {
    ws();
    if (text.charCodeAt(i) !== 0x22) fail("syntax");
    const keyAt = i;
    string();
    const key = JSON.parse(text.slice(keyAt, i)) as string;
    if (open.seen !== undefined) {
      if (open.seen.has(key)) fail("duplicate-member", keyAt);
      open.seen.add(key);
    }
    ws();
    if (text.charCodeAt(i) !== 0x3a) fail("syntax");
    i++;
    ws();
    open.key = key;
    open.at = i;
  };
  const stack: Open[] = [];
  try {
    for (;;) {
      // A value starts here.
      ws();
      const c = text.charCodeAt(i);
      if (c === 0x7b || c === 0x5b) {
        const parent = stack[stack.length - 1];
        const object = c === 0x7b;
        const level =
          parent === undefined || parent.envelope ? 1 : parent.level + 1;
        if (level > maxDepth) fail("depth-limit");
        const envelope =
          object &&
          (parent === undefined
            ? members !== undefined
            : stack.length === 1 &&
              parent.envelope &&
              envelopes.includes(parent.key));
        const unique =
          duplicates === "all" ||
          (duplicates === "top" && (parent === undefined || envelope));
        const open: Open = {
          close: object ? 0x7d : 0x5d,
          level,
          envelope,
          seen: object && unique ? new Set() : undefined,
          key: "",
          at: 0,
        };
        stack.push(open);
        i++;
        ws();
        if (text.charCodeAt(i) !== open.close) {
          if (object) name(open);
          continue;
        }
        i++;
        stack.pop();
      } else if (c === 0x22) {
        string();
      } else if (text.startsWith("true", i)) {
        i += 4;
      } else if (text.startsWith("false", i)) {
        i += 5;
      } else if (text.startsWith("null", i)) {
        i += 4;
      } else {
        number = i;
        NUMBER.lastIndex = i;
        if (!NUMBER.test(text)) {
          const word = ["true", "false", "null"].find((w) => w[0] === text[i]);
          if (word !== undefined) for (let k = 0; text[i] === word[k]; k++) i++;
          misplaced();
        }
        i = NUMBER.lastIndex;
      }
      // A value ended here: close each container it completes.
      for (;;) {
        const open = stack[stack.length - 1];
        if (open === undefined) {
          ws();
          if (i !== text.length) misplaced();
          return undefined;
        }
        if (stack.length === 1 && open.close === 0x7d) {
          members?.set(open.key, text.slice(open.at, i));
          if (member !== undefined && open.key === member.name) {
            if (member.raw !== undefined) fail("duplicate-member", open.at);
            member.raw = text.slice(open.at, i);
          }
        }
        ws();
        const d = text.charCodeAt(i);
        if (d === 0x2c) {
          i++;
          if (open.close === 0x7d) name(open);
          break;
        }
        if (d !== open.close) misplaced();
        i++;
        stack.pop();
      }
    }
  } catch (error) {
    if (isScanFailure(error)) return error;
    throw error;
  }
}

/** Check one complete JSON text, nested at most `maxDepth` containers deep. */
export function checkJson(
  text: string,
  duplicates: Duplicates,
  maxDepth = MAX_DEPTH,
): ScanFailure | undefined {
  return scan(text, { duplicates, maxDepth });
}

/** The exact value of a single top-level occurrence. Other names may repeat. */
export function uniqueMember(text: string, name: string): string | undefined {
  const member: { name: string; raw?: string } = { name };
  if (scan(text, { duplicates: "none", maxDepth: MAX_DEPTH, member }))
    return undefined;
  return member.raw;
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
  const members = new Map<string, string>();
  const failure = scan(text, {
    duplicates: nested === "all" ? "all" : "top",
    maxDepth: MAX_DEPTH,
    members,
    envelopes,
  });
  if (failure !== undefined) return failure;
  if (kindOf(text) !== "object") return { reason: "syntax", offset: 0 };
  return members;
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
