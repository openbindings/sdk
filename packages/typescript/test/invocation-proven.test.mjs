// The SDK document adapter against the real core, through the built entries.
// The fault-injection test also targets the exact storage handle directly.
//
// Needs dist (npm run build:wasm && npm run build). The in-memory frame exchange below
// is a synthetic test carrier; the package ships none.
import test from "node:test";
import assert from "node:assert/strict";
import * as sdk from "../dist/index.js";
import { jsonRaw } from "../dist/json.js";
import { liveStorageOwners } from "../dist/testing.js";

await sdk.initialize();
const {
  COMPLETE,
  DefaultOperationInvoker,
  InvocationError,
  Json,
  RemoteOperationInvoker,
  interfaceView,
  serveOperationInvoker,
} = await import("../dist/invocation.js");

const KIND = "example.proven@1";
// Exact tokens a parse-and-stringify would change; the escaped pair stays escaped.
const Z_DATA = String.raw`{ "n" : 9007199254740993, "f": 1.00, "z": -0, "e": 1.0e+2, "s": "😀😀" }`;
// Odd outer whitespace, CRLF, non-BMP keys and aliases, prototype names, absent versus null data.
const MAIN = `\t{\r\n  "openbindings": "0.2.0",\r\n  "operations": {
    "lookup": { "aliases": ["find", "🔎", "__proto__"], "input": true, "output": true },
    "constructor": { "aliases": ["toString"] },
    "𐐀": {}
  },
  "sources": {
    "s": { "kind": "${KIND}", "data": 9007199254740993.00 },
    "bare": { "kind": "${KIND}" },
    "other": { "kind": "other.kind@1", "data": null }
  },
  "bindings": {
    "z": { "operation": "lookup", "source": "s", "data": ${Z_DATA} },
    "a": { "operation": "lookup", "source": "bare", "data": null },
    "😀": { "operation": "lookup", "source": "s" },
    "｡": { "operation": "lookup", "source": "other", "data": [-0.0, 1E-7] },
    "c": { "operation": "constructor", "source": "s", "data": "toString" }
  }
}\n  `;
// UTF-8 byte order: U+FF61 (EF BD A1) precedes U+1F600 (F0 ...); UTF-16 order is the reverse.
const LOOKUP_RUST = ["a", "z", "｡", "😀"];
const LOOKUP_UTF16 = ["a", "z", "😀", "｡"];
// Entries reached only through local references: the text alone reproduces them.
const LOCAL = `{"openbindings":"0.2.0","operations":{"go":{"$ref":"#/x-op"}},"x-op":{"aliases":["start"]},"sources":{"s":{"kind":"${KIND}"}},"bindings":{"b":{"$ref":"#/x-b"}},"x-b":{"operation":"go","source":"s","data":1.0e+2}}`;
// Entries reached only through registered resources: the text alone does not.
const EXTERNAL =
  '{"openbindings":"0.2.0","operations":{"run":{"$ref":"urn:proven:op"}},"sources":{"s":{"$ref":"urn:proven:src"}},"bindings":{"b":{"operation":"run","source":"s","data":{"mode":1.50}}}}';
const RESOURCES = [
  { uri: "urn:proven:op", document: '{"aliases":["go"],"input":true}' },
  {
    uri: "urn:proven:src",
    document: `{"kind":"${KIND}","data":9007199254740993.00}`,
  },
];
const JSON_WS = /^[ \t\n\r]+|[ \t\n\r]+$/g;
// Invocation values nest at most this many containers, as the core's default JsonLimits.maxDepth.
const MAX_DEPTH = 10_000;

function pinned(text, options) {
  const result = sdk.validateDocument(text, options);
  assert.equal(
    result.status,
    "conformant",
    JSON.stringify(result.report ?? result.refusal),
  );
  return result.document;
}

/** A draft proof; the assessment is released here. */
function drafted(text, resources = []) {
  const result = sdk.assessDocument(text, { resources });
  assert.equal(result.status, "assessed");
  try {
    const proof = result.assessment.conformant();
    assert.ok(proof, JSON.stringify(result.assessment.report));
    return proof;
  } finally {
    result.assessment.dispose();
  }
}

/** Adapt and release: the view must outlive its proof. */
function viewOf(proof) {
  try {
    return interfaceView(proof);
  } finally {
    proof.dispose();
  }
}

