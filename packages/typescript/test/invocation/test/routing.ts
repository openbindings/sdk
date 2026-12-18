/**
 * Test fixture: a minimal routing view over the synthetic document's exact
 * text, kept from the trial's document.ts. It is NOT a conformance check and
 * not production: the SDK has no default admission, so serving fixtures pass
 * this explicitly as `ServeOptions.admit`. A real harness admits documents with
 * the SDK's `validateDocument` and adapts the result to `InterfaceView`.
 */
import type {
  BindingRecord,
  InterfaceView,
} from "../../../dist/invocation/document.js";
import {
  failure,
  type BoundaryFailure,
} from "../../../dist/invocation/errors.js";
import { checkJson } from "../../../dist/invocation/exact-json.js";
import { Json } from "../../../dist/invocation/json.js";

type Plain = { [key: string]: unknown };

function isObject(value: unknown): value is Plain {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function entries(value: unknown): [string, unknown][] {
  return isObject(value) ? Object.entries(value) : [];
}

/**
 * Admit an interface for routing. Repeated member names anywhere are refused,
 * because the ordinary parse used for routing would otherwise collapse them.
 */
export function admitInterface(text: string): InterfaceView | BoundaryFailure {
  if (checkJson(text, "all") !== undefined)
    return failure("invalid-request", "/interface");
  const root: unknown = JSON.parse(text);
  if (!isObject(root) || typeof root["openbindings"] !== "string")
    return failure("invalid-request", "/interface");
  const names = new Map<string, string>();
  const operations = new Set<string>();
  for (const [key, operation] of entries(root["operations"])) {
    if (!isObject(operation))
      return failure("invalid-request", "/interface/operations");
    operations.add(key);
    const aliases = operation["aliases"] ?? [];
    if (!Array.isArray(aliases))
      return failure("invalid-request", "/interface/operations");
    for (const name of [key, ...aliases]) {
      if (typeof name !== "string" || names.has(name))
        return failure("invalid-request", "/interface/operations");
      names.set(name, key);
    }
  }
  const kinds = new Map<string, string>();
  for (const [key, source] of entries(root["sources"])) {
    const kind = isObject(source) ? source["kind"] : undefined;
    if (typeof kind !== "string")
      return failure("invalid-request", "/interface/sources");
    kinds.set(key, kind);
  }
  const bindings = new Map<string, BindingRecord>();
  for (const [key, binding] of entries(root["bindings"])) {
    if (!isObject(binding))
      return failure("invalid-request", "/interface/bindings");
    const operation = binding["operation"];
    const source = binding["source"];
    const kind = typeof source === "string" ? kinds.get(source) : undefined;
    if (
      typeof operation !== "string" ||
      !operations.has(operation) ||
      typeof source !== "string" ||
      kind === undefined
    ) {
      return failure("invalid-request", "/interface/bindings");
    }
    // Routing only: binding data is re-serialized here; delegates send `text` unchanged.
    const data =
      "data" in binding ? Json.of(JSON.stringify(binding["data"])) : undefined;
    bindings.set(key, Object.freeze({ key, operation, source, kind, data }));
  }
  const byOperation = new Map<string, BindingRecord[]>();
  for (const key of [...bindings.keys()].sort()) {
    const record = bindings.get(key);
    if (record === undefined) continue;
    const list = byOperation.get(record.operation) ?? [];
    list.push(record);
    byOperation.set(record.operation, list);
  }
  return Object.freeze({
    text,
    operationIdentifiedBy: (name: string) => names.get(name),
    binding: (key: string) => bindings.get(key),
    operationBindings: (operation: string) => byOperation.get(operation) ?? [],
  });
}
