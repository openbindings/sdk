import assert from "node:assert/strict";
import test from "node:test";
import { initialize } from "../dist/index.js";
import { discover } from "../dist/http-discovery.js";

await initialize();

for (const phase of ["before", "headers", "body"]) {
  test(
    `discovery stops even with an unreadable abort reason during ${phase}`,
    { timeout: 2500 },
    async () => {
      const revoked = Proxy.revocable({}, {});
      revoked.revoke();
      for (const [reason, status] of [
        [new DOMException("late", "TimeoutError"), "timeout"],
        [
          {
            get name() {
              throw Error("not readable");
            },
          },
          "cancelled",
        ],
        [revoked.proxy, "cancelled"],
      ]) {
        const caller = new AbortController();
        let count = 0,
          transport,
          closed = false;
        const reached = Promise.withResolvers();
        if (phase === "before") caller.abort(reason);
        const attempt = discover("https://example.test", {
          signal: caller.signal,
          fetch: async (_, { signal }) => {
            count++;
            transport = signal;
            if (phase === "headers") {
              reached.resolve();
              return new Promise(() => {});
            }
            return new Response(
              new ReadableStream(
                {
                  pull() {
                    reached.resolve();
                    return new Promise(() => {});
                  },
                  cancel() {
                    closed = true;
                  },
                },
                { highWaterMark: 0 },
              ),
            );
          },
        });
        if (phase !== "before") {
          await reached.promise;
          caller.abort(reason);
          assert.equal(transport.aborted, true);
        }
        const answer = await attempt;
        assert.equal(answer.status, status);
        assert.equal("reason" in answer, false);
        assert.equal(count, phase === "before" ? 0 : 1);
        assert.equal(closed, phase === "body");
      }
    },
  );
}