const textOf = (json) => json?.text;
const utf8Order = (a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b));

/** Echoes the selected binding's data, then its source's data, then completes. */
class EchoData {
  calls = 0;
  constructor(kind) {
    this.kind = kind;
  }
  canActOn(kind) {
    return this.kind === undefined || kind === this.kind;
  }
  async handlePreflight() {
    return { kind: "answer", challenge: null };
  }
  async handleInvoke(request, io) {
    this.calls++;
    const record = request.interface.binding(request.binding);
    for (const value of [record.data, record.sourceData])
      if (value !== undefined) await io.send(value);
    return COMPLETE;
  }
}

/** Runs one attempt to its terminal, so nothing is left for cleanup. */
async function run(invoker, view, address) {
  const admission = invoker.invoke({
    interface: view,
    address,
    context: undefined,
  });
  assert.equal(admission.status, "admitted");
  const call = admission.value;
  call.input.close();
  const frames = [];
  for (
    let frame = await call.output.next();
    frame !== undefined;
    frame = await call.output.next()
  )
    frames.push(frame);
  return {
    binding: frames[0]?.binding,
    outputs: frames
      .filter((f) => f.event.kind === "output")
      .map((f) => f.event.value.text),
    terminal: frames.at(-1)?.event,
  };
}

/** One direction of the synthetic exchange: an unbounded queue that ends once closed and drained. */
function queue() {
  const items = [];
  const waiters = [];
  let closed = false;
  return {
    push(item) {
      if (closed) return false;
      const waiter = waiters.shift();
      if (waiter) waiter(item);
      else items.push(item);
      return true;
    },
    close() {
      closed = true;
      for (const waiter of waiters.splice(0)) waiter(undefined);
    },
    next() {
      if (items.length > 0) return Promise.resolve(items.shift());
      if (closed) return Promise.resolve(undefined);
      return new Promise((resolve) => waiters.push(resolve));
    },
  };
}

/** A synthetic in-memory frame exchange: each connection serves one FrameServerEnd. */
function exchange(serve) {
  const stats = { connections: 0 };
  const connect = () => {
    stats.connections++;
    const inbound = queue();
    const outbound = queue();
    const lost = new AbortController();
    const release = () => {
      lost.abort();
      inbound.close();
      outbound.close();
    };
    void serve({
      read: () => inbound.next(),
      write: async (frame) => (outbound.push(frame) ? "accepted" : "closed"),
      end: () => outbound.close(),
      signal: lost.signal,
    });
    return {
      write: async (frame) => (inbound.push(frame) ? "accepted" : "closed"),
      end: () => inbound.close(),
      read: () => outbound.next(),
      abort: release,
    };
  };
  return { connect, stats };
}

/** A remote host whose document admission is the adapter over its own SDK assessment. */
function remoteHost(kind, assess) {
  const received = [];
  const admit = (text) => {
    received.push(text);
    const proof = assess(text);
    // A BoundaryFailure refuses the peer's document.
    if (proof === undefined)
      return Object.freeze({ kind: "invalid-request", pointer: "/interface" });
    return viewOf(proof);
  };
  const { connect, stats } = exchange((end) =>
    serveOperationInvoker(new DefaultOperationInvoker(kind), end, { admit }),
  );
  return { remote: new RemoteOperationInvoker({ connect }), received, stats };
}

const hostPinned = (text) => {
  const result = sdk.validateDocument(text);
  return result.status === "conformant" ? result.document : undefined;
};
const hostDraft = (resources) => (text) => {
  const result = sdk.assessDocument(text, { resources });
  if (result.status !== "assessed") return undefined;
  try {
    return result.assessment.conformant();
  } finally {
    result.assessment.dispose();
  }
};

// Warm every route once, so fixed arenas exist before any baseline.
function warm() {
  for (const make of [
    () => pinned(MAIN),
    () => pinned(LOCAL),
    () => drafted(EXTERNAL, RESOURCES),
    () => drafted(MAIN),
  ])
    viewOf(make());
}
warm();

