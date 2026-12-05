# Cloudflare Workers

Import `@openbindings/sdk/openbindings.wasm` as a compiled module and await
`initialize(module)` inside the request context. Initialization checks host
entropy before seeding the engine. See the
[workerd service example](../packages/typescript/examples/workerd-service.mjs).
A Worker written in Rust uses the crates directly; the
[Rust Worker example](../examples/rust-worker/README.md) sets the limits below
and is tested on a local workerd.

A Worker isolate cannot start a dedicated worker, so `workerEvaluator` refuses preparation
there with `implementation`. Choose the optional `defaultEvaluator`, which runs inside Wasm.

The platform's **128 MB ceiling is per isolate**, shared by concurrent requests,
JavaScript and Wasm. **Wasm linear memory only grows** within an instance.
Its high-water mark lasts for that instance's life. Disposal lets its allocator reuse
space; it does not shrink `memory.buffer.byteLength`.

The tables below measure linear-memory capacity in fresh Node v22.23.0
processes on Darwin arm64 on 2026-11-15, using the registration repair based on
`3fcabf67`. The release Wasm SHA-256 is
`c2cf03227365463e11d87ee37eb08186a800849e7e818cd87cd757f6ad15b1f8`.
Run `node tools/workers-memory/run.mjs` from the repository root against the
built package to regenerate the tables; see the [runner instructions](../tools/workers-memory/README.md).
The runner completed 363 fresh-process observations, including the full recipe.
A rerun on the combined 2026-11-15 repairs (Wasm SHA-256
`ecfbb26e4056caa8b65a55a359665cb4d85b1f042aed544ad5f07d0de9bfeee7`, after the pattern and evaluator repairs) reproduced every
linear-memory figure within 0.063 MiB; the default 49,000-link chain varies by
0.5 MiB between runs (73.625 or 74.125 MiB of growth) on either build.
On 2026-12-02 the runner was rerun on the build in which no limit selects an
evaluation lane (Wasm SHA-256
`0b7472500715b503226b53afe0f3f44ee35aaff72d3442424bad7d9efc5744c7`). The
document, default-preparation, completing-allowance and capacity tables
reproduced within 0.063 MiB, and the 49,000-link chain within that 0.5 MiB. The
preparation sweep, the complete recipe and the timings the limits table cites
are from that rerun.
Timings are single cold observations, separate from the repeated registration
performance comparison. The instrument is the SDK Wasm instance's `memory.buffer.byteLength`, with a
fresh process per row and per preparation-allowance search trial.

**Local workerd enforces neither an isolate memory limit nor a CPU limit.**
Measured in local workerd on 2026-11-14 at `2351ac2`, process RSS was 33.3 MiB
for an empty Worker, 81.2 MiB with the SDK loaded and 121.5 MiB after first use.
First validation took 59-104 ms and first preparation 18-29 ms. These are local
process/timing observations, not platform quotas or deployed latency. Whether
the platform counts compiled Wasm code toward the isolate ceiling is unmeasured.

## Limits to set

Start with a **64 MiB target for linear memory plus one UTF-8 request body**,
leaving roughly half the isolate for other use. This is a measured sizing
heuristic, not a guarantee for arbitrary schemas, dependency allocations,
concurrent bodies or compiled code. Enforce the body limit while reading the
stream, before buffering it all; an SDK byte limit cannot bound the host's copy.

