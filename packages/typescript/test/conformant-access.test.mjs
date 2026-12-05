import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import * as sdk from "../dist/index.js";
import * as bridge from "../dist/wasm/openbindings_wasm.js";
await sdk.initialize(
  await readFile(
    new URL("../dist/wasm/openbindings_wasm_bg.wasm", import.meta.url),
  ),
);
const text = String.raw`{"openbindings":"0.2.0","name":"\ud800\udc00","version":"\uffff","description":"\ud800\udc00","schemas":{"t":true,"f":false,"o":{}},"operations":{"run":{"aliases":["go"],"description":"\ud800\udc00","tags":["\ud800\udc00"],"input":true,"output":false,"examples":{"e":{"description":"\ud800\udc00","input":null}}}},"sources":{"s":{"kind":"\ud800\udc00","description":"\ud800\udc00","data":null}},"dependencies":{"d":{"operation":"run","kinds":["\ud800\udc00"],"description":"\ud800\udc00"}},"bindings":{"b":{"source":"s","operation":"run","description":"\ud800\udc00"}}}`;

test("Rust proof transfer is single-use and unavailable to parsed or forged handles", () => {
  const parsed = bridge.WasmDocument.parseBytes(new TextEncoder().encode(text));
  assert.equal(typeof parsed.operationIdentifiedBy, "undefined");
  const rawDocument = parsed.value(),
    plainInput = rawDocument.at("/operations/run/input");
  assert.ok(plainInput instanceof bridge.WasmJson);
  assert.equal(typeof plainInput.prepare, "undefined");
  plainInput.free();
  rawDocument.free();
  const transfer = parsed.validate();
  assert.equal(JSON.parse(transfer.report()).report.conclusion, "conformant");
  const proof = transfer.takeConformant();
  assert.ok(proof instanceof bridge.WasmConformantDocument);
  assert.equal(transfer.takeConformant(), undefined);
  transfer.free();
  parsed.free();
  const retained = proof.retain();
  proof.free();
  const resources = new bridge.WasmResources();
  const operation = JSON.parse(retained.operationIdentifiedBy("go"));
  assert.equal(operation.key, "run");
  const contract = retained.inputSchema(operation.key);
  assert.ok(contract instanceof bridge.WasmSchema);
  const preparation = contract.prepareWith(resources, "{}", undefined, false);
  assert.equal(JSON.parse(preparation.result()).status, "ready");
  preparation.free();
  contract.free();
  resources.free();
  retained.free();
  for (const source of [
    '{"openbindings":"0.2.0"}',
    '{"openbindings":"0.3.0","operations":{}}',
  ]) {
    const unproven = bridge.WasmDocument.parseBytes(
      new TextEncoder().encode(source),
    );
    const result = unproven.validate();
    assert.equal(result.takeConformant(), undefined);
    assert.equal(result.takeConformant(), undefined);
    result.free();
    unproven.free();
  }
  const unproven = sdk.Document.parse(text).value;
  assert.equal(typeof unproven.operationIdentifiedBy, "undefined");
  const rawValue = unproven.value(),
    exactInput = rawValue.at("/operations/run/input");
  assert.ok(exactInput instanceof sdk.ExactJson);
  assert.equal(typeof exactInput.prepare, "undefined");
  exactInput.dispose();
  rawValue.dispose();
  assert.throws(() =>
    sdk.ConformantDocument.prototype.operationIdentifiedBy.call(unproven, "go"),
  );
  assert.throws(() =>
    sdk.ConformantDocument.prototype.operationIdentifiedBy.call(
      Object.create(sdk.ConformantDocument.prototype),
      "go",
    ),
  );
  // Overriding JS evidence cannot mint Rust proof.
  const invalid = sdk.Document.parse('{"openbindings":"0.2.0"}').value;
  invalid.validate = () => ({
    status: "report",
    report: { conclusion: "conformant" },
  });
  assert.equal(sdk.Document.prototype.validate.call(invalid).status, "report");
  invalid.dispose();
  unproven.dispose();
});