test("exact original text, from text and from bytes, independent of the proof's lifetime", () => {
  const baseline = liveStorageOwners();
  const proof = pinned(MAIN);
  const view = interfaceView(proof);
  assert.equal(proof.disposed, false, "the caller keeps ownership");
  assert.deepEqual(new TextEncoder().encode(view.text), proof.toBytes());
  proof.dispose();
  assert.equal(view.text, MAIN);
  assert.equal(viewOf(pinned(new TextEncoder().encode(MAIN))).text, MAIN);
  assert.equal(liveStorageOwners(), baseline);
});

test("full alias namespace agrees with the core, including non-BMP and prototype names", () => {
  const proof = pinned(MAIN);
  try {
    const view = interfaceView(proof);
    let names = 0;
    for (const operation of proof.operations()) {
      for (const name of [operation.key, ...(operation.aliases ?? [])]) {
        assert.equal(
          view.operationIdentifiedBy(name),
          proof.operationIdentifiedBy(name).key,
          name,
        );
        names++;
      }
    }
    assert.equal(names, 7);
    assert.equal(view.operationIdentifiedBy("🔎"), "lookup");
    assert.equal(view.operationIdentifiedBy("__proto__"), "lookup");
    assert.equal(view.operationIdentifiedBy("toString"), "constructor");
    assert.equal(view.operationIdentifiedBy("𐐀"), "𐐀");
    for (const miss of [
      "missing",
      "",
      "Find",
      "🔍",
      "valueOf",
      "hasOwnProperty",
      "\ud83d",
    ]) {
      assert.equal(view.operationIdentifiedBy(miss), undefined, miss);
      if (miss !== "\ud83d")
        assert.equal(proof.operationIdentifiedBy(miss), undefined, miss);
    }
  } finally {
    proof.dispose();
  }
});

test("binding records hold the proof's exact binding and source data, absent distinct from null", () => {
  const proof = pinned(MAIN);
  try {
    const view = interfaceView(proof);
    for (const binding of proof.bindings()) {
      const record = view.binding(binding.key);
      assert.deepEqual(
        {
          key: record.key,
          operation: record.operation,
          source: record.source,
          kind: record.kind,
        },
        {
          key: binding.key,
          operation: binding.operationKey,
          source: binding.sourceKey,
          kind: proof.source(binding.sourceKey).kind,
        },
      );
      for (const [json, owner] of [
        [record.data, proof.bindingData(binding.key)],
        [record.sourceData, proof.sourceData(binding.sourceKey)],
      ]) {
        try {
          assert.equal(textOf(json), owner?.text);
          if (json !== undefined) assert.ok(Json.is(json));
        } finally {
          owner?.dispose();
        }
      }
    }
    const data = Object.fromEntries(
      LOOKUP_RUST.concat("c").map((key) => [
        key,
        textOf(view.binding(key).data),
      ]),
    );
    assert.deepEqual(data, {
      a: "null",
      z: Z_DATA,
      "｡": "[-0.0, 1E-7]",
      "😀": undefined,
      c: '"toString"',
    });
    assert.equal(textOf(view.binding("z").sourceData), "9007199254740993.00");
    assert.equal(view.binding("a").sourceData, undefined);
    assert.equal(textOf(view.binding("｡").sourceData), "null");
    assert.equal(
      view.binding("z").sourceData,
      view.binding("😀").sourceData,
      "one exact value per source",
    );
    for (const miss of ["missing", "lookup", "find", "__proto__", "toString"])
      assert.equal(view.binding(miss), undefined, miss);
    // An ordinary parse and stringify of the same text re-serializes data and loses the integer.
    const ordinary = JSON.stringify(JSON.parse(MAIN).bindings.z.data);
    assert.notEqual(ordinary, Z_DATA);
    assert.ok(ordinary.includes("9007199254740992"));
  } finally {
    proof.dispose();
  }
});

