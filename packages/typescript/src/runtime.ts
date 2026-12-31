/** Explicit host initialization for the Rust/Wasm engine. */
import type * as Core from "./wasm/core/openbindings_wasm.js";
import {
  SdkError,
  recovered,
  requireUsable,
  trapped,
  wasmFailure,
} from "./diagnostics.js";

/** @internal Shared operations of the single initialized Wasm instance. */
export let wasm: Pick<
  typeof Core,
  Exclude<keyof typeof Core, "default" | "initSync">
>;
let withEvaluator = false;

/** @internal Select the asset for implicit initialization before the first call. */
export function selectDefaultEvaluator(): void {
  withEvaluator = true;
}

function asset(): URL {
  return withEvaluator
    ? new URL("./wasm/openbindings_wasm_bg.wasm", import.meta.url)
    : new URL("./wasm/core/openbindings_wasm_bg.wasm", import.meta.url);
}
/** Host input for WebAssembly initialization. A compiled module or bytes avoids fetching; URL/string/Request inputs and the default initializer may use host loading. Schema interpretation and evaluation perform no resource I/O. */
export type WasmInput =
  | BufferSource
  | WebAssembly.Module
  | Response
  | Request
  | URL
  | string;

let initialization: Promise<void> | undefined;
let compiledModule: WebAssembly.Module | undefined;
// A trap in the very first start may have consumed a Response. A retry can
// use its compiled module or explicitly supply corrected bootstrap input.
let bootstrapRetry: WebAssembly.Module | undefined;
let ready = false;

/** Initialize before using SDK APIs. Concurrent calls share one promise. After an SDK wasm-trap, call again to start a fresh instance from the last successfully initialized module. Input is awaited only while no module is established; a call that joins a pending initialization, or follows a successful start, ignores its input without awaiting it. Reacquire all owners after recovery. A trap during the first start can retry its compiled module or accept corrected bootstrap input. Failed initialization can be retried. Requires host crypto.getRandomValues (request-scoped hosts should call inside a request). Without input, Node reads the installed Wasm asset from disk and browsers fetch the module-relative asset. Supplying bytes/module bypasses default loading. */
export function initialize(
  input?: WasmInput | Promise<WasmInput>,
): Promise<void> {
  if (ready && trapped) {
    ready = false;
    initialization = undefined;
  }
  return (initialization ??= (async () => {
    // Always yield before changing the glue. A reentrant caller can request
    // recovery while a synchronous operation is still unwinding.
    let module = await (compiledModule ?? input ?? bootstrapRetry);
    if (trapped) wasm?.discardInstance();
    // Check before entering Rust: the engine's randomized hash tables require
    // host entropy, and some hosts only permit it inside a request handler.
    try {
      globalThis.crypto.getRandomValues(new Uint8Array(1));
    } catch {
      throw new SdkError(
        "host-entropy-unavailable",
        "The host must permit crypto.getRandomValues during initialization. In request-scoped hosts such as workerd, call initialize() inside a request handler.",
      );
    }
    if (
      module === undefined &&
      (globalThis as { process?: { versions?: { node?: string } } }).process
        ?.versions?.node
    ) {
      // Keep Node loading lazy so browsers and explicit-input hosts need no
      // Node builtins. Resolve from this installed module, never the caller's cwd.
      const builtin = "node:fs/promises";
      const { readFile } = (await import(builtin)) as {
        readFile(path: URL): Promise<Uint8Array<ArrayBuffer>>;
      };
      module = await readFile(asset());
    }
    const compiled = compiledModule ?? (await packageModule(module));
    const full = WebAssembly.Module.exports(compiled).some(
      ({ name }) => name === "evaluatorLimits",
    );
    const [bindings, { default: signature }] = full
      ? await Promise.all([
          import("./wasm/openbindings_wasm.js"),
          import("./wasm/openbindings_wasm_signature.js"),
        ])
      : await Promise.all([
          import("./wasm/core/openbindings_wasm.js"),
          import("./wasm/core/openbindings_wasm_signature.js"),
        ]);
    checkSignature(compiled, signature);
    wasm = bindings;
    try {
      await bindings.default({ module_or_path: compiled });
      // Keep the public trap guard up until the replacement has host entropy.
      wasm.initializeRuntime();
    } catch (error) {
      wasm.discardInstance(); // start can fail after bindgen installs exports
      if (!compiledModule && error instanceof WebAssembly.RuntimeError)
        bootstrapRetry = compiled;
      throw wasmFailure(error);
    }
    compiledModule = compiled;
    bootstrapRetry = undefined;
    if (trapped) recovered();
    ready = true;
  })().catch((error) => {
    initialization = undefined;
    if (error instanceof SdkError) throw error;
    const failure = new SdkError(
      "wasm-initialization",
      "Unable to initialize the OpenBindings WebAssembly module.",
    );
    Object.defineProperty(failure, "cause", {
      value: error,
      configurable: true,
    });
    throw failure;
  }));
}

/**
 * Compile initialization input before selecting its matching bindings. URL, string and
 * Request inputs are fetched, and a Response compiles as a stream when served as
 * application/wasm.
 */
async function packageModule(
  input: WasmInput | undefined,
): Promise<WebAssembly.Module> {
  let source: WasmInput = input ?? asset();
  if (
    typeof source === "string" ||
    source instanceof URL ||
    (typeof Request === "function" && source instanceof Request)
  )
    source = await fetch(source);
  let module: WebAssembly.Module;
  if (Object.prototype.toString.call(source) === "[object WebAssembly.Module]")
    module = source as WebAssembly.Module;
  else if (typeof Response === "function" && source instanceof Response) {
    if (!source.ok)
      throw new Error("Unable to fetch the OpenBindings WebAssembly module.");
    module =
      typeof WebAssembly.compileStreaming === "function" &&
      source.headers.get("Content-Type")?.trim().toLowerCase() ===
        "application/wasm"
        ? await WebAssembly.compileStreaming(source)
        : await WebAssembly.compile(await source.arrayBuffer());
  } else module = await WebAssembly.compile(source as BufferSource);
  return module;
}

function checkSignature(
  module: WebAssembly.Module,
  signature: readonly (readonly string[])[],
) {
  const entries = [
    ...WebAssembly.Module.imports(module).map(({ module, name, kind }) =>
      JSON.stringify(["import", kind, module, name]),
    ),
    ...WebAssembly.Module.exports(module).map(({ name, kind }) =>
      JSON.stringify(["export", kind, name]),
    ),
  ].sort();
  if (
    entries.length !== signature.length ||
    entries.some((entry, index) => entry !== JSON.stringify(signature[index]))
  )
    throw new SdkError(
      "wasm-initialization",
      "the supplied module is not this package's: its imports and exports differ from those its bindings were generated for",
    );
}

/** @internal */
export function requireReady(): void {
  requireUsable();
  if (!ready)
    throw new SdkError(
      "not-initialized",
      "Call and await initialize() before using the SDK.",
    );
}

/** @internal Clone the already compiled module to a dedicated evaluator worker. */
export function initializedModule(): WebAssembly.Module {
  requireReady();
  return compiledModule!;
}
