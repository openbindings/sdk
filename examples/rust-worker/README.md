# Rust on Workers

This external crate is a Cloudflare Workers service written in Rust. It checks
each request body against the `createOrder` operation's input schema in
[`src/orders.json`](src/orders.json) and answers with an HTTP status: 200 when
the body satisfies the schema, 422 when it fails, 400 when it is not admitted
JSON, and 503 when the evaluator reaches no verdict, such as when a limit stops
it. A Worker must not accept an undecided value or call it invalid.

An isolate has 128 MB, and the SDK's default preparation allowance is 512 MiB,
so the service sets every limit as the [Workers guide](../../docs/workers.md)
recommends: a 4 MiB, 250,000-node body; 16 MiB and 100,000,000 work units to
prepare; 4 MiB and 100,000,000 work units to evaluate. None of them selects a
lane: the evaluator enforces each on its faster compiled lane, which this
contract's input schema fits, so setting them does not move evaluation to the
slower Original lane. `node test.mjs measure` times both settings.

`src/lib.rs` compiles to a `cdylib` with wasm-bindgen, and
[`worker.mjs`](worker.mjs) is the Worker's entry. The module is instantiated
once per isolate. The service is prepared on the first request, because
preparing draws the engine's hash seed from host entropy and a Worker supplies
host entropy only while it handles a request; a Worker that prepares at module
scope fails there.

## Build

```sh
cargo build --locked --release --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir pkg \
  "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/rust_worker.wasm"
```

wasm-bindgen must be version 0.2.129, the version the crate pins. `pkg/` then
holds `rust_worker.js` and `rust_worker_bg.wasm`, the modules `worker.mjs`
imports. To deploy with Wrangler, upload `worker.mjs` as the main module with
`pkg/` beside it; Wrangler treats a `.wasm` import as a compiled module.

## Test

`cargo test --locked` checks the service natively. `node test.mjs` builds the
Worker as above, serves it on a local [workerd](https://github.com/cloudflare/workerd)
and checks its replies; `node test.mjs measure` also times one check, over
loopback HTTP from outside the isolate, under the Worker limits and under the
SDK defaults:

```sh
WORKERD_BIN=node_modules/workerd/bin/workerd \
WORKERD_CAPNP=node_modules/workerd/workerd.capnp \
WASM_BINDGEN=wasm-bindgen node test.mjs measure
```

Local workerd enforces neither the CPU nor the memory limits of deployed
Workers, runs on the local machine's processor, and serves no other tenants,
so its timings show the two settings side by side but are not those of a
deployed Worker.

On 2026-12-02, workerd 2026-11-04 on an Apple M1 Max (Node v22.23.0) took a
median of 1.851 µs to check the satisfying body and 1.478 µs for the failing
one under the Worker limits, and 1.778 and 1.434 µs under the defaults. The
same example built against `aa6dfdec`, where setting a limit selected the
slower Original lane, took 12.370 and 7.028 µs under the Worker limits, and
1.744 and 1.460 µs under the defaults.
