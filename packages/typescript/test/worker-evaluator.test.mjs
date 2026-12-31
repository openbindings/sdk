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

test("worker facts use exact Rust JSON and reject malformed token text", async () => {
  const facts = [
    { kind: "numeric-bound", bound: "1.00000000000000000001e+999" },
    { kind: "enum", choices: ["9007199254740993", '"\\ud800"'] },
    { kind: "enum", choices: ['"\ud800"'] },
    {
      kind: "type",
      expected: [
        "array",
        "boolean",
        "integer",
        "null",
        "number",
        "object",
        "string",
      ],
    },
    { kind: "required", member: "" },
    { kind: "size-bound", bound: "3" },
    { kind: "matched", alternatives: [0, 2, 3] },
    { kind: "alternatives", problems: [[], []] },
    { kind: "matched", alternatives: [1, 1] },
    { kind: "matched", alternatives: [2, 0] },
    { kind: "matched", alternatives: [-1] },
    { kind: "matched", alternatives: [Number.MAX_SAFE_INTEGER + 1] },
    { kind: "alternatives", problems: [[null]] },
    { kind: "type", expected: ["String"] },
    { kind: "type", choices: ["number"] },
    { kind: "required", member: "", extra: 1 },
    { kind: "unknown", member: "" },
    { kind: "numeric-bound", bound: "1e+" },
    { kind: "size-bound", bound: " 1" },
    { kind: "enum", choices: ["1!"] },
  ];
  const evaluator = workerEvaluator(
    moduleURL(
      "export function prepare(root){return {evaluate(i){return {status:'fails',message:'failed',problemsComplete:true,problems:[{instance:'',schema:root.origin,code:'example',message:'different',details:" +
        JSON.stringify(facts) +
        "[i]}]}}}}",
    ),
    { timeoutMs: 5000 },
  );
  const resources = resource("true");
  const ready = await resources.prepare("urn:app:schema", evaluator);
  try {
    assert.equal(ready.status, "ready");
    for (const [index, fact] of facts.entries()) {
      const result = await ready.schema.explain(index);
      if (index < 8) assert.deepEqual(result.problems[0].details, fact);
      else assert.equal(result.detail.reason, "evaluator-failure");
    }
    const cancelled = await ready.schema.evaluateJson('{"x":1,"x":2}', {
      signal: AbortSignal.abort(),
    });
    assert.equal(cancelled.detail.reason, "cancelled");
  } finally {
    ready.schema?.dispose();
    resources.dispose();
  }
});

test("a core host leaves the worker application free to initialize its own full SDK", async () => {
  const entry = JSON.stringify(
    new URL("../dist/index.js", import.meta.url).href,
  );
  const full = JSON.stringify(
    new URL("../dist/json-schema-evaluator.js", import.meta.url).href,
  );
  const evaluator = workerEvaluator(
    moduleURL(
      "import {initialize} from " +
        entry +
        ";import {evaluatorLimits} from " +
        full +
        ";" +
        "export async function prepare(){await initialize();evaluatorLimits();return {evaluate(){return {status:'satisfies'}}}}",
    ),
    { timeoutMs: 5000 },
  );
  const resources = resource("true");
  const ready = await resources.prepare("urn:app:schema", evaluator);
  try {
    assert.equal(ready.status, "ready");
    assert.equal((await ready.schema.evaluate(1)).status, "satisfies");
  } finally {
    ready.schema?.dispose();
    resources.dispose();
  }
});

