// Validate detached worker answers before exposing them as SDK results.

import type { PreparationFailure, ValueOutcome } from "./schema.js";
type RecordValue = Record<string, unknown>;
const record = (v: unknown): v is RecordValue =>
  !!v && typeof v === "object" && !Array.isArray(v);
const string = (v: unknown): v is string => typeof v === "string";
type Checks = typeof import("./wasm/core/openbindings_wasm.js#worker-checks");
let checks: Checks | undefined;
// The detached strings themselves never round-trip through Wasm. Lone
// surrogates are non-whitespace and never pointer separators or escapes.
const label = (v: unknown) => string(v) && !!checks?.workerLabel(v);
const pointer = (v: unknown) => string(v) && !!checks?.workerPointer(v);
const origin = (v: unknown) =>
  record(v) &&
  (v.retrievalUri === null || string(v.retrievalUri)) &&
  pointer(v.pointer) &&
  only(v, "retrievalUri", "pointer");
const only = (v: RecordValue, ...fields: string[]) =>
  Object.keys(v).every((k) => fields.includes(k));
const optionalOrigin = (v: unknown) => v === null || origin(v);
type Shape = { kind: string; details?: string | RecordValue };
type Rules = {
  preparation: Shape[];
  resolution: Shape[];
  defects: string[];
  reasons: string[];
  facts: { kind: string; field: string; observe: string }[];
  types: string[];
};
let rules: Rules | undefined;
let failureDetail:
  | ((explain: boolean, hasProblems: boolean, complete: boolean) => boolean)
  | undefined;

// Only the trusted Rust descriptors cross as JSON. The detached answer
// stays in JS, including UTF-16 units and optional undefined fields.
function matches(
  shapes: Shape[],
  value: RecordValue,
  nested: boolean,
): boolean {
  const shape = shapes.find((entry) => entry.kind === value.kind);
  if (!shape || !rules) return false;
  const details = value.details;
  if (shape.details === undefined) return details === undefined;
  if (string(shape.details))
    return string(details) && rules.defects.includes(details);
  if (!record(details)) return false;
  const keys = Object.keys(shape.details);
  if (!only(details, ...keys)) return false;
  for (const key of keys) {
    if (!Object.hasOwn(details, key)) return false;
    const item = details[key];
    if (string(shape.details[key])) {
      if (!string(item)) return false;
    } else if (
      nested ||
      !record(item) ||
      !only(item, "kind", "details") ||
      !matches(rules.resolution, item, true)
    ) {
      return false;
    }
  }
  return true;
}
export function preparationFailure(v: unknown): v is PreparationFailure {
  return (
    !!rules &&
    record(v) &&
    only(v, "kind", "details", "origin") &&
    optionalOrigin(v.origin) &&
    matches(rules.preparation, v, false)
  );
}
// A distinct ESM instance lets application code inside the worker initialize
// its own SDK with either asset. The host passes compiled code, never a URL.
let checkToken: ((text: string, number: boolean) => boolean) | undefined;
export async function prepareChecks(engine: WebAssembly.Module) {
  const full = WebAssembly.Module.exports(engine).some(
    ({ name }) => name === "evaluatorLimits",
  );
  const bridge = full
    ? await import("./wasm/openbindings_wasm.js#worker-checks")
    : await import("./wasm/core/openbindings_wasm.js#worker-checks");
  await bridge.default({ module_or_path: engine });
  bridge.initializeRuntime();
  rules = JSON.parse(bridge.workerDiagnostics());
  checks = bridge;
  failureDetail = bridge.workerFailureDetail;
  checkToken = bridge.diagnosticToken;
}
function jsonToken(v: unknown, number = false): boolean {
  if (!string(v) || !checkToken) return false;
  try {
    // Worker facts are JS strings. A raw lone unit is ordinary string
    // content for the syntax check. Retain the original detached fact,
    // including that unit. No decoded value or key equality is inferred.
    return checkToken(v.replace(/[\uD800-\uDFFF]/gu, "\ufffd"), number);
  } catch {
    checkToken = undefined;
    return false;
  }
}
function array(v: unknown, check: (item: unknown) => boolean): boolean {
  if (!Array.isArray(v)) return false;
  for (const item of v) if (!check(item)) return false;
  return true;
}
function details(v: unknown): boolean {
  if (!record(v) || !rules) return false;
  const rule = rules.facts.find((fact) => fact.kind === v.kind);
  if (!rule || !Object.hasOwn(v, rule.field) || !only(v, "kind", rule.field))
    return false;
  const value = v[rule.field];
  const types = rules.types;
  switch (rule.observe) {
    case "types":
      return array(value, (t) => string(t) && types.includes(t));
    case "text":
      return string(value);
    case "number":
      return jsonToken(value, true);
    case "tokens":
      return array(value, jsonToken);
    case "ascending": {
      let previous = -1;
      return array(value, (n) => {
        if (
          typeof n !== "number" ||
          !Number.isSafeInteger(n) ||
          !checks?.workerIndex(previous, n)
        )
          return false;
        previous = n;
        return true;
      });
    }
    case "groups":
      return array(value, (group) => array(group, problem));
    default:
      return false;
  }
}
function problem(v: unknown): boolean {
  return (
    record(v) &&
    only(v, "instance", "schema", "code", "message", "details") &&
    pointer(v.instance) &&
    origin(v.schema) &&
    label(v.code) &&
    label(v.message) &&
    (v.details === undefined || details(v.details))
  );
}
export function valueOutcome(
  v: unknown,
  detail: "outcome" | "explain",
): v is ValueOutcome {
  if (!rules || !failureDetail || !record(v)) return false;
  switch (v.status) {
    case "satisfies":
      return Object.keys(v).length === 1;
    case "fails":
      return (
        only(v, "status", "message", "problems", "problemsComplete") &&
        label(v.message) &&
        typeof v.problemsComplete === "boolean" &&
        Array.isArray(v.problems) &&
        failureDetail(
          detail === "explain",
          v.problems.length > 0,
          v.problemsComplete,
        ) &&
        array(v.problems, problem)
      );
    case "undefined":
    case "no-verdict":
      return (
        only(v, "status", "detail") &&
        record(v.detail) &&
        (v.status === "undefined"
          ? only(v.detail, "code", "message", "location")
          : only(v.detail, "reason", "code", "message", "location")) &&
        optionalOrigin(v.detail.location) &&
        label(v.detail.code) &&
        label(v.detail.message) &&
        (v.status === "undefined" ||
          (string(v.detail.reason) && rules.reasons.includes(v.detail.reason)))
      );
    default:
      return false;
  }
}
