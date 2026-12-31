import assert from "node:assert/strict";
import test from "node:test";
import { initialize } from "../dist/index.js";
import { wasmFailure } from "../dist/diagnostics.js";
import {
  COMPLETE,
  DefaultOperationInvoker,
  Invocation,
  InvocationError,
  Json,
  RemoteOperationInvoker,
  errorOutcome,
  invocationLimits,
  invokeBinding,
  isBoundaryFailure,
  preflightBinding,
} from "../dist/invocation.js";
import { admitInterface } from "./invocation/test/routing.ts";

await initialize();
const view = admitInterface(
  JSON.stringify({
    openbindings: "0.2.0",
    operations: { echo: {} },
    sources: { s: { kind: "example.exchange@1" } },
    bindings: { b: { operation: "echo", source: "s" } },
  }),
);
assert.equal(isBoundaryFailure(view), false);
const direct = (binding) => ({ interface: view, binding, context: undefined });
const request = (binding) => ({
  interface: view,
  address: { kind: "binding", binding },
  context: undefined,
});
function admitted(call) {
  assert.equal(call.status, "admitted");
  return call.value;
}

test("empty binding requests and missing addresses stop at different boundaries", async () => {
  let starts = 0;
  const unexpected = () => {
    starts++;
    assert.fail("unexpected provider work");
  };
  const provider = {
    canActOn: unexpected,
    handleInvoke: unexpected,
    handlePreflight: unexpected,
  };
  const invoker = new DefaultOperationInvoker(provider);
  for (const call of [invokeBinding, preflightBinding]) {
    const refused = call(provider, direct(""));
    assert.equal(refused.status, "refused");
    assert.equal(refused.failure.pointer, "/binding");
  }
  for (const call of [
    invokeBinding(provider, direct("missing")),
    invoker.invoke(request("")),
  ]) {
    const { output } = admitted(call);
    assert.equal(
      (await output.next()).event.error.code,
      "ERR_BINDING_NOT_FOUND",
    );
    assert.equal(await output.next(), undefined);
  }
  for (const call of [
    preflightBinding(provider, direct("missing")),
    invoker.preflight(request("")),
  ]) {
    assert.equal((await admitted(call)).error.code, "ERR_BINDING_NOT_FOUND");
  }
  assert.equal(starts, 0);
});

test("a provider can report a missing binding but cannot undo selection", async () => {
  for (const [error, expected] of [
    [InvocationError.bindingNotFound(), "ERR_BINDING_NOT_FOUND"],
    [InvocationError.operationNotFound(), "ERR_EXECUTION_FAILED"],
  ]) {
    const report = async () => errorOutcome(error);
    const provider = { handleInvoke: report, handlePreflight: report };
    const call = admitted(invokeBinding(provider, direct("b")));
    assert.equal((await call.output.next()).event.error.code, expected);
    const advice = await admitted(preflightBinding(provider, direct("b")));
    assert.equal(advice.error.code, expected);
  }
});

test("preflight observes which event arrived first in the same turn", async () => {
  for (const remote of [false, true]) {
    for (const abortFirst of [false, true]) {
      const caller = new AbortController();
      const gate = Promise.withResolvers();
      const advise = () => gate.promise;
      const options = { signal: caller.signal };
      const call = remote
        ? new RemoteOperationInvoker({
            connect: () => assert.fail("unexpected invocation"),
            preflight: advise,
          }).preflight(request("b"), options)
        : preflightBinding({ handlePreflight: advise }, direct("b"), options);
      const answer = admitted(call);
      if (abortFirst) caller.abort();
      gate.resolve(
        remote
          ? { kind: "result", text: '{"binding":"b","challenge":null}' }
          : { kind: "answer", challenge: null },
      );
      if (!abortFirst) caller.abort();
      const reply = await answer;
      if (abortFirst) assert.equal(reply.error.code, "ERR_CANCELLED");
      else assert.equal(reply.kind, "answer");
    }
  }
});

test("a full output queue keeps its prefix ahead of a size refusal", async () => {
  const limits = invocationLimits({ outputCapacity: 1, maxValueBytes: 1 });
  const call = Invocation.create(limits, undefined, async (io) => {
    // Issue both sends during one active read, before the caller can drain.
    await Promise.resolve();
    const first = io.send(Json.of("1"));
    const second = io.send(Json.of("22"));
    await first;
    await second;
    return COMPLETE;
  });
  assert.equal((await call.output.next()).event.value.text, "1");
  assert.equal(call.control.boundaryFailure()?.kind, "output-resource-limit");
  const terminal = await call.output.next();
  assert.equal(terminal.event.error.code, "ERR_EXECUTION_FAILED");
  assert.equal(await call.output.next(), undefined);
});

test("a local decoder trap and a rejected carrier read have different outcomes", async () => {
  for (const local of [false, true]) {
    let releases = 0;
    const invoker = new RemoteOperationInvoker({
      connect: () => ({
        write: async () => "accepted",
        async read() {
          const trap = new WebAssembly.RuntimeError("synthetic");
          if (!local) throw trap;
          // Simulate a poisoned SDK immediately before decoding a valid frame.
          wasmFailure(trap);
          return '{"kind":"complete","binding":"b"}';
        },
        abort() {
          releases++;
        },
        end() {},
      }),
    });
    try {
      const call = admitted(invoker.invoke(request("b")));
      const { event } = await call.output.next();
      assert.equal(
        event.error.code,
        local ? "ERR_EXECUTION_FAILED" : "ERR_TRANSPORT_CLOSED",
      );
      assert.equal(
        call.control.boundaryFailure().kind,
        local ? "provider-exception" : "outer-transport-loss",
      );
      assert.equal(call.control.diagnostic().hasCause, !local);
      assert.equal(releases, 1);
      assert.equal(await call.output.next(), undefined);
      if (local) assert.throws(() => Json.of("1"), { code: "wasm-trap" });
    } finally {
      if (local) await initialize();
    }
  }
});