test("detached worker checks use the vocabulary of each Rust asset", async () => {
  const { readFile } = await import("node:fs/promises");
  const { prepareChecks, valueOutcome, preparationFailure } = await import(
    "../dist/evaluator-answer.js"
  );
  const item = {
    instance: "",
    schema: { retrievalUri: null, pointer: "/\ud800" },
    code: "c",
    message: "why",
  };
  for (const folder of ["core/", ""]) {
    const bytes = await readFile(
      new URL(
        "../dist/wasm/" + folder + "openbindings_wasm_bg.wasm",
        import.meta.url,
      ),
    );
    await prepareChecks(await WebAssembly.compile(bytes));
    const resolution = (cause) =>
      preparationFailure(
        structuredClone({
          kind: "resolution",
          origin: null,
          details: { cause },
        }),
      );
    for (const details of [
      "malformed-reference",
      "missing-target",
      "non-schema-target",
      "missing-anchor",
      "ambiguous-anchor",
      "invalid-identifier",
    ]) {
      assert.ok(resolution({ kind: "undefined", details }));
    }
    assert.ok(!resolution({ kind: "undefined", details: "other" }));
    assert.ok(
      !resolution({
        kind: "resource-unavailable",
        details: { uri: "x", extra: 0 },
      }),
    );
    assert.ok(
      resolution({ kind: "resource-unavailable", details: { uri: "x" } }),
    );
    assert.ok(
      !resolution({ kind: "resource-unavailable", details: { uri: 42 } }),
    );
    assert.ok(resolution({ kind: "cancelled" }));
    assert.ok(!resolution({ kind: "cancelled", details: null }));
    assert.ok(
      !resolution({
        kind: "resolution",
        details: { cause: { kind: "cancelled" } },
      }),
    );
    const refuse = (reason) =>
      valueOutcome(
        {
          status: "no-verdict",
          detail: { reason, code: "c", message: "why", location: null },
        },
        "explain",
      );
    for (const reason of [
      "unsupported-capability",
      "conservative-preparation",
      "resource-unavailable",
      "limit-exceeded",
      "cancelled",
      "evaluator-failure",
    ])
      assert.ok(refuse(reason));
    assert.ok(!refuse("unrecognized"));
    for (const [detail, problems, problemsComplete, allowed] of [
      ["outcome", [], false, true],
      ["outcome", [], true, false],
      ["outcome", [item], false, false],
      ["outcome", [item], true, false],
      ["explain", [], false, true],
      ["explain", [], true, false],
      ["explain", [item], false, true],
      ["explain", [item], true, true],
    ]) {
      assert.equal(
        valueOutcome(
          structuredClone({
            status: "fails",
            problems,
            problemsComplete,
            message: "why",
          }),
          detail,
        ),
        allowed,
      );
    }
  }
});

test("detached diagnostics keep exact pointers and use Rust label and index checks", async () => {
  const { prepareChecks, valueOutcome } = await import(
    "../dist/evaluator-answer.js"
  );
  const { readFileSync } = await import("node:fs");
  for (const asset of ["core/", ""]) {
    const wasm = new URL(
      `../dist/wasm/${asset}openbindings_wasm_bg.wasm`,
      import.meta.url,
    );
    await prepareChecks(new WebAssembly.Module(readFileSync(wasm)));
    const problem = {
      instance: "/~01/\ud800",
      schema: { retrievalUri: null, pointer: "/~1" },
      code: "\ufeff",
      message: "why",
      details: { kind: "matched", alternatives: [0, Number.MAX_SAFE_INTEGER] },
    };
    const accepted = (change) => {
      const copy = structuredClone({ ...problem, ...change });
      const ok = valueOutcome(
        {
          status: "fails",
          message: "why",
          problems: [copy],
          problemsComplete: true,
        },
        "explain",
      );
      assert.equal(copy.instance, change.instance ?? problem.instance);
      return ok;
    };
    assert.equal(accepted({}), true);
    assert.equal(accepted({ code: "\u0085" }), false);
    assert.equal(accepted({ message: "\udfff" }), true);
    for (const instance of ["/~", "/~2", "a", "/\ud800~3"]) {
      assert.equal(accepted({ instance }), false);
    }
    for (const alternatives of [[-1], [1, 1], [2, 1], [0.5], [2 ** 53]]) {
      assert.equal(
        accepted({ details: { kind: "matched", alternatives } }),
        false,
      );
    }
  }
});

test("an earlier stopped abort still cancels a pending evaluation", async () => {
  const resources = resource("true");
  try {
    const evaluator = workerEvaluator(
      moduleURL("export function prepare(){return {evaluate(){for(;;){}}}}"),
      { timeoutMs: 1000 },
    );
    const ready = await resources.prepare("urn:app:schema", evaluator);
    try {
      const controller = new AbortController();
      controller.signal.addEventListener("abort", (event) =>
        event.stopImmediatePropagation(),
      );
      const running = ready.schema.evaluate(0, { signal: controller.signal });
      controller.abort();
      assert.equal((await running).detail.reason, "cancelled");
    } finally {
      ready.schema.dispose();
    }
  } finally {
    resources.dispose();
  }
});