test("candidate order is the core's UTF-8 order, not UTF-16, and selection reports it", () => {
  const proof = pinned(MAIN);
  let view;
  try {
    view = interfaceView(proof);
    for (const operation of ["lookup", "constructor", "𐐀"]) {
      assert.deepEqual(
        view.operationBindings(operation).map((r) => r.key),
        proof.operationBindings(operation).map((b) => b.key),
      );
    }
  } finally {
    proof.dispose();
  }
  const keys = view.operationBindings("lookup").map((r) => r.key);
  assert.deepEqual(keys, LOOKUP_RUST);
  assert.deepEqual([...keys].sort(utf8Order), LOOKUP_RUST);
  assert.deepEqual([...keys].sort(), LOOKUP_UTF16);
  assert.deepEqual(
    view.operationBindings("constructor").map((r) => r.key),
    ["c"],
  );
  for (const name of ["𐐀", "find", "missing"])
    assert.deepEqual(view.operationBindings(name), []);
  const select = (kind, address) =>
    new DefaultOperationInvoker(kind).select({
      interface: view,
      address,
      context: undefined,
    });
  const chosen = select(new EchoData(), { kind: "operation", name: "find" });
  assert.ok(chosen instanceof InvocationError);
  assert.equal(chosen.code, "ERR_BINDING_SELECTION_REQUIRED");
  assert.deepEqual(JSON.parse(chosen.data.text).candidates, LOOKUP_RUST);
  // Routing knowledge filters without reordering: "｡" has another kind.
  const routed = select(new EchoData(KIND), { kind: "operation", name: "🔎" });
  assert.deepEqual(JSON.parse(routed.data.text).candidates, ["a", "z", "😀"]);
});

test("the view, its records and lists are frozen, detached and hold no SDK owner", () => {
  const view = viewOf(pinned(MAIN));
  assert.ok(Object.isFrozen(view));
  assert.deepEqual(Reflect.ownKeys(view).sort(), [
    "binding",
    "operationBindings",
    "operationIdentifiedBy",
    "references",
    "text",
  ]);
  assert.throws(() => {
    view.text = "{}";
  }, TypeError);
  assert.ok(
    Object.isFrozen(view.references) &&
      Object.isFrozen(view.references.resources),
  );
  for (const operation of ["lookup", "constructor", "𐐀"]) {
    const list = view.operationBindings(operation);
    assert.ok(Object.isFrozen(list));
    assert.throws(() => list.push(list[0]), TypeError);
    for (const record of list) {
      assert.ok(Object.isFrozen(record));
      assert.deepEqual(Reflect.ownKeys(record).sort(), [
        "data",
        "key",
        "kind",
        "operation",
        "source",
        "sourceData",
      ]);
      assert.equal(view.binding(record.key), record);
      for (const value of Object.values(record)) {
        assert.ok(
          !(value instanceof sdk.ExactJson) &&
            !(value instanceof sdk.ConformantDocument),
        );
      }
      assert.throws(() => {
        record.kind = "other";
      }, TypeError);
    }
  }
});

test("effective references: local hops stay self-contained, registered ones are listed, never flattened", () => {
  // retainsNativeChains reports retained native reference chains, which the pinned rules keep for local hops.
  const localProof = pinned(LOCAL);
  assert.equal(localProof.retainsNativeChains, true);
  assert.equal(localProof.usesNativeReferences, true);
  for (const [entry, pointer] of [
    [{ kind: "operation", key: "go" }, "/x-op"],
    [{ kind: "binding", key: "b" }, "/x-b"],
  ]) {
    const hop = localProof.chain(entry).site(1);
    assert.deepEqual([hop.uri, hop.location.pointer], [null, pointer]);
  }
  const local = viewOf(localProof);
  assert.equal(local.text, LOCAL);
  assert.deepEqual(local.references, {
    retainsNativeChains: true,
    used: true,
    resources: [],
    selfContained: true,
  });
  assert.equal(local.operationIdentifiedBy("start"), "go");
  assert.deepEqual(
    { ...local.binding("b"), data: textOf(local.binding("b").data) },
    {
      key: "b",
      operation: "go",
      source: "s",
      kind: KIND,
      data: "1.0e+2",
      sourceData: undefined,
    },
  );
  // The text alone has no operation or source member on the binding.
  assert.deepEqual(Object.keys(JSON.parse(LOCAL).bindings.b), ["$ref"]);

  const external = viewOf(drafted(EXTERNAL, RESOURCES));
  assert.equal(external.text, EXTERNAL, "resources are not inlined");
  assert.equal(external.references.retainsNativeChains, true);
  assert.equal(external.references.used, true);
  assert.equal(external.references.selfContained, false);
  assert.deepEqual(
    [...external.references.resources].sort(),
    RESOURCES.map((r) => r.uri).sort(),
  );
  assert.equal(
    external.operationIdentifiedBy("go"),
    "run",
    "alias from a resource",
  );
  assert.equal(external.binding("b").kind, KIND, "kind from a resource");
  assert.equal(textOf(external.binding("b").data), '{"mode":1.50}');
  assert.equal(textOf(external.binding("b").sourceData), "9007199254740993.00");
  assert.ok(!EXTERNAL.includes("9007199254740993"));
  // The pinned rules, holding no registrations, cannot establish it from the text.
  assert.equal(sdk.validateDocument(EXTERNAL).status, "report");

  assert.deepEqual(viewOf(pinned(MAIN)).references, {
    retainsNativeChains: false,
    used: false,
    resources: [],
    selfContained: true,
  });
  assert.deepEqual(viewOf(drafted(MAIN)).references, {
    retainsNativeChains: true,
    used: false,
    resources: [],
    selfContained: true,
  });
});