test("preflight preserves observed loss and caller withdrawal order", async () => {
  for (const reject of [false, true]) {
    for (const abortFirst of [false, true]) {
      const caller = new AbortController();
      const gate = Promise.withResolvers();
      let starts = 0;
      const remote = new RemoteOperationInvoker({
        connect: () => assert.fail("unexpected invocation"),
        preflight: () => {
          starts++;
          return gate.promise;
        },
      });
      const answer = admitted(
        remote.preflight(request("b"), { signal: caller.signal }),
      );
      if (abortFirst) caller.abort();
      if (reject) gate.reject(new Error("synthetic loss"));
      else gate.resolve({ kind: "lost" });
      if (!abortFirst) caller.abort();
      assert.equal(
        (await answer).error.code,
        abortFirst ? "ERR_CANCELLED" : "ERR_TRANSPORT_CLOSED",
      );
      assert.equal(starts, 1);
    }
  }
});

test("preflight never consults payload getters on a lost carrier", async () => {
  for (const abortLater of [false, true]) {
    const caller = new AbortController();
    const gate = Promise.withResolvers();
    let reads = 0;
    let starts = 0;
    const remote = new RemoteOperationInvoker({
      connect: () => assert.fail("unexpected invocation"),
      preflight: () => {
        starts++;
        return gate.promise;
      },
    });
    const answer = admitted(
      remote.preflight(request("b"), { signal: caller.signal }),
    );
    gate.resolve({
      kind: "lost",
      get text() {
        reads++;
        throw new Error("unrelated payload");
      },
    });
    if (abortLater) caller.abort();
    assert.equal((await answer).error.code, "ERR_TRANSPORT_CLOSED");
    assert.equal(reads, 0);
    assert.equal(starts, 1);
  }
});

test("a suppressed abort wakes waits and preserves earlier loss without signal composition", async (t) => {
  const { getEventListeners } = await import("node:events");
  const { serveOperationInvoker } = await import("../dist/invocation.js");
  const any = Object.getOwnPropertyDescriptor(AbortSignal, "any");
  t.after(() => Object.defineProperty(AbortSignal, "any", any));
  for (const implementation of [
    undefined,
    () => {
      throw Error("no composition");
    },
  ]) {
    Object.defineProperty(AbortSignal, "any", {
      value: implementation,
      configurable: true,
    });
    for (const mode of [
      "serve",
      "attempt",
      "pending",
      "loss",
      "reject",
      "withdrawn",
    ]) {
      const owner = new AbortController();
      const { signal } = owner;
      signal.addEventListener("abort", (e) => e.stopImmediatePropagation());
      const blocked = Promise.withResolvers();
      let starts = 0,
        releases = 0;
      const start = () => {
        starts++;
        return blocked.promise;
      };
      let result;
      if (mode === "serve") {
        result = serveOperationInvoker(
          { invoke: () => assert.fail("no invocation") },
          {
            signal,
            read: start,
            write: () => assert.fail("no response"),
            end() {
              releases++;
            },
          },
          { admit: () => assert.fail("no request") },
        ).then(() => "ended");
      } else if (mode === "attempt") {
        result = Invocation.create(invocationLimits(), signal, start)
          .output.next()
          .then((v) => v.event.error.code);
      } else {
        const remote = new RemoteOperationInvoker({
          connect: () => assert.fail("no exchange"),
          preflight: start,
        });
        result = admitted(remote.preflight(request("b"), { signal })).then(
          (v) => v.error.code,
        );
      }
      if (mode === "loss") blocked.resolve({ kind: "lost" });
      if (mode === "reject") blocked.reject(Error("lost"));
      owner.abort();
      if (mode === "withdrawn") blocked.resolve({ kind: "lost" });
      assert.equal(
        await result,
        mode === "serve"
          ? "ended"
          : ["loss", "reject"].includes(mode)
            ? "ERR_TRANSPORT_CLOSED"
            : "ERR_CANCELLED",
        mode,
      );
      assert.equal(starts, 1);
      assert.equal(releases, mode === "serve" ? 1 : 0);
      assert.equal(getEventListeners(signal, "abort").length, 1);
    }
  }
});

test("a malformed preflight reply keeps its place ahead of a later abort", async () => {
  for (const malformed of [
    null,
    {
      get kind() {
        throw new Error("unreadable kind");
      },
    },
    {
      kind: "result",
      get text() {
        throw new Error("unreadable payload");
      },
    },
  ]) {
    for (const abortFirst of [false, true]) {
      const caller = new AbortController();
      const gate = Promise.withResolvers();
      const call = new RemoteOperationInvoker({
        connect: () => assert.fail("unexpected invocation"),
        preflight: () => gate.promise,
      }).preflight(request("b"), { signal: caller.signal });
      const answer = admitted(call);
      if (abortFirst) caller.abort();
      gate.resolve(malformed);
      if (!abortFirst) caller.abort();
      const reply = await answer;
      assert.equal(
        reply.error.code,
        abortFirst ? "ERR_CANCELLED" : "ERR_EXECUTION_FAILED",
      );
    }
  }
});