| Setting | Starting value | Rule and measurement |
| --- | ---: | --- |
| JSON `maxBytes` | 4 MiB | Choose the largest tested input whose worst shape leaves preparation/evaluation room. Copied identifiers at 4 MiB reached 45.875 MiB; with a body, about 50 MiB. At 8 MiB they reached 59.875 MiB, exceeding the 64 MiB target once the body is added. A byte refusal still grew linear memory by 4.063 MiB at the 4 MiB limit. |
| JSON `maxNodes` | 250,000 | Reserve about 16 MiB for node-dense admission: the roughly 250,000-node shapes reached 14.688-15.438 MiB, and refusal at this cap reached 16.125 MiB. Scale from measured node-dense shapes, not document bytes alone. |
| JSON `maxDepth` | 10,000 (default) | Keep the existing qualified depth ceiling: 9,990 array levels grew memory by 1.125 MiB. This is not a stack-byte guarantee. |
| `preparationLimits.maxSdkReservationBytes` | 16 MiB for up to 3,000 supplied records or 16,000 links | Registration includes the supplied source arena: 3,000 records need 9.632 MiB, so 8 MiB refuses. Contained records need 6.312 MiB to prepare. Use 64 MiB for 49,000 links and also raise evaluation storage to 8 MiB. Measure total capacity plus body bytes against the host budget. Reservation bytes are not memory growth. |
| `preparationLimits.maxSdkWorkUnits` | 100,000,000 | Smallest tested decade completing both large preparations when memory permits: 1,000,000 completed the records, but 10,000,000 still refused the chain. The complete qualified chain recipe took 283.408-289.198 ms, including 128.787-131.579 ms preparing. Lower and remeasure for a smaller CPU budget. |
| `limits.patternSearchWorkUnits` | 250,000,000 (default) | Bounds one uncancellable pattern search, on either lane; insufficient work returns `pattern-search-work-limit`. Raise it or use `null` to remove the ceiling; neither selects a lane. This is not a deadline. |
| `limits.evaluationSdkWorkUnits` | 100,000,000 | Smallest tested decade deciding both large values: 1,000,000 returned no-verdict for the records, as did 10,000,000 for the chain. The hostile pattern returned no-verdict in 3.468 ms with `evaluation-work-limit`, versus 1.858 s before the default search ceiling. Default limits now refuse that search with `pattern-search-work-limit`. Use this for hostile work, not memory sizing. Units are not a deadline. |
| `limits.evaluationSdkReservationBytes` | 4 MiB | Completes the 3,000-record value and 16,000-link chain. With 16 MiB to prepare, the records stay on Original, where 1 MiB returns `semantic-analysis-memory-limit`; with the default 512 MiB the compiled lane decides them within 1 MiB. The 49,000-link chain needs 8 MiB in the complete recipe; at 4 MiB it returns `semantic-analysis-memory-limit`. This is SDK accounting, not all allocation. |
| Validation `maxFindings` | 100 | Smallest nonzero retention tested. On 100,000 invalid operations it saved 2.813 MiB versus 4,096 findings; it is secondary to admission limits. Truncation does not change rule conclusions. |

Setting these limits selects no lane: each is enforced on whichever lane decides
a value, so an eligible schema keeps the faster compiled lane. The work and
reservation accounting is the SDK's; it is not a deadline or a cap on all
isolate allocation.

At a request boundary, distinguish `no-verdict` from `fails`. A Worker must not
accept an undecided value or label it schema-invalid. For example, return 503
with the fixed `detail.code` for `no-verdict`, 422 for `fails`, and 200 for
`satisfies`; choose a separate error response for `undefined`. Apply the same
policy to `evaluate` and `explain`, and bound retries rather than automatically
raising limits. The service example implements this mapping.

Apply JSON limits to documents, supplied resources **and values**. Ordinary
`evaluate(value)` uses default JSON admission; to enforce these smaller limits,
use `parseJson(text, { limits: jsonLimits })`, check for `parsed`, evaluate its
exact owner, then dispose it. For example, reuse these option objects:

