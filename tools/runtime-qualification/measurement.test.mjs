import assert from "node:assert/strict";
import test from "node:test";
import {
  amplification,
  callsPerSecond,
  discovery,
  retainedBatch,
  invalidSerializedBatch,
} from "./workloads.mjs";
test("retained timer encloses complete batch with a verdict guard", () => {
  const events = [];
  const value = { exact: true };
  const contract = {
    evaluate(input) {
      assert.equal(input, value);
      events.push("evaluate");
      return { status: "satisfies" };
    },
  };
  let ticks = 0;
  const result = retainedBatch(contract, value, "satisfies", 10, () => {
    events.push("clock");
    return ticks++ * 5;
  });
  assert.deepEqual(events, ["clock", ...Array(10).fill("evaluate"), "clock"]);
  assert.deepEqual(result, { elapsedMs: 5, perCallMs: 0.5 });
  assert.throws(
    () =>
      retainedBatch(
        { evaluate: () => ({ status: "fails" }) },
        value,
        "satisfies",
        10,
        () => 0,
      ),
    /changed verdict/,
  );
});
test("unresolved and nonfinite durations cannot become a throughput claim", () => {
  for (const duration of [0, -1, NaN, Infinity, -Infinity])
    assert.equal(callsPerSecond(duration), null);
  assert.equal(callsPerSecond(2), 500);
  const contract = { evaluate: () => ({ status: "satisfies" }) };
  assert.equal(
    retainedBatch(contract, null, "satisfies", 10, () => 0).perCallMs,
    0,
  );
  assert.throws(
    () => retainedBatch(contract, null, "satisfies", 10, () => NaN),
    /invalid timer/,
  );
});
test("diagnostic timer includes every validation, guard, and one serialization", () => {
  const events = [];
  const value = { exact: true };
  const result = {
    status: "fails",
    toJSON() {
      events.push("serialize");
      return { status: "fails" };
    },
  };
  const contract = {
    evaluate(input) {
      assert.equal(input, value);
      events.push("evaluate");
      return result;
    },
  };
  let ticks = 0;
  const batch = invalidSerializedBatch(contract, value, 10, () => {
    events.push("clock");
    return ticks++ * 20;
  });
  assert.deepEqual(events, [
    "clock",
    ...Array.from({ length: 10 }, () => ["evaluate", "serialize"]).flat(),
    "clock",
  ]);
  assert.equal(batch.elapsedMs, 20);
  assert.equal(batch.perCallMs, 2);
  assert.equal(batch.lastResult, result);
  assert.equal(batch.serializedCodeUnits, '{"status":"fails"}'.length);
  assert.throws(
    () =>
      invalidSerializedBatch(
        {
          evaluate: () => ({
            status: "satisfies",
            toJSON() {
              throw Error("must not serialize an unexpected verdict");
            },
          }),
        },
        value,
        10,
        () => 0,
      ),
    /changed verdict/,
  );
});
test("diagnostic batches retain zero as unresolved and reject nonfinite clocks", () => {
  const contract = { evaluate: () => ({ status: "fails" }) };
  assert.equal(
    invalidSerializedBatch(contract, null, 10, () => 0).perCallMs,
    0,
  );
  assert.throws(
    () => invalidSerializedBatch(contract, null, 10, () => NaN),
    /invalid timer/,
  );
});

test("discovery inspects the expected operation and releases the proof", async () => {
  for (const key of ["run", "unrelated"]) {
    let inspections = 0;
    let disposals = 0;
    const http = {
      async discover() {
        return {
          status: "found",
          document: {
            operations() {
              inspections++;
              return [{ key }];
            },
            dispose() {
              disposals++;
            },
          },
        };
      },
    };
    const testing = { liveStorageOwners: () => 0 };
    const result = discovery({}, testing, http, { small: {} }, false);
    if (key === "run") await result;
    else await assert.rejects(result, /discovered inspection/);
    assert.equal(inspections, 1);
    assert.equal(disposals, 1);
  }
});

test("amplification refuses a failed verdict with no diagnostics", () => {
  const dispose = () => {};
  const schema = {
    explain: () => ({ status: "fails", problemsComplete: false, problems: [] }),
    dispose,
  };
  const proof = {
    operationIdentifiedBy: () => ({ key: "check" }),
    inputSchema: () => ({
      prepare: () => ({ status: "ready", schema }),
      dispose,
    }),
    dispose,
  };
  const value = {
    validate: () => ({ status: "conformant", document: proof }),
    dispose,
  };
  const parse = () => ({ status: "parsed", value });
  const sdk = { Document: { parse }, parseJson: parse };
  assert.throws(() => amplification(sdk, {}, false), /requires diagnostics/);
});
