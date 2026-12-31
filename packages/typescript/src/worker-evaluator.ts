/** Application-supplied evaluators run separately from the caller's event loop. */
import { observeAbort } from "./abort.js";
import { initializedModule } from "./runtime.js";
import type { WasmSchemaNode } from "./wasm/core/openbindings_wasm.js";
import type { NodeDescriptor } from "./evaluator-worker.js";
import type { ExactInput, JsonInput } from "./json.js";
import { ExactJson, isExact, jsonRaw, parseJson, scalar } from "./json.js";
import {
  decode,
  generation,
  requireUsable,
  SdkError,
  wasmCall,
} from "./diagnostics.js";
import { Managed, freeRaw, handle } from "./ownership.js";
import {
  Evaluator,
  ExternalSchemas,
  admitOrdinary,
  schemaRaw,
  resourceRaw,
  isAborted,
  workSignal,
  preparationLimits,
  cancelledValue,
} from "./schema.js";
import type {
  SchemaPreparation,
  PreparationFailure,
  PreparationLimits,
  PreparationRequest,
  WorkOptions,
  ValueOutcome,
  ValueCheck,
  JsonCheck,
} from "./schema.js";

type Stop = "cancelled" | "limit-exceeded" | "implementation";
const implementation = "The schema evaluator could not complete the call.";
function refused(reason: Stop): PreparationFailure {
  if (reason === "cancelled") return { kind: reason, origin: null };
  if (reason === "limit-exceeded")
    return {
      kind: reason,
      origin: null,
      details: { resource: "evaluator-timeout" },
    };
  return {
    kind: "implementation",
    origin: null,
    details: { message: implementation },
  };
}
function declined(reason: Stop): ValueOutcome {
  if (reason === "cancelled") return cancelledValue();
  const timeout = reason === "limit-exceeded";
  return {
    status: "no-verdict",
    detail: {
      reason: timeout ? reason : "evaluator-failure",
      code: timeout ? "evaluator-timeout" : "evaluator-failure",
      message: timeout
        ? "The schema evaluator exceeded its deadline."
        : implementation,
      location: null,
    },
  };
}

class NodeOwner extends Managed {
  constructor(raw: WasmSchemaNode) {
    super(raw);
  }
}
// Workers only see descriptors. Original Rust owners stay in their creating
// instance and repeated queries for one node share a single retained handle.
class Environment {
  private nodes: NodeOwner[] = [];
  private ids = new Map<string, number>();
  describe(raw: WasmSchemaNode): NodeDescriptor {
    const owner = new NodeOwner(raw);
    let retained = false;
    try {
      const meta = decode<Omit<NodeDescriptor, "id">>(
        wasmCall(() => raw.metadata()),
      );
      const key = JSON.stringify(meta.origin);
      const existing = this.ids.get(key);
      if (existing !== undefined) return { ...meta, id: existing };
      const id = this.nodes.length;
      this.ids.set(key, id);
      this.nodes.push(owner);
      retained = true;
      return { ...meta, id };
    } finally {
      if (!retained) owner.dispose();
    }
  }
  query(id: number, operation: string, arg: string): unknown {
    const raw = handle<WasmSchemaNode>(this.nodes[id]);
    try {
      switch (operation) {
        case "value":
          return wasmCall(() => raw.value());
        case "source":
          return wasmCall(() => raw.source());
        case "subschema":
          return {
            status: "located",
            target: this.describe(
              wasmCall(() => raw.subschema(JSON.stringify(arg))),
            ),
          };
        case "dynamicAnchor": {
          const node = wasmCall(() => raw.dynamicAnchor(scalar(arg)));
          return {
            status: "located",
            target: node ? this.describe(node) : null,
          };
        }
        case "resolve": {
          const target = wasmCall(() => raw.resolve(scalar(arg)));
          try {
            const dynamicAnchor =
              wasmCall(() => target.dynamicAnchor()) ?? null;
            const schema = this.describe(wasmCall(() => target.node()));
            return { status: "located", target: { schema, dynamicAnchor } };
          } finally {
            freeRaw(target);
          }
        }
        default:
          throw new Error();
      }
    } catch (error) {
      if (typeof error !== "string") throw error;
      return { status: "unresolved", ...decode<object>(error) };
    }
  }
  dispose() {
    for (const node of this.nodes) node.dispose();
    this.nodes.length = 0;
    this.ids.clear();
  }
}

type Reply =
  | { ready: true }
  | { failure: PreparationFailure }
  | { value: ValueOutcome }
  | { failed: true };
type WorkerHandle = {
  terminate(): unknown;
  postMessage(port: MessagePort, transfer: MessagePort[]): void;
};
async function launch(failed: () => void): Promise<WorkerHandle> {
  const url = new URL("./evaluator-worker.js", import.meta.url);
  if (typeof Worker === "function") {
    const worker = new Worker(url, { type: "module" });
    worker.onerror = failed;
    return worker;
  }
  const builtin = "node:worker_threads";
  const { Worker: NodeWorker } = await import(builtin);
  const worker = new NodeWorker(url, { execArgv: [] });
  worker.on("error", failed);
  worker.on("exit", failed);
  return worker;
}

