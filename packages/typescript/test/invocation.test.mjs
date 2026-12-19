import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { createServer } from "node:net";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import ts from "typescript";

// The invocation tests in test/invocation/ are type-checked strictly, then run
// from their TypeScript sources in place (Node type stripping) against the
// built SDK under dist/invocation. Nothing is emitted. See its README.md.
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const suite = path.join(root, "test/invocation");
const MODULES = [
  "channel",
  "errors",
  "operation",
  "remote",
  "frames",
  "carrier",
  "document",
  "exact-json",
  "json",
  "serve",
  "proven",
];
// Floors, so tests added later do not break the runner.
const SUITE_CASES = 211;
const TCP_CASES = 11;
// Every value src/invocation.ts exports, in module namespace (code unit) order.
const PUBLIC = [
  "COMPLETE",
  "Context",
  "ContextChallenge",
  "DefaultOperationInvoker",
  "Invocation",
  "InvocationControl",
  "InvocationError",
  "InvocationInput",
  "InvocationOutput",
  "Json",
  "ProviderIo",
  "RemoteOperationInvoker",
  "SettledError",
  "errorOutcome",
  "interfaceView",
  "invocationLimits",
  "invokeBinding",
  "isBoundaryFailure",
  "preflightBinding",
  "serveOperationInvoker",
  "servePreflight",
];
const INTERNAL = [
  "checkJson",
  "objectMembers",
  "isScanFailure",
  "MAX_DEPTH",
  "loopback",
  "admitInterface",
  "decodeInputFrame",
  "decodeOutputFrame",
  "encodeOutputFrame",
  "FRAME_SLACK",
];

const built = (name) => path.join(root, `dist/invocation/${name}`);
const privateModule = (name) => import(pathToFileURL(built(`${name}.js`)).href);

function requireBuild() {
  const missing = MODULES.filter((name) => !existsSync(built(`${name}.js`)));
  assert.deepEqual(missing, [], "dist/invocation is incomplete: npm run build");
}

function requireTypeStripping() {
  assert.ok(
    process.features.typescript,
    "this Node does not run .ts sources (type stripping is off)",
  );
}

const formatHost = {
  getCanonicalFileName: (name) => name,
  getCurrentDirectory: () => root,
  getNewLine: () => "\n",
};

/** Type-check one project without emitting; returns its program and diagnostics. */
function typeCheck(project) {
  const diagnostics = [];
  const config = ts.getParsedCommandLineOfConfigFile(
    project,
    { noEmit: true },
    {
      ...ts.sys,
      onUnRecoverableConfigFileDiagnostic: (diagnostic) =>
        diagnostics.push(diagnostic),
    },
  );
  assert.ok(config, ts.formatDiagnostics(diagnostics, formatHost));
  assert.equal(config.options.strict, true, `${project} is not strict`);
  const program = ts.createProgram({
    rootNames: config.fileNames,
    options: config.options,
  });
  diagnostics.push(...config.errors, ...ts.getPreEmitDiagnostics(program));
  return { program, text: ts.formatDiagnostics(diagnostics, formatHost) };
}

/** Cases from the harness's `report()` text: `ok  name` or `FAIL name` plus indented message lines. */
function parseReport(stdout) {
  const cases = [];
  for (const line of stdout.split("\n")) {
    const match = /^(ok {2}|FAIL) (.*)$/.exec(line);
    if (match)
      cases.push({ name: match[2], ok: match[1] !== "FAIL", lines: [] });
    else if (/^\d+ passed, \d+ failed$/.test(line)) break;
    else cases.at(-1)?.lines.push(line.trim());
  }
  return cases;
}

/** Why a TCP listener cannot be opened on 127.0.0.1 here, or undefined. */
function loopbackUnavailable() {
  return new Promise((resolve) => {
    const server = createServer();
    server.once("error", (error) =>
      resolve(`no TCP loopback here: ${error.code ?? error.message}`),
    );
    server.listen(0, "127.0.0.1", () => server.close(() => resolve(undefined)));
  });
}

test("invocation tests type-check strictly against dist/invocation", () => {
  requireBuild();
  for (const project of ["tsconfig.json", "tsconfig.net.json"]) {
    const { program, text } = typeCheck(path.join(suite, project));
    assert.equal(text, "", `${project}:\n${text}`);
    const declarations = program
      .getSourceFiles()
      .map((file) => path.resolve(file.fileName));
    assert.ok(
      declarations.includes(built("channel.d.ts")),
      `${project} did not check against dist/invocation declarations`,
    );
  }
});

test("invocation suite runs against dist/invocation", async (t) => {
  requireBuild();
  requireTypeStripping();
  const { run } = await import(
    pathToFileURL(path.join(suite, "test/suite.ts")).href
  );
  const results = await run();
  assert.ok(
    results.length >= SUITE_CASES,
    `${results.length} cases ran, expected at least ${SUITE_CASES}`,
  );
  for (const result of results) {
    await t.test(result.name, () => {
      if (!result.ok) assert.fail(result.message ?? "failed");
    });
  }
});

test("invocation TCP loopback runs against dist/invocation", async (t) => {
  requireBuild();
  requireTypeStripping();
  const unavailable = await loopbackUnavailable();
  if (unavailable !== undefined) {
    t.skip(unavailable);
    return;
  }
  // Its own process: the file registers and runs its cases at load.
  const result = spawnSync(
    process.execPath,
    [path.join(suite, "net/tcp-loopback.ts")],
    { cwd: root, encoding: "utf8", timeout: 120_000 },
  );
  const output = `${result.stdout ?? ""}\n${result.stderr ?? ""}`;
  assert.equal(result.error, undefined, output);
  const cases = parseReport(result.stdout ?? "");
  assert.ok(
    cases.length >= TCP_CASES,
    `${cases.length} TCP cases ran, expected at least ${TCP_CASES}\n${output}`,
  );
  for (const { name, ok, lines } of cases) {
    await t.test(name, () => {
      if (!ok) assert.fail(lines.join("\n"));
    });
  }
  assert.equal(result.status, 0, output);
});

test("dist/invocation ships no test fixtures", async () => {
  requireBuild();
  assert.equal("loopback" in (await privateModule("carrier")), false);
  assert.equal("admitInterface" in (await privateModule("document")), false);
});

test("@openbindings/sdk/invocation exposes the tested values only", async (t) => {
  requireBuild();
  let exported;
  try {
    exported = await import("@openbindings/sdk/invocation");
  } catch (error) {
    if (error?.code !== "ERR_PACKAGE_PATH_NOT_EXPORTED") throw error;
    t.skip("package.json does not export ./invocation");
    return;
  }
  for (const name of PUBLIC) assert.ok(name in exported, `${name} is public`);
  assert.deepEqual(Object.keys(exported), PUBLIC, "no other value is public");
  for (const name of INTERNAL) {
    assert.equal(name in exported, false, `${name} is not public`);
  }
  const tested = new Set(
    (await Promise.all(MODULES.map(privateModule))).flatMap(Object.values),
  );
  for (const [name, value] of Object.entries(exported)) {
    assert.ok(tested.has(value), `${name} is not the dist/invocation value`);
  }
});
