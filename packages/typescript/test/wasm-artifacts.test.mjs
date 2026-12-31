import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  discoverRuntimeArtifacts,
  runtimeFiles,
} from "../scripts/wasm-artifacts.mjs";

const repository = fileURLToPath(new URL("../../../", import.meta.url));
const packageRoot = path.join(repository, "packages/typescript");

test("browser host serves every built module including routing dependencies", async () => {
  const served = await runtimeFiles(packageRoot);
  assert.ok(served.includes("invocation/routing.js"));
  assert.deepEqual(
    served,
    await discoverRuntimeArtifacts(path.join(packageRoot, "dist")),
  );
});

test("build record includes nested modules and rejects missing or altered snippets", async (t) => {
  // The built package's copy, which the copy step checked against every recorded hash. The generated
  // `src/wasm` is not committed, so a test job that receives only `dist` has no other copy.
  const wasm = path.join(packageRoot, "dist/wasm");
  const info = JSON.parse(await readFile(path.join(wasm, "build-info.json")));
  assert.deepEqual(
    Object.keys(info.artifacts),
    await discoverRuntimeArtifacts(wasm),
  );
  const snippets = Object.keys(info.artifacts).filter((name) =>
    name.startsWith("snippets/"),
  );
  assert.ok(snippets.length > 0, "operation transport emits a runtime snippet");

  // Exercise the actual build-record check on an isolated copy of its inputs.
  const temporary = path.join(repository, "target/wasm-artifacts-tests");
  await mkdir(temporary, { recursive: true });
  const fixture = await mkdtemp(path.join(temporary, "sdk-"));
  t.after(() => rm(fixture, { recursive: true, force: true }));
  for (const name of Object.keys(info.rustSource.files)) {
    const destination = path.join(fixture, name);
    await mkdir(path.dirname(destination), { recursive: true });
    await cp(path.join(repository, name), destination);
  }
  const emitter = "tools/emit-routing.rs";
  const generator = path.join(fixture, emitter);
  await cp(path.join(repository, emitter), generator);
  const fixturePackage = path.join(fixture, "packages/typescript");
  for (const name of [
    "scripts",
    "src/wasm-module.d.ts",
    "src/invocation/routing.ts",
    "src/budget.ts",
    "src/discovery-constants.ts",
  ])
    await cp(path.join(packageRoot, name), path.join(fixturePackage, name), {
      recursive: true,
    });
  await cp(wasm, path.join(fixturePackage, "src/wasm"), { recursive: true });
  for (const name of ["LICENSE", "NOTICE"])
    await cp(path.join(repository, name), path.join(fixture, name));
  const check = () =>
    spawnSync(
      process.execPath,
      [path.join(fixturePackage, "scripts/copy-wasm.mjs")],
      { encoding: "utf8" },
    );
  assert.equal(check().status, 0, "the complete build is accepted");
  for (const name of snippets) {
    const snippet = path.join(fixturePackage, "src/wasm", name);
    const bytes = await readFile(snippet);
    assert.deepEqual(
      await readFile(path.join(fixturePackage, "dist/wasm", name)),
      bytes,
    );
    await rm(snippet);
    const missing = check();
    assert.notEqual(missing.status, 0);
    assert.match(missing.stderr, /ENOENT/);
    await writeFile(
      snippet,
      Buffer.concat([bytes, Buffer.from("\n// changed\n")]),
    );
    const altered = check();
    assert.notEqual(altered.status, 0);
    assert.match(altered.stderr, /Generated Wasm artifact changed/);
    await writeFile(snippet, bytes);
  }
  const generatorBytes = await readFile(generator);
  await writeFile(
    generator,
    Buffer.concat([generatorBytes, Buffer.from("\n// changed\n")]),
  );
  const changedGenerator = check();
  assert.notEqual(changedGenerator.status, 0);
  assert.match(changedGenerator.stderr, /Generated Wasm is stale/);
  await writeFile(generator, generatorBytes);
  assert.equal(check().status, 0, "the restored generator is accepted");

  const constants = path.join(fixturePackage, "src/discovery-constants.ts");
  const policy = await readFile(constants);
  await writeFile(constants, Buffer.concat([policy, Buffer.from("// drift")]));
  const changedDiscovery = check();
  assert.notEqual(changedDiscovery.status, 0);
  assert.match(changedDiscovery.stderr, /Discovery constants changed/);
  await writeFile(constants, policy);
  const admission = path.join(fixturePackage, "src/budget.ts");
  const saved = await readFile(admission);
  await writeFile(admission, Buffer.concat([saved, Buffer.from("// drift")]));
  const mismatch = check();
  assert.notEqual(mismatch.status, 0);
  assert.match(mismatch.stderr, /Admission rules changed/);
  await writeFile(admission, saved);
  const program = path.join(fixturePackage, "src/invocation/routing.ts");
  const original = await readFile(program);
  await writeFile(
    program,
    Buffer.concat([original, Buffer.from("\n// stale\n")]),
  );
  const stale = check();
  assert.notEqual(stale.status, 0);
  assert.match(stale.stderr, /Invocation routing changed/);
  await writeFile(program, original);
  assert.equal(check().status, 0, "the restored program is accepted");
});
