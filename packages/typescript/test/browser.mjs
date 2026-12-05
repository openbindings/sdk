import fs from "node:fs/promises";
import http from "node:http";
import path from "node:path";
import crypto from "node:crypto";
import { fileURLToPath } from "node:url";
import { chromium, webkit } from "playwright-core";
import { runtimeFiles } from "../scripts/wasm-artifacts.mjs";
import { firstUsePage, firstUseLoadingFailures } from "./first-use-browser.mjs";
import { discoveryPage } from "./discovery-browser.mjs";
import { editorPage } from "./editor-browser.mjs";
import {
  usingExampleFiles,
  usingExamplesPage,
} from "./using-examples-browser.mjs";
const packageRoot = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
);
const root = path.resolve(packageRoot, "../..");
const engine = process.argv[2] ?? "chromium";
const id = crypto.randomUUID(),
  output =
    process.env.OB_BROWSER_OUTPUT ??
    path.join(root, "tools/qualification/hosts", engine);
await fs.mkdir(output, { recursive: true });
const requests = JSON.parse(
  await fs.readFile(
    process.env.OB_BROWSER_REQUESTS ??
      path.join(root, "tools/qualification/corpus/browser-requests.json"),
    "utf8",
  ),
);
const files = new Map();
await usingExampleFiles(packageRoot, files);
for (const name of await runtimeFiles(packageRoot)) {
  const bytes = await fs.readFile(path.join(packageRoot, "dist", name));
  files.set(
    "/conformant-contracts.mjs",
    await fs.readFile(path.join(packageRoot, "test/conformant-contracts.mjs")),
  );
  files.set(
    "/using/conformant-contracts.mjs",
    await fs.readFile(path.join(packageRoot, "test/conformant-contracts.mjs")),
  );
  files.set("/dist/" + name, bytes); // match the installed package layout
}
for (const name of [
  "true-only.mjs",
  "first-use.html",
  "first-use.mjs",
  "editor.html",
  "editor.mjs",
  "editor-worker.mjs",
  "worker-owner.mjs",
  "worker-view.mjs",
])
  files.set(
    "/examples/" + name,
    await fs.readFile(path.join(packageRoot, "examples", name)),
  );