test("deep disposal: every route releases all storage once its roots are gone", () => {
  const baseline = liveStorageOwners();
  const routes = {
    text: () => viewOf(pinned(MAIN)),
    bytes: () => viewOf(pinned(new TextEncoder().encode(MAIN))),
    parsed: () => {
      const document = sdk.Document.parse(MAIN).value;
      const result = document.validate();
      const retained = result.document.retain();
      try {
        return interfaceView(retained);
      } finally {
        result.document.dispose();
        retained.dispose();
        document.dispose();
      }
    },
    local: () => viewOf(pinned(LOCAL)),
    external: () => viewOf(drafted(EXTERNAL, RESOURCES)),
    reassessed: () => {
      const document = sdk.Document.parse(EXTERNAL).value;
      const result = document.assess({ resources: RESOURCES });
      const proof = result.assessment.conformant();
      try {
        return interfaceView(proof);
      } finally {
        proof.dispose();
        result.assessment.dispose();
        document.dispose();
      }
    },
  };
  const views = Object.fromEntries(
    Object.entries(routes).map(([name, make]) => [name, make()]),
  );
  assert.equal(liveStorageOwners(), baseline);
  for (const name of ["text", "bytes", "parsed"]) {
    assert.equal(views[name].text, MAIN);
    assert.equal(textOf(views[name].binding("z").data), Z_DATA);
    assert.deepEqual(
      views[name].operationBindings("lookup").map((r) => r.key),
      LOOKUP_RUST,
    );
  }
  for (const name of ["external", "reassessed"])
    assert.equal(
      textOf(views[name].binding("b").sourceData),
      "9007199254740993.00",
    );
});

test("data at the invocation depth bound is wrapped exactly; deeper data is refused with every owner released", () => {
  // Root object, bindings and the binding itself put the data three containers down.
  const limits = { maxDepth: MAX_DEPTH + 3 + 1 };
  const nested = (depth) => "[".repeat(depth) + "]".repeat(depth);
  const documentWith = (data) =>
    `{"openbindings":"0.2.0","operations":{"op":{}},"sources":{"s":{"kind":"${KIND}"}},"bindings":{"b":{"operation":"op","source":"s","data":${data}}}}`;
  const baseline = liveStorageOwners();
  const atBound = viewOf(pinned(documentWith(nested(MAX_DEPTH)), { limits }));
  assert.equal(textOf(atBound.binding("b").data), nested(MAX_DEPTH));
  let attempts = 0;
  const remote = new RemoteOperationInvoker({
    connect() {
      attempts++;
      throw Error("unexpected connection");
    },
    preflight() {
      attempts++;
      throw Error("unexpected preflight");
    },
  });
  for (const method of ["invoke", "preflight"]) {
    const attempt = remote[method]({
      interface: atBound,
      address: { kind: "binding", binding: "b" },
    });
    assert.equal(attempt.status, "refused");
    assert.deepEqual(attempt.failure, {
      kind: "frame-resource-limit",
      pointer: "/interface",
    });
  }
  assert.equal(attempts, 0);
  const deeper = pinned(documentWith(nested(MAX_DEPTH + 1)), { limits });
  try {
    assert.throws(
      () => interfaceView(deeper),
      (error) => error instanceof RangeError && error.code === "depth-limit",
    );
    assert.equal(deeper.disposed, false, "the caller keeps ownership");
  } finally {
    deeper.dispose();
  }
  assert.equal(liveStorageOwners(), baseline);
});

