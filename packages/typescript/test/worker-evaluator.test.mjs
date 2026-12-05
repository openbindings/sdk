import test from "node:test";
import assert from "node:assert/strict";
import {
  Document,
  ExternalSchemas,
  parseJson,
  initialize,
  workerEvaluator,
} from "../dist/index.js";

await initialize();
const moduleURL = (source) =>
  new URL("data:text/javascript," + encodeURIComponent(source));
function resource(schema) {
  const parsed = parseJson(schema).value;
  try {
    return new ExternalSchemas([["urn:app:schema", parsed]]);
  } finally {
    parsed.dispose();
  }
}
test("an application validator retains its original resolution environment and exact values", async () => {
  const evaluator = workerEvaluator(
    moduleURL(`
    export async function prepare(root, limits) {
      if (limits.maxIdentityBytes !== 100000) throw Error();
      const sub = await root.subschema("/properties/count");
      const ref = await sub.target.resolve("urn:app:schema#/$defs/count");
      const target = ref.target.schema;
      const anchor = await target.dynamicAnchor("count");
      const dynamic = await target.resolve("#count");
      if (anchor.target.origin.pointer !== target.origin.pointer || dynamic.target.dynamicAnchor !== "count") throw Error();
      if (JSON.parse(await target.source()).$defs.count.const !== true || target.resourceBase.uri !== "urn:app:schema") throw Error();
      const absent = await target.resolve("urn:missing");
      if (absent.cause.kind !== "resource-unavailable" || ref.target.dynamicAnchor !== null) throw Error();
      return {async evaluate(text,detail) {
        if (JSON.parse(await target.value()).const === true && text === "9007199254740993")
          return {status:"satisfies"};
        const problems = detail === "outcome" ? [] : [{instance:"",schema:target.origin,code:"const",message:"Different value."}];
        return {status:"fails",message:"Different value.",problems,problemsComplete: problems.length !== 0};
      }};
    }`),
    { timeoutMs: 5000 },
  );
  const doc = Document.parse(
    '{"openbindings":"0.2.0","operations":{"run":{"input":{"properties":{"count":{"$ref":"urn:app:schema#/$defs/count"}}}}}}',
  ).value;
  const proof = doc.validate().document;
  const schema = proof.inputSchema("run");
  const resources = resource(
    '{"$defs":{"count":{"$dynamicAnchor":"count","const":true}}}',
  );
  const attempt = schema.prepare(evaluator, {
    resources,
    preparationLimits: { maxIdentityBytes: 100000 },
  });
  for (const owner of [schema, proof, doc, resources]) owner.dispose();
  const ready = await attempt;
  assert.equal(ready.status, "ready", JSON.stringify(ready.failure));
  const validator = ready.schema.retain();
  ready.schema.dispose();
  try {
    assert.equal(
      (await validator.evaluateJson("9007199254740993")).status,
      "satisfies",
    );
    assert.equal((await validator.evaluate(7)).problemsComplete, false);
    assert.deepEqual((await validator.explain(7)).problems[0].schema, {
      pointer: "/$defs/count",
      retrievalUri: "urn:app:schema",
    });
    assert.equal(
      (await validator.evaluateJson('{"x":0,"x":0}')).detail.code,
      "duplicate-instance-members",
    );
    assert.equal((await validator.evaluateJson("bad")).status, "input-error");
    assert.equal((await validator.evaluate(NaN)).status, "input-error");
  } finally {
    validator.dispose();
  }
});
test("supplied custom preparations preserve capability, lookup and cancellation refusals", async () => {
  const resources = resource("false");
  const evaluator = workerEvaluator(
    new URL("../examples/true-only.mjs", import.meta.url),
    { timeoutMs: 5000 },
  );
  try {
    for (const invalid of [
      undefined,
      {},
      Object.create(Object.getPrototypeOf(evaluator)),
    ]) {
      assert.throws(() => resources.prepare("urn:app:schema", invalid), {
        code: "invalid-evaluator",
      });
    }
    const result = await resources.prepare("urn:app:schema", evaluator);
    assert.deepEqual(result.failure, {
      kind: "unsupported-capability",
      details: { capability: "true-only" },
      origin: { retrievalUri: "urn:app:schema", pointer: "" },
    });
    assert.equal(
      (await resources.prepare("urn:missing", evaluator)).failure.details.cause
        .kind,
      "resource-unavailable",
    );
    assert.equal(
      (
        await resources.prepare("urn:app:schema", evaluator, {
          signal: AbortSignal.abort(),
        })
      ).failure.kind,
      "cancelled",
    );
    assert.equal(
      (
        await resources.prepare("urn:app:schema", evaluator, {
          preparationLimits: { maxSdkWorkUnits: 0 },
        })
      ).failure.kind,
      "limit-exceeded",
    );
  } finally {
    resources.dispose();
  }
});
test("worker throws, malformed answers and deadlines settle without disabling the engine", async () => {
  const resources = resource("true");
  try {
    for (const body of [
      "throw Error('private')",
      "return {kind:'resolution',details:{},origin:null}",
      "for(;;){}",
    ]) {
      const timeout = body.startsWith("for");
      const evaluator = workerEvaluator(
        moduleURL("export function prepare(){" + body + "}"),
        { timeoutMs: timeout ? 150 : 5000 },
      );
      const result = await resources.prepare("urn:app:schema", evaluator);
      assert.equal(
        result.failure.kind,
        timeout ? "limit-exceeded" : "implementation",
      );
    }
    const evaluator = workerEvaluator(
      moduleURL(`export function prepare(){return {evaluate(v){
      if(v==="0") throw Error("private");
      if(v==="1") return {status:"fails",message:"failed",problemsComplete:true,problems:[{}]};
      if(v==="2") for(;;){}
      if(v==="3") return {status:"no-verdict",detail:{reason:"resource-unavailable",code:"missing",message:"Resource unavailable.",location:null}};
      return {status:"undefined",detail:{code:"undefined",message:"Undefined.",location:null}};
    }}}`),
      { timeoutMs: 1000 },
    );
    const ready = await resources.prepare("urn:app:schema", evaluator);
    try {
      for (const v of [0, 1])
        assert.equal(
          (await ready.schema.evaluate(v)).detail.reason,
          "evaluator-failure",
        );
      assert.equal((await ready.schema.evaluate(5)).status, "undefined");
      assert.equal(
        (await ready.schema.evaluate(3)).detail.reason,
        "resource-unavailable",
      );
      assert.equal(
        (await ready.schema.evaluate(5, { signal: AbortSignal.abort() })).detail
          .reason,
        "cancelled",
      );
      assert.equal(
        (await ready.schema.evaluate(2)).detail.reason,
        "limit-exceeded",
      );
    } finally {
      ready.schema.dispose();
    }
    const again = await resources.prepare("urn:app:schema", evaluator);
    try {
      const controller = new AbortController();
      const running = again.schema.evaluate(2, { signal: controller.signal });
      const queued = again.schema.evaluate(5);
      controller.abort();
      assert.equal((await running).detail.reason, "cancelled");
      assert.equal((await queued).detail.reason, "evaluator-failure");
    } finally {
      again.schema.dispose();
    }
    const healthy = workerEvaluator(
      new URL("../examples/true-only.mjs", import.meta.url),
      { timeoutMs: 5000 },
    );
    const retry = await resources.prepare("urn:app:schema", healthy);
    try {
      assert.equal((await retry.schema.evaluate(null)).status, "satisfies");
    } finally {
      retry.schema.dispose();
    }
  } finally {
    resources.dispose();
  }
});
