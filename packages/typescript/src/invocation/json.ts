import {
  checkJson,
  kindOf,
  tokenText,
  type JsonKind,
  type ScanFailure,
} from "./exact-json.js";

/** Wraps a scanner-checked slice; assigned by Json's static block. */
let wrapScanned: (text: string) => Json;

/**
 * One exact JSON value retained as text. Invocation relays it unchanged and
 * never converts numbers or reorders members. It makes no schema claim.
 * Only `parse` (and its conveniences) or the internal scanner create one, so
 * a frame never splices text that was not checked.
 */
export class Json {
  readonly #text: string;
  #bytes: number | undefined;

  private constructor(text: string) {
    this.#text = text;
  }

  static {
    wrapScanned = (text) => new Json(text);
  }

  /** Whether `value` is a Json made here, not an object posing as one. */
  static is(value: unknown): value is Json {
    return typeof value === "object" && value !== null && #text in value;
  }

  /**
   * Admit JSON text as data, nested at most MAX_DEPTH containers deep. Duplicate
   * member names inside the value are retained; surrounding JSON whitespace is
   * not part of the value, as in the SDK's exact token text.
   */
  static parse(text: string): Json | ScanFailure {
    if (typeof text !== "string") return { reason: "syntax", offset: 0 };
    const failure = checkJson(text, "none");
    return failure ?? new Json(tokenText(text));
  }

  /** Test and example convenience: admit known-good JSON text or throw TypeError. */
  static of(text: string): Json {
    const value = Json.parse(text);
    if (value instanceof Json) return value;
    throw Object.assign(new TypeError("invalid JSON text"), {
      code: value.reason,
    });
  }

  /** A JSON string value with exact JavaScript string content. */
  static string(value: string): Json {
    return Json.of(JSON.stringify(value));
  }

  /** The exact JSON text of the value, without surrounding whitespace. It may hold private data. */
  get text(): string {
    return this.#text;
  }

  /** The JSON kind of the value, read from its first token without parsing it. */
  get kind(): JsonKind {
    return kindOf(this.#text);
  }

  /** UTF-8 byte length of the exact text, for the optional delivery policy. */
  get byteLength(): number {
    this.#bytes ??= utf8Length(this.#text);
    return this.#bytes;
  }

  /** Whether the UTF-8 length exceeds `max`, counting no further than needed. */
  exceeds(max: number): boolean {
    return this.#bytes !== undefined
      ? this.#bytes > max
      : utf8Exceeds(this.#text, max);
  }

  /** Value-free description; operation values may be private. */
  toString(): string {
    return `Json(<${this.kind}>)`;
  }
}

/** Wrap a slice already checked by the exact scanner. Internal: not exported from index.ts. */
export function scannedJson(text: string): Json {
  return wrapScanned(text);
}

/** UTF-8 bytes as TextEncoder writes them (a lone surrogate becomes U+FFFD), stopping once past `limit`. */
function utf8Count(text: string, limit: number): number {
  let bytes = 0;
  for (let i = 0; i < text.length && bytes <= limit; i++) {
    const c = text.charCodeAt(i);
    if (c < 0x80) bytes += 1;
    else if (c < 0x800) bytes += 2;
    else if (
      c >= 0xd800 &&
      c <= 0xdbff &&
      (text.charCodeAt(i + 1) & 0xfc00) === 0xdc00
    ) {
      bytes += 4;
      i++;
    } else bytes += 3;
  }
  return bytes;
}

export function utf8Length(text: string): number {
  return utf8Count(text, Infinity);
}

/** Bound a text without allocating its encoding or reading past the bound. */
export function utf8Exceeds(text: string, max: number): boolean {
  return utf8Count(text, max) > max;
}
