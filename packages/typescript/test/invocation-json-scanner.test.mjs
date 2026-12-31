// Check the invocation wrapper against the root JSON API over the same Rust engine.
// Both must preserve exact text and report refusals at the same place.
//
// Needs dist with its Wasm (npm run build).
import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { initialize, parseJson } from "../dist/index.js";
import { Json } from "../dist/invocation.js";
import { MAX_DEPTH, checkJson } from "../dist/invocation/exact-json.js";

await initialize(
  await readFile(
    new URL("../dist/wasm/openbindings_wasm_bg.wasm", import.meta.url),
  ),
);

/** What Rust says of a text. A place is a UTF-8 byte offset. */
function rust(text) {
  let result;
  try {
    result = parseJson(text);
  } catch (error) {
    // Rust text cannot hold a lone surrogate, so the facade refuses it before the parser.
    assert.equal(error.code, "unpaired-surrogate");
    return { refused: "unpaired-surrogate" };
  }
  if (result.status !== "parsed") {
    const { code, byteOffset } = result.error;
    return { refused: code === "depth-limit" ? code : "syntax", byteOffset };
  }
  const { kind, duplicateNames } = result.value.metadata;
  const exact = result.value.text;
  result.value.dispose();
  return { text: exact, kind, duplicateNames };
}

/** What the invocation entry reports, in the same words. */
function script(text) {
  const value = Json.parse(text);
  if (!Json.is(value)) {
    // Raw unpaired surrogates cannot be represented in Rust text.
    if (!text.isWellFormed()) return { refused: "unpaired-surrogate" };
    const byteOffset = Buffer.byteLength(text.slice(0, value.offset));
    return { refused: value.reason, byteOffset };
  }
  assert.equal(value.byteLength, Buffer.byteLength(value.text));
  const duplicateNames = checkJson(text, "all")?.reason === "duplicate-member";
  return { text: value.text, kind: value.kind, duplicateNames };
}

const agree = (text) =>
  assert.deepEqual(
    script(text),
    rust(text),
    JSON.stringify(text.slice(0, 200)),
  );

const HARD = {
  numbers: [
    "0 -0 0.0 1E+9 1e-9 9007199254740993 -12.0e10 0.1e00 1e999",
    "01 -01 00 +1 - -a .5 1. 1.e1 1.5. 1.5.2 1e 1e+ 1e+- 1e5e 1e5.0 0x1 1_0 NaN Infinity",
  ].flatMap((line) => line.split(" ")),
  literals:
    "true false null t tru truex fals falsnull nul nulll TRUE undefined".split(
      " ",
    ),
  strings: [
    '"\\"\\\\\\/\\b\\f\\n\\r\\t\\u00E9"',
    '"\u007f\u2028\ufffd\u{1d11e}"',
    '"',
    '"a',
    '"\\',
    '"\\"',
    '"\\x"',
    '"\\U0041"',
    '"\\u"',
    '"\\u12"',
    '"\\u12g4"',
    '"\\u00é9"',
    '"\t"',
    '"\n"',
    '"\u0000"',
    "'a'",
  ],
  surrogates: [
    '"\\ud834\\udd1e"',
    '"\\ud800"',
    '"\\udc00\\ud800"',
    '{"\\ud800":1,"\\ud800":2}',
    '"\ud800"',
    '"\udc00"',
    '"\ud800\\udc00"',
    '{"\ud83d":1}',
    "\ud800",
    '01"\ud800"',
  ],
  names: [
    '{"a":1,"a":2}',
    '{"a":1,"\\u0061":2}',
    '[{"o":{"a":1,"a":1}}]',
    '{"a":{"a":1},"b":{"a":1}}',
    '{"":1,"":2}',
    '{"é":1,"e\u0301":2}',
    "{a:1}",
    '{"a"}',
    '{"a" 1}',
    '{"a":}',
    '{"a":1,}',
    '{"a":1 "b":2}',
    "{,}",
    "{1:2}",
  ],
  containers: [
    "[]",
    "{}",
    "[1,]",
    "[,1]",
    "[1 2]",
    "[1",
    "[",
    "{",
    "]",
    "}",
    "[}",
    "{]",
    "[]]",
    "1 2",
    "1,2",
    "[1]x",
  ],
  whitespace: [
    "",
    " ",
    " \t\r\n1\n\r\t ",
    '\n{ "a" :\t[ 1 , 2 ] }\r',
    "\u00a01",
    "1\u00a0",
    "\ufeff1",
    "1\ufeff",
    "\u20281",
    "\f1",
    "\v1",
    "1\u0000",
    "[1.5 .2]",
    "1 .5",
  ],
  depth: [MAX_DEPTH, MAX_DEPTH + 1].flatMap((depth) => [
    "[".repeat(depth) + "]".repeat(depth),
    '{"é":'.repeat(depth) + "1" + "}".repeat(depth),
    "[".repeat(depth),
    ` ["é",${"[".repeat(depth - 1)}!`,
  ]),
};

