# Controlled runtime qualification

This is a public-API caller harness for C1–C5 of the SDK adoption plan. It changes no SDK APIs. `protocol.json` is the frozen local assisted-pilot budget and sampling contract, including product rationale, host scope, noise handling, and the single permitted inconclusive rerun. Passing baseline timings do not imply acceptable performance on every workload or host.

## Inputs and reproducibility

Use Node `^22.23.0 || ^24.17.0 || >=26.2.0`, Python 3, Rust 1.99.0, an unpacked
`npm pack` archive, its original `.tgz`, and installed Chromium/WebKit with their
matching Playwright driver. The `./http-discovery` client sets the package's Node
floor because it needs undici to reject truncated chunked responses. Only Wasm
loading uses `fetch` outside HTTP discovery. Node reads the default asset from
disk. [nodejs/undici#5273](https://github.com/nodejs/undici/pull/5273)

The baseline used Playwright1.61.0 with Chromium revision1228/WebKit2311. Use real workerd and its matching `workerd.capnp`; no Node compatibility flag or mock workerd is used. All paths are supplied by the caller. Historical design directories are not runtime dependencies of these scripts.

```sh
python3 tools/runtime-qualification/fixtures.py /tmp/sdk-fixtures
cargo build --release --locked --manifest-path tools/runtime-qualification/native/Cargo.toml
export PLAYWRIGHT_MODULE=/absolute/path/to/playwright-core/index.mjs
export NODE_BIN=/absolute/path/to/node
export NODE_VERSION=v22.23.0
export WORKERD_BIN=/absolute/path/to/workerd
export WORKERD_CAPNP=/absolute/path/to/workerd.capnp
python3 tools/runtime-qualification/compare.py --self-test
python3 tools/runtime-qualification/campaign.py \
  --package /absolute/unpacked/package --archive /absolute/sdk.tgz \
  --fixtures /tmp/sdk-fixtures --source /absolute/sdk \
  --native tools/runtime-qualification/native/target/release/sdk-runtime-qualification \
  --regression tools/runtime-qualification/native/target/release/runtime-regression \
  --output /tmp/sdk-check --mode check
```

`check` executes assertions with harness timers disabled. It is suitable for deterministic correctness validation, not a latency gate. Optional `BROWSER_EXECUTABLE` selects an installed browser binary; normally the matching Playwright driver resolves its own binaries. Scripts require loopback listening and browser/workerd subprocess permissions.

Before measuring, compile everything and reserve an exclusive local window with every active SDK worker. Run the same command with `--mode measure --quiet-window OWNER-CONFIRMED-ID` and a fresh output directory. Nothing silently overwrites an earlier campaign. The process snapshot catches active compilers, but cannot establish host isolation by itself. No latency gate belongs in shared CI without demonstrated stability.

```sh
python3 tools/runtime-qualification/compare.py /tmp/baseline > /tmp/baseline-budget-report.json
python3 tools/runtime-qualification/compare.py /tmp/candidate /tmp/baseline > /tmp/candidate-comparison.json
```

A candidate uses its own exact archive, source, and separately built native binaries. Keep the same fixtures/protocol/host/runtime versions; record any amended harness and invalidate affected evidence. For the historical twelve regression jobs, additionally use `paired-regression.py` with both preserved native binaries so the same quiet campaign alternates baseline/candidate order across jobs.

## Work and observations

Three tiers use 8/128/900,000 integer-array entries; the representative and near tiers have 16 operations. The near document also has a 900,000-entry extension array: 90% of the default 1,000,000-node admission limit, not a claim of approaching every independent limit. Its valid value satisfies because the default evaluator's work allowance grows with the value checked. Small and representative values satisfy too. The harness asserts that invalid values fail and records problem counts and completeness. Its current outcome-only `evaluate` calls retain zero problems with incomplete details. Separate `explain` calls cap retained problems at 100. The supplemental 32KiB-key/257-property witness preserves diagnostic output amplification from the earlier investigation; changed diagnostic caps change output volume and cannot justify an equivalent-output speedup claim.

The runners acquire a validated document before preparing contracts, and import ownership counters from the separate `testing` entry. Rebuild both comparison packages against these same caller steps when comparing current builds; older observations used a different preparation API.

The serial runners distinguish parse, validate, context+preparation, exact value admission, first validation, retained validation, invalid validation, JSON serialization, and cleanup. `complete` sums the document parse/assessment/context+prepare/value admission/first validation stages and excludes report serialization and cleanup. Throughput is single-caller retained-call throughput, not an HTTP server capacity claim. Revision 3 retains the revision 2 timer for retained JavaScript validation using one outer timer around 10,000 calls for small/representative and 1 call for near, with 2 warmup and 7 measured batches. Preparation and exact value admission stay outside; an in-loop outcome guard adds the same caller overhead to both variants. workerd uses the same counts with its external HTTP clock. The combined invalid+serialize metric uses a separate outer batch timer over 1,000 small/200 representative/1 near calls, with 2 warmup and 7 measured batches. A retained contract and exact invalid value are prepared outside the timer; each call includes validate, its verdict guard, and exactly one JSON.stringify. No extra per-call JSON inspection or parsing is added. workerd uses the same batch counts with an external request timer, which additionally includes one final summary and loopback overhead. Other per-stage samples are descriptive and remain below-resolution when their clocks return zero. This corrects coarse-clock single-call differencing; preserve baseline 1, and rerun baseline together with the final candidate before comparing hot-call rates or the combined diagnostic cost. Seven batch averages give medians and descriptive tails only. File reads, fixture transport to the harness, and assertion/observation construction are outside stage timers.

Cold Node trials use fresh processes. Cold browser trials use fresh browser processes and real module Workers. They distinguish module import, local asset read/fetch, Wasm compilation, and instantiation+initialization. These are local cached-filesystem/loopback measurements, not internet transfer measurements. Runtime assets come from the generated `dist/wasm/build-info.json` inventory plus the facade JavaScript, preserving nested snippet paths in browser and workerd modules. Each asset records raw/gzip 9/brotli 11 bytes and a separately labeled 10Mbps+100ms transfer model. Native cold observations include the complete small valid/invalid harness workflow plus process startup. workerd imports a native Wasm module; initialization happens inside `fetch`. workerd's internal clock does not establish CPU timing, so its cost observations use external loopback request durations. They include HTTP overhead and are not deployed Cloudflare latency or quota evidence.

The browser harness URL-resolves the delivered Worker example's bare SDK import (the bundler's normal job), then runs the delivered `WorkerOwner`/`createWorkerView` logic unchanged. It tests latest-edit suppression, malformed-edit recovery, one-shot editor roundtrips, and a 10ms main-page heartbeat after Worker initialization. Browser Worker computation does not run on the main thread. Unicode editor-coordinate mapping is a separate consumer-example gate; these baseline Workers do not claim to implement it.

