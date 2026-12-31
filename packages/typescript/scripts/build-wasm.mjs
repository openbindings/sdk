import { format } from "prettier";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import {
  appendFile,
  readFile,
  mkdir,
  mkdtemp,
  rm,
  writeFile,
} from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { discoverRuntimeArtifacts } from "./wasm-artifacts.mjs";
import {
  repository,
  packageRoot,
  rustSourceIdentity,
  sha256,
} from "./source-identity.mjs";
const cli = process.env.WASM_BINDGEN ?? "wasm-bindgen";
const version = execFileSync(cli, ["--version"], { encoding: "utf8" }).trim();
if (version !== "wasm-bindgen 0.2.129")
  throw new Error("Build requires wasm-bindgen 0.2.129.");
const before = await rustSourceIdentity();
const target = path.resolve(
  repository,
  process.env.CARGO_TARGET_DIR ?? "target",
);
// Check the native selection program before building any guest. The invocation
// entry shares the initialized SDK engine for exact JSON.
const scratch = path.join(target, "debug");
await mkdir(scratch, { recursive: true });
const generatedHashes = {};
const generator = await mkdtemp(path.join(scratch, "routing-"));
try {
  for (const [name, output] of [
    ["routing", "src/invocation/routing.ts"],
    ["budget", "src/budget.ts"],
    ["discovery", "src/discovery-constants.ts"],
  ]) {
    const emitter = "tools/emit-" + name + ".rs";
    const executable = path.join(
      generator,
      name + (process.platform === "win32" ? ".exe" : ""),
    );
    execFileSync(
      process.env.RUSTC ?? "rustc",
      ["--edition", "2024", emitter, "-o", executable],
      { cwd: repository, stdio: "inherit" },
    );
    const raw = execFileSync(executable, [], {
      cwd: repository,
      encoding: "utf8",
    });
    const generated = Buffer.from(await format(raw, { parser: "typescript" }));
    generatedHashes[name] = sha256(generated);
    if (!generated.equals(await readFile(path.join(packageRoot, output))))
      throw new Error("Stale " + output + ". Regenerate with " + emitter + ".");
  }
} finally {
  await rm(generator, { recursive: true, force: true });
}
// The module embeds the source path of every panic location it can report.
// Cargo passes workspace sources as relative paths, but registry sources live
// under the builder's Cargo home. Map each builder-specific directory to a fixed
// name so the module's bytes, and its recorded hash, do not depend on where it
// was built. rustc applies the last matching mapping, so the most specific
// directory goes last.
const hostDirectories = [
  [
    path.resolve(process.env.CARGO_HOME ?? path.join(os.homedir(), ".cargo")),
    "/cargo",
  ],
  [
    execFileSync(process.env.RUSTC ?? "rustc", ["--print", "sysroot"], {
      cwd: repository,
      encoding: "utf8",
    }).trim(),
    "/rustc/sysroot",
  ],
  [path.resolve(repository), "/openbindings-sdk"],
  [target, "/target"],
].sort(([a], [b]) => a.length - b.length);
// CARGO_ENCODED_RUSTFLAGS takes precedence over every other flag source, so
// carry any flags the builder set in the environment.
const inherited =
  process.env.CARGO_ENCODED_RUSTFLAGS !== undefined
    ? process.env.CARGO_ENCODED_RUSTFLAGS.split("\x1f")
    : (process.env.RUSTFLAGS ?? "").split(/\s+/);