class Session {
  private readonly channel = new MessageChannel();
  private worker?: WorkerHandle;
  private stopped = false;
  private owners = 0;
  private closeWhenIdle = false;
  retain() {
    ++this.owners;
  }
  release(collected = false) {
    if (--this.owners !== 0) return;
    // A caller can await a check after dropping its last handle. Explicit
    // disposal cancels outstanding calls, while collection lets them finish.
    if (collected && this.pending.size) this.closeWhenIdle = true;
    else this.close();
  }
  private next = 0;
  private pending = new Map<number, (reply: Reply | Stop) => void>();
  constructor(
    private readonly environment: Environment,
    private readonly timeout: number,
  ) {
    this.channel.port1.onmessage = ({ data }) => {
      if (this.stopped) return;
      if (data.query === undefined) this.pending.get(data.id)?.(data);
      else {
        try {
          const result = environment.query(data.id, data.operation, data.arg);
          this.channel.port1.postMessage({ query: data.query, result });
        } catch {
          this.close("implementation");
        }
      }
    };
    this.channel.port1.onmessageerror = () => this.close("implementation");
  }
  async start() {
    try {
      const worker = await launch(() => this.close("implementation"));
      if (this.stopped) {
        worker.terminate();
        return;
      }
      this.worker = worker;
      worker.postMessage(this.channel.port2, [this.channel.port2]);
    } catch {
      this.close("implementation");
    }
  }
  call(message: object, signal?: AbortSignal): Promise<Reply | Stop> {
    if (isAborted(signal)) return Promise.resolve("cancelled");
    if (this.stopped) return Promise.resolve("implementation");
    return new Promise((resolve) => {
      const id = this.next++;
      const deadline = performance.now() + this.timeout;
      const abort = () => this.close("cancelled", id);
      let detach: (() => void) | undefined;
      const timer = setTimeout(
        () => this.close("limit-exceeded", id),
        this.timeout,
      );
      this.pending.set(id, (reply) => {
        if (typeof reply !== "string" && performance.now() >= deadline) {
          this.close("limit-exceeded", id);
          return;
        }
        clearTimeout(timer);
        detach?.();
        this.pending.delete(id);
        resolve(reply);
        if (this.closeWhenIdle && !this.pending.size) this.close();
      });
      try {
        if (signal) {
          detach = observeAbort(signal, abort);
          // A synchronous notice can close this call during registration.
          if (this.stopped) {
            detach();
            return;
          }
        }
        this.channel.port1.postMessage({ ...message, id });
      } catch {
        this.close("implementation");
      }
    });
  }
  close(reason: Stop = "implementation", interrupted?: number) {
    if (this.stopped) return;
    this.stopped = true;
    for (const [id, finish] of this.pending)
      finish(id === interrupted ? reason : "implementation");
    this.channel.port1.close();
    this.channel.port2.close();
    this.worker?.terminate();
    this.environment.dispose();
  }
}

const finalizer =
  typeof FinalizationRegistry === "function"
    ? new FinalizationRegistry<Session>((session) => session.release(true))
    : undefined;

