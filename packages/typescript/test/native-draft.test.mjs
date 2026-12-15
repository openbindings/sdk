import test from "node:test";
import assert from "node:assert/strict";
import { runInNewContext } from "node:vm";
import * as sdk from "../dist/index.js";
import { liveStorageOwners } from "../dist/testing.js";

await sdk.initialize();
const uri = "urn:src";
const source = { kind: "source", key: "s" };
const sourceText =
  ' {"openbindings":"0.2.0","operations":{},"sources":{"s":{"$ref":"urn:src","x-use":true}}} ';
const valid = '{"kind":"first","data":9007199254740993.00}';
const byValue = '{"openbindings":"0.2.0","operations":{"go":{}}}';
const encode = (text) => new TextEncoder().encode(text);
const resources = (document) => [{ uri, document }];
const disposed = { code: "disposed-handle" };
function assess(bytes, resources = [], limits) {
  const result = sdk.assessNativeDraft(bytes, { resources, limits });
  assert.equal(result.status, "assessed");
  return result.assessment;
}

test("identical bytes against distinct snapshots preserve literals, typed entries and independent ownership", () => {
  const raw = encode(sourceText);
  const doc = sdk.Document.parse(raw).value;
  assert.equal(doc.validate().report.conclusion, "undetermined");
  const bytes = runInNewContext("new Uint8Array(data)", {
    data: encode("  " + valid + "\n"),
  });
  const first = doc.assessNativeDraft({
    resources: resources(bytes),
  }).assessment;
  const retained = first.conformant();
  const proof = first.conformant();
  assert.ok(proof.isNativeDraft && proof.usesNativeReferences);
  const chain = proof.chain(source);
  assert.equal(chain.length, 2);
  assert.equal(chain.stop, null);
  assert.equal(chain.site(0).uri, null);
  assert.equal(chain.site(0).location.pointer, "/sources/s");
  assert.deepEqual(chain.site(1), {
    uri,
    location: { pointer: "", byteOffset: 2, line: 1, byteColumn: 3 },
  });
  assert.equal(chain.site(2), undefined);
  assert.throws(() => chain.site(2 ** 32), RangeError);
  const detached = chain.site(1);
  assert.ok(Object.isFrozen(detached.location));
  assert.throws(() => {
    detached.location.pointer = "changed";
  }, TypeError);
  const data = proof.sourceData("s");
  const literal = proof.value();
  const later = doc.assessNativeDraft({
    resources: resources('{"kind":"second"}'),
  }).assessment;
  doc.dispose();
  raw.fill(0);
  bytes.fill(0);
  const next = later.conformant();
  assert.equal(next.source("s").kind, "second");
  next.dispose();
  assert.deepEqual(first.toBytes(), encode(sourceText));
  assert.ok(first.retainedBytes() > sourceText.length);
  assert.ok(proof.retainedBytes() > sourceText.length);
  proof.dispose();
  assert.throws(() => chain.site(0), disposed);
  assert.equal(detached.uri, uri);
  assert.equal(first.chain(source).site(1).uri, uri);
  first.dispose();
  first.dispose();
  assert.throws(() => first.conformant(), disposed);
  assert.equal(first.report.conclusion, "conformant");
  assert.deepEqual(retained.toBytes(), encode(sourceText));
  assert.equal(retained.source("s").kind, "first");
  const editable = retained.intoDocument();
  assert.equal(editable.validate().report.conclusion, "undetermined");
  editable.dispose();
  assert.equal(literal.text, sourceText.trim());
  assert.equal(data.text, "9007199254740993.00");
  literal.dispose();
  data.dispose();
  later.dispose();
});