```ts
const MiB = 1024 * 1024;
const jsonLimits = { maxBytes: 4 * MiB, maxNodes: 250_000, maxDepth: 10_000 };
const preparationLimits = {
  maxSdkReservationBytes: 16 * MiB, // up to 3,000 supplied records or 16,000 links
  maxSdkWorkUnits: 100_000_000,
};
const prepareOptions = {
  preparationLimits,
  limits: {
    evaluationSdkWorkUnits: 100_000_000,
    evaluationSdkReservationBytes: 4 * MiB,
  },
};
// Document.parse(text, { limits: jsonLimits })
// document.validate({ limits: { maxFindings: 100 } })
// parseJson(resourceText, { limits: jsonLimits })
// new ExternalSchemas(entries, { limits: preparationLimits })
// resources.with(uri, exactValue, { limits: preparationLimits })
// Import defaultEvaluator from "@openbindings/sdk/json-schema-evaluator".
// schema.prepare(defaultEvaluator, { ...prepareOptions, resources })
// resources.prepare(uri, defaultEvaluator, prepareOptions)
// parseJson(valueText, { limits: jsonLimits })
// prepared.evaluate(exactValue)
```

`validateDocument(text, { limits: jsonLimits })` accepts admission limits only;
use `Document.parse` then `Document.validate` to limit findings. Registration
and preparation choose separate allowances; a registration policy does not
carry into a later prepare call. Bound aggregate supplied resources and cached
owners too. Pattern, resource-count and reference-report allowances were not
qualified by this sweep; measure and budget them separately before admitting
workloads that use them. Increasing one allowance requires revisiting the
remaining budget and qualifying the deployed Worker.

## Document memory

Default-limit validation, MiB of linear memory after the call. "Many" means
operations with 600-character descriptions and two-property inputs; "nested"
means up to 2,000 object-schema levels with sibling string properties. Requested
sizes are rounded down by the generators; the runner records exact byte counts.

| Requested size, MiB | Many | Nested |
| ---: | ---: | ---: |
| 1 | 4.750 | 4.500 |
| 2 | 7.063 | 7.063 |
| 8 | 22.188 | 22.063 |
| 16 | 42.250 | 41.938 |
| 24 | 74.313 | 74.313 |
| 32 | 82.313 | 82.125 |

| Other default-limit shape | Input bytes | Linear MiB |
| --- | ---: | ---: |
| 999,000 zeros, about a million nodes | 1,998,051 | 52.250 |
| 499,000 object members, about a million nodes | 5,876,941 | 55.938 |
| 333,320 copied `$id` paths | 33,262,164 | 209.438 |

Ordinary shapes would fit the 64 MiB target at 16 MiB of input
(`42.25 + 16 = 58.25`), but node-dense and copied-identifier shapes invalidate
that as a general admission rule. Set bytes and nodes together.

## Preparation memory

The tables below were rerun with the same release build as the document and
complete-recipe tables. The default-limit capacities and contained preparation
thresholds reproduced the previous measurements; the supplied sweep now also
applies its selected allowance during registration.

Each record has eight properties, two required, with integer, string, number,
boolean, array and enum checks and no additional properties. "Supplied" here
means a contained operation input referring to an `ExternalSchemas` resource,
not direct supplied-root preparation. "Distinct" adds the record index to each
property name. Values satisfy the schemas. All calls below use default limits.

| Records | Placement | Before prepare MiB | Growth MiB | After prepare MiB |
| ---: | --- | ---: | ---: | ---: |
| 100 | contained | 2.938 | 1.188 | 4.125 |
| 1,000 | contained | 5.438 | 14.000 | 19.438 |
| 3,000 | contained | 15.250 | 41.500 | 56.750 |
| 100 | supplied | 2.688 | 1.438 | 4.125 |
| 1,000 | supplied | 5.750 | 13.750 | 19.500 |
| 3,000 | supplied | 15.250 | 41.750 | 57.000 |
| 3,000 | contained, distinct | 15.375 | 42.000 | 57.375 |
| 3,000 | supplied, distinct | 15.375 | 42.250 | 57.625 |

| Pointer-chain links, ending in integer | Before prepare MiB | Growth MiB | After prepare MiB |
| ---: | ---: | ---: | ---: |
| 1,000 | 2.875 | 1.125 | 4.000 |
| 4,000 | 3.375 | 6.188 | 9.563 |
| 16,000 | 5.625 | 26.563 | 32.188 |
| 32,000 | 9.250 | 53.188 | 62.438 |
| 49,000 | 15.938 | 73.625 | 89.563 |

