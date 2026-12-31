// Writes while the input queue is full. The Rust channel tests run the same table.
//
// Needs dist with its Wasm (npm run build).
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { initialize } from "../dist/index.js";
import {
  COMPLETE,
  Invocation,
  Json,
  invocationLimits,
} from "../dist/invocation.js";

await initialize();

const { cases } = JSON.parse(
  readFileSync(
    new URL(
      "../../../crates/openbindings-invocation/tests/support/full_queue_writes.json",
      import.meta.url,
    ),
    "utf8",
  ),
);
assert.equal(cases.length, 4);

const turn = () => new Promise((resolve) => setTimeout(resolve, 0));
/** The answer a write has given by the next turn. A blocked write must not hang the test. */
const answer = (write) => Promise.race([write, turn().then(() => "waiting")]);

for (const { event, waiting, oversized } of cases) {
  test(`full queue: ${event}`, async () => {
    const provider = Promise.withResolvers();
    const finish = Promise.withResolvers();
    const call = Invocation.create(
      invocationLimits({ inputCapacity: 1, maxValueBytes: 1 }),
      undefined,
      async (io) => {
        provider.resolve(io);
        await finish.promise;
        return COMPLETE;
      },
    );
    const { input, output, control } = call;
    // A provider starts with the first output read.
    const reads = [output.next()];
    const io = await provider.promise;
    const send = (text) => input.send(Json.of(text));
    assert.equal(await answer(send("1")), "accepted");
    assert.equal(await answer(send("10")), "too-large", "waits for no room");
    const small = send("2");
    assert.equal(await answer(small), "waiting");
    assert.equal(await answer(send("10")), "too-large", "nor behind a waiter");
    switch (event) {
      case "room":
        assert.equal((await io.receive()).text, "1");
        break;
      case "caller-closes":
        input.close();
        break;
      case "provider-closes":
        io.closeInput();
        break;
      case "cancelled":
        control.cancel();
        break;
      default:
        assert.fail(`unknown event ${event}`);
    }
    assert.equal(await answer(small), waiting);
    assert.equal(await answer(send("10")), oversized);
    finish.resolve();
    // Undefined follows the terminal, and only then is the count final.
    while ((await reads.at(-1)) !== undefined) reads.push(output.next());
    assert.equal(control.undeliveredInputs(), 1);
  });
}