test("failures release every acquired owner and leave the caller's proof alive", () => {
  const baseline = liveStorageOwners();
  const points = [
    "toBytes",
    "operations",
    "sources",
    "bindings",
    "bindingData",
    "sourceData",
    "operationBindings",
    "retainsNativeChains",
    "usesNativeReferences",
    "examples",
    "dependencies",
    "chain",
    "text",
  ];
  const fired = new Set();
  for (const make of [
    () => pinned(MAIN),
    () => pinned(LOCAL),
    () => drafted(EXTERNAL, RESOURCES),
  ]) {
    for (const point of points) {
      const proof = make();
      const acquired = [];
      let thrown = false;
      const boom = () => {
        thrown = true;
        return Object.assign(new Error("injected"), { code: "injected" });
      };
      const proxy = new Proxy(proof, {
        get(target, name) {
          const value = Reflect.get(target, name, target);
          if (typeof value !== "function") {
            if (name === point) throw boom();
            return value;
          }
          return (...args) => {
            if (name === point) throw boom();
            const result = value.apply(target, args);
            if (!(result instanceof sdk.ExactJson)) return result;
            acquired.push(result);
            // The adapter checks depth and reads text from the same
            // registered handle. Inject the failure at that boundary.
            if (point === "text")
              jsonRaw(result).text = () => {
                throw boom();
              };
            return result;
          };
        },
      });
      try {
        let view;
        try {
          view = interfaceView(proxy);
        } catch (error) {
          assert.ok(thrown, String(error));
          assert.equal(error.code, "injected");
        }
        if (thrown) fired.add(point);
        else assert.equal(typeof view.text, "string", point);
        assert.ok(
          acquired.every((owner) => owner.disposed),
          `${point} leaked an owner`,
        );
        assert.equal(
          proof.disposed,
          false,
          "the adapter never disposes the caller's proof",
        );
      } finally {
        proof.dispose();
      }
    }
  }
  assert.deepEqual(
    [...fired].sort(),
    [...points].sort(),
    "every injection point was reached",
  );
  assert.equal(liveStorageOwners(), baseline);
});

test("only a live conformant proof is accepted", () => {
  const baseline = liveStorageOwners();
  const released = pinned(MAIN);
  released.dispose();
  assert.throws(
    () => interfaceView(released),
    (error) =>
      error instanceof sdk.SdkError && error.code === "disposed-handle",
  );
  const view = viewOf(pinned(MAIN));
  const document = sdk.Document.parse(MAIN).value;
  const assessment = sdk.assessDocument(MAIN).assessment;
  const value = sdk.parseJson(MAIN).value;
  try {
    for (const candidate of [
      undefined,
      null,
      {},
      "{}",
      view,
      document,
      assessment,
      value,
    ]) {
      assert.throws(
        () => interfaceView(candidate),
        (error) =>
          error instanceof TypeError && error.code === "document-conformance",
      );
    }
  } finally {
    value.dispose();
    assessment.dispose();
    document.dispose();
  }
  assert.equal(liveStorageOwners(), baseline);
});

test("invalid documents yield no proof, so no view", () => {
  const base = (members) =>
    `{"openbindings":"0.2.0","operations":{"op":{}},"sources":{"s":{"kind":"${KIND}"}}${members}}`;
  for (const [name, text] of [
    ["missing operations", '{"openbindings":"0.2.0"}'],
    [
      "unpaired surrogate",
      '{"openbindings":"0.2.0","operations":{},"x":"\\ud800"}',
    ],
    [
      "shared alias",
      '{"openbindings":"0.2.0","operations":{"a":{"aliases":["x"]},"b":{"aliases":["x"]}}}',
    ],
    [
      "undeclared operation",
      base(',"bindings":{"b":{"operation":"nope","source":"s"}}'),
    ],
    [
      "undeclared source",
      base(',"bindings":{"b":{"operation":"op","source":"nope"}}'),
    ],
    [
      "duplicate member",
      base(
        ',"bindings":{"b":{"operation":"op","source":"s","data":1,"data":2}}',
      ),
    ],
    ["malformed", "{"],
  ]) {
    const result = sdk.validateDocument(text);
    assert.equal(result.status, "report", name);
    assert.notEqual(result.report.conclusion, "conformant", name);
    assert.equal("document" in result, false, name);
  }
  assert.equal(
    sdk.validateDocument('{"openbindings":"0.3.0","operations":{}}').status,
    "version-refused",
  );
  const missing = sdk.assessDocument(EXTERNAL, {
    resources: [RESOURCES[0], { uri: RESOURCES[1].uri, absent: true }],
  });
  assert.equal(missing.status, "assessed");
  assert.equal(missing.assessment.conformant(), undefined);
  missing.assessment.dispose();
});