/** An independently prepared application validator. Calls on its dedicated worker run in order. Dispose to release the worker and its original schema environment. */
export class WorkerPreparedSchema {
  private readonly born = generation;
  private session?: Session;
  private constructor(session: Session) {
    this.session = session;
    session.retain();
    finalizer?.register(this, session, this);
  }
  /** Whether this owner was released or its original Wasm instance was replaced. */
  get disposed(): boolean {
    return !this.session || this.born !== generation;
  }
  /** Retain another owner of the same worker and its local validator state. */
  retain(): WorkerPreparedSchema {
    return new WorkerPreparedSchema(this.active());
  }
  /** @internal */
  static from(session: Session) {
    return new WorkerPreparedSchema(session);
  }
  /** Release this owner. Releasing the last owner terminates the worker and settles outstanding calls. */
  dispose() {
    finalizer?.unregister(this);
    this.session?.release();
    this.session = undefined;
  }
  /** Release this validator at the end of a using scope. */
  [Symbol.dispose]() {
    this.dispose();
  }
  private active() {
    requireUsable();
    if (!this.session || this.born !== generation)
      throw new SdkError(
        "disposed-handle",
        "This SDK handle has been disposed.",
      );
    return this.session;
  }
  /** Admit ordinary JSON before asking the worker for a verdict. */
  evaluate(
    value: Exclude<JsonInput, ExactJson>,
    options?: WorkOptions,
  ): Promise<ValueCheck>;
  /** Evaluate an admitted exact input, preserving the four value outcomes. */
  evaluate(value: ExactJson, options?: WorkOptions): Promise<ValueOutcome>;
  /** Admit ordinary JSON and evaluate it in the worker. */
  evaluate(value: JsonInput, options?: WorkOptions): Promise<ValueCheck>;
  evaluate(value: JsonInput, options: WorkOptions = {}) {
    return this.check(value, options, "outcome");
  }
  /** Admit ordinary JSON before asking the worker for diagnostics. */
  explain(
    value: Exclude<JsonInput, ExactJson>,
    options?: WorkOptions,
  ): Promise<ValueCheck>;
  /** Request an explanation at original instance and schema coordinates. */
  explain(value: ExactJson, options?: WorkOptions): Promise<ValueOutcome>;
  /** Admit ordinary input before requesting failure diagnostics. */
  explain(value: JsonInput, options?: WorkOptions): Promise<ValueCheck>;
  explain(value: JsonInput, options: WorkOptions = {}) {
    return this.check(value, options, "explain");
  }
  /** Admit exact JSON text or bytes before evaluating the value. */
  evaluateJson(value: ExactInput, options: WorkOptions = {}) {
    return this.checkJson(value, options, "outcome");
  }
  /** Admit exact JSON text or bytes before requesting an explanation. */
  explainJson(value: ExactInput, options: WorkOptions = {}) {
    return this.checkJson(value, options, "explain");
  }
  private async checkJson(
    input: ExactInput,
    options: WorkOptions,
    detail: "outcome" | "explain",
  ): Promise<JsonCheck> {
    this.active();
    const signal = workSignal(options);
    this.active();
    const result = parseJson(input);
    if (result.status !== "parsed") return result;
    try {
      return this.run(result.value, signal, detail);
    } finally {
      result.value.dispose();
    }
  }
  private async check(
    value: JsonInput,
    options: WorkOptions,
    detail: "outcome" | "explain",
  ): Promise<ValueCheck> {
    this.active();
    if (isExact(value)) jsonRaw(value);
    const signal = workSignal(options);
    this.active();
    if (isAborted(signal)) return cancelledValue();
    if (isExact(value)) return this.run(value, signal, detail);
    const admitted = admitOrdinary(value);
    if (!(admitted instanceof ExactJson)) return admitted;
    try {
      return this.run(admitted, signal, detail);
    } finally {
      admitted.dispose();
    }
  }
  private async run(
    value: ExactJson,
    signal: AbortSignal | undefined,
    detail: "outcome" | "explain",
  ): Promise<ValueOutcome> {
    const session = this.active();
    const cancelled = isAborted(signal);
    const stopped = wasmCall(() => jsonRaw(value).valuePrecheck(cancelled));
    if (stopped !== undefined) return decode<ValueOutcome>(stopped);
    const reply = await session.call({ value: value.text, detail }, signal);
    return typeof reply === "string"
      ? declined(reply)
      : "value" in reply
        ? reply.value
        : declined("implementation");
  }
}

async function prepareWorker(
  module: string,
  timeout: number,
  request: PreparationRequest<never>,
): Promise<SchemaPreparation<WorkerPreparedSchema>> {
  const { root, resources, settings, signal } = request;
  if (request.limits !== undefined)
    throw new SdkError(
      "invalid-work-options",
      "Set preparationLimits on prepare() and timeoutMs on workerEvaluator().",
    );
  if (isAborted(signal))
    return { status: "refused", failure: refused("cancelled") };
  const empty = resources === undefined ? new ExternalSchemas() : undefined;
  const environment = new Environment();
  let descriptor;
  try {
    const external = resourceRaw(resources ?? empty!);
    const raw = wasmCall(() =>
      typeof root === "string"
        ? external.environment(root, settings)
        : schemaRaw(root).environment(external, settings),
    );
    descriptor = environment.describe(raw);
  } catch (error) {
    environment.dispose();
    if (typeof error !== "string") throw error;
    return { status: "refused", failure: decode<PreparationFailure>(error) };
  } finally {
    empty?.dispose();
  }
  const limits: PreparationLimits = {
    ...preparationLimits(),
    ...(settings && decode<Partial<PreparationLimits>>(settings)),
  };
  let session: Session;
  try {
    session = new Session(environment, timeout);
  } catch {
    environment.dispose();
    return { status: "refused", failure: refused("implementation") };
  }
  const attempt = session.call(
    { module, root: descriptor, limits, engine: initializedModule() },
    signal,
  );
  void session.start();
  const reply = await attempt;
  if (typeof reply !== "string" && "ready" in reply)
    return { status: "ready", schema: WorkerPreparedSchema.from(session) };
  session.close();
  return {
    status: "refused",
    failure:
      typeof reply === "string"
        ? refused(reply)
        : "failure" in reply
          ? reply.failure
          : refused("implementation"),
  };
}

/** Select an application module exporting SchemaEvaluator.prepare. timeoutMs bounds each worker call including module startup and queueing. An elapsed deadline or in-flight abort terminates this validator's worker; prepare again to retry. */
export function workerEvaluator(
  module: URL,
  options: {
    /** Positive wall-clock allowance for one worker call, in milliseconds (maximum 2147483647). */
    timeoutMs: number;
  },
): Evaluator<never, Promise<SchemaPreparation<WorkerPreparedSchema>>> {
  const url = module.href,
    timeout = options.timeoutMs;
  if (!Number.isInteger(timeout) || timeout < 1 || timeout > 2147483647)
    throw new SdkError(
      "invalid-work-options",
      "Evaluator timeoutMs must be an integer from 1 to 2147483647.",
    );
  return Evaluator.from((request) => prepareWorker(url, timeout, request));
}