Choose preparation's reservation by the workload it admits. Among contained
records at 10, 100, 300, 1,000 and 3,000 and chains at 1,000, 4,000, 16,000 and
49,000 links, these are the largest **tested** completions, not absolute maxima.
Only `preparationLimits.maxSdkReservationBytes` is changed in this table:

| Allowance MiB | Contained records | Chain links |
| ---: | ---: | ---: |
| 8 | 3,000 | 4,000 |
| 16 | 3,000 | 16,000 |
| 32 | 3,000 | 16,000 |
| 64 | 3,000 | 49,000 |

The rule is to start with the smallest row that admits the application's
required shape, then measure total linear capacity with its real document and
value, leaving room for host memory and other owners. If that exceeds the host
budget, reduce the admitted workload. For shapes beyond these rows, use the
runner's completing-allowance search and qualify actual capacity separately.
Preparation charges held collection capacities and shared owners, with
version-bound profiles for fixed compiler and dependency construction. Native
counting-allocator qualification on 43 record/resource and cold-dialect samples
measures charge/peak requested held heap at 1.000735-1.690947; a separate large
`const` sample measures 1.340629. These factors exclude allocator metadata,
stack, RSS and reallocation overlap, and do not qualify the chain family.

The completing allowance divided by Wasm growth is a different ratio: 4.29-15.06
on the nonzero-growth rows below, rather than the previous 34-91. Zero growth
reuses capacity committed during admission and does not mean zero allocation.
Binary-search brackets are within 1%; these are completing upper endpoints,
not exact byte minima.

| Shape | Size | Refused MiB | Completing MiB | Growth MiB | Allowance / growth |
| --- | ---: | ---: | ---: | ---: | ---: |
| records | 10 | 0.089 | 0.090 | 0.000 | undefined |
| records | 100 | 0.307 | 0.309 | 0.000 | undefined |
| records | 300 | 0.797 | 0.805 | 0.188 | 4.29 |
| records | 1,000 | 2.109 | 2.125 | 0.438 | 4.86 |
| records | 3,000 | 6.281 | 6.312 | 0.000 | undefined |
| chain | 1,000 | 1.078 | 1.086 | 0.000 | undefined |
| chain | 4,000 | 3.781 | 3.812 | 0.313 | 12.20 |
| chain | 16,000 | 14.750 | 14.875 | 2.250 | 6.61 |
| chain | 49,000 | 44.000 | 44.250 | 2.938 | 15.06 |

The 3,000-record allowance falls from the previous 105 MiB to 6.312 MiB.
Start at 8 MiB for contained records or up to 4,000 links. Use 16 MiB when
registering 3,000 supplied records or preparing 16,000 links, then qualify
the application's actual capacity against its host budget. This is a starting
policy for those shapes, not a guarantee that an arbitrary schema fits.

Setting `preparationLimits.maxSdkReservationBytes` gave these outcomes and
linear-memory growth across preparation, or across registration if it refuses.
Registration receives the same allowance. Records are 3,000 contained/supplied;
the chain has 49,000 links. Each cell starts from a fresh process.

| Allowance MiB | Records, contained / supplied | Chain |
| ---: | --- | --- |
| 8 | prepare ready / register refused, 0 / 0 MiB | prepare refused, 0 MiB |
| 16 | ready / ready, 0 / 0 MiB | refused, 0 MiB |
| 32 | ready / ready, 0 / 0 MiB | refused, 2.938 MiB |
| 64 | ready / ready, 0 / 0 MiB | ready, 6.813 MiB |
| 512 (default) | ready / ready, 41.500 / 41.813 MiB | ready, 74.125 MiB |

Preparation refusals have `failure.kind: "limit"` and
`failure.details.resource: "preparation-sdk-reservation-bytes"`. Registration
throws `SdkError` with code `resource`. All allowed a
later small preparation and evaluation in the same instance. No tested growth
exceeded its allowance, but this is **not a cap on linear-memory growth**:
reservations omit allocator overhead, prior admission/registration, and some
dependency allocation. They can also refuse well before that much memory is
allocated. The 512 MiB default exceeds the isolate ceiling.

