// Local draft observer. Only the public TypeScript API handles the inputs.
import { readFile } from "node:fs/promises";
import { createInterface } from "node:readline";
import * as sdk from "../../../packages/typescript/dist/index.js";
import { defaultEvaluator } from "../../../packages/typescript/dist/json-schema-evaluator.js";
import { observeWithProof } from "./sdk-observe.mjs";
import assert from "node:assert/strict";

await sdk.initialize(
  await readFile(
    new URL(
      "../../../packages/typescript/dist/wasm/openbindings_wasm_bg.wasm",
      import.meta.url,
    ),
  ),
);

function inspect(proof) {
  const chains = [],
    schemas = [];
  const record = (entry) => {
    const chain = proof.chain(entry);
    assert.equal(chain.stop, null);
    chains.push(Array.from({ length: chain.length }, (_, i) => chain.site(i)));
  };
  for (const { key } of proof.operations()) {
    record({ kind: "operation", key });
    for (const example of proof.examples(key) ?? [])
      record({ kind: "example", operation: key, key: example.key });
    for (const side of ["input", "output"]) {
      const schema =
        side === "input" ? proof.inputSchema(key) : proof.outputSchema(key);
      if (!schema) continue;
      try {
        schemas.push({
          operation: key,
          side,
          uri: schema.nativeUri,
          location: schema.physicalLocation,
        });
      } finally {
        schema.dispose();
      }
    }
  }
  for (const { key } of proof.sources() ?? []) record({ kind: "source", key });
  for (const { key } of proof.bindings() ?? [])
    record({ kind: "binding", key });
  for (const { key } of proof.dependencies() ?? [])
    record({ kind: "dependency", key });
  return { chains, schemas, usesNativeReferences: proof.usesNativeReferences };
}

function observe(request) {
  const { id, given } = request;
  const bytes = Buffer.from(given.documentBase64, "base64");
  const resources = given.nativeResources
    .filter((r) => !r.unavailable)
    .map((r) =>
      r.absent
        ? { uri: r.uri, absent: true }
        : { uri: r.uri, document: Buffer.from(r.documentBase64, "base64") },
    );
  const result = sdk.assessNativeDraft(bytes, { resources });
  if (result.status === "version-refused")
    return {
      id,
      executed: true,
      outcome: "not-assessed",
      draft: { refusal: result.refusal },
    };

  const { assessment } = result;
  const { conclusion, evidence, complete, contradiction } = assessment.report;
  let proof;
  try {
    assert.deepEqual(Buffer.from(assessment.toBytes()), bytes, id);
    proof = assessment.conformant();
    assert.equal(!!proof, conclusion === "conformant", id);
  } finally {
    assessment.dispose();
  }
  try {
    if (proof) {
      assert.ok(proof.isNativeDraft, id);
      assert.deepEqual(Buffer.from(proof.toBytes()), bytes, id);
    }
    const draft = {
      report: assessment.report,
      proof: proof ? inspect(proof) : null,
    };
    if (request.action === "validate-document")
      return {
        id,
        executed: true,
        outcome: conclusion,
        rules: evidence,
        complete,
        contradiction,
        draft,
      };
    assert.ok(proof, id);
    return {
      ...observeWithProof(sdk, request, defaultEvaluator, proof),
      draft,
    };
  } finally {
    proof?.dispose();
  }
}

for await (const line of createInterface({ input: process.stdin }))
  console.log(JSON.stringify(observe(JSON.parse(line))));