test("local invocation selects through the view and relays exact data", async () => {
  const view = viewOf(pinned(MAIN));
  const kind = new EchoData(KIND);
  const invoker = new DefaultOperationInvoker(kind);
  const chosen = await run(invoker, view, {
    kind: "operation",
    name: "🔎",
    selection: ["😀", "z"],
  });
  assert.equal(chosen.binding, "😀");
  assert.deepEqual(chosen.outputs, ["9007199254740993.00"]);
  assert.deepEqual(chosen.terminal, COMPLETE);
  const explicit = await run(invoker, view, { kind: "binding", binding: "z" });
  assert.equal(explicit.binding, "z");
  assert.deepEqual(explicit.outputs, [Z_DATA, "9007199254740993.00"]);
  const sole = await run(invoker, view, {
    kind: "operation",
    name: "toString",
  });
  assert.equal(sole.binding, "c");
  assert.deepEqual(sole.outputs, ['"toString"', "9007199254740993.00"]);
  const ambiguous = await run(invoker, view, {
    kind: "operation",
    name: "__proto__",
  });
  assert.equal(ambiguous.terminal.error.code, "ERR_BINDING_SELECTION_REQUIRED");
  assert.deepEqual(JSON.parse(ambiguous.terminal.error.data.text).candidates, [
    "a",
    "z",
    "😀",
  ]);
  const unknown = await run(invoker, view, {
    kind: "operation",
    name: "valueOf",
  });
  assert.equal(unknown.terminal.error.code, "ERR_OPERATION_NOT_FOUND");
  assert.equal(kind.calls, 3);
});

test("delegation sends the exact text, and the host's own proof answers", async () => {
  const baseline = liveStorageOwners();
  const view = viewOf(pinned(MAIN));
  const kind = new EchoData(KIND);
  const host = remoteHost(kind, hostPinned);
  const result = await run(host.remote, view, {
    kind: "operation",
    name: "find",
    selection: ["z"],
  });
  assert.equal(result.binding, "z");
  assert.deepEqual(result.outputs, [Z_DATA, "9007199254740993.00"]);
  assert.deepEqual(result.terminal, COMPLETE);
  // A frame member has no outer whitespace: the host receives the text with only that trimmed.
  assert.deepEqual(host.received, [MAIN.replace(JSON_WS, "")]);
  const all = remoteHost(new EchoData(), hostPinned);
  const ambiguous = await run(all.remote, view, {
    kind: "operation",
    name: "lookup",
  });
  assert.equal(ambiguous.terminal.error.code, "ERR_BINDING_SELECTION_REQUIRED");
  assert.deepEqual(
    JSON.parse(ambiguous.terminal.error.data.text).candidates,
    LOOKUP_RUST,
  );
  assert.equal(liveStorageOwners(), baseline);
});

test("transfer keeps local chains and refuses external dependencies before either carrier", async () => {
  const baseline = liveStorageOwners();
  const local = remoteHost(new EchoData(KIND), hostPinned);
  const served = await run(local.remote, viewOf(pinned(LOCAL)), {
    kind: "operation",
    name: "start",
  });
  assert.deepEqual(local.received, [LOCAL]);
  assert.equal(served.binding, "b");
  assert.deepEqual(served.terminal, COMPLETE);

  const view = viewOf(drafted(EXTERNAL, RESOURCES));
  assert.equal(view.references.selfContained, false);
  for (const assess of [
    hostPinned,
    hostDraft(RESOURCES),
    hostDraft([
      RESOURCES[0],
      { uri: RESOURCES[1].uri, document: `{"kind":"${KIND}","data":1}` },
    ]),
  ]) {
    const kind = new EchoData(KIND);
    const host = remoteHost(kind, assess);
    for (const method of ["preflight", "invoke"]) {
      const answer = host.remote[method]({
        interface: view,
        address: { kind: "operation", name: "go" },
        context: undefined,
      });
      assert.equal(answer.status, "refused");
      assert.equal(answer.failure.kind, "invalid-request");
    }
    assert.deepEqual(host.received, []);
    assert.equal(host.stats.connections, 0);
    assert.equal(kind.calls, 0);
  }
  assert.equal(liveStorageOwners(), baseline);
});