for (const [name, texts] of Object.entries(HARD)) {
  test(`scanner and Rust parser agree: ${name}`, () => texts.forEach(agree));
}

test("scanner and Rust parser agree: generated texts", () => {
  // A fixed seed: every run has the same texts.
  let state = 20261229;
  const below = (n) => {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return (state >>> 0) % n;
  };
  const seeds = [
    ...["[1,-0,1.5e-7,1E+9,0.0]", "-12.0e10", '[[],[{}],""]', "  [ ] "],
    ...[
      '{"a":1,"a":2}',
      '{"\\u0061":[true,false,null]}',
      '{"k":{"x":"\u{1d11e}"}}',
    ],
    ...['"\\u00e9\\ud800\\n"', '"\\ud834\\udd1e"'],
  ].map((text) => [...text]);
  const pieces = [
    ...'"\\{}[],:01-+.eEut/ \t\n\r\f\v\u0000\u001f\u007f\u00a0\ufeff\u2028é\u{1f525}',
    ...["\\u12", "\\uD800", "\\x", "rue", "null", "\ud800", "\udc00"],
  ];
  const texts = new Set();
  while (texts.size < 20_000) {
    const text = [...seeds[below(seeds.length)]];
    for (let edits = below(3); edits >= 0; edits--) {
      const added = below(4) === 0 ? [] : [pieces[below(pieces.length)]];
      text.splice(below(text.length + 1), below(2), ...added);
    }
    texts.add(text.join(""));
  }
  const admitted = [...texts].filter((text) => {
    agree(text);
    return Json.is(Json.parse(text));
  });
  // Edits must leave enough of both answers to compare.
  assert.ok(admitted.length > 1_000, `${admitted.length} admitted`);
  assert.ok(texts.size - admitted.length > 10_000);
});

test("the first offending code unit wins, including malformed suffixes", () => {
  assert.deepEqual(Json.parse("!\ud800"), { reason: "syntax", offset: 0 });
  assert.deepEqual(Json.parse('"😀\ud800"'), {
    reason: "unpaired-surrogate",
    offset: 3,
  });
  assert.deepEqual(Json.parse('"\u0001\ud800"'), {
    reason: "syntax",
    offset: 1,
  });
  assert.deepEqual(Json.parse("\udc00"), { reason: "syntax", offset: 0 });
  const deep = "[".repeat(10001);
  assert.deepEqual(Json.parse(deep + "\udc00"), {
    reason: "depth-limit",
    offset: 10000,
  });
  assert.deepEqual(checkJson('{"é":0,"\\u00e9":' + deep, "top"), {
    reason: "duplicate-member",
    offset: 7,
  });
});
test("member ranges align after long non-BMP and escaped keys", async () => {
  const { objectMembers } = await import("../dist/invocation/exact-json.js");
  const key = "x".repeat(4095) + "😀".repeat(4097) + "\ud800";
  const result = objectMembers(
    "{" + JSON.stringify(key) + ':9007199254740993,"😀":-0.00E+40}',
  );
  assert.deepEqual(
    [...result],
    [
      [key, "9007199254740993"],
      ["😀", "-0.00E+40"],
    ],
  );
});
