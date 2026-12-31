// Only the worker imports the application's module. Original-schema queries go
// back to the immutable environment owned by the SDK instance that admitted it.
import type {
  SchemaEvaluator,
  EvaluatorSchemaNode,
  SchemaValidator,
  SchemaQuery,
} from "./evaluator-contract.js";
import type { PreparationLimits } from "./schema.js";
import {
  prepareChecks,
  preparationFailure,
  valueOutcome,
} from "./evaluator-answer.js";

export type NodeDescriptor = Pick<
  EvaluatorSchemaNode,
  "origin" | "resourceRoot" | "resourceBase" | "dialect"
> & { id: number };
type NodeQuery = "value" | "source" | "resolve" | "subschema" | "dynamicAnchor";
type WorkerCall =
  | {
      id: number;
      module: string;
      engine: WebAssembly.Module;
      root: NodeDescriptor;
      limits: PreparationLimits;
    }
  | { id: number; value: string; detail: "outcome" | "explain" };
function serve(port: MessagePort) {
  let next = 0,
    validator: SchemaValidator;
  const queries = new Map<number, (value: unknown) => void>();
  function query<T>(
    id: number,
    operation: NodeQuery,
    arg?: string,
  ): Promise<T> {
    if (
      operation !== "value" &&
      operation !== "source" &&
      typeof arg !== "string"
    )
      return Promise.reject(new TypeError("Expected a string."));
    return new Promise((resolve) => {
      const query = next++;
      queries.set(query, (value) => resolve(value as T));
      port.postMessage({ query, id, operation, arg });
    });
  }
  function wrap(desc: NodeDescriptor): EvaluatorSchemaNode {
    const { id, ...metadata } = desc;
    async function lookup<T, U>(
      op: NodeQuery,
      arg: string,
      convert: (v: T) => U,
    ): Promise<SchemaQuery<U>> {
      const result = await query<SchemaQuery<T>>(id, op, arg);
      return result.status === "located"
        ? { status: "located", target: convert(result.target) }
        : result;
    }
    return {
      ...metadata,
      value: () => query<string>(id, "value"),
      source: () => query<string>(id, "source"),
      subschema: (p) => lookup("subschema", p, wrap),
      resolve: (ref) =>
        lookup(
          "resolve",
          ref,
          (target: {
            schema: NodeDescriptor;
            dynamicAnchor: string | null;
          }) => ({ ...target, schema: wrap(target.schema) }),
        ),
      dynamicAnchor: (name) =>
        lookup(
          "dynamicAnchor",
          name,
          (node: NodeDescriptor | null) => node && wrap(node),
        ),
    };
  }
  async function call(data: WorkerCall) {
    try {
      if ("module" in data) {
        // One instance per isolated worker. Validation is still within the
        // session deadline, without a new fetch or compilation.
        await prepareChecks(data.engine);
        const module: SchemaEvaluator = await import(data.module);
        const result = await module.prepare(
          wrap(data.root),
          Object.freeze(data.limits),
        );
        if (
          result &&
          "evaluate" in result &&
          typeof result.evaluate === "function"
        ) {
          validator = result;
          port.postMessage({ id: data.id, ready: true });
          return;
        }
        const failure: unknown = structuredClone(result);
        if (preparationFailure(failure)) {
          port.postMessage({ id: data.id, failure });
          return;
        }
      } else {
        // Clone before checking, so getters cannot change the checked answer
        // when it crosses the port. Validation itself is covered by the timer.
        const value: unknown = structuredClone(
          await validator.evaluate(data.value, data.detail),
        );
        if (valueOutcome(value, data.detail)) {
          port.postMessage({ id: data.id, value });
          return;
        }
      }
    } catch {
      /* A thrown value is private to the evaluator. */
    }
    port.postMessage({ id: data.id, failed: true });
  }
  // A validator can hold mutable state. Even asynchronous calls run in order.
  let queue = Promise.resolve();
  port.onmessage = ({ data }) => {
    if (data.query !== undefined) {
      queries.get(data.query)?.(data.result);
      queries.delete(data.query);
    } else queue = queue.then(() => call(data));
  };
}

if (typeof globalThis.addEventListener === "function") {
  globalThis.addEventListener("message", (e) => serve(e.data as MessagePort), {
    once: true,
  });
} else {
  const builtin = "node:worker_threads";
  const { parentPort } = await import(builtin);
  parentPort.once("message", serve);
}
