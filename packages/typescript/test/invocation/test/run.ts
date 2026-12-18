/**
 * Node entry, from packages/typescript: `node test/invocation/test/run.ts [filter]`
 * (Node type stripping; see ../README.md). Uses no Node module; the exit
 * status is set through `globalThis.process` only when that host object exists.
 */
import { report, run } from "./suite.ts";

type HostProcess = { argv?: string[]; exitCode?: number };
const host = (globalThis as { process?: HostProcess }).process;

const results = await run(host?.argv?.[2]);
console.log(report(results));
if (host !== undefined)
  host.exitCode = results.every((r) => r.ok) && results.length > 0 ? 0 : 1;