const rustflags = [
  ...inherited.filter(Boolean),
  ...hostDirectories.map(
    ([from, to]) => "--remap-path-prefix=" + from + "=" + to,
  ),
];
const env = { ...process.env, CARGO_ENCODED_RUSTFLAGS: rustflags.join("\x1f") };
const output = path.join(packageRoot, "src/wasm");
async function buildVariant(output, withEvaluator) {
  execFileSync(
    "cargo",
    [
      "build",
      ...(withEvaluator ? ["--features", "json-schema-evaluator"] : []),
      "--locked",
      "--release",
      "--target",
      "wasm32-unknown-unknown",
      "-p",
      "openbindings-wasm",
    ],
    { cwd: repository, stdio: "inherit", env },
  );

  await mkdir(output, { recursive: true });
  await rm(path.join(output, "snippets"), { recursive: true, force: true });
  execFileSync(
    cli,
    [
      "--target",
      "web",
      "--remove-name-section",
      "--out-dir",
      output,
      path.join(
        target,
        "wasm32-unknown-unknown/release/openbindings_wasm.wasm",
      ),
    ],
    { stdio: "inherit" },
  );
  // Bindgen also registers raw owners internally, separately from the facade's
  // registry. Guard those callbacks too: none may reenter a trapped instance or
  // throw from GC. Refuse a generator change that leaves a callback uncovered.
  const bindingsPath = path.join(output, "openbindings_wasm.js");
  const bindings = await readFile(bindingsPath, "utf8");
  const callbacks = /new FinalizationRegistry\(ptr => (wasm\.\w+\(ptr, 1\))\)/g;
  const guarded = bindings.replace(
    callbacks,
    (_, call) => `wasmFinalizer(ptr => ${call})`,
  );
  if (
    !bindings.match(callbacks)?.length ||
    bindings.match(callbacks).length !==
      bindings.match(/new FinalizationRegistry\(/g)?.length
  )
    throw new Error("Unrecognized Wasm finalizer bindings.");
  // Release the singleton and its views before attempting to allocate another
  // memory. Reuse the generator's list of views reset at every installation.
  const views = bindings.match(
    /wasmModule = module;\n((?:    cached\w+Memory\d+ = null;\n)+)    wasm\.__wbindgen_start\(\);/,
  )?.[1];
  if (!views || !bindings.includes("let wasmModule, wasmInstance, wasm;"))
    throw new Error("Unrecognized Wasm instance bindings.");
  await writeFile(
    bindingsPath,
    `import { wasmFinalizer } from "${withEvaluator ? ".." : "../.."}/diagnostics.js";\n` +
      guarded +
      "\nexport function discardInstance() {\n" +
      "    wasm = wasmInstance = wasmModule = undefined;\n" +
      views +
      "}\n",
  );
  await appendFile(
    path.join(output, "openbindings_wasm.d.ts"),
    "\nexport function discardInstance(): void;\n",
  );
  // Refuse a module with different imports or exports before entering its start.
  const compiled = await WebAssembly.compile(
    await readFile(path.join(output, "openbindings_wasm_bg.wasm")),
  );
  const signature = [
    ...WebAssembly.Module.imports(compiled).map(({ module, name, kind }) => [
      "import",
      kind,
      module,
      name,
    ]),
    ...WebAssembly.Module.exports(compiled).map(({ name, kind }) => [
      "export",
      kind,
      name,
    ]),
  ]
    .map((entry) => JSON.stringify(entry))
    .sort();
  await writeFile(
    path.join(output, "openbindings_wasm_signature.js"),
    "// Generated by scripts/build-wasm.mjs: the imports and exports of\n" +
      "// openbindings_wasm_bg.wasm, sorted by their JSON text.\n" +
      "export default [\n" +
      signature.map((entry) => "  " + entry + ",\n").join("") +
      "];\n",
  );
  await writeFile(
    path.join(output, "openbindings_wasm_signature.d.ts"),
    "/** The imports and exports of openbindings_wasm_bg.wasm, sorted by their JSON text. */\n" +
      "declare const signature: readonly (readonly string[])[];\n" +
      "export default signature;\n",
  );
}

await buildVariant(output, true);
await buildVariant(path.join(output, "core"), false);
const after = await rustSourceIdentity();
if (before.sha256 !== after.sha256)
  throw new Error(
    "Rust source changed during the Wasm build; rebuild the stable source.",
  );
const artifacts = await discoverRuntimeArtifacts(output);
// A builder path in the output would make its hash depend on the builder.
for (const name of artifacts) {
  const bytes = await readFile(path.join(output, name));
  for (const directory of [
    ...hostDirectories.map(([from]) => from),
    os.homedir(),
  ]) {
    const prefix = path.join(directory, path.sep);
    if (prefix !== path.sep && bytes.includes(prefix))
      throw new Error(name + " embeds the build-host path " + prefix + ".");
  }
}
// A source archive may sit inside an unrelated Git checkout. Only attribute
// this package to Git when its own root carries a repository/worktree marker.
const checkout = existsSync(path.join(repository, ".git"));
const info = {
  format: "openbindings.wasm-build@1",
  rustSource: after,
  routingSha256: generatedHashes.routing,
  budgetSha256: generatedHashes.budget,
  discoverySha256: generatedHashes.discovery,
  commit: checkout
    ? execFileSync("git", ["rev-parse", "HEAD"], {
        cwd: repository,
        encoding: "utf8",
      }).trim()
    : null,
  treeClean: checkout
    ? !execFileSync("git", ["status", "--porcelain"], {
        cwd: repository,
        encoding: "utf8",
      }).trim()
    : null,
  cargo: execFileSync("cargo", ["--version"], { encoding: "utf8" }).trim(),
  wasmBindgen: version,
  artifacts: Object.fromEntries(
    await Promise.all(
      artifacts.map(async (name) => [
        name,
        sha256(await readFile(path.join(output, name))),
      ]),
    ),
  ),
};
await writeFile(
  path.join(output, "build-info.json"),
  JSON.stringify(info, null, 2) + "\n",
);
console.log(
  JSON.stringify({
    rustSource: info.rustSource.sha256,
    artifacts: info.artifacts,
  }),
);
