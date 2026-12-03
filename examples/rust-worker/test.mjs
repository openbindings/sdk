// Build the example for wasm32, serve it on a local workerd, and check its
// replies. With `measure`, also time a check under the Worker limits and under
// the SDK defaults. Nothing is deployed.
//
//   WORKERD_BIN=... WORKERD_CAPNP=... [WASM_BINDGEN=...] node test.mjs [measure]
//
// WORKERD_BIN is the workerd binary and WORKERD_CAPNP its `workerd.capnp`
// schema, both from the `workerd` npm package. WASM_BINDGEN is the
// wasm-bindgen 0.2.129 command, `wasm-bindgen` by default.
//
// The timings are taken outside the isolate, over loopback HTTP: a Worker's
// clocks do not advance while it computes. Each sample is one request that
// checks a body many times, less one request that checks it no times, divided
// by the count. Local workerd enforces neither CPU nor memory limits, and its
// timings are not those of deployed Workers.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs/promises";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const measure = process.argv[2] === "measure";
const { WORKERD_BIN, WORKERD_CAPNP } = process.env;
if (!WORKERD_BIN || !WORKERD_CAPNP)
  throw Error("Set WORKERD_BIN and WORKERD_CAPNP; see the README.");

const run = (command, args) =>
  execFileSync(command, args, { cwd: here, stdio: "inherit" });
const target = path.resolve(here, process.env.CARGO_TARGET_DIR ?? "target");
run("cargo", ["build", "--locked", "--release", "--target", "wasm32-unknown-unknown"]);
run(process.env.WASM_BINDGEN ?? "wasm-bindgen", [
  "--target",
  "web",
  "--out-dir",
  "pkg",
  path.join(target, "wasm32-unknown-unknown/release/rust_worker.wasm"),
]);

// The example's own entry serves `example`; `measure` loops over checks.
const runRoot = path.join(here, ".workerd");
await fs.mkdir(runRoot, { recursive: true });
await fs.writeFile(
  path.join(runRoot, "measure.mjs"),
  `import module from "./pkg/rust_worker_bg.wasm";
import { initSync, Service } from "./pkg/rust_worker.js";
initSync({ module });
const services = new Map();
export default {
  async fetch(request) {
    const { limits, body, repetitions } = await request.json();
    let service = services.get(limits);
    if (!service) {
      service = limits === "worker" ? new Service() : Service.withDefaultLimits();
      services.set(limits, service);
    }
    const bytes = new TextEncoder().encode(body);
    let status = 0;
    for (let n = 0; n < repetitions; n++) {
      const reply = service.check(bytes);
      status = reply.status;
      reply.free();
    }
    return Response.json({ status });
  },
};
`,
);
const file = (name) => JSON.stringify(path.join(here, name));
const modules = (entry) =>
  [
    `(name="${path.basename(entry)}",esModule=embed ${JSON.stringify(entry)})`,
    `(name="pkg/rust_worker.js",esModule=embed ${file("pkg/rust_worker.js")})`,
    `(name="pkg/rust_worker_bg.wasm",wasm=embed ${file("pkg/rust_worker_bg.wasm")})`,
  ].join(",");
const service = (name, entry) =>
  `(name="${name}",worker=(modules=[${modules(entry)}],compatibilityDate="2026-10-08"))`;
await fs.writeFile(
  path.join(runRoot, "config.capnp"),
  `using Workerd = import ${JSON.stringify(path.resolve(WORKERD_CAPNP))};
const config :Workerd.Config = (
  services=[${service("example", path.join(here, "worker.mjs"))},${service("measure", path.join(runRoot, "measure.mjs"))}],
  sockets=[(name="example",address="127.0.0.1:0",http=(),service="example"),(name="measure",address="127.0.0.1:0",http=(),service="measure")]);
`,
);

