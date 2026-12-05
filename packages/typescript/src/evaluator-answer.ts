// Validate detached worker answers before exposing them as SDK results.
import type { PreparationFailure, ValueOutcome } from "./schema.js";
type RecordValue = Record<string, unknown>;
const record = (v: unknown): v is RecordValue =>
  !!v && typeof v === "object" && !Array.isArray(v);
const string = (v: unknown): v is string => typeof v === "string";
const label = (v: unknown) => string(v) && v.trim().length > 0;
const pointer = (v: unknown) =>
  string(v) && (v === "" || v.startsWith("/")) && !/~(?![01])/.test(v);
const origin = (v: unknown) =>
  record(v) &&
  (v.retrievalUri === null || string(v.retrievalUri)) &&
  pointer(v.pointer) &&
  only(v, "retrievalUri", "pointer");
const only = (v: RecordValue, ...fields: string[]) =>
  Object.keys(v).every((k) => fields.includes(k));
const optionalOrigin = (v: unknown) => v === null || origin(v);
const reasons = [
  "unsupported-capability",
  "conservative-preparation",
  "resource-unavailable",
  "limit-exceeded",
  "cancelled",
  "evaluator-failure",
];
const defects = [
  "malformed-reference",
  "missing-target",
  "non-schema-target",
  "missing-anchor",
  "ambiguous-anchor",
  "invalid-identifier",
];
function resolution(v: unknown): boolean {
  if (!record(v) || !only(v, "kind", "details")) return false;
  switch (v.kind) {
    case "undefined":
      return string(v.details) && defects.includes(v.details);
    case "resource-unavailable":
    case "unsupported-dialect":
      return (
        record(v.details) && only(v.details, "uri") && string(v.details.uri)
      );
    case "unsupported-capability":
      return (
        record(v.details) &&
        only(v.details, "capability") &&
        string(v.details.capability)
      );
    case "limit-exceeded":
      return (
        record(v.details) &&
        only(v.details, "resource") &&
        string(v.details.resource)
      );
    default:
      return (
        v.details === undefined &&
        [
          "invalid-external-schema",
          "cancelled",
          "identity-conflict",
          "resolver-failure",
          "wrong-environment",
          "not-schema-location",
          "invalid-anchor-name",
        ].some((kind) => kind === v.kind)
      );
  }
}
export function preparationFailure(v: unknown): v is PreparationFailure {
  if (
    !record(v) ||
    !only(v, "kind", "details", "origin") ||
    !optionalOrigin(v.origin)
  )
    return false;
  switch (v.kind) {
    case "cancelled":
    case "invalid-external-schema":
      return v.details === undefined;
    case "resolution":
      return (
        record(v.details) &&
        only(v.details, "cause") &&
        resolution(v.details.cause)
      );
    case "limit-exceeded":
      return (
        record(v.details) &&
        only(v.details, "resource") &&
        string(v.details.resource)
      );
    case "unsupported-capability":
      return (
        record(v.details) &&
        only(v.details, "capability") &&
        string(v.details.capability)
      );
    case "implementation":
      return (
        record(v.details) &&
        only(v.details, "message") &&
        string(v.details.message)
      );
    default:
      return false;
  }
}
const numberToken = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?$/;
function jsonToken(v: unknown) {
  if (!string(v)) return false;
  try {
    JSON.parse(v);
    return true;
  } catch {
    return false;
  }
}
function array(v: unknown, check: (item: unknown) => boolean): boolean {
  if (!Array.isArray(v)) return false;
  for (const item of v) if (!check(item)) return false;
  return true;
}
function details(v: unknown): boolean {
  if (!record(v)) return false;
  switch (v.kind) {
    case "type":
      return (
        only(v, "kind", "expected") &&
        array(
          v.expected,
          (t) =>
            string(t) &&
            [
              "null",
              "boolean",
              "object",
              "array",
              "number",
              "integer",
              "string",
            ].includes(t),
        )
      );
    case "required":
      return only(v, "kind", "member") && string(v.member);
    case "numeric-bound":
    case "size-bound":
      return (
        only(v, "kind", "bound") && string(v.bound) && numberToken.test(v.bound)
      );
    case "enum":
      return only(v, "kind", "choices") && array(v.choices, jsonToken);
    case "matched": {
      let previous = -1;
      return (
        only(v, "kind", "alternatives") &&
        array(v.alternatives, (n) => {
          if (
            typeof n !== "number" ||
            !Number.isSafeInteger(n) ||
            n <= previous
          )
            return false;
          previous = n;
          return true;
        })
      );
    }
    case "alternatives":
      return (
        only(v, "kind", "problems") &&
        array(v.problems, (group) => array(group, problem))
      );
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
  if (!record(v)) return false;
  switch (v.status) {
    case "satisfies":
      return Object.keys(v).length === 1;
    case "fails":
      return (
        only(v, "status", "message", "problems", "problemsComplete") &&
        label(v.message) &&
        typeof v.problemsComplete === "boolean" &&
        Array.isArray(v.problems) &&
        (detail === "explain" || v.problems.length === 0) &&
        (v.problems.length > 0 || !v.problemsComplete) &&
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
          (string(v.detail.reason) && reasons.includes(v.detail.reason)))
      );
    default:
      return false;
  }
}