The lifetime control performs 1,000 retained validations and 200 alternating document/resource replacements, checks released owners at 20/50/100/200 replacements, and checks old retained contracts after parent release and preparation-cache eviction. All complete paths are warmed before recording the comparison count; eight fixed schema arenas are expected on this baseline. Arena counts are not handle counts, allocated-byte counts, RSS, or Wasm memory capacity. Node process RSS/heap/external bytes and native peak RSS are observations only. Revision 2 and later capture Node workload memory before gzip/Brotli inspection; baseline 1 Node peak/after values include that compression work and cannot be attributed to the SDK; the public facade does not expose Worker/Wasm capacity. A stable owner count is not a total-memory or no-leak proof.

C4 includes discovered-document inspection and deterministic disposal. Node uses an injected Fetch Response; browsers use actual loopback HTTP. The near case explicitly raises HTTP decoded-body admission to 64MiB so its 1.8MiB document can reach the parser. No WAN claim follows. Native C4 timing remains unqualified; a separate check covers HTTP discovery in a native archive consumer.

The six byte-identical historical fixtures regenerate to their preserved SHA256 identities, retaining the original twelve jobs and exact 15% OR +10µs healthy/contract / +1ms diagnostic allowances. Both adoption variants already have the 8MiB document pointer cap, so the observer expects it on both sides. Raw/gzip runtime asset growth retains the original 15% allowance, counting every inventoried module and facade JavaScript file. Rebuild both comparison packages with complete inventories before comparing growth. These thresholds do not turn the old jobs into a general speed ranking.

## Evidence contract

Each campaign records source commit/status, archive/native/harness/protocol/fixture hashes, host information, commands, stdout/stderr/exit receipts, all samples, verdict/count/completeness/wire-size observations, cleanup checkpoints, and limitations. Missing or incompatible inputs fail; noisy metrics remain inconclusive. A zero-duration sample is below the host clock resolution, never instantaneous work or infinite throughput; that metric remains inconclusive until a separately frozen batched timing protocol resolves it. At most one complete rerun may follow a declared inconclusive campaign, preserving both. Campaigns use NODE_BIN (default: node from PATH), record its resolved executable and version, and enforce NODE_VERSION when supplied. Comparisons reject differing fixture/protocol/host identities and Node/browser/workerd versions. The owner still reviews semantic differences and final candidate identity.

This harness measures macOS native, Node22, named Chromium/WebKit desktop Workers, and local workerd. Linux/Windows native CI remains required; their timings are unmeasured here. Firefox, other JS hosts, mobile/second-device behavior, arbitrary custom evaluators, and deployed Cloudflare are unqualified. No broad performance grade is generated.
