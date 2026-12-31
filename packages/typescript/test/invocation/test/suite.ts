import { initialize } from "../../../dist/index.js";
import { run as runTests } from "./harness.ts";

export { report, type TestResult } from "./harness.ts";

/** The fixture kind and routing view parse JSON during module evaluation. */
export async function run(filter?: string, module?: WebAssembly.Module) {
  await initialize(module);
  await import("./unit.ts");
  await import("./scenarios.ts");
  return runTests(filter);
}
