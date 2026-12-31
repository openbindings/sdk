// Where a refused context challenge is wrong. A Rust test reads the same table.
//
// Needs dist with its Wasm (npm run build).
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { initialize } from "../dist/index.js";
import {
  ContextChallenge,
  InvocationError,
  Json,
  isBoundaryFailure,
} from "../dist/invocation.js";

await initialize();

const { cases } = JSON.parse(
  readFileSync(
    new URL(
      "../../../crates/openbindings-invocation/tests/support/challenge_places.json",
      import.meta.url,
    ),
    "utf8",
  ),
);
assert.equal(cases.length, 8);

for (const { challenge, place } of cases) {
  const text = JSON.stringify(challenge);
  test(`challenge ${text} is refused at "${place}"`, () => {
    const data = Json.of(text);
    const alone = ContextChallenge.parse(data);
    assert.ok(isBoundaryFailure(alone));
    assert.deepEqual({ ...alone }, { kind: "invalid-carrier", pointer: place });
    const inError = InvocationError.create("CONTEXT_REQUIRED", data);
    assert.ok(isBoundaryFailure(inError));
    assert.equal(inError.pointer, `/data${place}`);
  });
}
