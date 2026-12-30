/** Optional Rust JSON Schema evaluator. Import before initializing the SDK. */
import * as wasm from "./wasm/openbindings_wasm.js";
import {
  requireReady,
  selectDefaultEvaluator,
  wasm as active,
} from "./runtime.js";
import { decode, SdkError, sdkCall, wasmCall } from "./diagnostics.js";
import { optionEntries } from "./json.js";
import { adopt, freeRaw } from "./ownership.js";
import {
  PreparedSchema,
  Evaluator,
  isAborted,
  resourceRaw,
  schemaRaw,
} from "./schema.js";
import type { SchemaPreparation } from "./schema.js";

selectDefaultEvaluator();

function requireEvaluator() {
  requireReady();
  if (active !== wasm)
    throw new SdkError(
      "evaluator-unavailable",
      "Import the JSON Schema evaluator before initialization or initialize with its Wasm asset.",
    );
}

/** Select the optional JSON Schema evaluator. Preparation and every value check run synchronously in the initialized Wasm instance. */
export const defaultEvaluator = Evaluator.from<
  Partial<EvaluatorLimits>,
  SchemaPreparation
>(({ root, resources, limits, settings, signal }) => {
  requireEvaluator();
  const encoded = limits === undefined ? undefined : encodedLimits(limits);
  const cancelled = isAborted(signal);
  const preparation = sdkCall(() => {
    // Owners in this instance have the evaluator-enabled bindings.
    if (typeof root === "string")
      return (resourceRaw(resources!) as wasm.WasmResources).prepare(
        root,
        encoded,
        settings,
        cancelled,
      );
    const raw = schemaRaw(root) as wasm.WasmSchema;
    return resources === undefined
      ? raw.prepare(encoded, settings, cancelled)
      : raw.prepareWith(
          resourceRaw(resources) as wasm.WasmResources,
          encoded,
          settings,
          cancelled,
        );
  });
  return takePreparation(preparation);
});

/** Built-in evaluator budgets. Each numeric value is a nonnegative 32-bit integer; evaluationSdkWorkUnits, patternSearchWorkUnits and schemaResources also accept null. Preparation exhaustion returns a preparation failure; evaluation exhaustion returns no-verdict. Exhausted diagnostics preserve an established failure with problemsComplete false. These budgets are not elapsed-time deadlines or total process-memory bounds. */
export interface EvaluatorLimits {
  /** Cooperative SDK evaluation work units; null (default) sets no caller-selected cap. Internal capability bounds still apply. These are SDK-defined debits, not CPU operations or a count of schema steps. */
  evaluationSdkWorkUnits: number | null;
  /** Maximum SDK work charged to one uncancellable pattern search; default 250,000,000. A larger charge returns pattern-search-work-limit: before a linear search, and when a backtracking search for lookaround or a backreference reaches it. null removes the ceiling. Every lane enforces it, and changing it selects no lane. This is not a deadline. */
  patternSearchWorkUnits: number | null;
  /** Maximum UTF-8 bytes in one schema pattern and its expanded form; default 1,048,576. */
  patternBytes: number;
  /** Caller-selected authored pattern group ceiling; default 32. The supported maximum remains 32 even when a larger value is requested. */
  patternDepth: number;
  /** Aggregate retained pattern-form bytes; default 4,194,304. Equivalent normalized forms share one immutable program across value patterns and property names. Expanded forms can be larger than their authored patterns. */
  totalPatternBytes: number;
  /** Immutable pattern-program footprint; default and supported maximum 67,108,864 bytes. Per-call search caches use evaluationSdkReservationBytes; this is not a process-memory measurement. */
  totalPatternMemory: number;
  /** SDK evaluation storage reservations; default 50,331,648 bytes. Completed exact comparison scratch releases its reservations. Includes proof, memo, scratch, search-cache and diagnostic storage. These are SDK estimates, not allocator requests, peak live memory, immutable pattern-program size or a process-memory bound. */
  evaluationSdkReservationBytes: number;
  /** Reached schema-resource bound; null (default) sets no additional resource-count cap. Original-environment preparation keeps its own footprint and 512 MiB storage allowance, with no work cap by default. */
  schemaResources: number | null;
}

/** Return a fresh frozen copy of default evaluator budgets. Requires initialization; values describe work/depth/retention units rather than elapsed-time deadlines. */
export function evaluatorLimits(): Readonly<EvaluatorLimits> {
  requireEvaluator();
  return Object.freeze(
    decode<EvaluatorLimits>(wasmCall(() => wasm.evaluatorLimits())),
  );
}

function encodedLimits(limits: Partial<EvaluatorLimits> = {}): string {
  const defaults = evaluatorLimits();
  const encoded: Record<string, number | null> = {};
  for (const [key, value] of optionEntries(
    limits,
    "Evaluator limits",
    "invalid-evaluator-limits",
  )) {
    // The per-search ceiling also accepts null to remove its finite default.
    const budget =
      typeof value === "number" &&
      Number.isSafeInteger(value) &&
      value >= 0 &&
      value <= 0xffffffff;
    if (
      !Object.hasOwn(defaults, key) ||
      !(
        budget ||
        (value === null &&
          (key === "patternSearchWorkUnits" ||
            defaults[key as keyof EvaluatorLimits] === null))
      )
    )
      throw new SdkError(
        "invalid-evaluator-limits",
        "Evaluator limits must be known budgets, each a nonnegative integer no greater than 4294967295; evaluationSdkWorkUnits, patternSearchWorkUnits and schemaResources may also be null to remove their caps.",
      );
    encoded[key.replace(/[A-Z]/g, (c) => "_" + c.toLowerCase())] = value;
  }
  return JSON.stringify(encoded);
}

function takePreparation(preparation: wasm.WasmPreparation): SchemaPreparation {
  try {
    const result = decode<
      Exclude<SchemaPreparation, { status: "ready" }> | { status: "ready" }
    >(wasmCall(() => preparation.result()));
    if (result.status !== "ready") {
      if (result.status !== "refused")
        throw new Error("Invalid preparation result.");
      return result;
    }
    const prepared = wasmCall(() => preparation.takeSchema());
    if (!prepared)
      throw new Error("Preparation invariant: ready schema missing.");
    return {
      status: "ready",
      schema: adopt(prepared, PreparedSchema.fromRaw),
    };
  } finally {
    freeRaw(preparation);
  }
}
