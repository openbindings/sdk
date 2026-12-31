// Fragments give the worker a separate ESM binding instance of the same asset.
declare module "*#worker-checks" {
  export default function init(options: {
    module_or_path: WebAssembly.Module;
  }): Promise<unknown>;
  export function initializeRuntime(): void;
  type Bridge = typeof import("./wasm/core/openbindings_wasm.js");
  export const workerLabel: Bridge["workerLabel"];
  export const workerPointer: Bridge["workerPointer"];
  export const workerIndex: Bridge["workerIndex"];
  export const diagnosticToken: Bridge["diagnosticToken"];
  export const workerDiagnostics: Bridge["workerDiagnostics"];
  export const workerFailureDetail: Bridge["workerFailureDetail"];
}
