import ts from "typescript";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  copyFileSync,
  mkdtempSync,
  realpathSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import {
  discoverySnippet,
  evaluatorSnippet,
  firstUseJavaScriptSnippet,
  firstUseSnippet,
} from "./readme-snippet.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const temporary = realpathSync(
  mkdtempSync(join(tmpdir(), "openbindings-package-")),
);
const npm = process.platform === "win32" ? "npm.cmd" : "npm";
try {
  const packed = JSON.parse(
    execFileSync(npm, ["pack", "--json", "--pack-destination", temporary], {
      cwd: root,
      encoding: "utf8",
    }),
  );
  assert.equal(packed.length, 1);
  for (const name of [
    "first-use.mjs",
    "first-use-node.mjs",
    "worker-parent-node.mjs",
    "worker-node.mjs",
    "first-use.html",
    "service-lifecycle.mjs",
    "inspect-edit.ts",
  ])
    assert(
      packed[0].files.some((file) => file.path === "examples/" + name),
      `Package must include the runnable ${name} example`,
    );
  // The JavaScript is tsc's unbundled output and the TypeScript sources are not
  // shipped, so the package carries no source maps that would name them.
  assert(
    !packed[0].files.some((file) => file.path.endsWith(".map")),
    "Package must not ship source maps",
  );
  // Invocation ships through its entry only, never a staged trial index.
  for (const name of ["dist/invocation/index.js", "dist/invocation/index.d.ts"])
    assert(
      !packed[0].files.some((file) => file.path === name),
      `Package must not ship ${name}`,
    );
  writeFileSync(
    join(temporary, "package.json"),
    JSON.stringify({ private: true, type: "module" }),
  );
  execFileSync(
    npm,
    [
      "install",
      "--ignore-scripts",
      "--no-audit",
      "--no-fund",
      "--no-package-lock",
      join(temporary, packed[0].filename),
    ],
    { cwd: temporary, stdio: "inherit" },
  );
  // Compile the exact TypeScript blocks delivered in the installed README.
  const installed = join(temporary, "node_modules/@openbindings/sdk");
  for (const file of packed[0].files.filter(({ path }) => path.endsWith(".js")))
    assert.doesNotMatch(
      readFileSync(join(installed, file.path), "utf8"),
      /sourceMappingURL/,
      `${file.path} must not reference a source map`,
    );
  const readme = readFileSync(join(installed, "README.md"), "utf8");
  writeFileSync(join(temporary, "readme.mts"), firstUseSnippet(readme));
  writeFileSync(
    join(temporary, "first-use.mjs"),
    firstUseJavaScriptSnippet(readme),
  );
  writeFileSync(join(temporary, "discovery.mts"), discoverySnippet(readme));
  copyFileSync(
    join(installed, "examples/inspect-edit.ts"),
    join(temporary, "inspect-edit.ts"),
  );
  execFileSync(
    process.execPath,
    [
      join(root, "node_modules/typescript/bin/tsc"),
      "--strict",
      "--target",
      "ES2022",
      "--module",
      "NodeNext",
      "--moduleResolution",
      "NodeNext",
      "--lib",
      "ES2022,DOM,ESNext.Disposable",
      "--outDir",
      join(temporary, "readme-build"),
      join(temporary, "readme.mts"),
      join(temporary, "discovery.mts"),
      join(temporary, "inspect-edit.ts"),
    ],
    { cwd: temporary, stdio: "inherit" },
  );
  writeFileSync(
    join(temporary, "readme-runner.mjs"),
    `
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { initialize } from "@openbindings/sdk";
await initialize(await readFile(new URL(import.meta.resolve("@openbindings/sdk/openbindings.wasm"))));
for (const path of ["./readme-build/readme.mjs", "./first-use.mjs"]) {
  const results = [];
  const log = console.log;
  try {
    console.log = (result) => results.push(JSON.parse(result));
    await import(path);
  } finally {
    console.log = log;
  }
  assert.equal(results.length, 2);
  assert.equal(results[0].result.status, "satisfies");
  const failure = results[1].result;
  assert.equal(failure.status, "fails");
  assert.equal(failure.problemsComplete, true);
  assert.equal(failure.problems[0].instance, "");
  assert.equal(failure.problems[0].code, "type");
  assert.deepEqual(failure.problems[0].details, { kind: "type", expected: ["integer"] });
}
console.log("Installed README TypeScript and JavaScript first-use blocks ran verbatim.");
`,
  );
  execFileSync(process.execPath, [join(temporary, "readme-runner.mjs")], {
    cwd: temporary,
    stdio: "inherit",
  });
  writeFileSync(
    join(temporary, "discovery-runner.mjs"),
    `
import assert from "node:assert/strict";
import { initialize } from "@openbindings/sdk";
import { liveStorageOwners } from "@openbindings/sdk/testing";
await initialize();
const baseline = liveStorageOwners();
const fetch = globalThis.fetch;
const log = console.log;
const cases = [
  [200, '{"openbindings":"0.2.0","operations":{"lookup":{}}}', "found a conformant document"],
  [200, '{"openbindings":"0.2.0","operations":{"lookup":{"$ref":"#/x-lookup"}},"x-lookup":{}}', "conformant, but discovery does not support its references"],
  [404, "", "absent (404)"],
  [401, "", "gated (401 or 403)"],
  [403, "", "gated (401 or 403)"],
  [0, "", "transport error: network"],
  [200, "{}", "discovery did not establish a conformant document"],
];
try {
  for (const [index, [status, body, expected]] of cases.entries()) {
    const messages = [];
    globalThis.fetch = async (url) => {
      assert.equal(url, "https://example.com/.well-known/openbindings");
      if (!status) throw new TypeError("simulated network failure");
      return new Response(body, { status });
    };
    console.log = (...args) => messages.push(args.join(" "));
    await import("./readme-build/discovery.mjs?case=" + index);
    assert.deepEqual(messages, [expected]);
    assert.equal(liveStorageOwners(), baseline, "Discovery example must release document owners");
  }
} finally {
  globalThis.fetch = fetch;
  console.log = log;
}
console.log("Installed README discovery block compiled and ran verbatim with simulated Fetch responses.");
`,
  );
  execFileSync(process.execPath, [join(temporary, "discovery-runner.mjs")], {
    cwd: temporary,
    stdio: "inherit",
  });
  for (const name of [
    "api-quality-cases.mjs",
    "fixed-diagnostic-cases.mjs",
    "diagnostic-policy-cases.mjs",
    "diagnostic-budget-cases.mjs",
    "diagnostic-details-cases.mjs",
    "inspect-edit-example-cases.mjs",
    "conformant-contracts.mjs",
  ]) {
    const filename = join(temporary, name);
    writeFileSync(
      filename,
      readFileSync(join(root, "test", name), "utf8")
        .replaceAll("../dist/testing.js", "@openbindings/sdk/testing")
        .replaceAll(
          "../dist/json-schema-evaluator.js",
          "@openbindings/sdk/json-schema-evaluator",
        ),
    );
  }
  writeFileSync(
    join(temporary, "worker-evaluator.mjs"),
    `
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { initialize, ExactJson, ExternalSchemas, workerEvaluator } from "@openbindings/sdk";
await initialize(await readFile(new URL(import.meta.resolve("@openbindings/sdk/core.wasm"))));
const module = new URL("./node_modules/@openbindings/sdk/examples/true-only.mjs", import.meta.url);
const value = ExactJson.from(true);
const resources = new ExternalSchemas([["urn:example", value]]);
try {
  const ready = await resources.prepare("urn:example", workerEvaluator(module, { timeoutMs: 5000 }));
  assert.equal(ready.status, "ready");
  try { assert.deepEqual(await ready.schema.evaluate(value), { status: "satisfies" }); }
  finally { ready.schema.dispose(); }
} finally { resources.dispose(); value.dispose(); }
`,
  );
  execFileSync(process.execPath, [join(temporary, "worker-evaluator.mjs")], {
    cwd: temporary,
    stdio: "inherit",
  });
  // The README block runs beside a copy of the module, as it tells the reader.
  copyFileSync(
    join(installed, "examples/true-only.mjs"),
    join(temporary, "true-only.mjs"),
  );
  writeFileSync(
    join(temporary, "application-evaluator.mjs"),
    evaluatorSnippet(readme),
  );
  assert.equal(
    execFileSync(
      process.execPath,
      [join(temporary, "application-evaluator.mjs")],
      { cwd: temporary, encoding: "utf8", timeout: 30_000 },
    ),
    "satisfies\n",
  );
  const declaration = readdirSync(join(installed, "dist"))
    .filter((name) => name.endsWith(".d.ts"))
    .sort()
    .map((name) => readFileSync(join(installed, "dist", name), "utf8"))
    .join("\n");
  assert(!readdirSync(join(installed, "dist")).includes("internal.js"));
  // Invocation must reach the shared runtime through package-local modules.
  const invocationGraph = new Set();
  const visit = (file) => {
    if (invocationGraph.has(file)) return;
    invocationGraph.add(file);
    if (file.startsWith(join(installed, "dist/wasm") + sep)) return;
    const text = readFileSync(file, "utf8");
    for (const { fileName: specifier } of ts.preProcessFile(text, true, true)
      .importedFiles) {
      assert.match(
        specifier,
        /^\.\.?\//,
        `${relative(installed, file)} imports ${specifier}`,
      );
      visit(join(dirname(file), specifier));
    }
  };
  visit(join(installed, "dist/invocation.js"));
  assert(
    invocationGraph.has(join(installed, "dist/runtime.js")),
    "Invocation must reach the SDK runtime",
  );
  for (const asset of ["wasm", "wasm/core"]) {
    const glue = readFileSync(
      join(installed, "dist", asset, "openbindings_wasm.js"),
      "utf8",
    );
    assert.match(glue, /export function scanInvocationJson\(/);
  }
  // Trial fixtures, scanner and frame codec stay out of the entry and its modules.
  const unshipped =
    /\b(?:loopback|Loopback\w*|admitInterface|admitAddress|admitCall|admitRequest|checkJson|objectMembers|MAX_DEPTH|POLL_CREDITS|FRAME_SLACK|(?:de|en)code\w*Frame)\b/;
  assert.doesNotMatch(
    readFileSync(join(installed, "dist/invocation.d.ts"), "utf8"),
    unshipped,
  );
  for (const name of readdirSync(join(installed, "dist/invocation")))
    assert.doesNotMatch(
      readFileSync(join(installed, "dist/invocation", name), "utf8"),
      /\bloopback\b|admitInterface/,
      `dist/invocation/${name} must not carry trial fixtures`,
    );
  assert.doesNotMatch(declaration, /interpretationCode/);
  assert.match(declaration, /readonly inputPointer: string \| null/);
  for (const name of [
    "Operation",
    "Binding",
    "Source",
    "Dependency",
    "Example",
  ]) {
    assert.match(declaration, new RegExp(`export interface ${name}\\b`));
    assert.doesNotMatch(
      declaration,
      new RegExp(`export declare class ${name}\\b`),
    );
  }
  writeFileSync(
    join(temporary, "consumer.mjs"),
    `
import assert from "node:assert/strict";
import { realpath } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import * as sdk from "@openbindings/sdk";
import * as http from "@openbindings/sdk/http-discovery";
import * as invocation from "@openbindings/sdk/invocation";
import * as testing from "@openbindings/sdk/testing";
import { apiQualityCases } from "./api-quality-cases.mjs";
import { fixedDiagnosticCases } from "./fixed-diagnostic-cases.mjs";
import { diagnosticPolicyCases } from "./diagnostic-policy-cases.mjs";
import { diagnosticBudgetCases } from "./diagnostic-budget-cases.mjs";
import { diagnosticDetailsCases } from "./diagnostic-details-cases.mjs";
import { inspectEditExampleCases } from "./inspect-edit-example-cases.mjs";
import * as inspectionEditing from "./readme-build/inspect-edit.js";
for (const name of ["Operation", "Binding", "Source", "Dependency", "Example"])
  assert(!Object.hasOwn(sdk, name), "Entry types have no runtime constructors");
assert(!Object.hasOwn(sdk, "liveStorageOwners"));
assert(!Object.hasOwn(http, "liveStorageOwners"));
assert.deepEqual(Object.keys(testing), ["liveStorageOwners"]);
assert.deepEqual(Object.keys(invocation), [
  "COMPLETE", "Context", "ContextChallenge", "DefaultOperationInvoker", "Invocation",
  "InvocationControl", "InvocationError", "InvocationInput", "InvocationOutput", "Json",
  "ProviderIo", "RemoteOperationInvoker", "SettledError", "errorOutcome", "interfaceView",
  "invocationLimits", "invokeBinding", "isBoundaryFailure", "preflightBinding",
  "serveOperationInvoker", "servePreflight",
]);
for (const name of Object.keys(invocation))
  assert(!Object.hasOwn(sdk, name), "The root entry must not re-export invocation's " + name);
assert.throws(() => testing.liveStorageOwners(), { code: "not-initialized" });
const { initialize, Document } = sdk;
const resolved = fileURLToPath(import.meta.resolve("@openbindings/sdk"));
assert.equal(await realpath(resolved), resolved, "Package must not resolve through a workspace symlink");
assert(resolved.startsWith(${JSON.stringify(join(temporary, "node_modules") + sep)}));
globalThis.fetch = () => { throw new Error("Node default initialization must not fetch"); };
const first = initialize();
assert.equal(first, initialize());
await first;
assert.equal(typeof testing.liveStorageOwners(), "number");
const parsed = Document.parse('{"openbindings":"0.2.0","operations":{"run":{}}}');
assert.equal(parsed.status, "parsed");
try {
  const checked = parsed.value.validate();
  assert.equal(checked.status, "conformant");
  checked.document.dispose();
} finally {
  parsed.value.dispose();
}
console.log(JSON.stringify({ installedPackage: true, ...await apiQualityCases(sdk, http), fixedDiagnostics: fixedDiagnosticCases(sdk), ...diagnosticPolicyCases(sdk), ...diagnosticBudgetCases(sdk), ...diagnosticDetailsCases(sdk) }));
console.log(JSON.stringify(inspectEditExampleCases(sdk, inspectionEditing)));
`,
  );
  execFileSync(process.execPath, [join(temporary, "consumer.mjs")], {
    cwd: temporary,
    stdio: "inherit",
  });
  const examples = join(temporary, "node_modules/@openbindings/sdk/examples");
  const firstUse = JSON.parse(
    execFileSync(process.execPath, [join(examples, "first-use-node.mjs")], {
      cwd: temporary,
      encoding: "utf8",
    }),
  );
  assert.equal(firstUse.accepted.result.status, "satisfies");
  assert.equal(firstUse.fails.result.status, "fails");
  assert.equal(firstUse.fails.result.problems[0].instance, "/id");
  assert.equal(firstUse.fails.result.problems[0].code, "minimum");
  assert.deepEqual(firstUse.fails.result.problems[0].details, {
    kind: "numeric-bound",
    bound: "1",
  });
  assert.equal(firstUse.invalidInput.result.status, "input-error");
  const worker = JSON.parse(
    execFileSync(process.execPath, [join(examples, "worker-parent-node.mjs")], {
      cwd: temporary,
      encoding: "utf8",
      timeout: 30_000,
    }),
  );
  assert.deepEqual(worker, firstUse.fails);
  const lifecycle = JSON.parse(
    execFileSync(process.execPath, [join(examples, "service-lifecycle.mjs")], {
      cwd: temporary,
      encoding: "utf8",
    }),
  );
  assert.equal(lifecycle.outcomes.inFlight.status, "fails");
  assert.equal(lifecycle.outcomes.current.status, "satisfies");
  assert.equal(lifecycle.outcomes.cancelled.detail.reason, "cancelled");
  assert.equal(lifecycle.outcomes.sameOwnerRecovery.status, "satisfies");
  assert.equal(lifecycle.arenas.released, lifecycle.arenas.warmed);
  console.log(
    "Installed first-use, Node worker and service lifecycle examples passed.",
  );
} finally {
  rmSync(temporary, { recursive: true, force: true });
}