test("unknown, absent, null, malformed, missing, cyclic and inadmissible targets keep distinct evidence", () => {
  for (const [set, rule, code] of [
    [[], undefined, "unavailable"],
    [[{ uri, absent: true }], "OBI-16", "absent-resource"],
    [resources("null"), "OBI-02", "expected-object"],
    [resources("{}"), "OBI-02", undefined],
    [resources('{"$ref":"#/missing"}'), "OBI-16", "missing-target"],
    [resources('{"$ref":"#"}'), "OBI-16", "reference-cycle"],
    [resources('{"kind":"a","kind":"b"}'), "OBI-01", "duplicate-member"],
    [resources('{"kind":"a","\\ud800":1}'), "OBI-01", "unpaired-surrogate"],
    [resources(new Uint8Array()), "OBI-01"],
    [resources(new Uint8Array([0xff])), "OBI-01"],
    [resources("{"), "OBI-01"],
  ]) {
    const a = assess(sourceText, set);
    assert.equal(a.conformant(), undefined);
    assert.equal(a.report.conclusion, rule ? "non-conformant" : "undetermined");
    assert.equal(a.report.complete, !!rule);
    assert.equal(
      a.report.evidence[rule ?? "OBI-16"],
      rule ? "violated" : "inconclusive",
    );
    const chain = a.chain(source);
    assert.deepEqual(a.toBytes(), encode(sourceText));
    if (code) assert.equal(chain.stop.code, code);
    if (rule === "OBI-01") {
      const f = a.report.findings.find((f) => f.rule === rule);
      assert.equal(f.uri, uri);
      assert.ok(Object.isFrozen(f.location));
      if (code === "unpaired-surrogate")
        assert.equal(f.location.pointer, "/\ud800");
    }
    assert.ok(Object.isFrozen(a.report.findings));
    assert.throws(() => {
      a.report.evidence["OBI-16"] = "met";
    }, TypeError);
    assert.throws(() => {
      a.report = {};
    }, TypeError);
    a.dispose();
    assert.throws(() => chain.site(0), disposed);
  }
});

test("consumer parse failures retain bytes, and refusal is outside assessment", () => {
  const input = Uint8Array.of(9, 0xff, 10);
  const a = assess(input);
  input.fill(0);
  assert.deepEqual(a.toBytes(), Uint8Array.of(9, 0xff, 10));
  assert.equal(a.report.evidence["OBI-01"], "violated");
  assert.equal(a.chain(source), undefined);
  a.dispose();
  const version = '{"openbindings":"0.3.0","operations":{}}';
  const doc = sdk.Document.parse(version).value;
  const refusal = sdk.assessNativeDraft(version);
  assert.equal(refusal.status, "version-refused");
  assert.equal(refusal.refusal.declared, "0.3.0");
  assert.ok(Object.isFrozen(refusal.refusal));
  assert.deepEqual(doc.assessNativeDraft(), refusal);
  doc.dispose();
  assert.throws(() => doc.assessNativeDraft(), disposed);
});

test("partial contradiction proves invalidity without inventing a violated rule", () => {
  const a = assess(
    '{"openbindings":"0.2.0","operations":{},"dependencies":{"d":{"$ref":"urn:dep"}}}',
  );
  assert.equal(a.report.conclusion, "non-conformant");
  assert.equal(a.report.complete, false);
  assert.equal(a.report.contradiction, true);
  assert.equal(Object.values(a.report.evidence).includes("violated"), false);
  assert.ok(
    a.report.findings.some((f) => f.rule === null && f.status === "violated"),
  );
  assert.equal(
    a.chain({ kind: "dependency", key: "d" }).stop.kind,
    "incomplete",
  );
  assert.equal(a.conformant(), undefined);
  a.dispose();
});

test("by-value draft, pinned proof and fragment use are distinguishable", () => {
  const a = assess(byValue, resources(new Uint8Array([0xff])));
  const pinned = sdk.validateDocument(byValue).document;
  const draft = a.conformant();
  a.dispose();
  assert.equal(pinned.isNativeDraft, false);
  assert.equal(draft.isNativeDraft, true);
  for (const proof of [pinned, draft]) {
    assert.equal(proof.usesNativeReferences, false);
    const chain = proof.chain({ kind: "operation", key: "go" });
    assert.equal(chain?.length, proof.isNativeDraft ? 1 : undefined);
    proof.dispose();
  }
  const local = assess(
    '{"openbindings":"0.2.0","operations":{"go":{"examples":{"e":{"$ref":"#/x-e"}}}},"x-e":{"input":null}}',
  );
  const proof = local.conformant();
  local.dispose();
  assert.ok(proof.usesNativeReferences);
  assert.equal(
    proof.chain({ kind: "example", operation: "go", key: "e" }).site(1).location
      .pointer,
    "/x-e",
  );
  proof.dispose();
});