test("a shadowed JS getter cannot replace proof data after admission", () => {
  const proof = pinned(MAIN);
  try {
    const real = proof.bindingData.bind(proof);
    proof.bindingData = (key) => {
      const owner = real(key);
      if (owner)
        Object.defineProperty(owner, "text", {
          get() {
            throw Error("shadowed");
          },
        });
      return owner;
    };
    const view = interfaceView(proof);
    assert.ok(
      proof
        .bindings()
        .some(({ key }) => view.binding(key)?.data?.text === Z_DATA),
    );
  } finally {
    proof.dispose();
  }
});

test("a raw external opening cannot use the receiver's own registration", async () => {
  const { servePreflight } = await import("../dist/invocation.js");
  let admissions = 0;
  const kind = new EchoData(KIND);
  const invoker = new DefaultOperationInvoker(kind);
  const options = {
    admit(text) {
      admissions++;
      return viewOf(drafted(text, RESOURCES));
    },
  };
  const input = `{"interface":${EXTERNAL},"operation":"go"}`;
  const reply = await servePreflight(invoker, options)(
    input,
    new AbortController().signal,
  );
  assert.equal(reply.kind, "error");
  assert.equal(JSON.parse(reply.text).code, "ERR_FRAME_PROTOCOL");
  const { connect } = exchange((end) =>
    serveOperationInvoker(invoker, end, options),
  );
  const carrier = connect();
  assert.equal(
    await carrier.write(`{"kind":"open","input":${input}}`),
    "accepted",
  );
  carrier.end();
  const terminal = JSON.parse(await carrier.read());
  assert.equal(terminal.kind, "error");
  assert.equal(terminal.error.code, "ERR_FRAME_PROTOCOL");
  assert.equal(admissions, 0);
  assert.equal(kind.calls, 0);
});

test("local shared examples spend their native budget once and exhaustion stays local", async () => {
  const { servePreflight } = await import("../dist/invocation.js");
  const chain = Array.from({ length: 256 }, (_, i) =>
    i === 255 ? { input: 1 } : { $ref: "#/x-e/" + (i + 1) },
  );
  let opened = 0;
  const remote = new RemoteOperationInvoker({
    connect() {
      opened++;
      throw Error("unexpected connection");
    },
    preflight() {
      opened++;
      throw Error("unexpected preflight");
    },
  });
  for (const count of [255, 256]) {
    const operations = Object.fromEntries(
      Array.from({ length: count }, (_, i) => ["op" + i, { $ref: "#/x-op" }]),
    );
    const text = JSON.stringify({
      openbindings: "0.2.0",
      operations,
      "x-op": { input: true, examples: { e: { $ref: "#/x-e/0" } } },
      "x-e": chain,
    });
    const view = viewOf(pinned(text));
    const result = remote.preflight({
      interface: view,
      address: { kind: "operation", name: "op0" },
    });
    assert.equal(result.status, "admitted");
    await result.value;
  }
  assert.equal(opened, 2);
  const examples = Object.fromEntries(
    Array.from({ length: 257 }, (_, i) => ["e" + i, { $ref: "#/x-e/0" }]),
  );
  const text = JSON.stringify({
    openbindings: "0.2.0",
    operations: { go: { input: true, examples } },
    "x-e": chain,
  });
  let admitted = false;
  const answer = await servePreflight(
    new DefaultOperationInvoker(new EchoData(KIND)),
    {
      admit() {
        admitted = true;
        throw Error("unexpected admission");
      },
    },
  )(`{"interface":${text},"operation":"go"}`, new AbortController().signal);
  assert.equal(admitted, false);
  assert.equal(answer.kind, "error");
  assert.equal(JSON.parse(answer.text).code, "ERR_EXECUTION_FAILED");
});