test("raw document receiver substitution rechecks proof at every authority entry", () => {
  const resources = new bridge.WasmResources();
  const refuses = (code) => (error) => JSON.parse(error).code === code;
  try {
    for (const source of [
      '{"openbindings":"0.2.0","name":7,"operations":{"op":{"input":true}}}',
      '{"openbindings":"0.2.0","operations":{"op":{"input":{"$ref":"#/name"}}},"name":"opaque"}',
      '{"openbindings":"0.3.0","operations":{"op":{"input":true}}}',
    ]) {
      const parsed = bridge.WasmDocument.parseBytes(
        new TextEncoder().encode(source),
      );
      const transfer = parsed.validate();
      try {
        assert.equal(transfer.takeConformant(), undefined);
        // Claude's exact receiver-substitution probe: no pointer or prototype edits.
        // Exercise both live snapshot carriers, including consumed evidence.
        for (const receiver of [parsed, transfer]) {
          assert.throws(
            () =>
              bridge.WasmConformantDocument.prototype.operationIdentifiedBy.call(
                receiver,
                "op",
              ),
            refuses("document-conformance"),
          );
          assert.throws(
            () => bridge.WasmConformantDocument.prototype.retain.call(receiver),
            refuses("document-conformance"),
          );
          assert.equal(
            bridge.WasmDocumentValidation.prototype.takeConformant.call(
              receiver,
            ),
            undefined,
          );
          const again =
            bridge.WasmConformantDocument.prototype.validate.call(receiver);
          assert.equal(again.takeConformant(), undefined);
          again.free();
          const editor =
            bridge.WasmConformantDocument.prototype.asDocument.call(receiver);
          assert.throws(
            () => bridge.WasmConformantDocument.prototype.retain.call(editor),
            refuses("document-conformance"),
          );
          editor.free();
          // Publication's generated argument check uses instanceof. Pass that
          // check deliberately to verify Rust still derives the actual proof.
          const originalPrototype = Object.getPrototypeOf(receiver);
          try {
            Object.setPrototypeOf(
              receiver,
              bridge.WasmConformantDocument.prototype,
            );
            assert.throws(
              () => new bridge.WasmPublication(receiver, "*"),
              refuses("publication-conformance"),
            );
          } finally {
            Object.setPrototypeOf(receiver, originalPrototype);
          }
        }
      } finally {
        transfer.free();
        parsed.free();
      }
    }
    // A substituted conformant snapshot can derive real proof, but only for
    // itself. Keep owners after dropping the original receiver and transfer.
    const parsed = bridge.WasmDocument.parseBytes(
      new TextEncoder().encode(
        '{"openbindings":"0.2.0","name":"readable","operations":{"op":{"input":true}}}',
      ),
    );
    const retained =
      bridge.WasmConformantDocument.prototype.retain.call(parsed);
    const proof =
      bridge.WasmDocumentValidation.prototype.takeConformant.call(parsed);
    assert.ok(proof);
    assert.equal(
      bridge.WasmDocumentValidation.prototype.takeConformant.call(parsed),
      undefined,
    );
    const operation =
      bridge.WasmConformantDocument.prototype.operationIdentifiedBy.call(
        parsed,
        "op",
      );
    const metadata = JSON.parse(operation);
    const contract = bridge.WasmConformantDocument.prototype.inputSchema.call(
      parsed,
      metadata.key,
    );
    parsed.free();
    const publication = new bridge.WasmPublication(proof, "*");
    publication.free();
    proof.free();
    retained.free();
    const preparation = contract.prepareWith(resources, "{}", undefined, false);
    assert.equal(JSON.parse(preparation.result()).status, "ready");
    const prepared = preparation.takeSchema();
    const value = bridge.WasmJson.parseBytes(new TextEncoder().encode("42"));
    assert.equal(
      JSON.parse(prepared.evaluate(value, false)).status,
      "satisfies",
    );
    assert.equal(
      JSON.parse(prepared.explain(value, false)).status,
      "satisfies",
    );
    value.free();
    prepared.free();
    preparation.free();
    contract.free();
  } finally {
    resources.free();
  }
});

