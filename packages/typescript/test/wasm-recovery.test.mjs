import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

// Save both layers of GC deliveries without depending on a host's scheduling.
const deliveries = [];
const Registry = globalThis.FinalizationRegistry;
globalThis.FinalizationRegistry = class {
  constructor(callback) {
    this.callback = callback;
  }
  register(_owner, held) {
    deliveries.push({ callback: this.callback, held });
  }
  unregister() {
    return true;
  }
};
const { defaultEvaluator } = await import("../dist/json-schema-evaluator.js");
const sdk = await import("../dist/index.js");
const http = await import("../dist/http-discovery.js");
const bridge = await import("../dist/wasm/openbindings_wasm.js");
const { handle } = await import("../dist/ownership.js");
const { liveStorageOwners } = await import("../dist/testing.js");
globalThis.FinalizationRegistry = Registry;
const module = await WebAssembly.compile(
  await readFile(
    new URL("../dist/wasm/openbindings_wasm_bg.wasm", import.meta.url),
  ),
);
const initialized = sdk.initialize(module);
await initialized;
const isTrap = (error) =>
  error instanceof sdk.SdkError && error.code === "wasm-trap";
const isRetired = (error) =>
  error instanceof sdk.SdkError &&
  error.code === "disposed-handle" &&
  /replaced WebAssembly instance/.test(error.message);

function induceTrap(t) {
  const hook = t.mock.method(bridge.WasmDocument, "create", () => {
    throw new WebAssembly.RuntimeError("fixture");
  });
  try {
    assert.throws(() => sdk.Document.create(), isTrap);
  } finally {
    hook.mock.restore();
  }
}

function acquire(word) {
  const document = sdk.Document.parse(
    JSON.stringify({
      openbindings: "0.2.0",
      operations: { [word]: { input: { const: word } } },
    }),
  ).value;
  const { document: proof, report } = document.validate();
  const operation = proof.operation(word);
  const schema = proof.inputSchema(word);
  const prepared = schema.prepare(defaultEvaluator).schema;
  const exact = sdk.parseJson(JSON.stringify({ [word]: [word] })).value;
  const cursor = exact.members();
  const member = cursor.next().value;
  const array = member.value();
  const elements = array.elements();
  const item = elements.next().value;
  const resource = schema.json();
  const resources = new sdk.ExternalSchemas([["urn:recovery", resource]]);
  const publication = new http.Publication(proof);
  const owners = [
    document,
    proof,
    schema,
    prepared,
    exact,
    cursor,
    member,
    array,
    elements,
    item,
    resource,
    resources,
    publication,
  ];
  return {
    document,
    proof,
    report,
    operation,
    schema,
    prepared,
    exact,
    cursor,
    member,
    elements,
    item,
    resources,
    publication,
    owners,
  };
}

test("retired owners, borrowed operands and both finalizer layers cannot enter replacement exports", async (t) => {
  const sentinel = sdk.Document.create();
  const address = handle(sentinel).__wbg_ptr;
  const old = acquire("old");
  const bytes = old.document.toBytes();
  const batch = deliveries.slice();
  assert.ok(batch.some(({ held }) => typeof held === "number"));
  assert.ok(batch.some(({ held }) => held instanceof bridge.WasmJson));
  induceTrap(t);
  assert.throws(() => old.prepared.evaluate("old"), isTrap);

  // Block and count any fresh Wasm entry, including free(ptr, 1). Finalizers
  // swallow exceptions, so checking only their return value would miss entry.
  const instantiate = WebAssembly.instantiate;
  let forbid = false,
    attempted = 0;
  t.mock.method(WebAssembly, "instantiate", async (...args) => {
    const instance = await instantiate(...args);
    if (args[0] !== module) return instance;
    const exports = Object.fromEntries(
      Object.entries(instance.exports).map(([name, value]) => [
        name,
        typeof value !== "function"
          ? value
          : (...params) => {
              if (forbid) {
                attempted++;
                throw Error("entered replacement Wasm");
              }
              return value(...params);
            },
      ]),
    );
    Object.defineProperty(instance, "exports", { value: exports });
    return instance;
  });
  await sdk.initialize();
  assert.equal(liveStorageOwners(), 0);
  const freshSentinel = sdk.Document.create();
  assert.equal(handle(freshSentinel).__wbg_ptr, address);
  const fresh = acquire("new");
  const request = new Request(
    "https://fixture.invalid/.well-known/openbindings",
  );
  const options = {
    get limits() {
      assert.fail("read options on a retired receiver");
    },
  };
  forbid = true;
  for (const call of [
    () => sentinel.retain(),
    () => old.document.validate(options),
    () => old.document.references(options),
    () => old.document.set(null, old.exact),
    () => old.proof.intoDocument(),
    () => old.proof.operation(null),
    () => old.schema.prepare(defaultEvaluator, options),
    () => old.prepared.evaluateJson("7"),
    () => old.prepared.explain(fresh.exact),
    () => old.exact.get(null),
    () => old.cursor.next(),
    () => old.member.name(),
    () => old.elements.next(),
    () => old.item.text,
    () => old.resources.with("urn:other", fresh.exact, options),
    () => old.resources.prepare("urn:recovery", defaultEvaluator),
    () => old.publication.respond(request),
    () => new http.Publication(old.proof),
    () => new sdk.ExternalSchemas([["urn:recovery", old.exact]]),
    () => sdk.ExactJson.from({ nested: old.item }),
    () => fresh.prepared.evaluate(old.exact),
    () => fresh.exact.equals(old.exact),
    () => fresh.document.set("/x", old.item),
    () => fresh.schema.prepare(defaultEvaluator, { resources: old.resources }),
  ])
    assert.throws(call, isRetired);
  for (const owner of [sentinel, ...old.owners]) {
    assert.equal(owner.disposed, true);
    owner.dispose();
    owner[Symbol.dispose]();
  }
  old.cursor.return();
  old.elements.return();
  for (const { callback, held } of batch) callback(held);
  assert.equal(attempted, 0);
  forbid = false;
  t.diagnostic(
    JSON.stringify({
      reusedAddress: address,
      oldBindgenDeliveries: batch.filter(({ held }) => typeof held === "number")
        .length,
      oldFacadeDeliveries: batch.filter(({ held }) => typeof held === "object")
        .length,
      replacementExportsEntered: attempted,
    }),
  );
  assert.equal(old.operation.key, "old");
  assert.equal(old.report.conclusion, "conformant");
  const validation = sdk.validateDocument(bytes);
  assert.equal(validation.status, "conformant");
  validation.document.dispose();
  assert.equal(fresh.proof.operation("old"), undefined);
  assert.equal(fresh.prepared.evaluate("old").status, "fails");
  assert.equal(fresh.prepared.evaluate("new").status, "satisfies");
  const supplied = fresh.resources.prepare(
    "urn:recovery",
    defaultEvaluator,
  ).schema;
  assert.equal(supplied.evaluate("new").status, "satisfies");
  const checked = freshSentinel.validate();
  assert.equal(checked.report.conclusion, "conformant");
  checked.document.dispose();
  for (const owner of [supplied, freshSentinel, ...fresh.owners])
    owner.dispose();
});