test("default validation transfers a local proof independently of the consumer owner", () => {
  const baseline = liveStorageOwners();
  for (let i = 0; i < 20; i++) {
    const owner = sdk.Document.parse(
      '{"openbindings":"0.2.0","operations":{"go":{"$ref":"#/x-op"}},"x-op":{}}',
    ).value;
    const result = owner.validate();
    owner.dispose();
    assert.equal(result.status, "conformant");
    const proof = result.document;
    assert.ok(proof.usesNativeReferences);
    assert.equal(
      proof.chain({ kind: "operation", key: "go" }).site(1).location.pointer,
      "/x-op",
    );
    proof.dispose();
    assert.equal(result.report.complete, true);
    assert.equal(liveStorageOwners(), baseline);
  }
});

test("admission preflight is whole-set, byte exact and separate from evidence retention", () => {
  const text = '{"kind":"🎵é"}';
  const limit = Buffer.byteLength(uri + text);
  for (const document of [text, encode(text)]) {
    const a = assess(sourceText, resources(document), {
      maxResourceBytes: limit,
      maxResources: 1,
    });
    assert.equal(a.report.conclusion, "conformant");
    a.dispose();
  }
  for (const [limits, code] of [
    [{ maxResources: 0 }, "resource-limit"],
    [{ maxResourceBytes: limit - 1 }, "resource-limit"],
    [{ maxHops: 0 }, "hop-limit"],
    [{ maxReferenceBytes: 0 }, "reference-byte-limit"],
    [{ maxWorkBytes: 0 }, "work-limit"],
  ]) {
    const a = assess(sourceText, resources(text), limits);
    assert.equal(a.report.conclusion, "undetermined");
    assert.equal(a.report.complete, false);
    assert.equal(a.chain(source).stop.code, code);
    assert.equal(a.conformant(), undefined);
    a.dispose();
  }
  const set = [
    { uri, absent: true },
    { uri: "urn:unused", document: "{}" },
  ];
  const over = assess(sourceText, set, { maxResources: 1 });
  assert.equal(over.chain(source).stop.code, "resource-limit");
  over.dispose();
  const absent = [{ uri, absent: true }];
  const full = assess(sourceText, absent);
  for (const limits of [{ maxFindings: 0 }, { maxPointerBytes: 0 }]) {
    const a = assess(sourceText, absent, limits);
    assert.deepEqual(a.report.evidence, full.report.evidence);
    assert.equal(a.report.conclusion, full.report.conclusion);
    assert.equal(a.report.findingsTruncated, true);
    assert.deepEqual(a.report.findings, []);
    a.dispose();
  }
  full.dispose();
});

test("configuration checks never coerce registration states, invalid UTF-16 or limits", () => {
  for (const set of [
    [{ uri: "rel", document: "{}" }],
    [{ uri: "urn:x#", absent: true }],
    [
      { uri, document: "{}" },
      { uri, absent: true },
    ],
    [{ uri, absent: true, document: "" }],
    [{ uri, absent: false }],
    [{ uri }],
    [{ uri, document: null }],
    [{ uri, document: undefined }],
    [
      {
        uri,
        get document() {
          throw Error();
        },
      },
    ],
    new Array(1),
    null,
    new Map(),
  ])
    assert.throws(() => assess(sourceText, set), {
      code: "invalid-native-resource",
    });
  for (const call of [
    () => assess("\ud800"),
    () => assess(byValue, resources("\ud800")),
    () => assess(byValue, [{ uri: "urn:\ud800", absent: true }]),
  ])
    assert.throws(call, { code: "unpaired-surrogate" });
  assert.throws(() => sdk.assessNativeDraft(byValue, { nativeResources: [] }), {
    code: "invalid-native-options",
  });
  const defaults = sdk.nativeDraftLimits();
  assert.ok(Object.isFrozen(defaults));
  assert.equal(Object.keys(defaults).length, 7);
  for (const key of Object.keys(defaults)) {
    for (const n of [-1, NaN, 1.5, 2 ** 32, Infinity, "1"]) {
      assert.throws(() => assess(byValue, [], { [key]: n }), {
        code: "invalid-native-limits",
      });
    }
    assess(byValue, [], { [key]: 0xffffffff }).dispose();
  }
  assert.throws(() => assess(byValue, [], { ignored: 0 }), {
    code: "invalid-native-limits",
  });
});