test("raw draft inspection preserves malformed fields, exact text and absence", () => {
  for (const bad of ["name", "version", "description"]) {
    const values = {
      openbindings: "0.2.0",
      name: "",
      version: "\ud800",
      description: "\udc00",
    };
    const source = JSON.stringify({ ...values, [bad]: 7, operations: {} });
    const doc = sdk.Document.parse(source).value;
    const root = doc.value();
    try {
      for (const [field, expected] of Object.entries(values)) {
        const value = root.get(field);
        assert.equal(JSON.parse(value.text), field === bad ? 7 : expected);
        assert.equal(value.metadata.location.pointer, `/${field}`);
        value.dispose();
      }
      assert.equal(doc.validate().status, "report");
      assert.equal(typeof doc.operationIdentifiedBy, "undefined");
    } finally {
      root.dispose();
      doc.dispose();
    }
  }
});

test("validated text and detached reads preserve decoded text and presence", () => {
  const unproven = sdk.Document.parse(text).value;
  const result = unproven.validate();
  assert.equal(result.status, "conformant");
  const proof = result.document;
  assert.equal(proof.openbindings, "0.2.0");
  assert.equal(proof.name.charCodeAt(0), 0xd800);
  assert.equal(proof.version.charCodeAt(0), 0xffff);
  assert.equal(proof.description.charCodeAt(0), 0xd800);
  const parsed = proof.asDocument();
  const parsedValue = parsed.value(),
    parsedName = parsedValue.get("name");
  assert.equal(JSON.parse(parsedName.text).charCodeAt(0), 0xd800);
  parsedName.dispose();
  parsedValue.dispose();
  parsed.dispose();
  const operations = proof.operations(),
    sources = proof.sources(),
    dependencies = proof.dependencies(),
    bindings = proof.bindings();
  assert.equal(operations[0].description.charCodeAt(0), 0xd800);
  assert.equal(operations[0].tags[0].charCodeAt(0), 0xd800);
  assert.equal(sources[0].kind.charCodeAt(0), 0xd800);
  assert.equal(dependencies[0].kinds[0].charCodeAt(0), 0xd800);
  assert.equal(bindings[0].description.charCodeAt(0), 0xd800);
  assert.equal(sdk.acceptsKind(dependencies[0], "\ud800\udc00"), true);
  for (const entry of [...operations, ...sources, ...dependencies, ...bindings])
    assert.ok(Object.isFrozen(entry));
  const schemas = proof.schemas();
  assert.deepEqual([...schemas.keys()], ["f", "o", "t"]);
  const operation = proof.operationIdentifiedBy("go");
  const example = proof.example(operation.key, "e");
  const inputContract = proof.inputSchema(operation.key),
    outputContract = proof.outputSchema(operation.key);
  const input = inputContract.json(),
    output = outputContract.json();
  inputContract.dispose();
  outputContract.dispose();
  const exampleInput = proof.exampleInput(operation.key, example.key);
  assert.equal(proof.exampleOutput(operation.key, example.key), undefined);
  assert.equal(example.description.charCodeAt(0), 0xd800);
  proof.dispose();
  unproven.dispose();
  assert.equal(input.text, "true");
  assert.equal(output.text, "false");
  assert.equal(exampleInput.text, "null");
  assert.deepEqual(
    [...schemas.values()].map((v) => {
      const json = v.json();
      try {
        return json.text;
      } finally {
        json.dispose();
      }
    }),
    ["false", "{}", "true"],
  );
  for (const value of [input, output, exampleInput, ...schemas.values()])
    value.dispose();
  for (const direction of ["input", "output"]) {
    for (const value of [undefined, "null", "true", "false", "{}"]) {
      const field = value === undefined ? "" : `,"${direction}":${value}`;
      const doc = sdk.Document.parse(
        `{"openbindings":"0.2.0","operations":{"run":{"description":"x"${field}}}}`,
      ).value;
      const root = doc.value(),
        raw = root.at(`/operations/run/${direction}`);
      assert.equal(raw?.text, value);
      raw?.dispose();
      root.dispose();
      const validation = doc.validate();
      if (value === "null") assert.equal(validation.status, "report");
      else {
        assert.equal(validation.status, "conformant");
        const proof = validation.document,
          op = proof.operation("run");
        const acquired = proof[`${direction}Schema`](op.key),
          exact = acquired?.json();
        assert.equal(exact?.text, value);
        exact?.dispose();
        acquired?.dispose();
        proof.dispose();
      }
      doc.dispose();
    }
  }
  for (const [fields, expected] of [
    ["", undefined],
    [',"schemas":{}', 0],
  ]) {
    const doc = sdk.Document.parse(
      `{"openbindings":"0.2.0","operations":{}${fields}}`,
    ).value;
    const proof = doc.validate().document;
    assert.equal(proof.schemas()?.size, expected);
    assert.equal(proof.name, undefined);
    proof.dispose();
    doc.dispose();
  }
});

