import { defaultEvaluator } from "../dist/json-schema-evaluator.js";
// Compile the reference's ownership and proof boundaries through public entrypoints.
import {
  initialize,
  ExternalSchemas,
  Document,
  parseJson,
  type JsonInput,
  type SchemaOrigin,
  type ValueOutcome,
  type ValueCheck,
  type SchemaPreparation,
  type PreparedSchema,
  type DocumentValidation,
  type ValidationOptions,
  type DocumentValidationResult,
  validateDocument,
} from "../dist/index.js";
import { Publication } from "../dist/http-discovery.js";

export async function referenceExample(wasmBytes: Uint8Array, source: string) {
  await initialize(wasmBytes);
  const parsed = Document.parse(source);
  if (parsed.status !== "parsed") return parsed.error;
  using document = parsed.value;
  const inventory = document.references();
  // @ts-expect-error Reading the list without handling completion caused stale renames.
  inventory.references;
  if (inventory.complete) {
    for (const reference of inventory.references) {
      reference.resourceRoot satisfies SchemaOrigin | null;
    }
    // @ts-expect-error Partial observations exist only in the incomplete case.
    inventory.retained;
  } else {
    inventory.retained satisfies readonly import("../dist/index.js").Reference[];
    inventory.limitation satisfies import("../dist/index.js").ReferenceRefusal;
    // @ts-expect-error Incomplete observations cannot be read as the full inventory.
    inventory.references;
  }
  document.references({ limits: { maxReportBytes: 16 * 1024 * 1024 } });
  const validationOptions: ValidationOptions = {
    limits: { maxFindings: 4200, maxPointerBytes: 16 * 1024 * 1024 },
  };
  document.validate(validationOptions);
  document.validate({});
  document.validate(undefined);
  // @ts-expect-error The removed separate method has no compatibility alias.
  document.validateWithLimits({ maxFindings: 4200 });
  // @ts-expect-error Limits belong under the limits option.
  document.validate({ maxFindings: 4200 });
  // @ts-expect-error Validation options reject unknown names.
  document.validate({ unexpected: true });
  // @ts-expect-error Validation retention accepts only known budgets.
  document.validate({ limits: { unexpected: 0 } });
  // Exact reads return owners; this one is scoped independently.
  using original = document.value();
  const copy: Uint8Array = original.bytes;
  const proof: DocumentValidationResult = document.validate();
  // Both entry points can transfer an independent proof.
  const plain: DocumentValidationResult = validateDocument(source);
  if (plain.status === "conformant") plain.document.dispose();
  if (plain.status === "report") void plain.report.conclusion;
  if (proof.status !== "conformant") return proof;
  using validated = proof.document;
  using publication = new Publication(validated);
  const operation = validated.operationIdentifiedBy("run"); // operation key or alias
  if (!operation) return { status: "operation-missing" as const };
  using input = validated.inputSchema(operation.key);
  if (!input) return { status: "no-schema" as const };
  const setup: SchemaPreparation = input.prepare(defaultEvaluator, {
    limits: { evaluationSdkWorkUnits: 2000000 },
  });
  if (setup.status !== "ready") return setup;
  using contract: PreparedSchema = setup.schema;
  const exact = parseJson("9007199254740993");
  if (exact.status !== "parsed") return exact.error;
  using value = exact.value;
  const exactOutcome: ValueOutcome = contract.evaluate(value);
  const ordinary: JsonInput = { precise: value };
  const ordinaryOutcome: ValueCheck = contract.evaluate(ordinary);
  if (ordinaryOutcome.status === "input-error") {
    ordinaryOutcome.error.instancePointer satisfies string | null;
  }
  if (exactOutcome.status === "no-verdict")
    exactOutcome.detail.reason satisfies string;
  // @ts-expect-error Ordinary admission introduces the input-error branch.
  const missingAdmission: ValueOutcome = contract.evaluate(ordinary);
  // @ts-expect-error Exact inspection cannot manufacture normative proof.
  new Publication(document);
  void missingAdmission;
  return { exactOutcome, ordinaryOutcome, sourceBytes: copy };
}

// Public snapshot accounting and parser coordinates are first-class facade types.
function snapshotBytes(document: import("../dist/index.js").Document): number {
  return document.retainedBytes();
}
function inputCoordinates(
  failure: import("../dist/index.js").InputFailure,
): [number, number] {
  return [failure.error.line, failure.error.byteColumn];
}
void snapshotBytes;
void inputCoordinates;
import type {
  JsonKind,
  PreparationLimits,
  ResourceRegistrationOptions,
  PrepareOptions,
} from "../dist/index.js";
import { preparationLimits } from "../dist/index.js";

export function exhaustiveJsonKind(
  value: import("../dist/index.js").ExactJson,
): JsonKind {
  const kind = value.metadata.kind;
  switch (kind) {
    case "null":
    case "boolean":
    case "number":
    case "string":
    case "array":
    case "object":
      return kind;
    default: {
      const impossible: never = kind;
      return impossible;
    }
  }
}
// @ts-expect-error JSON has exactly six value kinds.
const nonJsonKind: JsonKind = "integer";

export function preparationControlTypes(
  schema: import("../dist/index.js").Schema,
  value: import("../dist/index.js").ExactJson,
) {
  const defaults: Readonly<PreparationLimits> = preparationLimits();
  const limits: Partial<PreparationLimits> = {
    maxSdkWorkUnits: null,
    maxSdkReservationBytes: 8 * 1024 * 1024,
  };
  const options: PrepareOptions = { preparationLimits: limits };
  const registration: ResourceRegistrationOptions = { limits };
  using resources = new ExternalSchemas([["urn:input", value]], registration);
  using extended = resources.with("urn:extra", value, registration);
  for (const result of [
    schema.prepare(defaultEvaluator, options),
    extended.prepare("urn:input", defaultEvaluator, options),
  ]) {
    if (result.status === "ready") result.schema.dispose();
  }
  // @ts-expect-error only the work budget permits null.
  const invalid: PreparationLimits = { ...defaults, maxSchemaNodes: null };
  return invalid;
}

// An application worker module and its caller use the shipped declaration graph.
import { workerEvaluator, type SchemaEvaluator } from "../dist/index.js";
export const prepare: SchemaEvaluator["prepare"] = async (root) => {
  if ((await root.value()) === "true")
    return { evaluate: () => ({ status: "satisfies" }) };
  return {
    kind: "unsupported-capability",
    details: { capability: "true-only" },
    origin: root.origin,
  };
};

async function workerCheck(
  input: import("../dist/index.js").Schema,
  value: import("../dist/index.js").ExactJson,
) {
  const evaluator = workerEvaluator(
    new URL("./true-only.js", import.meta.url),
    { timeoutMs: 1000 },
  );
  const result = await input.prepare(evaluator);
  if (result.status === "refused") return result.failure;
  using validator = result.schema;
  (await validator.evaluate(value)) satisfies ValueOutcome;
  (await validator.explain({ nested: value })) satisfies ValueCheck;
  // @ts-expect-error Evaluator-specific budgets belong to the default evaluator.
  await input.prepare(evaluator, { limits: { patternBytes: 1 } });
}
void workerCheck;