test("repeated use, exact keys, nested examples and identical pointers retain physical identity", () => {
  const first = "https://EXAMPLE.test/a?q=1",
    second = first.toLowerCase();
  const text = JSON.stringify({
    openbindings: "0.2.0",
    operations: {
      one: { $ref: first + "#/op" },
      two: { $ref: second + "#/op" },
      again: { $ref: first + "#/op" },
    },
  });
  const carrier =
    '{"op":{"$ref":"#/terminal"},"terminal":{"input":true,"examples":{"e":{"$ref":"urn:examples#/x"}}}}';
  const a = assess(text, [
    { uri: first, document: carrier },
    { uri: second, document: carrier.replace("true", "false") },
    { uri: "urn:examples", document: '{"x":{"input":1.00}}' },
  ]);
  const proof = a.conformant();
  assert.ok(proof, JSON.stringify(a.report));
  a.dispose();
  for (const [key, uri] of [
    ["one", first],
    ["two", second],
    ["again", first],
  ]) {
    const path = proof.chain({ kind: "operation", key });
    assert.equal(path.site(0).location.pointer, "/operations/" + key);
    assert.equal(path.site(1).location.pointer, "/op");
    assert.equal(path.site(2).location.pointer, "/terminal");
    assert.equal(path.site(2).uri, uri);
    const nested = proof.chain({ kind: "example", operation: key, key: "e" });
    assert.equal(nested.site(0).uri, uri);
    assert.equal(nested.site(0).location.pointer, "/terminal/examples/e");
    assert.equal(nested.site(1).uri, "urn:examples");
  }
  const schema = proof.inputSchema("one"),
    other = proof.inputSchema("two");
  const retained = schema.retain(),
    value = proof.exampleInput("again", "e");
  proof.dispose();
  schema.dispose();
  assert.equal(value.text, "1.00");
  value.dispose();
  for (const [s, uri, text] of [
    [retained, first, "true"],
    [other, second, "false"],
  ]) {
    assert.equal(s.nativeUri, uri);
    assert.equal(s.physicalLocation.pointer, "/terminal/input");
    const json = s.json();
    s.dispose();
    assert.equal(json.metadata.location.pointer, "/terminal/input");
    assert.equal(json.text, text);
    json.dispose();
  }
});

test("all success, refusal and failure paths release storage after warming", () => {
  function exercise() {
    for (const document of [valid, "{", "null"]) {
      const a = assess(sourceText, resources(document));
      const proof = a.conformant();
      const retained = proof?.retain();
      a.dispose();
      proof?.dispose();
      retained?.dispose();
    }
    assert.throws(() =>
      assess(sourceText, [...resources(valid), { uri, absent: true }]),
    );
    assert.equal(
      sdk.assessNativeDraft('{"openbindings":"1.0.0"}', {
        resources: resources(valid),
      }).status,
      "version-refused",
    );
  }
  exercise();
  const baseline = liveStorageOwners();
  for (let i = 0; i < 20; i++) exercise();
  assert.equal(liveStorageOwners(), baseline);
});

test("syntax precedes lookup budgets and resource JSON admission remains inconclusive", () => {
  for (const [ref, code] of [
    ["relative", "reference-uri"],
    ["#name", "reference-pointer"],
  ]) {
    const a = assess(sourceText.replace("urn:src", ref), [], { maxHops: 0 });
    assert.equal(a.chain(source).stop.code, code);
    assert.equal(a.report.evidence["OBI-15"], "violated");
    a.dispose();
  }
  const deep = "[".repeat(10001) + "0" + "]".repeat(10001);
  const a = assess(sourceText, resources(deep));
  assert.equal(a.report.conclusion, "undetermined");
  assert.equal(a.report.complete, false);
  assert.equal(a.chain(source).stop.code, "admission-limit");
  assert.ok(
    a.report.findings.some((f) => f.code === "depth-limit" && f.uri === uri),
  );
  a.dispose();
});

test("draft names and aliases retain exact identities through adoption", () => {
  for (const key of [
    "a/input",
    "a~1b",
    "a%2Fb",
    "送信",
    "\0",
    "é",
    "e\u0301",
    "$ref",
  ]) {
    const token = encodeURIComponent(
      key.replaceAll("~", "~0").replaceAll("/", "~1"),
    );
    const a = assess(
      JSON.stringify({
        openbindings: "0.2.0",
        operations: { [key]: { $ref: "#/x-pool/" + token } },
        "x-pool": {
          [key]: {
            aliases: [key, "lookup", "lookup"],
            examples: { [key]: {} },
          },
        },
      }),
    );
    const proof = a.conformant();
    a.dispose();
    assert.equal(proof.operationIdentifiedBy("lookup").key, key);
    assert.equal(proof.operationIdentifiedBy(key).key, key);
    proof.dispose();
  }
});
