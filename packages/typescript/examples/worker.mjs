import { defaultEvaluator } from "@openbindings/sdk/json-schema-evaluator";
// The Worker owns every Wasm handle. Only input bytes and plain results cross realms.
import {
  initialize,
  validateDocument,
  Document,
  parseJson,
} from "@openbindings/sdk";
self.onmessage = async ({ data }) => {
  const {
    id,
    document: bytes,
    operation = "run",
    direction = "input",
    value,
  } = data;
  let document, proof, selected, schema, prepared, input;
  try {
    await initialize(); // retryable if a previous attempt failed
    if (data.kind === "initialize") {
      self.postMessage({ id, status: "ready" });
      return;
    }
    self.postMessage({ id, status: "started" });
    if (value === undefined) {
      const checked = validateDocument(new Uint8Array(bytes));
      if (checked.status === "conformant") proof = checked.document;
      self.postMessage({
        id,
        status: "report",
        assessment:
          checked.status === "conformant"
            ? { status: "report", report: checked.report }
            : checked,
      });
      return;
    }
    const parsed = Document.parse(new Uint8Array(bytes));
    if (parsed.status !== "parsed") {
      self.postMessage({ id, status: "input-error", error: parsed.error });
      return;
    }
    document = parsed.value;
    const parsedValue = parseJson(new Uint8Array(value));
    if (parsedValue.status !== "parsed") {
      self.postMessage({ id, status: "input-error", error: parsedValue.error });
      return;
    }
    input = parsedValue.value;
    if (direction !== "input" && direction !== "output")
      throw new TypeError("direction must be input or output.");
    const checked = document.validate();
    if (checked.status !== "conformant") {
      self.postMessage({ id, status: "report", assessment: checked });
      return;
    }
    proof = checked.document;
    selected = proof.operationIdentifiedBy(operation); // operation key or alias
    if (!selected) {
      self.postMessage({ id, status: "operation-missing", operation });
      return;
    }
    schema =
      direction === "input"
        ? proof.inputSchema(selected.key)
        : proof.outputSchema(selected.key);
    if (!schema) {
      self.postMessage({
        id,
        status: "no-schema",
        operation,
        direction,
      });
      return;
    }
    const setup = schema.prepare(defaultEvaluator);
    if (setup.status !== "ready") {
      self.postMessage({ id, status: "preparation", preparation: setup });
      return;
    }
    prepared = setup.schema;
    self.postMessage({
      id,
      status: "evaluated",
      result: prepared.evaluate(input),
    });
  } catch (error) {
    self.postMessage({
      id,
      status: "error",
      error: {
        code: error?.code ?? "worker-error",
        message: String(error?.message ?? error),
        location: error?.location,
      },
    });
  } finally {
    input?.dispose();
    prepared?.dispose();
    schema?.dispose();
    proof?.dispose();
    document?.dispose();
  }
};
