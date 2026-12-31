import assert from "node:assert/strict";
import test from "node:test";
import { initialize } from "../dist/index.js";
import {
  RemoteOperationInvoker,
  isBoundaryFailure,
} from "../dist/invocation.js";
import { admitInterface } from "./invocation/test/routing.ts";

await initialize();

test("a malformed preflight reply cannot impersonate withdrawal", async () => {
  const view = admitInterface(
    JSON.stringify({
      openbindings: "0.2.0",
      operations: { echo: {} },
      sources: { s: { kind: "example.exchange@1" } },
      bindings: { b: { operation: "echo", source: "s" } },
    }),
  );
  assert.equal(isBoundaryFailure(view), false);
  const request = {
    interface: view,
    address: { kind: "binding", binding: "b" },
    context: undefined,
  };
  for (const [withdraw, expected] of [
    [false, "ERR_EXECUTION_FAILED"],
    [true, "ERR_CANCELLED"],
  ]) {
    const caller = new AbortController();
    let starts = 0;
    const invoker = new RemoteOperationInvoker({
      connect: () => assert.fail("unexpected invocation"),
      async preflight() {
        starts++;
        if (withdraw) caller.abort();
        return "abandoned";
      },
    });
    const result = invoker.preflight(request, { signal: caller.signal });
    assert.equal(result.status, "admitted");
    const answer = await result.value;
    assert.equal(starts, 1);
    assert.equal(caller.signal.aborted, withdraw);
    assert.equal(answer.kind, "error");
    assert.equal(answer.error.code, expected);
  }
});