async function freePort() {
  const probe = net.createServer();
  await new Promise((resolve) => probe.listen(0, "127.0.0.1", resolve));
  const { port } = probe.address();
  await new Promise((resolve) => probe.close(resolve));
  return port;
}
const ports = { example: await freePort(), measure: await freePort() };
let log = "";
const child = spawn(
  WORKERD_BIN,
  [
    "serve",
    "config.capnp",
    "-I/",
    "--socket-addr",
    `example=127.0.0.1:${ports.example}`,
    "--socket-addr",
    `measure=127.0.0.1:${ports.measure}`,
  ],
  { cwd: runRoot },
);
child.stdout.on("data", (bytes) => (log += bytes));
child.stderr.on("data", (bytes) => (log += bytes));
const exited = new Promise((resolve) => child.once("exit", resolve));
const origin = (name) => `http://127.0.0.1:${ports[name]}`;

async function post(name, body) {
  const response = await fetch(origin(name), {
    method: "POST",
    body,
    signal: AbortSignal.timeout(120_000),
  });
  return { status: response.status, body: await response.text() };
}

try {
  let ready = false;
  for (let n = 0; n < 200 && !ready; n++) {
    if (child.exitCode !== null) throw Error("workerd exited: " + log);
    try {
      ready = (await fetch(origin("example"))).status === 405;
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  }
  if (!ready) throw Error("workerd did not become ready: " + log);

  const order = JSON.stringify({
    customer: "a@example.com",
    items: [
      { sku: "ABC-1234", quantity: 2 },
      { sku: "XYZ-0001", quantity: 1 },
    ],
    note: "leave at the door",
  });
  const wrong = JSON.stringify({
    customer: "a@example.com",
    items: [{ sku: "abc", quantity: 0 }],
  });
  const replies = [
    [order, 200, { outcome: "satisfies" }],
    [wrong, 422, { outcome: "fails" }],
    ['{"customer":', 400, { error: "json" }],
    // Past the Worker's 4 MiB body limit, refused before parsing.
    [JSON.stringify({ note: "x".repeat(4 * 1024 * 1024) }), 400, { error: "json" }],
  ];
  for (const [body, status, expected] of replies) {
    const reply = await post("example", body);
    assert.equal(reply.status, status, reply.body);
    const parsed = JSON.parse(reply.body);
    for (const [key, value] of Object.entries(expected))
      assert.equal(parsed[key], value, reply.body);
  }
  console.log(`example: ${replies.length} replies as expected`);

  if (measure) {
    const repetitions = 20_000;
    const batch = async (limits, body, count) => {
      const started = performance.now();
      const reply = await post(
        "measure",
        JSON.stringify({ limits, body, repetitions: count }),
      );
      const elapsed = performance.now() - started;
      assert.equal(reply.status, 200, reply.body);
      return { elapsed, status: JSON.parse(reply.body).status };
    };
    const samples = {};
    for (let round = 0; round < 9; round++)
      for (const limits of ["worker", "defaults"])
        for (const [name, body, status] of [
          ["satisfies", order, 200],
          ["fails", wrong, 422],
        ]) {
          const none = await batch(limits, body, 0);
          const many = await batch(limits, body, repetitions);
          assert.equal(many.status, status);
          // The first two rounds warm the isolate's tiers.
          if (round < 2) continue;
          const key = `${limits} ${name}`;
          (samples[key] ??= []).push(
            ((many.elapsed - none.elapsed) * 1000) / repetitions,
          );
        }
    const median = (values) => {
      const sorted = [...values].sort((a, b) => a - b);
      return sorted[Math.floor(sorted.length / 2)];
    };
    console.log(
      JSON.stringify(
        {
          workerd: execFileSync(WORKERD_BIN, ["--version"], {
            encoding: "utf8",
          }).trim(),
          node: process.version,
          host: `${os.type()} ${os.release()} ${os.arch()}, ${os.cpus()[0]?.model}`,
          repetitions,
          microsecondsPerCheck: Object.fromEntries(
            Object.entries(samples).map(([key, values]) => [
              key,
              {
                median: Number(median(values).toFixed(3)),
                samples: values.map((value) => Number(value.toFixed(3))),
              },
            ]),
          ),
        },
        null,
        2,
      ),
    );
  }
} finally {
  child.kill("SIGTERM");
  await exited;
}