test("concurrent recovery shares one attempt, keeps the trap guard through failure and reuses the compiled module", async (t) => {
  const healthy = sdk.initialize();
  await healthy;
  const old = sdk.Document.create();
  induceTrap(t);
  await healthy; // A promise cached by the caller describes its original start.
  assert.throws(() => sdk.Document.create(), isTrap);
  const instantiate = WebAssembly.instantiate;
  const entered = Promise.withResolvers();
  const gate = Promise.withResolvers();
  let attempts = 0;
  t.mock.method(WebAssembly, "instantiate", async (input, imports) => {
    attempts++;
    assert.equal(input, module);
    if (attempts === 1) {
      entered.resolve();
      await gate.promise;
    }
    return instantiate(input, imports);
  });
  const unexpected = () => assert.fail("reloaded the module");
  t.mock.method(WebAssembly, "compile", unexpected);
  t.mock.method(WebAssembly, "compileStreaming", unexpected);
  t.mock.method(globalThis, "fetch", unexpected);
  const first = sdk.initialize("https://fixture.invalid/unneeded");
  assert.notEqual(first, healthy);
  await entered.promise;
  assert.equal(sdk.initialize(), first);
  assert.throws(() => old.toBytes(), isTrap);
  assert.throws(() => sdk.Document.create(), isTrap);
  gate.reject(new WebAssembly.RuntimeError("replacement failed"));
  await assert.rejects(first, isTrap);
  assert.throws(() => sdk.Document.create(), isTrap);
  const second = sdk.initialize();
  const together = Array.from({ length: 16 }, () => sdk.initialize(module));
  assert.ok(together.every((promise) => promise === second));
  await Promise.all(together);
  assert.equal(attempts, 2);
  assert.equal(sdk.initialize(), second);
  assert.throws(() => old.toBytes(), isRetired);
  old.dispose();
  sdk.Document.create().dispose();
});

test("a pending discovery assesses its detached bytes on the recovered instance", async (t) => {
  const headers = Promise.withResolvers();
  const pending = http.discover("https://fixture.invalid", {
    fetch: () => headers.promise,
  });
  induceTrap(t);
  await sdk.initialize();
  headers.resolve(new Response('{"openbindings":"0.2.0","operations":{}}'));
  const result = await pending;
  assert.equal(result.status, "found");
  assert.equal(result.document.openbindings, "0.2.0");
  result.document.dispose();
});

test("entropy refusal and a trap in bindgen start leave recovery retryable", async (t) => {
  const old = sdk.Document.create();
  induceTrap(t);
  const entropy = t.mock.method(crypto, "getRandomValues", () => {
    throw Error("outside request");
  });
  await assert.rejects(sdk.initialize(), { code: "host-entropy-unavailable" });
  assert.throws(() => old.validate(), isTrap);
  entropy.mock.restore();

  const instantiate = WebAssembly.instantiate;
  let starts = 0;
  const hook = t.mock.method(WebAssembly, "instantiate", async (...args) => {
    const instance = await instantiate(...args);
    if (args[0] === module)
      Object.defineProperty(instance, "exports", {
        value: {
          ...instance.exports,
          __wbindgen_start() {
            starts++;
            throw new WebAssembly.RuntimeError("start");
          },
        },
      });
    return instance;
  });
  await assert.rejects(sdk.initialize(), isTrap);
  assert.equal(starts, 1);
  assert.throws(() => sdk.Document.create(), isTrap);
  hook.mock.restore();
  await sdk.initialize();
  assert.throws(() => old.validate(), isRetired);
  old.dispose();
  sdk.Document.create().dispose();
});

test("repeated allocation traps release retired Wasm memories while JS owners are retained", async () => {
  const file = fileURLToPath(
    new URL("./wasm-recovery-cycles.mjs", import.meta.url),
  );
  const { stdout } = await promisify(execFile)(
    process.execPath,
    ["--expose-gc", "--wasm-max-mem-pages=128", file, "24"],
    { timeout: 120_000 },
  );
  // The child asserts that each retired instance, memory and buffer is
  // collected while JS owners from retired instances stay reachable.
  assert.deepEqual(JSON.parse(stdout), { cycles: 24, instantiations: 25 });
});