files.set(
  "/fixed-diagnostic-cases.mjs",
  await fs.readFile(path.join(packageRoot, "test/fixed-diagnostic-cases.mjs")),
);
files.set(
  "/diagnostic-budget-cases.mjs",
  await fs.readFile(path.join(packageRoot, "test/diagnostic-budget-cases.mjs")),
);
files.set(
  "/observer.mjs",
  await fs.readFile(
    path.join(root, "tools/qualification/replay/sdk-observe.mjs"),
  ),
);
files.set(
  "/execution-frames.mjs",
  await fs.readFile(path.join(packageRoot, "test/execution-frames.mjs")),
);
files.set(
  "/compiled-depth.mjs",
  await fs.readFile(path.join(packageRoot, "test/compiled-depth.mjs")),
);
files.set(
  "/reference-preparation.mjs",
  await fs.readFile(path.join(packageRoot, "test/reference-preparation.mjs")),
);
files.set(
  "/syntax-facts.mjs",
  await fs.readFile(path.join(packageRoot, "test/syntax-facts.mjs")),
);
files.set(
  "/pattern-cache.mjs",
  await fs.readFile(path.join(packageRoot, "test/pattern-cache.mjs")),
);
files.set(
  "/exact-pointers.mjs",
  await fs.readFile(path.join(packageRoot, "test/exact-pointers.mjs")),
);
files.set(
  "/original-explain.mjs",
  await fs.readFile(path.join(packageRoot, "test/original-explain.mjs")),
);
files.set(
  "/original-explain-controls.json",
  await fs.readFile(
    path.join(
      root,
      "crates/openbindings-json-schema-evaluator/src/semantic/explain/controls.json",
    ),
  ),
);
files.set(
  "/syntax-facts-input.json",
  await fs.readFile(
    path.join(
      root,
      "crates/openbindings-json-schema-evaluator/src/semantic/construction/shared-meta-input.json",
    ),
  ),
);
files.set(
  "/diagnostic-budget-worker.mjs",
  Buffer.from(`
import * as sdk from "/dist/index.js";
import { diagnosticBudgetCases } from "/diagnostic-budget-cases.mjs";
try { await sdk.initialize(); self.postMessage(diagnosticBudgetCases(sdk)); }
catch (error) { self.postMessage({ error: String(error) }); }
`),
);
const server = http.createServer((req, res) => {
  if (req.url === "/") {
    res.setHeader("Content-Type", "text/html");
    res.end(`<title>${id}</title>`);
  } else if (files.has(req.url)) {
    res.setHeader(
      "Content-Type",
      req.url.endsWith(".wasm")
        ? "application/wasm"
        : req.url.endsWith(".html")
          ? "text/html"
          : "text/javascript",
    );
    res.end(files.get(req.url));
  } else {
    res.statusCode = 404;
    res.end();
  }
});
let browser;
try {
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  browser = await { chromium, webkit }[engine].launch({
    headless: true,
    ...(engine === "chromium" && process.env.CHROMIUM_EXECUTABLE
      ? { executablePath: process.env.CHROMIUM_EXECUTABLE }
      : {}),
  });
  const page = await browser.newPage();
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  if ((await page.title()) !== id) throw Error("fresh host identity");
  const result = await page.evaluate(
    async ({ requests }) => {
      const sdk = await import("/dist/index.js"),
        { observe } = await import("/observer.mjs"),
        { fixedDiagnosticCases } = await import("/fixed-diagnostic-cases.mjs"),
        { diagnosticBudgetCases } = await import(
          "/diagnostic-budget-cases.mjs"
        );
      const { defaultEvaluator } = await import(
        "/dist/json-schema-evaluator.js"
      );
      const { executionFrameCases } = await import("/execution-frames.mjs");
      const { compiledDepthCases } = await import("/compiled-depth.mjs");
      const { referencePreparationCases } = await import(
        "/reference-preparation.mjs"
      );
      const { syntaxFactCases } = await import("/syntax-facts.mjs");
      const syntaxInput = await (
        await fetch("/syntax-facts-input.json")
      ).json();
      await sdk.initialize();
      // A public operation read exercises the generated inline-JavaScript module.
      const parsed = sdk.Document.parse(
        '{"openbindings":"0.2.0","operations":{"run":{"description":"snippet record","aliases":["alias"],"tags":["tag"]}}}',
      );
      if (parsed.status !== "parsed") throw Error("operation document parse");
      try {
        const checked = parsed.value.validate();
        if (checked.status !== "conformant")
          throw Error("operation document validation");
        try {
          const record = checked.document.operation("run");
          if (
            JSON.stringify(record) !==
              JSON.stringify({
                key: "run",
                description: "snippet record",
                aliases: ["alias"],
                tags: ["tag"],
              }) ||
            !Object.isFrozen(record) ||
            !Object.isFrozen(record.aliases) ||
            !Object.isFrozen(record.tags)
          )
            throw Error("operation record transport");
        } finally {
          checked.document.dispose();
        }
      } finally {
        parsed.value.dispose();
      }
      const run = (list) =>
        list.map((request) => {
          try {
            return observe(sdk, request, defaultEvaluator);
          } catch (error) {
            return { id: request.id, executed: false, error: String(error) };
          }
        });
      return {
        openbindings: run(requests.openbindings),
        suite: run(requests.suite),
        executionFrames: executionFrameCases(sdk),
        compiledDepth: compiledDepthCases(sdk),
        referencePreparation: referencePreparationCases(sdk),
        syntaxFacts: syntaxFactCases(sdk, syntaxInput),
        originalExplain: (
          await import("/original-explain.mjs")
        ).originalExplainCases(
          sdk,
          await (await fetch("/original-explain-controls.json")).json(),
          await import("/dist/testing.js"),
        ),
        exactPointers: (await import("/exact-pointers.mjs")).exactPointerCases(
          sdk,
        ),
        patternCaches: (await import("/pattern-cache.mjs")).patternCacheCases(
          sdk,
        ),
        fixedDiagnostics: fixedDiagnosticCases(sdk),
        ...diagnosticBudgetCases(sdk),
      };
    },
    { requests },
  );
  await page.evaluate(async () => {
    const sdk = await import("/dist/index.js");
    const value = sdk.ExactJson.from(true);
    const resources = new sdk.ExternalSchemas([["urn:app:schema", value]]);
    try {
      const evaluator = sdk.workerEvaluator(
        new URL("/examples/true-only.mjs", location.href),
        { timeoutMs: 5000 },
      );
      const ready = await resources.prepare("urn:app:schema", evaluator);
      if (ready.status !== "ready")
        throw Error("Application evaluator refused true.");
      try {
        if (
          (await ready.schema.evaluateJson("9007199254740993")).status !==
          "satisfies"
        )
          throw Error("Application evaluator returned the wrong verdict.");
      } finally {
        ready.schema.dispose();
      }
    } finally {
      resources.dispose();
      value.dispose();
    }
  });
  result.diagnosticBudgetWorker = await page.evaluate(
    () =>
      new Promise((resolve, reject) => {
        const worker = new Worker("/diagnostic-budget-worker.mjs", {
          type: "module",
        });
        worker.onmessage = ({ data }) => {
          worker.terminate();
          if (data.error) reject(new Error(data.error));
          else resolve(data);
        };
        worker.onerror = (error) => {
          worker.terminate();
          reject(new Error(error.message));
        };
      }),
  );
  await discoveryPage(browser, `http://127.0.0.1:${server.address().port}`);
  const exampleUrl = `http://127.0.0.1:${server.address().port}/examples/first-use.html`;
  const firstUse = await firstUsePage(browser, exampleUrl);
  const loadingFailures = await firstUseLoadingFailures(browser, exampleUrl);
  const editor = await editorPage(
    browser,
    new URL("./editor.html", exampleUrl).href,
  );
  const usingExamples = await usingExamplesPage(
    browser,
    new URL("../using/index.html", exampleUrl).href,
  );
  await fs.writeFile(
    path.join(output, "editor.json"),
    JSON.stringify(editor, null, 2),
  );
  await fs.writeFile(
    path.join(output, "first-use.json"),
    JSON.stringify(
      {
        ...firstUse,
        fixedDiagnostics: result.fixedDiagnostics,
        diagnosticBudget: result.diagnosticBudget,
        diagnosticBudgetWorker: result.diagnosticBudgetWorker,
        loadingFailures,
        usingExamples,
      },
      null,
      2,
    ),
  );
  await fs.writeFile(
    path.join(output, "openbindings.json"),
    JSON.stringify(result.openbindings, null, 2),
  );
  await fs.writeFile(
    path.join(output, "evaluator.json"),
    JSON.stringify(result.suite, null, 2),
  );
  await fs.writeFile(
    path.join(output, "execution-frames.json"),
    JSON.stringify(result.executionFrames, null, 2),
  );
  await fs.writeFile(
    path.join(output, "compiled-depth.json"),
    JSON.stringify(result.compiledDepth, null, 2),
  );
  await fs.writeFile(
    path.join(output, "reference-preparation.json"),
    JSON.stringify(result.referencePreparation, null, 2),
  );
  await fs.writeFile(
    path.join(output, "syntax-facts.json"),
    JSON.stringify(result.syntaxFacts, null, 2),
  );
  await fs.writeFile(
    path.join(output, "pattern-cache.json"),
    JSON.stringify(result.patternCaches, null, 2),
  );
  await fs.writeFile(
    path.join(output, "exact-pointers.json"),
    JSON.stringify(result.exactPointers, null, 2),
  );
  await fs.writeFile(
    path.join(output, "original-explain.json"),
    JSON.stringify(result.originalExplain, null, 2),
  );
  await fs.writeFile(
    path.join(output, "host.json"),
    JSON.stringify(
      {
        engine,
        browserVersion: browser.version(),
        assets: Object.fromEntries(
          [...files].map(([name, bytes]) => [
            name,
            crypto.createHash("sha256").update(bytes).digest("hex"),
          ]),
        ),
      },
      null,
      2,
    ),
  );
  console.log(
    `${engine}: observed ${result.openbindings.length} OpenBindings cases and ${result.suite.length} evaluator groups; run the independent judge next.`,
  );
  if ([...result.openbindings, ...result.suite].some((row) => !row.executed))
    process.exitCode = 1;
} finally {
  if (browser) await browser.close();
  await new Promise((resolve) => server.close(resolve));
}