No limit selects a lane. Preparation builds the compiled lane within what the
allowance leaves and keeps it only where it fits; below 512 MiB these three
workloads do not fit it and stay on Original. A compiled construction whose
charge cannot fit is abandoned before its schema walk, but finding a schema's
reach comes first: for the chain at 64 MiB it raised growth from 2.938 MiB,
measured when nondefault allowances skipped the compiled lane, to 6.813 MiB.
Repeating the sweep with `evaluationSdkWorkUnits: 100_000_000` produced the same
outcomes, including the supplied registration refusal at 8 MiB, and the same
growth, but for the chain's 0.5 MiB variation at 512 MiB. Use preparation
reservations for preparation storage and evaluation work units for work.

## Registration memory

Registration keeps the supplied JSON arena and its identity index. It counts each
shared arena once, follows collection capacity and releases temporary index and
normalization storage. That retained source is already available to preparation,
so registration and preparation have different minimum allowances.

These byte-exact Node searches confirm that the successful allowance minus one
byte refuses; both use 100,000,000 registration work units. Before is `3fcabf67`.

| Supplied records | Before MiB | After MiB |
| ---: | ---: | ---: |
| 1,000 | 6.023 | 2.500 |
| 3,000 | 19.691 | 9.632 |

The native counting allocator measures the source arena once plus peak held
registration storage, excluding released parsing scratch. Across 39 record,
chain, shared-owner, identifier and subtree samples, charge/held-heap is
1.000000-1.102068, within the same 1.0-1.7 qualification used for preparation.
Native 1,000 and 3,000 records need exactly 3,146,176 and 12,198,288 bytes,
both 1.000000 times their measured held heap. Before, the ratios were 2.174401
and 1.864741. Native widths differ from Wasm; these are not Wasm-growth ratios.
The repeated release registration comparison improved production native time 17-22% and
Node time 19-21%; native held memory fell by 104 bytes per tested shape and
Wasm capacity was unchanged. Commands and instruments are in the
[runner instructions](../tools/workers-memory/README.md#registration-and-the-complete-guide-recipe).

## Complete guide recipe

Every documented shape below uses the code block's JSON limits for the document,
supplied resource and value, 100 retained validation findings, the selected
registration limits, and the preparation/evaluation limits together. Each row
runs twice in fresh processes: constructor / `with()`. All owners remain alive
until the synchronous recipe finishes. Both modes have the same outcome. Values separated by `/` in either measurement
column are constructor / `with()`.

The starting options are 16 MiB for registration/preparation and 4 MiB for
evaluation. Explicit larger-chain rows change only the allowances shown.
A refusal stops the recipe at that stage. Contained workloads register one
Boolean resource to exercise both registration APIs. Annotation-only array,
object and deep JSON documents also select that Boolean schema for preparation
and evaluation; other contained workloads select their documented schema.
The original document remains alive. Nested-schema admission can succeed while
preparation refuses its independent schema-depth limit
(`preparationLimits.maxSchemaDepth`, 256 schema levels by default). The 250,000 array and
125,000 object shapes exceed 250,000 total nodes once the document wrapper is
included. Copied-ID and findings rows also show why admission-only results do
not promise a completed request.

| Workload | Outcome / stopping stage | Linear high-water MiB | Complete recipe ms |
| --- | --- | ---: | ---: |
| many, 1 MiB | satisfies | 5.000 | 71.043 / 70.894 |
| nested, 1 MiB | prepare: schema-depth-limit | 4.750 | 65.728 / 66.860 |
| many, 2 MiB | satisfies | 7.500 | 83.541 / 84.350 |
| nested, 2 MiB | prepare: schema-depth-limit | 7.500 | 79.362 / 78.587 |
| many, 8 MiB | parse document: byte-limit | 5.938 | 26.958 / 27.041 |
| nested, 8 MiB | parse document: byte-limit | 5.938 | 26.453 / 26.401 |
| many, 16 MiB | parse document: byte-limit | 5.938 | 29.398 / 30.245 |
| nested, 16 MiB | parse document: byte-limit | 5.938 | 27.846 / 27.320 |
| many, 24 MiB | parse document: byte-limit | 5.938 | 33.854 / 33.180 |
| nested, 24 MiB | parse document: byte-limit | 5.938 | 28.910 / 28.635 |
| many, 32 MiB | parse document: byte-limit | 5.938 | 33.969 / 31.313 |
| nested, 32 MiB | parse document: byte-limit | 5.938 | 29.895 / 29.819 |
| array, 999,000 | parse document: node-limit | 16.125 | 18.574 / 18.534 |
| object, 499,000 | parse document: byte-limit | 5.938 | 25.870 / 25.856 |
| 333,320 copied IDs, about 32 MiB | parse document: byte-limit | 5.938 | 115.602 / 101.214 |
| 40,000 copied IDs, about 4 MiB | prepare: preparation-sdk-reservation-bytes | 30.313 | 207.632 / 215.377 |
| 80,000 copied IDs, about 4 MiB, with fragments | validate: schema-mismatch | 45.875 | 293.028 / 292.837 |
| 80,000 copied IDs, about 8 MiB, with fragments | parse document: byte-limit | 5.938 | 27.311 / 28.118 |
| array, 250,000 | parse document: node-limit | 14.688 | 12.119 / 12.359 |
| object, 125,000 | parse document: node-limit | 15.438 | 17.428 / 17.328 |
| deep, 9,990 | satisfies | 3.250 | 48.712 / 49.388 |
| findings, 100,000 | parse document: node-limit | 16.188 | 20.879 / 21.108 |
| 10 records, contained | satisfies | 2.750 | 57.444 / 57.674 |
| 100 records, contained | satisfies | 4.188 | 72.576 / 69.993 |
| 300 records, contained | satisfies | 8.000 | 91.806 / 94.274 |
| 1,000 records, contained | satisfies | 7.188 / 7.563 | 99.208 / 98.838 |
| 3,000 records, contained | satisfies | 17.938 | 170.537 / 170.537 |
| 3,000 records, contained, distinct | satisfies | 18.063 | 185.576 / 187.399 |
| 10 records, supplied | satisfies | 2.688 | 57.510 / 59.094 |
| 100 records, supplied | satisfies | 4.125 | 72.848 / 71.949 |
| 300 records, supplied | satisfies | 7.938 | 95.131 / 95.731 |
| 1,000 records, supplied | satisfies | 6.625 / 7.000 | 105.809 / 106.231 |
| 3,000 records, supplied | satisfies | 16.813 | 191.566 / 191.527 |
| 3,000 records, supplied, distinct | satisfies | 17.750 | 225.282 / 222.238 |
| 1,000 links | satisfies | 4.000 | 74.246 / 74.015 |
| 4,000 links | satisfies | 9.688 | 126.391 / 126.807 |
| 16,000 links | satisfies | 8.313 | 127.732 / 127.319 |
| 32,000 links | prepare: preparation-sdk-reservation-bytes | 12.375 | 141.759 / 140.812 |
| 49,000 links | prepare: preparation-sdk-reservation-bytes | 18.188 | 167.188 / 166.440 |
| hostile pattern | evaluate: evaluation-work-limit | 10.250 | 56.507 / 56.963 |
| 49,000 links, 64 MiB preparation, 4 MiB evaluation | evaluate: semantic-analysis-memory-limit | 24.313 / 23.750 | 273.126 / 272.623 |
| 32,000 links, 64 MiB preparation, 8 MiB evaluation | satisfies | 17.938 | 210.841 / 207.854 |
| 49,000 links, 64 MiB preparation, 8 MiB evaluation | satisfies | 23.750 | 283.408 / 289.198 |

The 3,000-record supplied recipe reaches 16.813 MiB linear capacity, or
17.750 MiB with distinct names, with both registration APIs. The qualified
49,000-link recipe reaches 23.750 MiB and completes in 283.408-289.198 ms.
Its document is 1,790,902 UTF-8 bytes; retain room for the host body, supplied
resource/value texts, JavaScript objects and concurrent requests as well.
These complete-recipe observations support the starting settings only for the
listed completing shapes; they are not a blanket schema admission guarantee.

## Handler habits

- Dispose every owner with `using` or `try`/`finally`: parsed values, documents,
  conformance proofs, schemas, prepared schemas and resource sets.
  Canonical entry reads such as `operations()` and `operation(key)` return detached,
  runtime-frozen records with no handles and nothing to dispose. Keep records across
  an `await` freely; navigation and exact payload queries use a live proof and keys.
  The [synchronous disposal probe](../tools/workers-memory/README.md#entry-disposal)
  measures 10,000 undisposed `operations()` calls in one turn.
- A forgotten `Schema` or `ExactJson` acquired from a document keeps its whole document
  in Wasm memory until disposed or finalized, even after the proof and document handles
  are disposed. Finalizers are best effort. Entry records do not pin that storage.
- Do not hold owners across an `await`. Read the bounded body first,
  finish SDK work synchronously, copy needed plain results, dispose, then await
  further I/O. Concurrent retained owners add to the same isolate's high-water mark.
- A timer-driven `AbortSignal` cannot interrupt synchronous SDK work: the timer
  cannot run until the call returns. The default per-search ceiling now refuses
  the measured hostile pattern before its uncancellable search runs. A search
  for lookaround or a backreference instead runs until it reaches the ceiling:
  72 to 131 ms in Node's Wasm for the
  [shapes measured](../crates/openbindings-json-schema-evaluator/PATTERN-WORK.md#backtracking-matcher).
  The ceiling does not bound an entire request or let timers interrupt admitted
  searches. Keep a cumulative work cap for aggregate work. A pre-aborted signal
  works.
  Before the ceiling, local workerd on 2026-11-14 measured a hostile evaluation stalling a ping
  to the same isolate for 1,671-1,947 ms; this is not deployed-platform timing.

## Memory exhaustion

A trap from SDK Wasm execution, including allocation failure, throws `SdkError` with code
`wasm-trap` and the fixed message `The OpenBindings WebAssembly instance trapped
and can no longer be used.` Validation and preparation fail immediately with
that code until `initialize()` successfully starts a replacement. The SDK
discards the trapped instance, reuses the previously initialized compiled
module and seeds the new runtime in request context. Concurrent calls to
`initialize()` share one attempt. A failed attempt rejects and can be retried.

The failure witness is a 49,000-link preparation under a 64 MiB Wasm cap.
Before this boundary guard, its bare `RuntimeError: unreachable` left preparation
broken while small-document validation still worked. That behavior was reproduced
in Node and local workerd on 2026-11-14. The package's child-Node regression now
caps memory with `--wasm-max-mem-pages=1024` and checks the stable error, immediate
follow-up refusals, safe disposal and successful validation after replacement.

Return an error such as 503 for the operation that trapped. Call and await
`initialize(module)` at the start of each request, including requests after a
trap. A promise saved by the application at startup describes only that start.
Recreate cached documents, resources and prepared schemas from their source inputs.
After replacement, using an old owner throws `SdkError` with code
`disposed-handle`. A request suspended at an await while another request
recovers can resume holding such an owner; answer it with 503 as well, so the
client retries against the rebuilt state. Its `dispose()` remains safe, as do late finalizers. Detached
reports and copied bytes stay usable. Reclamation timing and available memory
for a replacement depend on the host.

For local failure probes, workerd's
`v8Flags = ["--wasm-max-mem-pages=2048"]` caps linear memory at 128 MiB
(65,536 bytes per page). It excludes the JS heap and compiled code and cannot
simulate the platform's complete memory accounting or CPU enforcement.
