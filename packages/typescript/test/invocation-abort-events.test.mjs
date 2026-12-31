import assert from "node:assert/strict";
import { getEventListeners } from "node:events";
import test from "node:test";
import { initialize } from "../dist/index.js";
import { Invocation, invocationLimits } from "../dist/invocation.js";
import { discover } from "../dist/http-discovery.js";

await initialize();

for (const mode of ["standard", "missing", "throwing"]) {
  test(`synthetic events cannot withdraw or hide a caller's cancellation (${mode})`, async (t) => {
    const saved = Object.getOwnPropertyDescriptor(AbortSignal, "any");
    t.after(() => {
      if (saved) Object.defineProperty(AbortSignal, "any", saved);
      else delete AbortSignal.any;
    });
    if (mode !== "standard")
      Object.defineProperty(AbortSignal, "any", {
        configurable: true,
        value:
          mode === "missing"
            ? undefined
            : () => {
                throw Error("unsupported");
              },
      });
    for (const suppress of [false, true]) {
      const caller = new AbortController();
      const { signal } = caller;
      if (suppress)
        signal.addEventListener("abort", (e) => e.stopImmediatePropagation());
      const baseline = getEventListeners(signal, "abort").length;
      const gate = Promise.withResolvers();
      const starts = [];
      const effects = [];
      for (let i = 0; i < 3; i++) {
        const entered = Promise.withResolvers();
        const attempt = Invocation.create(
          invocationLimits(),
          signal,
          async (_, local) => {
            entered.resolve(local);
            await gate.promise;
            if (!local.aborted) effects.push(i);
            return { kind: "complete" };
          },
        );
        const frame = attempt.output.next();
        starts.push({ attempt, frame, local: await entered.promise });
      }
      const synthetic = new Event("abort");
      gate.resolve();
      for (let n = 0; n < 3; n++) signal.dispatchEvent(synthetic);
      assert.equal(signal.aborted, false);
      for (const { attempt, local } of starts) {
        assert.equal(local.aborted, false);
        assert.equal(attempt.control.outcome(), undefined);
      }
      caller.abort();
      for (const { local } of starts) assert.ok(local.aborted);
      for (const { frame } of starts)
        assert.equal((await frame).event.error.code, "ERR_CANCELLED");
      assert.deepEqual(effects, []);
      assert.equal(getEventListeners(signal, "abort").length, baseline);
    }
    const ctl = new AbortController();
    const entered = Promise.withResolvers();
    const data = Promise.withResolvers();
    const attempt = discover("http://127.0.0.1", {
      signal: ctl.signal,
      timeoutMs: 2000,
      fetch: async (_, { signal }) => {
        entered.resolve(signal);
        return data.promise;
      },
    });
    const transport = await entered.promise;
    ctl.signal.dispatchEvent(new Event("abort"));
    assert.equal(transport.aborted, false);
    ctl.abort();
    assert.equal(transport.aborted, true);
    assert.equal((await attempt).status, "cancelled");
    data.resolve(new Response(null, { status: 404 }));
  });
}
