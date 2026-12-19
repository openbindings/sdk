/** Registers every test. Import once from any host entry point. */
import "./unit.ts";
import "./scenarios.ts";

export { report, run, type TestResult } from "./harness.ts";
