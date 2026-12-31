import test from "node:test";
import assert from "node:assert/strict";
import * as sdk from "../dist/index.js";

await sdk.initialize();

function parsed(result) {
  assert.equal(result.status, "parsed");
  return result.value;
}

test("edit envelope, exact operands and multibyte text keep distinct charges", () => {
  const text = '{"x-🎵":[0]}';
  const document = parsed(
    sdk.Document.parse('{"x-🎵":0}', {
      limits: { maxBytes: Buffer.byteLength(text), maxNodes: 4, maxDepth: 2 },
    }),
  );
  const zero = parsed(sdk.parseJson("0"));
  try {
    for (const value of [[0], [zero]]) {
      const changed = document.edit([{ op: "set", pointer: "/x-🎵", value }]);
      assert.equal(new TextDecoder().decode(changed.toBytes()), text);
      changed.dispose();
    }
    // Three UTF-16 units including quotes, but four UTF-8 bytes.
    assert.throws(() => document.set("/x-🎵", "é"), {
      code: "byte-limit",
      inputPointer: null,
    });
    // The envelope itself costs more than the maximum written content.
    assert.throws(() => document.set("/x-🎵", ["x".repeat(30), undefined]), {
      code: "byte-limit",
      inputPointer: null,
    });
    assert.equal(zero.text, "0");
    assert.equal(new TextDecoder().decode(document.toBytes()), '{"x-🎵":0}');
  } finally {
    zero.dispose();
    document.dispose();
  }
});

test("row shape, member counts, descriptors and depth refuse in traversal order", () => {
  const document = parsed(
    sdk.Document.parse("{}", { limits: { maxNodes: 4, maxDepth: 2 } }),
  );
  let reads = 0;
  const value = {
    a: 1,
    b: 2,
    get c() {
      reads++;
      return 3;
    },
  };
  try {
    for (const [row, code] of [
      [{ op: "remove", pointer: 2, value }, "invalid-edits"],
      [{ op: "set", pointer: 2 }, "invalid-pointer"],
      [{ op: "set", pointer: "/x" }, "invalid-edits"],
      [{ op: "other", pointer: 2, value }, "invalid-edits"],
      [{ op: "set", pointer: "/x", extra: 1, value }, "invalid-edits"],
    ])
      assert.throws(() => document.edit([row]), { code, inputPointer: null });
    assert.throws(() => document.set("/x", value), {
      code: "accessor-property",
      inputPointer: "/0/value/c",
    });
    value.d = 4;
    assert.throws(() => document.set("/x", value), {
      code: "node-limit",
      inputPointer: null,
    });
    assert.throws(() => document.set("/x", [[value]]), {
      code: "depth-limit",
      inputPointer: null,
    });
    value[Symbol()] = true;
    assert.throws(() => document.set("/x", value), {
      code: "symbol-key",
      inputPointer: "/0/value",
    });
    assert.equal(reads, 0);
  } finally {
    document.dispose();
  }
});

const uri = "urn:op";
const consumer =
  '{"openbindings":"0.2.0","operations":{"go":{"$ref":"urn:op"}}}';

function assess(resources, limits) {
  const result = sdk.assessDocument(consumer, { resources, limits });
  assert.equal(result.status, "assessed");
  const assessment = result.assessment;
  try {
    return assessment.chain({ kind: "operation", key: "go" }).stop?.code;
  } finally {
    assessment.dispose();
  }
}

test("whole-set supply charges absent URIs and present scalar or binary data", () => {
  const absent = { uri: "urn:unused", absent: true };
  const text = '{"description":"🎵é"}';
  const total = Buffer.byteLength(absent.uri + uri + text);
  for (const document of [text, new TextEncoder().encode(text)]) {
    const set = [{ uri, document }, absent];
    assert.equal(assess(set, { maxResourceBytes: total }), undefined);
    assert.equal(
      assess(set, { maxResourceBytes: total - 1 }),
      "resource-limit",
    );
    assert.equal(assess(set, { maxResources: 1 }), "resource-limit");
    assert.equal(assess(set, { maxResourceBytes: 0xffffffff }), undefined);
  }
});

test("a supply refusal stops before the next property or representation", () => {
  assert.equal(assess(new Array(1), { maxResources: 0 }), "resource-limit");
  const huge = new Proxy([], {
    get: (target, key) => (key === "length" ? 2 ** 32 : target[key]),
    getOwnPropertyDescriptor() {
      throw Error("examined an over-limit set");
    },
  });
  assert.equal(assess(huge, { maxResources: 0 }), "resource-limit");
  const coerced = new Proxy([], {
    get: () => ({
      valueOf() {
        throw Error("coerced a non-number");
      },
    }),
  });
  assert.throws(() => assess(coerced, { maxResources: 0 }), {
    code: "invalid-native-resource",
  });
  const illFormed = [{ uri, document: "\ud800" }];
  assert.equal(
    assess(illFormed, { maxResourceBytes: uri.length - 1 }),
    "resource-limit",
  );
  assert.throws(() => assess(illFormed, { maxResourceBytes: uri.length }), {
    code: "unpaired-surrogate",
  });
  const malformedNext = [{ uri, document: "🎵" }, null];
  assert.equal(
    assess(malformedNext, { maxResourceBytes: uri.length + 3 }),
    "resource-limit",
  );
  assert.throws(
    () => assess(malformedNext, { maxResourceBytes: uri.length + 4 }),
    { code: "invalid-native-resource" },
  );
});