function accepts(document, key, kind) {
  const dependency = document.dependency(key);
  return dependency && sdk.acceptsKind(dependency, kind);
}
test("conformant kind filters compare decoded text and handle unpaired caller strings", () => {
  const parsed = sdk.Document.parse(
    String.raw`{"openbindings":"0.2.0","name":"caf\u00e9","description":"\ud834\udd1e","version":"\uffff","operations":{"run":{}},"sources":{"s":{"kind":"caf\u00e9\ud834\udd1e"}},"dependencies":{"escaped":{"operation":"run","kinds":["caf\u00e9\uD834\uDD1E"]},"literal":{"operation":"run","kinds":["café𝄞"]},"all":{"operation":"run"}}}`,
  ).value;
  const checked = parsed.validate();
  assert.equal(checked.status, "conformant");
  const proof = checked.document;
  try {
    assert.equal(proof.name, "café");
    assert.equal(proof.description, "𝄞");
    assert.equal(proof.version, "\uffff");
    const source = proof.source("s");
    assert.equal(source.kind, "café𝄞");
    assert.ok(Object.isFrozen(source));
    for (const key of ["escaped", "literal", "all"]) {
      assert.equal(accepts(proof, key, "café𝄞"), true);
    }
    assert.equal(accepts(proof, "escaped", "cafe𝄞"), false);
    assert.equal(accepts(proof, "literal", "\ud800"), false);
    assert.equal(accepts(proof, "all", "\ud800"), true);
    assert.equal(accepts(proof, "missing", "café𝄞"), undefined);
  } finally {
    proof.dispose();
    parsed.dispose();
  }
});

test("undetermined admission evidence cannot produce a proof through Rust/Wasm or TypeScript", () => {
  const source =
    '{"openbindings":"0.2.0","operations":{},"x":[' +
    "0,".repeat(1_000_000) +
    "0]}";
  const bytes = new TextEncoder().encode(source);
  const raw = JSON.parse(bridge.validateBytes(bytes)[0]);
  assert.equal(raw.report.conclusion, "undetermined");
  assert.throws(() => bridge.WasmDocument.parseBytes(bytes));
  const result = sdk.validateDocument(bytes);
  assert.equal(result.status, "report");
  assert.equal(result.report.conclusion, "undetermined");
  assert.equal(sdk.Document.parse(bytes).status, "input-error");
  assert.throws(() =>
    sdk.ConformantDocument.prototype.operationIdentifiedBy.call(result, "run"),
  );
});
