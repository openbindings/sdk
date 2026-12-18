/**
 * Browser module entry, loaded by harness/browser.html from the JavaScript that
 * tsconfig.browser.json emits beside the sources, so relative imports of
 * packages/typescript/dist resolve unchanged. It also works in a dedicated
 * Worker: `runInBrowser()` returns results.
 */
import { report, run, type TestResult } from "../test/suite.ts";

export async function runInBrowser(
  filter?: string,
): Promise<readonly TestResult[]> {
  const results = await run(filter);
  const text = report(results);
  console.log(text);
  const target =
    typeof document === "undefined" ? null : document.getElementById("results");
  if (target !== null) {
    target.textContent = text;
    target.dataset["status"] = results.every((r) => r.ok) ? "passed" : "failed";
  }
  return results;
}

if (typeof document !== "undefined") {
  void runInBrowser(
    new URLSearchParams(location.search).get("filter") ?? undefined,
  );
}
