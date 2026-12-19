// The README invocation example, run end to end through the package's own entries.
//
// Needs dist (npm run build:wasm && npm run build). The lines between the example
// markers are the README block, byte for byte. Its in-memory carrier is synthetic:
// the package ships none, and no real transport is exercised here.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { liveStorageOwners } from "@openbindings/sdk/testing";

// example:start
import { initialize, validateDocument } from "@openbindings/sdk";
import {
  COMPLETE,
  DefaultOperationInvoker,
  Json,
  RemoteOperationInvoker,
  interfaceView,
  serveOperationInvoker,
} from "@openbindings/sdk/invocation";

const KIND = "example.echo@1";
const DOCUMENT = `{
  "openbindings": "0.2.0",
  "operations": { "echo": { "aliases": ["repeat"] } },
  "sources": {
    "mine": { "kind": "${KIND}", "data": {"scale": 1.0e+2} },
    "theirs": { "kind": "example.other@1" }
  },
  "bindings": {
    "echo.mine": { "operation": "echo", "source": "mine", "data": {"id": 9007199254740993} },
    "echo.theirs": { "operation": "echo", "source": "theirs" }
  }
}`;

/** Prove `text` under admission limits and adapt the proof. The view is detached, so the proof is released at once. */
function viewOf(text) {
  const checked = validateDocument(text, {
    limits: { maxBytes: 1 << 20, maxNodes: 100_000 },
  });
  if (checked.status !== "conformant") return undefined;
  try {
    return interfaceView(checked.document);
  } finally {
    checked.document.dispose();
  }
}

/** Binding invoker for KIND: sends the binding's and its source's exact data, then echoes each input. */
const echo = {
  canActOn: (kind) => kind === KIND,
  handlePreflight: async () => ({ kind: "answer", challenge: null }),
  async handleInvoke(request, io) {
    const record = request.interface.binding(request.binding);
    await io.send(record.data);
    await io.send(record.sourceData);
    for (let value; (value = await io.receive()) !== undefined; )
      await io.send(value);
    return COMPLETE;
  },
};

/** One direction of a synthetic in-memory exchange. A test double, not a transport. */
function pipe() {
  const items = [];
  const waiters = [];
  let closed = false;
  return {
    write: async (item) => {
      if (closed) return "closed";
      const waiter = waiters.shift();
      if (waiter) waiter(item);
      else items.push(item);
      return "accepted";
    },
    read: async () =>
      items.length > 0
        ? items.shift()
        : closed
          ? undefined
          : new Promise((resolve) => waiters.push(resolve)),
    end: () => {
      closed = true;
      for (const waiter of waiters.splice(0)) waiter(undefined);
    },
  };
}

/** Each attempt gets its own serving host over two pipes; a real Connect adapts a WebSocket, stream or port. */
function connectTo(invoker, exchanges) {
  return () => {
    const inbound = pipe();
    const outbound = pipe();
    const lost = new AbortController();
    const end = {
      read: inbound.read,
      write: outbound.write,
      end: outbound.end,
      signal: lost.signal,
    };
    exchanges.push(
      serveOperationInvoker(invoker, end, {
        // The host proves the peer's text itself: the caller's proof never travels.
        admit: (text) =>
          viewOf(text) ?? { kind: "invalid-request", pointer: "/interface" },
      }),
    );
    return {
      write: inbound.write,
      end: inbound.end,
      read: outbound.read,
      abort: () => {
        lost.abort();
        inbound.end();
        outbound.end();
      },
    };
  };
}

/** Run one attempt to its terminal. Reading output drives the provider. */
async function call(invoker, view, address, value) {
  const admission = invoker.invoke({
    interface: view,
    address,
    context: undefined,
  });
  if (admission.status === "refused") throw new Error(admission.failure.kind);
  const { input, output, control } = admission.value;
  try {
    // "accepted" is local acceptance, not delivery. One value fits the default inputCapacity before any read.
    await input.send(value);
    input.close();
    let binding;
    const values = [];
    for (let frame; (frame = await output.next()) !== undefined; ) {
      binding ??= frame.binding;
      if (frame.event.kind === "output") values.push(frame.event.value.text);
    }
    const outcome = control.outcome();
    return {
      binding,
      values,
      status: outcome.kind === "complete" ? "complete" : outcome.error.code,
      evidence: control.diagnostic(),
    };
  } finally {
    output.abandon(); // After the terminal this only releases; before it, it cancels.
  }
}

async function example() {
  await initialize();
  const view = viewOf(DOCUMENT);
  if (view === undefined) throw new Error("not conformant");
  // An alias, routed by kind: "echo.mine" is the only binding `echo` can act on.
  const address = { kind: "operation", name: "repeat" };
  const value = Json.of("[9007199254740993, -0, 1.00]");
  const echoes = new DefaultOperationInvoker(echo);
  const local = await call(echoes, view, address, value);

  // A delegate sends `view.text` only: delegate when the text alone yields the same entries.
  if (!view.references.selfContained) throw new Error("not self-contained");
  const exchanges = [];
  const remote = new RemoteOperationInvoker({
    connect: connectTo(echoes, exchanges),
  });
  const delegated = await call(remote, view, address, value);

  // Explicit cancellation before any read: nothing connects, and the accepted value is undelivered.
  const admission = remote.invoke({
    interface: view,
    address,
    context: undefined,
  });
  if (admission.status === "refused") throw new Error(admission.failure.kind);
  const { input, output, control } = admission.value;
  await input.send(value);
  control.cancel();
  const last = await output.next();
  const cancelled = {
    status: last.event.error.code,
    undelivered: control.undeliveredInputs(),
  };

  await Promise.all(exchanges); // Every serving host has finished its exchange.
  return { local, delegated, cancelled, connections: exchanges.length };
}
// example:end

const VALUES = [
  '{"id": 9007199254740993}',
  '{"scale": 1.0e+2}',
  "[9007199254740993, -0, 1.00]",
];

test("the README invocation example is this file's tested example, byte for byte", () => {
  const lines = readFileSync(new URL(import.meta.url), "utf8").split("\n");
  const start = lines.indexOf("// example:start");
  const end = lines.indexOf("// example:end");
  assert.ok(start >= 0 && end > start, "example markers");
  const block = "```js\n" + lines.slice(start + 1, end).join("\n") + "\n```\n";
  const readme = readFileSync(new URL("../README.md", import.meta.url), "utf8");
  assert.ok(readme.includes(block), "README.md carries the tested example");
});

test("the example proves, routes, delegates and cancels, preserving exact values", async () => {
  // The first run warms every route, so fixed arenas exist before the baseline.
  await example();
  const baseline = liveStorageOwners();
  const result = await example();
  assert.equal(liveStorageOwners(), baseline, "no SDK owner outlives it");
  assert.deepEqual(result, {
    local: {
      binding: "echo.mine",
      values: VALUES,
      status: "complete",
      evidence: undefined,
    },
    delegated: {
      binding: "echo.mine",
      values: VALUES,
      status: "complete",
      // Carrier acceptance only: the frame contract cannot show remote receipt.
      evidence: { kind: "remote-input-evidence", written: 1, unwritten: 0 },
    },
    cancelled: { status: "ERR_CANCELLED", undelivered: 1 },
    connections: 1,
  });
  assert.ok(Object.isFrozen(result.delegated.evidence), "sealed at settlement");
  // An ordinary parse and stringify would not preserve them.
  for (const text of VALUES)
    assert.notEqual(JSON.stringify(JSON.parse(text)), text);
});
