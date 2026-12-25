// The README invocation example, run end to end through the package's own entries.
//
// Needs dist (npm run build:wasm && npm run build). The lines between the markers
// in invocation-example.mts are the README block, byte for byte. Node drops their
// types, and `npm run test:types` checks them. The in-memory carrier is synthetic:
// the package ships none, and no real transport is exercised here.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { liveStorageOwners } from "@openbindings/sdk/testing";
import { example } from "./invocation-example.mts";

const VALUES = [
  '{"id": 9007199254740993}',
  '{"scale": 1.0e+2}',
  "[9007199254740993, -0, 1.00]",
];

test("the README invocation example is the tested example, byte for byte", () => {
  const file = new URL("./invocation-example.mts", import.meta.url);
  const lines = readFileSync(file, "utf8").split("\n");
  const start = lines.indexOf("// example:start");
  const end = lines.indexOf("// example:end");
  assert.ok(start >= 0 && end > start, "example markers");
  const block = "```ts\n" + lines.slice(start + 1, end).join("\n") + "\n```\n";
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
