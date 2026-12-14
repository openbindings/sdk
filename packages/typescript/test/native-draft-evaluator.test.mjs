import test from "node:test";
import assert from "node:assert/strict";
import * as sdk from "../dist/index.js";
import { defaultEvaluator } from "../dist/json-schema-evaluator.js";
import { liveStorageOwners } from "../dist/testing.js";
import * as bridge from "../dist/wasm/openbindings_wasm.js";

await sdk.initialize();

const uri = "https://example.test/catalog";
const consumer =
  '{"openbindings":"0.2.0","operations":{"call":{"$ref":"https://example.test/catalog#/operations/op"}},"schemas":{"S":false}}';
const carrier =
  '{"openbindings":"0.2.0","operations":{"op":{"aliases":["find"],"input":{"$ref":"#/schemas/S"},"output":{"$ref":"https://example.test/catalog"}}},"schemas":{"S":{"type":"integer"}}}';
const options = { resources: [{ uri, document: carrier }] };

test("carrier scope survives every parent and stays separate from schema retrieval", () => {
  const { assessment } = sdk.assessNativeDraft(consumer, options);
  const proof = assessment.conformant();
  const operation = proof.operationIdentifiedBy("find");
  assert.equal(operation.key, "call");
  const input = proof.inputSchema(operation.key);
  const output = proof.outputSchema(operation.key);
  const local = proof.schema("S");
  proof.dispose();
  assessment.dispose();
  assert.equal(local.nativeUri, null);
  assert.equal(local.physicalLocation.pointer, "/schemas/S");
  local.dispose();
  assert.equal(input.nativeUri, uri);
  assert.equal(input.physicalLocation.pointer, "/operations/op/input");
  const prepared = input.prepare(defaultEvaluator).schema;
  input.dispose();
  assert.equal(prepared.evaluate(1).status, "satisfies");
  const failure = prepared.explain("bad");
  assert.equal(failure.status, "fails");
  assert.deepEqual(failure.problems[0].schema, {
    retrievalUri: null,
    pointer: "/schemas/S/type",
  });
  prepared.dispose();

  const absent = output.prepare(defaultEvaluator).schema;
  assert.equal(absent.evaluate(1).detail.reason, "resource-unavailable");
  absent.dispose();
  const schema = sdk.parseJson("false").value;
  const resources = new sdk.ExternalSchemas([[uri, schema]]);
  const supplied = output.prepare(defaultEvaluator, { resources }).schema;
  schema.dispose();
  resources.dispose();
  output.dispose();
  assert.equal(supplied.evaluate(1).status, "fails");
  supplied.dispose();
});

test("whole-set refusal crosses no registrations and a broken report releases the snapshot", () => {
  sdk.assessNativeDraft(consumer, options).assessment.dispose();
  const baseline = liveStorageOwners();
  const input = bridge.WasmNativeInput.prototype,
    assessment = bridge.WasmNativeAssessment.prototype;
  const present = input.present,
    report = assessment.report;
  try {
    input.present = () => assert.fail("declined registration was transferred");
    for (const limits of [
      { maxResources: 0 },
      { maxResourceBytes: Buffer.byteLength(uri + carrier) - 1 },
    ]) {
      const result = sdk.assessNativeDraft(consumer, { ...options, limits });
      assert.equal(result.assessment.report.conclusion, "undetermined");
      result.assessment.dispose();
    }
    input.present = present;
    assessment.report = () => "{";
    assert.throws(() => sdk.assessNativeDraft(consumer, options), SyntaxError);
  } finally {
    input.present = present;
    assessment.report = report;
  }
  assert.equal(liveStorageOwners(), baseline);
});
