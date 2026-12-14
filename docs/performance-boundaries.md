# Performance and allocation boundaries

This page retains dated measurements and implementation history for maintainers.
It is not a current latency guarantee or a release qualification. Use
[current capabilities](../CAPABILITIES.md) and the
[evaluator execution policy](../crates/openbindings-json-schema-evaluator/README.md#execution-paths)
for supported APIs, routing and limits.

The November sections describe the restored compiled lane's current admission
rules and their recorded experiments. The October measurements describe older
revisions, including removed API names, caches and preparation algorithms. In
those historical sections, "now", "current", "before" and "after" refer to the
measured revision, not this checkout. No old limit setting is an integration
instruction. The document-validation and diagnostic-allocation tables retain
measurements of engine `a2e5a380018754bf8b96ffebadd4545fec0a07cb` on macOS 26.6.2
arm64, Rust 1.99.0 and wasm-bindgen 0.2.129, with later dates stated locally.
Matched candidate performance and final hosted-platform qualification require
separate runs. The performance workflow's timing remains advisory.

## Uncancellable pattern searches (November 2026)

Original charges a conservative bound on the work of its unmodified matcher.
Finite anchored searches charge only the positions they can inspect. Unanchored
searches may prove a match in a bounded prefix; an inconclusive prefix returns
the search-limit code. Assertions retain the complete input. The
[bound derivation](../crates/openbindings-json-schema-evaluator/PATTERN-WORK.md)
describes the pinned engine and the public ordinary and hostile corpora.
Cancellation is observed before and after the matcher call, never during it. The default `pattern_search_work_units`
(`patternSearchWorkUnits` in TypeScript) is 250,000,000. A larger charge returns
`no-verdict`, reason `limit-exceeded`, code `pattern-search-work-limit`, before
a linear search, and when a backtracking search for lookaround or a
backreference reaches the ceiling. The separate code identifies this safety
ceiling even when the caller has set no cumulative work cap, and its fixed
diagnostic contains no document values. Callers can raise the ceiling or remove
it with Rust `None` / TypeScript `null`; the latter uses the same numeric
validation and defaults read from Wasm as the other evaluator limits.

This follows the compiled lane's uncancellable-work policy below: a work bound
chosen using reference-host measurements, not an elapsed-time ceiling. The limits
principle leaves interruptible work to the caller. Work that cannot be cancelled
gets a default like storage because the caller's other control is unavailable.
It bounds one search, not the sum of searches or the whole request. A cumulative
work cap remains optional, and hard interruption requires host isolation.

Every lane enforces this ceiling, at its default or any other value, and
changing it selects no lane. The compiled `pattern` keyword charges each search
as Original does and leaves a search past the ceiling to Original, whose bounded
search may still decide it; a value whose `patternProperties` names could take
one search past the ceiling is left to Original before the pass. Both hostile
counted repetitions in the review reach Original that way.

The held work-counter repair accompanies this ceiling: `Graph` accounts in
`u64` only when a cumulative cap exists, and pattern factors are widened before
multiplication. An uncapped call has no ledger to overflow. Shared preparation
receives the entire charge, split into pointer-sized chunks on wasm32. Remaining
allowances clamp before conversion. Public cumulative cap types stay unchanged;
TypeScript numeric limits remain nonnegative 32-bit integers.

The following historical calibration predates the refined state weights and
finite inspection bounds. Calibration on 2026-11-14 used macOS 26.6.2 arm64, Rust 1.99.0 release,
wasm-bindgen 0.2.129 and Node 22.19.0. For each pattern, the public ceiling
located its exact program weight with an empty input; the measured late-mismatch
input then spent almost 250,000,000 units. The Wasm run used a 50,331,647-byte
reservation to keep every shape on Original, including the alternation. Three
evaluations per shape gave:

| Pattern family | Input bytes | Charge | Native median ms | Wasm median ms |
| --- | ---: | ---: | ---: | ---: |
| `nested-20` | 30,261 | 249,994,382 | 1.52 | 2.31 |
| `nested-50` | 4,973 | 249,998,214 | 29.63 | 46.06 |
| `nested-100` | 1,247 | 249,925,728 | 98.12 | 161.95 |
| `nested-200` | 311 | 249,681,432 | 41.45 | 70.36 |
| `loop-20` | 30,144 | 249,992,485 | 122.08 | 193.04 |
| `loop-50` | 4,969 | 249,956,210 | 116.80 | 189.26 |
| `loop-100` | 1,247 | 249,965,664 | 106.76 | 172.96 |
| `loop-200` | 311 | 249,691,416 | 42.65 | 69.32 |
| `nullable-200` | 310 | 249,627,571 | 76.42 | 126.21 |
| `alternation` | 798,721 | 249,999,986 | 19.98 | 35.76 |

The nested form is `^(?:a{1,N}){1,N}$`; the looping form is
`^(?:(?:a{1,N}){1,N}|a)*$`; `nullable-200` uses `a{0,200}` in the nested
form; `alternation` is `^(a|aa)*$`. Values are repeated `a` ending in `b`.
The worst observed admitted sample was 122.23 ms native and 193.73 ms in Wasm.
The chosen ceiling leaves conservative margin below the compiled lane's about
800 ms of ordinary uncancellable application work on this reference host, while
keeping both in the hundreds-of-milliseconds range. These finite shapes do not
prove a maximum latency for every admitted pattern, machine or engine build.

The review's two 200-by-200 patterns charge 800,261 and 800,293 units per input
position. Both are refused at 2,001, 20,001 and 50,001 characters by default in
Rust and TypeScript, with the same outcome and code. Removing the ceiling runs
them to a verdict. The full native `redos-control` case (50,001 characters)
returned `pattern-search-work-limit` in 0.185 ms by default, versus `fails` after
20,672 ms with the ceiling removed. The 20,001-character nested form took
0.109 ms versus 5,696 ms. The supplied TypeScript witness refused in 0.2-3.6 ms
by default; removing the ceiling returned `fails` at 20,001 and 50,001 characters
in 15,551 and 11,708 ms in one-shot runs. An ordinary anchored pattern still
gives its usual verdict.
The wide-counter regression uses an early mismatch at 20,001 characters with the
search ceiling removed: no cumulative cap gives `fails`, while `u32::MAX` gives
`evaluation-work-limit` on native and Wasm.

Ordinary evaluation used the unchanged `tools/evaluator-bench` release instrument
before and after, with 200,000 evaluations per fresh process and 11 alternating
pairs in each of two batches. The simple pattern was `^[A-Za-z]+$`, the VM
pattern `^(ab|cd)+$`, and the value `abcdabcd`. A reservation of 50,331,647 bytes
selected Original under that revision's policy; default settings retained
compiled selection. All timed
outcomes were `satisfies`. Medians in ns/value:

| Workload | Before | After | Repeat before | Repeat after |
| --- | ---: | ---: | ---: | ---: |
| Simple, default lane | 59.54 | 59.13 | 59.98 | 59.60 |
| Simple, Original | 641.44 | 652.80 | 653.30 | 662.99 |
| VM, default lane | 73.69 | 71.56 | 74.17 | 70.61 |
| VM, Original | 1,021.88 | 1,035.87 | 1,040.48 | 1,043.75 |

The largest increase was 1.8%, 11.4 ns for Original simple patterns; the repeat
was 1.5%, 9.7 ns. Repeat ranges overlapped for every workload. These small
changes do not trigger the instrument's advisory timing threshold; the runs do
not claim a speedup or establish zero cost. Both binaries were built with
`cargo build --locked --release --manifest-path tools/evaluator-bench/Cargo.toml`;
the same instrument sources, compiler and requests were used on both sides.
Calibration and ordinary timing are separate from deployed Worker qualification.

## Per-owner retained storage (November 2026)

Rust `ComparisonContext::retained_bytes()` estimates allocations kept alive by
the context, including complete exact source arenas and completed reference
indexes. Like `Document::retained_bytes()`, it uses existing capacities and
estimated tree occupancy only when called. It adds no preparation or evaluation
work. Shared storage is counted per owner, so summing separate owner estimates
overcounts sharing. It is neither resident memory nor what dropping a handle
frees, and excludes allocator overhead and Wasm memory growth. Later indexing
and source-location lookups can grow the estimate. Concurrent calls can observe
that growth; the estimate is not an atomic heap snapshot or a hard admission cap.

The [retained-size qualification tool](../tools/retained-size-qualification/README.md)
compares context estimates with requested live allocation bytes for cold and
warmed contexts at 10, 100 and 500 operations. The factor-two test applies only
to those shapes. Rust `SchemaValidator::retained_bytes` defaults to `None`;
`PreparedSchema::retained_bytes` forwards it. The default evaluator estimates
its SDK lane's original environment, source snapshots, supplied resources,
completed caches, plan maps, operands and patterns. Shared storage is counted
once within a validator and again for each separately queried owner. Regex NFA
representation sizes and collection occupancy are estimates where capacities
are not exposed. Process-wide packaged schemas and fixed format validators are
excluded. The compiled `jsonschema` lane returns `None` because the library's
retained allocations are opaque; its internals are neither modeled nor wrapped.
Custom validators keep the default `None` unless they implement accounting.

`PreparedOperation::retained_bytes` sums its document snapshot, operation name
and present prepared-schema slots, returning `None` if any present slot does.
Absent slots add nothing. Summing slots deliberately counts shared storage per
owner, so an operation estimate can exceed its unique live allocation bytes.
The qualification tool also checks SDK validator estimates against a counting
allocator at 10, 100 and 500 operations, after dropping preparation inputs,
and reports live bytes with `None` for the library lane. Queries do no retained
bookkeeping. Preparation and evaluation never call them. This is a Rust API;
the TypeScript facade has no corresponding method.


The November 14 owner-ruling qualification on macOS 26.6.2 arm64 found SDK
validator estimate/live ratios of 0.973, 1.001 and 1.008 at 10, 100 and 500
operations. The compiled lane returned `None` at every size. Matched
`tools/evaluator-bench` runs against `bc012c01` covered scalar, reference-heavy
and SDK-lane missing-reference workloads. All 20 mode comparisons stayed within
the timing thresholds; warm preparation and evaluation allocation counts,
requested bytes and peak heap were unchanged. This shared-host qualification
uses two batches of 20 pairs, not a portable latency or memory guarantee.

## Limits principle (November 2026)

Comparison `max_work`, preparation `max_sdk_work_units` and pull
`max_relationship_work` are `Option<usize>`, all `None` by default. A time bound
is the caller's choice through `WorkControl` cancellation or `Some(work_units)`.
Their memory defaults remain 64 MiB, 512 MiB and 64 MiB, respectively, for
conservative reservations of storage held at once. Scratch releases its charge
when dropped; retained reports, shared normalized targets, indexes and prepared
programs stay charged. Mixed construction estimates remain conservative until
their owning construction ends. These are SDK estimates, not total process
memory bounds or allocator accounting.

Preparation now charges held collection capacities and shared program owners
at their storage lifetimes. Cold fixed compilers and dependency construction
use version-bound profiles. Native counting-allocator qualification on 43
record/resource and cold-dialect samples measures charge/peak requested held
heap at 1.000735-1.690947. A 262,156-byte `const` schema charges 3,920 bytes for
2,924 held bytes (1.340629 times): its payload is already owned on entry and
fixed syntax checking does not copy it. Its syntax work extent is unchanged.
The meter excludes allocator metadata, stack, RSS and reallocation overlap;
these samples qualify the pinned profiles, not every possible schema. Wasm
linear-memory growth and allowance/growth ratios are a separate measurement
in the [Workers guide](workers.md#preparation-memory).

On this host, a starting preparation suggestion is
`max_sdk_work_units: Some(250_000_000)`. On 2026-11-12 it reached its work cap in
250.8 ms preparing a large supplied schema with 5,500 eight-property records,
each with a distinct bounded name pattern. With `Some(300_000_000)` that same
schema completed in 242.1 to 249.6 ms (three fresh processes, median 245.9 ms).
This is an observation of this host, Darwin 25.6.0 arm64 with Rust 1.99.0,
release thin LTO and one codegen unit. It is a suggestion to measure against an
application's own documents and hardware. Units do not bound every dependency
operation and do not establish a portable duration or hard deadline. A
preparation work cap selects no lane: compiled construction runs within what the
Original plan leaves of it, and a compiled lane that does not fit leaves the
schema on Original. Use cancellation for an application elapsed-time policy.

The sequential public API probe used the workspace's pinned dependencies. The
interface workload is the maintainer's 40 named eight-property record schemas,
with inputs and outputs referencing them. Pull adds one operation and binding per
item, 40 shared records, and 20 declared uses per binding. Preparation uses an
object containing 1,000 or 3,000 eight-property records, as both a contained and
a supplied schema. Each call starts from a fresh process and an already parsed
input; ingestion and conformance are outside the elapsed preparation/comparison
measurement. No other Cargo or benchmark job runs concurrently.

The measurement table records median release elapsed time and maximum observed
requested live heap across three samples. The peak includes the input baseline;
the incremental peak is measured above that baseline. System allocator metadata,
arenas, stack and internal realloc overlap are excluded. Peak RSS was unavailable:
the sandbox denied `/usr/bin/time -l` access to `sysctl kern.clockrate`.

| Public operation | Items | Elapsed ms | Peak heap MiB | Incremental peak MiB |
| --- | ---: | ---: | ---: | ---: |
| Interface self-comparison | 1,000 | 14.516 | 4.896 | 1.451 |
| Interface self-comparison | 3,000 | 42.617 | 13.708 | 3.028 |
| Pull relationships | 1,000 | 4.957 | 9.542 | 1.843 |
| Pull relationships | 3,000 | 13.971 | 22.386 | 3.394 |

The former contained/supplied preparation rows could not be reproduced on
2026-11-14: the exact generator and invocation were not found in this
repository's `tools/`, benchmark fixtures, tests, examples or this page's
commands. Their numbers have been removed rather than used to predict Worker
cost. The [Workers guide](workers.md#preparation-memory) measures a separately
specified eight-property-record workload in the built TypeScript package.
Its supplied case prepares a contained reference to a supplied resource;
it is not a direct `ExternalSchemas.prepare` call or a native heap measurement.

The decision receipt records all release boundaries, conservative sites left
cumulative, commands and raw samples. These observations are not a release or
hosted-platform performance qualification.

## Schema comparison membership (2026-11-14)

Directional enum membership uses a sorted vector of borrowed exact instance
values, built by fallible heapsort, and binary searches. Required names use the
order normalization already supplies. For combined set sizes N this needs at
most O(N log N) comparisons; value sizes still determine each exact comparison's
work. Single lookups and sets of at most eight values use linear scans. No
input-value hashing or lossy serialization participates in equality. Authored
enum order and first-failure reasons are retained. The amended profile continues
past unresolved members and union pairs to find later eligible failures; a
compatible counterpart may still end that variant's coverage search.

The review witness compares N strings against 2N strings, with all matching
values after a disjoint prefix. On Darwin arm64, Rust 1.99.0, release thin LTO,
one codegen unit, the unchanged `2351ac2` code and repaired code measured:

| N | Before ms | After ms | Verdict |
| ---: | ---: | ---: | --- |
| 2,000 | 75.082 | 1.568 | Compatible |
| 8,000 | 891.613 | 6.757 | Compatible |
| 32,000 | 13,792.196 | 30.785 | Compatible |

These are single fresh-process samples, with inputs parsed before timing and no
concurrent build or test. Small sets, required names, const against enum and
reference paths were measured the same way: ten alternating baseline and
candidate pairs showed small-case median ratios from 0.992 to 1.022, with pair
ranges crossing 1.0 for each; the 8,000-name required case improved from
324.091 ms to 4.672 ms. These are local observations, not a
portable timing guarantee. At this pin, `tools/evaluator-bench` has no
schema-comparison dependency or directional-comparison workloads.

## Prepared value contracts

Here “value contract” refers to a prepared schema. Retain a `PreparedSchema`
for repeated validation. Reusing a conformant document and `ExternalSchemas`
also saves work, but each `prepare` call prepares a fresh schema. The SDK does not transparently cache arbitrary custom
evaluator results.

The Original evaluator builds an enum index only after repeated queries within
one evaluation. For more than eight choices, the first `ilog2(m)` membership
queries against the same schema position use the first-match linear walk. The
next query uses fallible in-place heapsort over four-byte choice positions;
subsequent queries use binary search. Across `q` queries, this takes order
`(m + q) log m` choice comparisons, with exact comparison also depending on each
JSON value's size. Enums of eight choices or fewer always use the linear walk.
The common single-query counter is inline, so a single query allocates nothing
new and adds no work debit. Other nodes use accounted entries keyed by schema
position. No index, enum state or enum charge is added during preparation.

Indexes and sorting use the evaluation's own reservation ledger and existing
`semantic-analysis-memory-limit` refusal. Exact comparison scratch is released
after each comparison; retained index storage stays charged. A sorted index of 20,000
choices costs 80,000 bytes, plus any counter-entry storage and comparison scratch.
Every evaluation starts fresh: retaining a prepared schema never warms an enum
index or changes a later call's work limit boundary. No fingerprint or secret
seed is involved. Exact ordering uses mathematical decimals, decoded UTF-16
strings and member-order independent objects, with heap frames for nesting.

`uniqueItems` still fingerprints each item and sorts the fixed-width candidates.
A same-fingerprint group of at most eight retains pairwise exact verification;
larger groups use that same charged heapsort and exact order over four-byte
positions, then compare neighbours. The first eight candidates may already
have undergone bounded pairwise checks. A group of `g` distinct colliding items
now needs order `g log g` exact comparisons, independent of host seed entropy.
The forced-collision seam's minimum completing evaluation work at 64 / 256 /
1,024 distinct integers fell from 67,600 / 1,473,136 / 26,533,552 to
19,356 / 139,427 / 831,106. Each fourfold increase stays within eight times the
previous work, and the gate fails against the former implementation. Values
without collisions keep their work debits; small groups keep pairwise verification.
Only large groups allocate the position scratch, charged to the evaluation's
cumulative reservation ledger. The fingerprint buffer remains read-only.

The unchanged public work-growth gate uses numeric choices under `items` and a
reversed integer array. Minimum completing work at 64 / 256 / 1,024 choices is
70,842 / 485,429 / 2,790,629, down from 207,193 / 4,072,729 / 70,947,865 at
`0b1d273a`. Every fourfold increase must stay within eight times the previous work.
Sorting now belongs to that evaluation work total. These witnesses guard this
shape, rather than proving a bound for every JSON value. Work counts match
wasm32 and 64-bit hosts; small enums and single queries never exceed their former
complete walk's debit. The unmodified library and admission's literal counts
remain unchanged.

The compiled lane reserves a conservative scratch estimate before exact
arithmetic and composite equality. Its default ceiling remains 48 MiB.
For acyclic schemas, string, boolean and null literals add no scratch charge.
Their SDK comparisons borrow parsed text and reject different kinds without
traversing containers. The library's string-enum threshold does not apply to
these SDK keyword overrides.

A value over that estimate retains the existing allocation-free exemption for
integer typing and i64 bounds. For an acyclic schema whose remaining scratch
sources are integer typing and `minimum`, `maximum`, `exclusiveMinimum` or
`exclusiveMaximum`, it can also enter when `4 * (V + B) + 512` fits the reservation.
`V` is the longest value number token and `B` is the longest comparison bound
in the reached schema closure. Using the whole closure conservatively includes
every applicable bound. The scan borrows token lengths and checks caller control
at every value node. Only values rejected by the old estimate and allocation-free
exemption pay for it; values already admitted pay no new value scan.

Each comparison borrows its prepared schema operand and drops its value decimal
and adjusted exponents before the next comparison. The factor four covers
overlapping coefficient and exponent buffers, including carry and realloc
transitions; the fixed tail covers boxed metadata and machine-sized offsets.
The [allocation proof](../tools/decimal-scratch/README.md) derives the bound from
the code and measures breadth, token length and both operands. It runs in the
regular verifier. A nearly 16 MiB exponent still exceeds the 48 MiB reservation
and selects Original. No exponent is expanded into coefficient zeros; comparison
work is linear in operand spelling lengths, with a fixed number of digit passes.

`multipleOf`, number and composite literals, `uniqueItems`, recursion, duplicate
names, unpaired surrogates and depth selection keep their existing rules. The
peak proof does not cover division, equality traversal, uniqueness storage or
recursive admission. This is a scratch selection rule, not a time bound, RSS
measurement or total allocation traffic limit.

Both lanes must agree whenever both decide. Original reserves its own proof,
memo and scratch storage, releasing completed exact-comparison scratch. It can
return `semantic-analysis-memory-limit` while the compiled lane completes within
its peak allowance. A refusal from either lane
is not a disagreement. Tests check newly admitted hostile decisions against
independently prepared Original evaluation with a larger diagnostic allowance;
production defaults are unchanged.

Native release measurements on aarch64-apple-darwin with Rust 1.99.0 compare
`53ab0d4` selection with the peak rule, retaining prepared owners and parsed
values. These are nine-sample medians, not workerd or end-to-end measurements.

| Value | Before ms | After ms | Outcome |
| --- | ---: | ---: | --- |
| 10 KB bounded decimals, already compiled | 0.011762 | 0.011695 | Satisfies in both |
| 25 KB money records | 0.810792 | 0.093250 | Satisfies in both |
| 100 KB money records | 3.290209 | 0.370250 | Satisfies in both |
| 16 MiB money records | 29.888250 | 14.555083 | Original refusal, then compiled Satisfies |

The 16 MiB records use longer SKU strings to fit the existing parser node cap.
Hostile 16 MiB arrays of 1 MiB tokens show the cost of completing a decision
after Original would refuse:

| Token shape | Default Original refusal ms | Compiled decision ms | Worst paired compiled/Original |
| --- | ---: | ---: | ---: |
| Significant fractions | 2.007959 | 30.413333 | 15.272x |
| Positive exponent spellings | 10.175125 | 76.284625 | 7.566x |
| Negative exponent spellings | 0.119292 | 1.782791 | 15.284x |

The worst median after/before ratio was **15.806x slower** for negative exponents,
against the baseline refusal of 0.112792 ms. The worst paired ratio within the
after run was **15.284x slower**. These compare completed decisions with early
refusals, not equal completed work. Independent Original with a larger test-only
allowance confirms each decision. A nearly value-sized exponent still selects
Original (0.000916 ms after); the recursive depth-340 and depth-341 probes keep
their Original route and take 0.381625 and 0.383125 ms after. Reproduce these
observations with the harness's `--release --test hostile_costs`, adding
`--baseline` for the previous selection. Parsing and preparation are excluded.

At preparation, an acyclic graph must also fit the recursive proof's existing
100,000-application finite-expansion ceiling. A memoized fold counts one for
each reached schema plus the weights of every outgoing reference and active
applicator occurrence, preserving duplicate paths. Counts saturate at 100,001;
the fold takes time linear in graph nodes and edges. Over the ceiling, selection
returns `acyclic-finite-expansion-profile` and retains the Original lane before
projection or compiler entry. This preparation rule, recursive admission,
scratch charges, public limits and defaults are unchanged.

Before evaluating a value, the compiled lane also requires
`schema_applications * value_nodes <= MAXIMUM_EVALUATION_APPLICATIONS`.
The ceiling is 40,000,000. The retained schema coefficient counts one per
application plus one per enum choice, because this lane compares choices
linearly. A parsed root's node count is constant time and includes member-name
tokens. Saturating multiplication declines overflow. Above the ceiling the
value selects Original before `is_valid`; cancellation and inherited-stop
checks retain precedence. This estimate is separate from the scratch estimate
and from the caller work cap's admission, which multiplies the same
applications by value nodes plus bytes and by the property-name pattern work.

The backend shares compiled targets but does not memoize their answers.
References and same-instance applicators sum every occurrence. Within one
schema node, sibling `properties` and `prefixItems` select disjoint subtrees,
so the coefficient uses their largest weight. Object and array selectors are
also mutually exclusive. Separate applicator sites, `patternProperties`,
`contains` and other potentially overlapping selectors still sum, including
repeated paths through ancestors. Recursive schemas retain the weighted finite
cut-DAG count, summed across productive entries, from their existing proof.

`required` rejects an object shorter than its list before lookups; its remaining
lookups are bounded by the value's member count. Wide `properties` walks value
members and small property/required scans have fixed cutoffs. They do not add
an independent schema-width multiplier. This is a bound on weighted application
expansion times value size, not all keyword cost or elapsed time. Pattern work,
comparison length, indexed lookup and exact arithmetic still affect latency.
The initial 10,000,000 candidate lost a valid 10 MB source-puller verdict on
Original. The final 40,000,000 ceiling keeps all 879 corpus slots below the
product boundary for every value the default one-million-node parser admits:
the largest tightened coefficient is 39. At the measured 20 ns per ordinary
application the product is about 800 ms for that ordinary application cost,
not an elapsed-time ceiling. Pattern work is outside that multiplication. Before
the per-search ceiling above, a hostile pattern took 1.858 s in Node on
2026-11-14; a timer-driven abort still took 2.018 s. Default limits now refuse
that Original search before entry. Set `evaluationSdkWorkUnits` for cumulative
work control; the [Workers guide](workers.md#limits-to-set) records the capped
result. Original observes caller controls; its cumulative work cap remains unset.

A two-reference `allOf` diamond with an operation input reference has
`4 * 2^levels - 2` expanded applications: 14 levels fit the preparation ceiling,
and 15 levels select Original. Timeout-protected tests decide 40 and 64 levels
with object, bounded integer and string-enum leaves, also under `anyOf`, `oneOf`,
`not` and `if`, at default and explicit limits. Original reuses completed
applications; the tests check passing and failing values against an independent
Boolean recurrence and pin 100,000 versus 100,001 applications exactly.

The 2026-11-07 comparison moved zero routes in 879 production schema slots,
the 1,546-case qualification kit and 35 protocol schema fixtures. The largest
structural acyclic production count measured by admission was 480. Enum
weighting raises that slot to 650 before disjoint-selector tightening and 26
after it. Across all 879 slots, the tightened median is 4, the 90th percentile
is 10 and the maximum is 39. At five bytes per node, none crosses the initial
10,000,000 candidate below 1 MB after tightening; 33 would before it. A separate shallow
schema with 4,096 properties referencing one shared definition counts 8,193
applications and stays compiled.

### Historical prepared-contract measurements (October 2026)

On 2026-10-15, paired release measurements against revision `3fd152c` on macOS
arm64 / Rust 1.99.0 produced the following medians, including shared carrier inspection
and compact reference routing. Preparation includes schema parsing, minimal document proof, resource
contexts, compilation and destruction; evaluation retains the value contract and parsed
value. Twelve adjacent randomized pairs used adaptive batches of at least 80 ms
targeting 120 ms. Ratio intervals are 95% paired bootstrap intervals within this
session, not portable budgets.

| Workload | Preparation before → after µs | Evaluation before → after µs | Evaluation ratio (95% interval) |
| --- | ---: | ---: | --- |
| scalar | 377.25 → 107.01 | 0.556 → 0.082 | 0.147 (0.146–0.147) |
| object | 441.32 → 161.63 | 0.796 → 0.555 | 0.698 (0.694–0.700) |
| array | 384.87 → 114.68 | 5,614.816 → 387.855 | 0.069 (0.069–0.069) |
| refs | 466.63 → 182.23 | 14.929 → 9.986 | 0.669 (0.666–0.673) |
| large-object | 385.99 → 113.34 | 7,525.669 → 988.652 | 0.132 (0.131–0.132) |

The direct SDK/jsonschema-rs 0.58.6 geometric mean over the original five
workloads × four modes (prepare, evaluate, parse, full) fell from **12.50× to
4.84×**. The peer supplies a two-outcome engine-cost reference with different
number and resource semantics. This aggregate is not the earlier 13.1× comparison
against the faster of two peers. Exact decimal-array evaluation changed by
+1.7% (ratio interval 1.007–1.026); integer shortcuts retain its general
arithmetic costs.

On 2026-10-16, preparing value contracts from the operation instead of a retained
context was compared with revision `37bfd7f` by the benchmark harness's cross-API
pairs (macOS arm64, Rust 1.99.0, two batches of 20 adjacent randomized pairs).
Preparation no longer assembles a core resolution space unless an evaluator asks
for the core projection, so one-shot preparation (`compile`) fell by 1–20% and
`full` by up to 20%; repeated preparation with the same document and resources
(`context`) stayed within 0.992–1.008. Allocation counts per operation fell for
one-shot preparation and were unchanged elsewhere. The evaluation path's machine
code is byte-identical apart from addresses; sub-microsecond evaluation rows
measured up to 4% slower in these builds, which is not yet attributed.

On 2026-10-17, separating `const` and `enum` literals from the projection, a
work allowance that grows with the value and a default `pattern_depth` of 32
were compared with revision `fa2d0b9` by the benchmark harness's identical
instrument pairs (macOS arm64, Rust 1.99.0, two batches of 20 adjacent
randomized pairs, shared host). Literals are now parsed once, into an arena that
holds only them, so `large-literal` preparation fell 1.5–2% and a 128-branch
`oneOf` of constants retains 2,533,394 instead of 2,636,468 bytes. A value contract no
longer keeps the annotations of the schemas its literals came from: an `enum`
beside an 8 MiB `description` retains 2.4 KB instead of 8.4 MB. Requested heap
and allocation counts were within policy on every row. Reference-chain evaluation
rows (`refs`, `reference-fan-in`, `reference-text-*`) measured 2–16% slower in
these builds, with instruction-identical hot functions at other alignments; with
64-byte function alignment for both builds the same rows measured 0.97–0.98.
`full` rows of 20,000-item arrays measured about 1–2% slower while their
preparation, parse and evaluation rows measured 0.99–1.00.

On 2026-10-24, preparation was compared with `8be7fe3` by the benchmark
harness's identical instrument pairs (macOS arm64, Rust 1.99.0, two batches of
20 adjacent randomized pairs, one-minute load 1.6 to 6.8). Preparation now
shares the revision's schema index and the meta-schema verdicts its validation
recorded there, takes core's projection as definitions instead of parsing it
back from text, reads each pattern from them without copying it, routes the
packaged meta-schemas' references only when one is resolved, walks a resource
set's schema positions once, registers only the SDK keywords a value contract
holds, and names the bundle with a URN. Apart from `large-literal` and
`missing-resource`, one-shot preparation (`compile`) took 0.61 to 0.94 times as
long (scalar 39.2 → 24.2 µs, object 79.7 → 55.5 µs, refs 95.9 → 68.5 µs) and
repeated preparation (`context`) 0.54 to 0.92 times; `large-literal` took 0.41
and 0.35 times as long, and `missing-resource` 0.15 and 0.14 times, since the
scan for missing resources no longer resolves the packaged meta-schemas'
references. Preparation allocations per operation fell by 24 to 81% and
requested bytes by 6 to 85%. Evaluation, parse, read, explanation and document
rows measured 0.96 to 1.02; document validation makes one more allocation, 24
bytes, to share its index. A resource set retains its schema positions once a
preparation walks them, so `reference-fan-in`, whose carrier holds 5,000
definitions, retains 94 KB (3%) more; preparing a value contract that reaches
one resource of 50 holding 1,000 schemas each takes 3.4 ms instead of 6.6 ms
without that walk kept, for 625 KB more held by the set. No heap or allocation
flag was raised. Over all 101 rows the geometric mean time ratio was 0.83, and
over the preparation rows 0.59.
Against jsonschema-rs 0.58.6 and boon 0.6.1 compiling the same schema bytes,
the SDK's validation and preparation of a document from its bytes went from
5.33, 1.60, 1.92, 3.06 and 6.21 times the faster peer's time to 3.62, 1.16,
1.36, 2.14 and 4.20 times on five representative workloads (a scalar, a
790-byte object, an array of such objects, a `propertyNames` map and a
recursive tree; median of ten fresh processes, one-minute load 2.1 to 3.4).

### Current execution and stack policy

No cumulative evaluation work cap applies by default. The separate per-search
ceiling above bounds uncancellable pattern work on both lanes. Setting
`Limits::evaluation_sdk_work_units` bounds SDK-defined work debits on whichever
lane decides the value; it selects no lane. The compiled lane admits a value
only when its applications, value size and name-pattern work fit the cap, then
charges reads and searches during the pass. These units are not a wall-clock
deadline. The default evaluation storage reservation is 48 MiB. Exhaustion on
either lane returns a limit no-verdict; compiled scratch admission can select
Original before backend execution.

Compiled evaluation recurses in the backend library. Preparation computes a
static bound on simultaneously held schema evaluations from the bundled
reference graph, and `depth::bound(...).deepest(1024)` sets its maximum value
depth. The figure is fixed, independent of caller settings and host stack size.
`Compiled::nests_within` tests the node count, then container nesting if needed.
A deeper value returns `None` from compiled selection and runs on Original;
crossing this boundary does not itself produce a no-verdict. Compiled execution
has no run-time stack guard. Its static bound requires separate qualification
on each host and build.

Original evaluates with heap frames. It samples stack addresses against
`SAMPLED_STACK_BYTES` (256 KiB) and can return `evaluation-stack-limit`.
Samples are an additional observation, not a bound on helper peaks or on an
engine's native call stack. Explanation uses Original diagnostics after the selected lane establishes failure. The internal JSON
`work::guard` currently has no production caller, so the compiled
`Stop::Stack` to `evaluation-depth-limit` mapping is unreachable through the
SDK's current production paths. There is no public stack-byte setting.
See [Stack](#stack) for current native and Wasm evidence.

Evaluation has no default wall-clock bound. Graphs exceeding the compiled
expansion ceiling take Original, whose completed-application reuse avoids
repeating the same application along exponential reference diamonds.

### Historical pattern and cache measurements (October 2026)

Patterns nested to the then-default depth of 32 prepare, and values are checked
against them, within a 256 KiB thread stack in release builds. The regex
crate's parser and compiler recurse at each group level; a debug build needs up
to about 1 MiB to compile 32 nested quantified groups, so the pattern stack test
runs in release builds. A `pattern` keyword's expression is compiled the first
time a string reaches it, so preparation compiles only `patternProperties`
names. Each pattern's form compiles within what the value contract's pattern memory
gives it (below), at most 32 MiB, enough for counted repetitions of large sets
(`^.{1,10000}$` compiles in about 40 ms with a 49 MB process peak), and a form
longer than `pattern_bytes` is neither
written out nor compiled: a 1 MiB pattern of 524,287 `\S`, whose form would
be about 115 MB, gives `pattern-size-limit` with a 100 MB process peak.

A fan-in workload has 100 distinct referring resources pointing to one supplied
integer schema with 5,000 unused definitions. Twelve adjacent fresh-child pairs
measure public preparation alone, after the proof and resources are built:

| Referrers | Public preparation before → after ms | Ratio (95% interval) |
| --- | ---: | --- |
| 1 | 6.333 → 6.032 | 0.960 (0.889–0.997) |
| 10 | 6.205 → 5.962 | 0.961 (0.950–0.971) |
| 100 | 8.008 → 7.739 | 0.953 (0.945–0.968) |

Repeated references with long spellings also retain only compact source handles.
The original spellings stay in the source document, and initialized carrier query
batches are released. The following fresh-child pairs isolate public preparation;
peak requested System heap includes the already-retained proof, resources and
process caches. Each case has one supplied integer target and repeats its pointer reference.
URI suffix widths are 256 and 1,024 bytes respectively. Twelve pairs give identical
peak counts (degenerate heap ratio intervals).

| References | Preparation before → after ms | Time ratio (95% interval) | Peak heap before → after MiB | Heap ratio |
| --- | ---: | --- | ---: | ---: |
| 1,000 | 11.351 → 10.727 | 0.939 (0.938–0.950) | 10.30 → 10.15 | 0.986 |
| 5,000 | 76.891 → 66.797 | 0.882 (0.860–0.894) | 55.01 → 50.38 | 0.916 |

The allocation regression widens these URI suffixes while retaining the space.
It observes zero extra retained cache bytes for both reference counts and limits
retained growth to 16 KiB and peak growth to 64 KiB; timings do not decide the test.

Reference associations are indexed once per schema space. A requested reference
prepares its target carrier once, sharing the copy and library preparation across
all referring resources. Other target carriers remain lazy. A counted regression
test requires one preparation for this workload and preserves the parent's 607
cancellation checks for projection; it does not assert wall-clock timing.

Requested System heap was measured in twelve fresh-child pairs separately from
time. Peaks below include protocol, retained owners and process caches; they
are not incremental evaluation scratch or RSS. Identical repeated counts give
degenerate intervals. Cached standard indexes add roughly 30 KiB to retained
process memory. The earlier six array/object parse/evaluate/full RSS pairs were
effectively unchanged (SDK/jsonschema-rs geometric mean 2.065× before and 2.069×
after); that RSS aggregate was not remeasured for these reference-cache corrections.

| Workload | Preparation peak before → after KiB | Evaluation peak before → after KiB |
| --- | ---: | ---: |
| scalar | 2,268.7 → 2,271.0 | 2,168.7 → 2,198.2 |
| object | 2,274.9 → 2,304.2 | 2,182.0 → 2,211.6 |
| array | 2,503.5 → 2,511.2 | 5,326.3 → 5,355.8 |
| refs | 2,298.8 → 2,330.0 | 2,284.1 → 2,313.6 |
| large-object | 4,100.9 → 4,108.0 | 18,186.1 → 18,215.7 |
| unique-array | 2,502.4 → 2,503.6 | 7,511.6 → 7,093.1 |

Exact integer shortcuts only apply where the original tokens prove the result;
all other tokens retain decimal arithmetic. Lazy reference inspection still uses
the library resolver and the complete explicit-resource identity policy. Standard
indexes cache only pinned immutable documents. Uniqueness verifies exact equality
for every hash collision. Depth and cancellation limits and original-source
diagnostics remain in force.

The separate [benchmark harness](../tools/evaluator-bench/README.md) and
[performance workflow](../.github/workflows/performance.yml) record outcomes before
timing and keep allocation instrumentation separate. The fan-in fixture includes
cold, compile, repeated preparation, evaluation and full modes. The two
reference-text fixtures also qualify preparation heap. Outcome checks, requested
heap and allocation counts enforce now: failed checks or a heap/count flag fail
the job. Heap flags require both >10% and >128 KiB for retained baseline, total
peak, incremental peak or requested bytes/op; count flags require both >5% and
>32/op.

A change that intends to alter a workload's outcome declares it in that
workload's fixture expectation. The comparison then checks the merge-base binary
against the merge base's expectation and the candidate against its own, reports
the row as outcome changed by this change with both expectations, and leaves it
out of timing and memory decisions. Either side missing its own expectation, or
any observation difference on a row whose expectation did not change, still fails
the job. Workloads present in only one fixture set are reported, not compared.

A regression that was reviewed and accepted is declared in the harness's
`accepted-residuals.json`, one exact workload, mode and metric per entry, with
the largest ratio accepted and the decision that accepted it. A declared flag
within its bound passes and is reported first in the summary; beyond its bound,
or undeclared, a flag still fails the job, and an entry whose row no longer
regresses is reported as stale.

The harness isolates SDK calls in `tools/evaluator-bench/src/sdk.rs`. It also
measures document validation directly from bytes (including the conformant
proof), conformant operation/text reads and full available failure diagnostics.
Document scales are 1, 50 and 1,000 operations, with shared `$defs` references in
the largest, plus a document with six findings. Explain inputs contain one and
64 independent violations. The current harness requires all 64 problems,
complete diagnostics and original code and instance/schema locations; the
one-violation input requires one problem.

Each mode's operation is selected before timing and runs in its own non-inlined
timed loop, so a change cannot recompile the loop of a mode it does not reach,
and no timed iteration compares mode names. Code placement still couples modes:
growing one loop moves every later one, and SDK changes move code the same way.
Layout effects cannot be removed entirely, so timing stays advisory on shared
runners.

On Linux, glibc adapts its mmap and trim thresholds to a process's earlier frees,
so a candidate whose preparation history differs from the baseline's can have
large blocks served by fresh mappings on one side and by reused heap on the other.
That once measured a 50,000-member parse at 1.9x with identical allocations and
RSS, and at 0.997 once the thresholds were pinned. The workflow therefore pins
`MALLOC_MMAP_THRESHOLD_` (32 MiB) and `MALLOC_TRIM_THRESHOLD_` (128 MiB) for both
sides; local runs on other allocators are unaffected.

On 2026-10-17 (macOS arm64, Rust 1.99.0, paired runs of 40 pairs per row on a
loaded host), removing per-iteration dispatch lowered the `baseline` floor from
5.1 to 2.9 ns and small evaluations by 1.3 to 3.9 ns; larger rows kept a median
ratio of 1.000. One extra `black_box` in the read loop moved every later loop by
120 bytes. The other non-cold rows then moved by a median of 0.17% (90th
percentile 0.57%), against 0.10% (0.48%) for two identical binaries; `one-of`
evaluation moved 1.7% and 1.9% in two runs. The previous single-function
structure, which this edit grew by exactly 64 bytes, moved by 0.14% (0.40%).
The `reference-text` evaluations run at two or three distinct speeds per
process and moved by up to 14% between differently laid out binaries in either
structure.

The workflow first tries the candidate's identical instrument against both SDK
revisions. If the baseline fails to build, it may build each revision's own
instrument only when their complete instrument diff changes `src/sdk.rs`,
SDK-owned workspace package blocks in the instrument's `Cargo.lock` and fixture
expectations exclusively; a fixture edit qualifies only when both generators
produce identical requests. Any fixture request, timing, check, allocator,
manifest, third-party lock or other instrument change prohibits that fallback.
Such pairs remain not comparable and pass with a report. Authorized pairs are marked `cross-API`, retain the
instrument diff and SHA-256 plus lock hashes, and face the same outcome, heap,
allocation-count and timing policy as identical-instrument pairs. Every build
uses its own new target directory, because Cargo can judge archived sources fresh
and reuse another tree's binary from a shared one. Each binary embeds digests of
the instrument and SDK sources it was compiled from; a mismatch with the claimed
trees fails the job, and the pair record keeps each build's digests and binary
hash.

Timing remains advisory until about 20 calibration runs show stable noise and
enforcement is explicitly reviewed. Shared runners report a confirmed >20%
paired regression above the absolute floor and a lower 95% bound >1.20;
dedicated runners use >10% / >1.10. Timing regressions, inconclusive timing and
RSS verification flags do not fail the job. Noise requests a rerun. See the
harness for exact floors, confirmation and calibration policy.

## Historical preparation (October 2026)

Preparation projects the value contract, bundles its definitions into one resource and
compiles that resource with the library once, so every reached schema compiles
once, whatever paths reach it. A schema reached through a `$dynamicRef` compiles
once for each dynamic context it is reached in. Preparation estimates the memory
the SDK holds for each specialized copy (160 bytes for the definition, 640 for
each object's map, 56 for each member, 32 for each array element and a byte for
each byte of its strings and member names) and for each context (64 bytes and 8
for each dynamic-scope entry), and a value contract whose copies and contexts would
pass its projected schemas' own estimate by more than `Limits::program_bytes`
(48 MiB by default) refuses with `program-specialization-limit`, whose message
gives the counts and sizes and names the setting. A counting allocator measures
cloned projected definitions at most a sixth below the estimate: 649 bytes for
a lone `$ref` against 713, 650 for `{"type":"integer","minimum":0}` against
770, and 151,092 for a 4,096-name `required` against 151,212. These count the
SDK's own output; the library's compiled program for an admitted value contract can
be larger. A context holds only the anchor names some
`$dynamicRef` looks up, and only those it assigns. The budget replaces three
separate caps (100,000 specialized definitions, 16,777,216 units of copied
JSON and 4,000,000 dynamic-scope entries), and its default keeps every outcome
of the review corpora they were measured on. Those corpora bound it from both
sides: 12 levels of fan-out whose 4,096 dynamic contexts need 44.8 MiB
prepare, and a chain of 4,000 resources, each declaring and dynamically
referencing its own anchor, whose contexts need 61.3 MiB refuses. One budget
cannot keep every outcome the separate caps gave, since a value contract's memory no
longer depends on which structure holds it: the 2,048 contexts of 11 levels
below, which the definition cap admitted, take more of the SDK's memory than
the 4,000-resource chain the entry cap refused, and now refuse too.

| Shape | Least `program_bytes` that prepares it | At the default |
| --- | --- | --- |
| 8 levels that each choose between two paths, one declaring that level's dynamic anchor (256 contexts) | 6.8 MiB | prepared |
| The same with 11 levels (2,048 contexts) | 70.1 MiB | refused; prepared before |
| The same with 13 levels and a 4,096-name `required` at the leaf | more than 1 GiB | refused |
| The same with 17 levels | more than 1 GiB | refused |
| A chain of 2,800 `$id` resources, each declaring and dynamically referencing its own anchor | 30.1 MiB | prepared |
| The same with 4,000 resources | 61.3 MiB | refused |
| The same with 8,000 resources | 244.7 MiB | refused |
| 1,000 resources sharing one with `required` of 100,000 names, with a reachable dynamic anchor | under 1 KiB | prepared |

Preparation uses the shared original-schema inventory and its work and storage
allowances. Unevaluated keywords select Original before compiled entry. The
outgoing compiler's stack-sized annotation-walk policy and its margin tables
no longer describe this code and have been removed.

### Stack

At `1d8b757`, the three compiled boundary release lib tests exercise satisfying
and failing linear chains at the deepest admitted compiled value and the next
reachable value depth on native threads of 256 KiB and 1 MiB. They cover the
recursive integer array, named, enum, binary, minimum, additional and union
shapes. The verifier and package CI run those exact tests in release mode.
The tests passed on macOS arm64 with Rust 1.99.0 on 2026-11-07. This is a
survival qualification at those thread sizes, not a measurement of unused bytes.

| Shape | Compiled check maximum container depth | Chain depth at that boundary |
| --- | ---: | ---: |
| Recursive integer array | 203 | 203 |
| Named | 340 | 170 |
| Enum | 340 | 170 |
| Binary | 340 | 340 |
| Minimum | 340 | 340 |
| Additional | 340 | 340 |
| Union | 203 | 102 |

Explain uses the same compiled admission for its verdict and Original for
failure diagnostics. Diagnostic exhaustion does not undo an established verdict.
The native tests compute these bounds with `qualified_depth()`; the Wasm
walk uses only public TypeScript APIs at default limits. Its shared module is
[`compiled-depth.mjs`](../packages/typescript/test/compiled-depth.mjs), used by
Node and the Chromium/WebKit harness and importable by a plain Worker after
SDK initialization. It checks both verdicts with `evaluate` and `explain`,
accepting only the expected verdict or a `limit-exceeded` no-verdict. Any
thrown error fails the walk.

A linear chain's evaluation path at one depth is a prefix of the next, so its
stack use grows with depth and the deepest admitted compiled value is the one
that can overflow. The walk covers every chain length from 64 links below
each compiled boundary through 128 links beyond it, shallower lengths every
16 links, and from there every 1,024 links to the default parser ceiling of
10,000 container levels, where the Original lane keeps its frames on the
heap. Named and enum chains have two container levels per node and only even
depths. Union uses both a leaf object and an empty branch terminal to cover
odd and even depths. The report retains both units, and every shape reaches
10,000 container levels. A Rust test pins each shape's compiled boundary to
the figure the walk is centred on.

On 2026-11-07, Node v22.19.0 / V8 12.4.254.21-node.29 on macOS arm64 ran
the walk from the Wasm artifact built from `1d8b757` in 13.6 seconds; an
earlier version that walked every depth to the compiled boundary and every
128 links beyond made 12,968 calls in 48.9 seconds with the same results.
Every call returned the expected verdict, with no no-verdict codes or thrown
errors. Each shape's deepest sampled check and explanation, for both
satisfying and failing values, was 10,000 container levels. These are deepest
observed verdicts, not a claim that evaluation stops there. The dense walk
crosses compiled selection; explanations and deeper checks exercise Original.

The same walk also passed with `--stack-size=512`, `256` and `192` KiB.
At 160 KiB, compiled binary evaluation threw `RangeError` at depth 288;
at 144 and 128 KiB, compiled integer-array evaluation threw at depths 201
and 178. This Node build reports an 864 KiB default, so the passing 192 KiB
run demonstrates 672 KiB of headroom in the configured V8 stack budget.
It does not measure exact live stack bytes or cover extra caller frames.
The reduced-stack probes are outside the test suite.

The artifact's shadow stack starts at 1 MiB in linear memory. V8 separately
limits native call depth, which the Original sampler cannot observe. A Wasm
trap does not unwind Rust frames or restore their stack-pointer updates;
continuing with that instance is not a recovery strategy.
An allocation failure during preparation was reproduced on 2026-11-14 with
a 64 MiB Node Wasm cap: the caller then received a bare `RuntimeError:
unreachable`, and a later integer-schema preparation also trapped. The package
now turns a trap into an `SdkError` with code `wasm-trap` and refuses every later
call on that instance with the same code. A later `initialize()` can start a
fresh instance from the cached compiled module. See
[Workers recovery](workers.md#memory-exhaustion).

Local workerd 2026-11-04 (compatibility date 2026-09-28) ran the same module
from a plain Worker on 2026-11-07 and passed at its default stack and with
`--stack-size=512` and `256` KiB, in 14 seconds. At 192 KiB compiled binary
evaluation threw `RangeError` at depth 318, at 160 KiB at depth 257, and at
128 KiB compiled integer-array evaluation at depth 129, so a Worker needs
between 192 and 256 KiB of V8 stack for the deepest admitted values, more
than Node does. Cloudflare's production stack size was not measured. Hosted
CI runs the module in Chromium and WebKit; these results are specific to the
hosts named.

### Historical preparation memory (October 2026)

Release measurements on macOS arm64, Rust 1.99.0, 2026-10-20, against `b6ef531`
(minimum of three preparations in one fresh process per shape; peak resident
memory of the whole process):

| Shape | Before | After |
| --- | --- | --- |
| 7 layers of 6 object schemas, each referencing 3 of the next, as 42 supplied resources | prepared, 2.9 ms, 13 MB | prepared, 2.9 ms, 12 MB |
| The same model as `$id` resources in one document | prepared, 3.9 ms, 13 MB | prepared, 3.1 ms, 12 MB |
| 12 layers of 6 schemas, each referencing 3 of the next, supplied | prepared, 5.7 ms, 16 MB | prepared, 5.3 ms, 14 MB |
| 24 levels of resource diamonds | prepared, 1.7 ms, 11 MB | prepared, 1.5 ms, 10 MB |
| The 7-layer model with one property holding a 2020-12 schema | prepared, 26.5 ms, 35 MB | prepared, 4.1 ms, 13 MB |
| 16,000-link same-document chain | prepared, 216 ms, 93 MB | prepared, 203 ms, 91 MB |
| 49,000-link same-document chain (1.79 MB) | refused, 0.64 s, 251 MB | prepared, 2.0 s, 273 MB |
| 13 levels of resource diamonds with a dynamic anchor | refused, 0.31 s, 109 MB | prepared, 0.9 ms, 10 MB |
| 1,000 `$id` resources sharing one with `required` of 100,000 names, with a reachable dynamic anchor | refused, 0.20 s, 305 MB | prepared, 68 ms, 86 MB |
| The same without the dynamic anchor | prepared, 75 ms, 88 MB | prepared, 59 ms, 103 MB |
| 1,000, 10,000 and 20,000 supplied resources | 31 ms, 1.38 s, 5.05 s | 19 ms, 0.22 s, 0.43 s |
| 10,000-resource `$id` chain | prepared, 1.20 s, 150 MB | prepared, 0.21 s, 109 MB |
| 99,990-resource `$id` chain (8 MB) | unfinished after 400 s | prepared, 8.0 s, 903 MB |
| 100 `unevaluatedProperties` walks reaching five recursive `patternProperties` subschemas | prepared, 2.7 ms | prepared, 3.0 ms |

"Refused" before is `preparation-work-limit`, the work charge the forked
compiler applied. Registering one bundled resource makes preparation linear in
the resources a value contract reaches, where registering each resource separately
was quadratic. `Limits::schema_resources` still refuses a value contract reaching more
than a configured number of resources before compiling it; there is no cap by
default. The last row is the benchmark's `unevaluated-patterns` workload: the
library's walk compiles the `true` the unevaluated-walk transform leaves for
each pattern, once for each of the 100 walks, where the fork's walk compiled
only the patterns.

The evaluator bounds what the SDK itself reads and writes: core's document
admission limits and its 100,000 schema positions per value contract; each pattern's
bytes and translated form (`pattern_bytes`) and the forms kept for all of a
value contract's patterns together (`total_pattern_bytes`, 4 MiB); the memory of
all of a value contract's patterns together, its run matchers and what the
regex crate builds for its compiled patterns (`total_pattern_memory`, 64 MiB,
below); and the memory dynamic specialization
adds to the program (`program_bytes`, 48 MiB). It does not estimate the memory
of the library's compiled program, which grows with what the library compiles.
`Limits::schema_resources` is a tighter cap an application can set. It refuses
a value contract after core projects it and before the evaluator copies its resources
and the library compiles them, so it bounds that compilation's memory as well
as its time. Measured on 2026-10-24 by the same method, against `1eb1814`
(each figure the median of three fresh processes), an 8 MB document whose
input reaches a chain of 99,990 `$id` resources prepared in 8.1 s at a 725 MB
peak without a cap, and refused (`schema-resource-limit`) in 1.1 s at a 499 MB
peak with a cap of 1,000; validating that document alone peaks at 56 MB, so
the projection, which comes before the cap, takes most of the rest. At core's
bound itself, a 7 MB input whose own `$defs` chain 99,999 one-schema `$id`
resources, exactly 100,000 schema positions, prepared in 7.4 s at a 749 MB
peak, and with one more resource it is refused (`schema-node-limit`) in 0.8 s
at a 321 MB peak, before the evaluator copies a resource. A shape's peak
varied by about a tenth between runs. The shapes below were measured by the
same method:

| Shape | Result |
| --- | --- |
| 99,990-resource `$id` chain (8 MB) | prepared, 8.1 s, 725 MB |
| 99,990-link same-document chain (3.7 MB) | prepared, 9.1 s, 457 MB |
| 100,000-link same-document chain | refused (`schema-node-limit`), 0.12 s, 119 MB |
| 11 levels of two paths, one declaring that level's dynamic anchor, ending in a schema of 27 subschemas reached in 2,048 dynamic contexts | refused (`program-specialization-limit`) at the default; with `program_bytes` raised it prepares as before, 0.71 s, 450 MB |
| A chain of 2,800 `$id` resources, each declaring and dynamically referencing its own anchor | prepared, 0.22 s, 122 MB |
| The same with 8,000 resources | refused (`program-specialization-limit`), 0.83 s, 236 MB |
| 13 levels of a two-way `anyOf` over dynamic anchors, with a 4,096-name `required` at the leaf | refused (`program-specialization-limit`), 0.04 s, 94 MB |
| 1,000 holders of `unevaluatedProperties`, each inheriting a base of 4,000 properties | prepared, 0.34 s, 400 MB |

The last row is within every bound: the memory is the library's compiled
program, as it was for the 2,048-context row when it prepared. The four
specialization rows were measured again on 2026-10-21 with `program_bytes` at
its default, on reconstructions of the shapes: the 8,000-resource chain now
refuses once its contexts' entries take the budget, about 6 million entries,
where a cap of 4,000,000 entries stopped it sooner.

`total_pattern_bytes` counts the forms the evaluator keeps, not the patterns.
A form spells every set out (`\S` takes 191 bytes), so 380 `pattern` values of
5,000 `\S` each, 3.8 MB in all, have 363 MB of forms; preparation counts each
form as it is written and refuses at the fifth. Each distinct `pattern` form is
kept once, shared by its matcher, and a schema holding it holds only its
matcher's index; each `patternProperties` name keeps its own form, which the
library matches, and counts. The diagnostic memory probe measures that
preparation, and the same document with the patterns as annotations, by
counting allocations:

| Shape | Heap added at peak, `e0338d6` | Now | Annotations instead |
| --- | --- | --- | --- |
| 380 such patterns | 1.22 GB, prepared | 23.0 MB, refused | 23.0 MB |
| 4 such patterns | 12.9 MB | 5.3 MB | 0.27 MB |
| 5 such patterns | 16.1 MB, prepared | 6.1 MB, refused | 0.32 MB |
| One such pattern 380 times | 501 MB, 2.1 s | 23.0 MB, 26 ms | 23.0 MB |
| 5 such `patternProperties` names | 151 MB, prepared | 6.1 MB, refused | 0.75 MB |

`total_pattern_memory` (64 MiB) bounds the memory of a value contract's patterns
together: its run matchers, and what the regex crate builds for its compiled
patterns. A distinct `pattern` form that is one anchored sequence of
single-character runs, every run but the last with a fixed count, is matched
by a run matcher, which holds 104 bytes, 24 for each step (adjacent literal
characters share one and are compared as bytes, as adjacent runs of one set
share one), 16 for each character of a short fixed part of ASCII it holds as a
table instead (at most 64 characters, two of them runs at least), 8 for each
range of a run's members past ASCII and a byte for each byte of literal text.
That is the memory it asks the allocator for, as 64-bit hosts lay it out: a
counting allocator finds the bytes it requests equal to the count, and each
part is allocated at its exact size, so the allocator keeps little beyond it
(macOS keeps 10,272 bytes for the 10,024 a 10,002-byte literal pattern's heap
requests, where a buffer shrunk in place kept 16,400). A 32-bit host holds
less, and the same count applies there, so no outcome depends on the host.
Each other distinct `pattern` form, and each `patternProperties` name, is
compiled through the regex crate's two documented size settings. A quarter of
the memory, at most 2 MiB each, is the compiled patterns' search caches
(`dfa_size_limit`), in equal parts; a cache bounds only how fast a search runs.
Each form first compiles within 48 KiB (`size_limit`). Every compiled pattern
also holds memory neither setting counts (about 7.7 KB for a small
`patternProperties` name), so the run matchers and these first allowances
share the other three quarters: at the default those are 48 MiB, which hold
1,024 first allowances, and each 48 KiB or part of it that the run matchers
hold takes the place of one, so beside one 100,000-character literal pattern
(100,128 bytes) 1,021 compiled patterns fit and 1,022 do not. Preparation reads
the patterns in order and refuses at the first past what the three quarters
hold, before compiling any. Run matchers read early can bring the refusal to
an earlier compiled pattern: with 1,025 compiled patterns and `^[a-z]+$` read
before most of them, it comes at the 1,024th compiled pattern read, one before
the count alone would place it. When the compiled patterns read
by then pass the count on their own, the message states the count; otherwise
it states the run matchers' bytes too.
The forms that need more share what is left: each is given an equal part,
those that need less than their part keep only the least they need, to within
a sixteenth, and the rest is shared again among the others, until all fit their
parts, none does, or the parts grow by no more than a sixteenth; those that
then do not fit are refused, and none is given more than 32 MiB. What a form is
given depends only on the value contract's forms, so no outcome depends on the order
strings reach the patterns, and small patterns change a large one's outcome
only through what they hold, 48 KiB for each compiled pattern and its bytes for
each run matcher: a counted-repetition name such as
`^.{1,10000}N$`, about 13.2 MiB, compiles beside up to 743 small patterns,
four compile together and five do not fit.

A run matcher once held a 56-byte run and an 8-byte set of its own for every
character, in a vector of doubling capacity: about 100 bytes for each byte of
a literal pattern, which the pattern memory did not count, so 380 distinct
literal patterns of 10,002 bytes, within `total_pattern_bytes`, kept 380 MB.
The diagnostic memory probe now bounds that shape. The 46 distinct patterns
the run matcher matches in the JSON Schema Test Suite, the specification's
corpus and the workloads and probes of the evaluator benchmark and of the
lane 2 performance review hold 130 bytes at the median and 232 at most,
6.2 KB together, an eighth of one compiled pattern's 48 KiB. Measured on
2026-10-25 against `095a6ca` (before) in a release build on macOS arm64 by
counting allocations: the heap a prepared value contract keeps beyond its
document, and the peak while preparing it. The process's maximum resident set
for the first row, parsing and validating its document included, fell from
316 MB to 39 MB; preparation took the same 150 ms in a build with one codegen
unit.

| Shape | Kept, before | Peak, before | Kept, now | Peak, now |
| --- | --- | --- | --- | --- |
| 380 distinct literal patterns of 10,002 bytes | 379.9 MB | 384.6 MB | 4.6 MB | 8.5 MB |
| The same in a supplied resource | 379.8 MB | 384.6 MB | 4.6 MB | 8.5 MB |
| 190 distinct such patterns, each twice | 190.3 MB | 193.2 MB | 2.7 MB | 4.6 MB |
| One such pattern 380 times | 1.8 MB | 2.7 MB | 0.8 MB | 1.7 MB |
| One literal pattern of 1 MiB | 67.2 MB | 131.1 MB | 1.1 MB | 7.4 MB |
| Four literal patterns of 1 MiB | 268.5 MB | 335.6 MB | 4.3 MB | 13.7 MB |
| `^t0x` and 4,998 `.a` | 1.3 MB | 2.9 MB | 0.43 MB | 1.5 MB |
| `^t0x` and 4,998 `\d` | 0.56 MB | 1.1 MB | 0.07 MB | 0.15 MB |

Each kept figure includes about 0.07 MB of the contract's other structures. In
the first row the run matchers hold exactly what the pattern memory counts for
them, 3,848,640 bytes: 10,000 bytes of text, a 24-byte step and a 104-byte
place for each. Each `.` holds its own three ranges past ASCII, 48 bytes with
its step, so the `.a` shape keeps a third of what it once kept.

A run matcher tests an ASCII character by its byte against its run's bitmap
and decodes any other, and it holds a short fixed part of ASCII sets and text,
such as a date, a UUID or a postal code, as a table it tests a byte at a time.
On a benchmark of 48 run-matched shapes against `095a6ca`, built with one
codegen unit, matching takes 0.73 of the time on geometric mean: postal codes
0.61, ISO datetimes 0.52, `[a-z][0-9]` eight times 0.59, `^\S+$` over 1,000
CJK characters 1.00, and strings of two to four characters past ASCII 1.00
to 1.07 across runs, under a nanosecond. On the lane 2 adapter `^[a-z]*$` over
4 MiB checks in 0.68 of the time, the 10,002-byte literal in 0.035 and a UUID
in 0.86, and no workload checks slower.

The memory is shared once per value contract, the first time a form is found that
does not fit its 48 KiB: at preparation for a `patternProperties` name, when the
SDK compiles each name's form and every `pattern` form, or when a string first
reaches a `pattern` form, when it compiles those not yet compiled. The library
takes one size setting for every name, so it first compiles the names within
48 KiB; when one does not fit, its build within the first round's parts is that
round, and otherwise it builds again within the largest size any name is given.
Refusing forms that together need more than is left takes about as much
building as is left, since an attempt that does not fit stops once it passes
its size: 40 such names refuse in about 0.2 s. Dividing the whole memory
equally among all of a value contract's patterns would refuse them in milliseconds,
but would refuse `^.{1,10000}$` beside ten small patterns too.

Each row ran in a fresh release process on macOS arm64 against revision
`2b45ce5` (before) and with the shared memory (now), 2026-10-21; the time is
preparation and, where it prepared, one check of a value reaching the patterns,
and the peak is the process's maximum resident set, which includes parsing and
validating the document:

| Shape | Before | Now |
| --- | --- | --- |
| 40 `patternProperties` names `^.{1,10000}N$` (909 bytes) | prepared, 1.6 s, 1.13 GB | refused (`pattern-total-memory-limit`), 0.2 s, 12 MB |
| 300 such names (6.8 KB) | not run here: about 28 MB per name, over 10 s in an earlier review | refused, 0.24 s, 11 MB |
| 4 such names | prepared, 0.16 s, 136 MB | prepared, 0.16 s, 136 MB |
| `^.{1,10000}$` alone | prepared, 0.04 s, 50 MB | prepared, 0.04 s, 49 MB |
| `^.{1,10000}$` beside 100 small names `aN\|b` | prepared, 0.04 s, 51 MB | prepared, 0.05 s, 53 MB |
| `^.{1,10000}$` beside 1,000 small names | prepared, 0.07 s, 62 MB | refused, 0.03 s, 16 MB |
| A `pattern` `^.{1,10000}0$` beside 100 small `pattern` values, checking a value that reaches it | 0.04 s, 52 MB | 0.04 s, 52 MB |
| Two names each compiling to about 29.7 MiB | prepared, 0.17 s, 170 MB | prepared, 0.18 s, 171 MB |
| 40 properties whose `pattern` is `^.{1,10000}N$`, checking a value that reaches each | 2.3 s, 1.14 GB | no verdict (`pattern-total-memory-limit`), 0.2 s, 12 MB |
| 100 names `[01]*1[01]{20}zN`, checking a 64 KiB key of random bits | 2.4 s, 341 MB | 1.0 s, 37 MB |
| 20,000 names `xNy+` (309 KB) | prepared, 0.38 s, 259 MB | refused, 0.07 s, 78 MB |

The 100-name row is the search cache: each name's automaton has a state for
every recent run of 21 bits, so each search filled its 2 MiB cache, which the
regex keeps; its part of the caches' quarter now holds it to 164 KiB. The
diagnostic memory probe bounds the 40-, 300- and 4-name and 100-name shapes by
counting allocations (the 40-name refusal adds 2.1 MB at its peak to the same
document with property names, and the 300-name one 140 KB). The JSON Schema
Test Suite, the specification's corpus, this repository's fixtures, the review
corpora and the public OpenAPI descriptions the OpenAPI client's field study
collected hold 5,389 distinct patterns the evaluator compiles (Stripe's
description holds the most of any document, 75). All but one compile within
48 KiB. The exception, `^[a-zA-Z0-9]{0,4096}$` from a peer library's tests, needs
more as a name and compiles beside up to 1,013 other patterns; as a `pattern`
value the run matcher matches it.

A host that prepares schemas from
untrusted parties should prepare them in an isolated worker or process with
an operating-system memory limit, as it would with any JSON Schema library.
Value evaluation uses the compiled static admission bound or Original heap
frames and sampled stack observation, plus SDK storage reservations and any
caller-selected `evaluation_sdk_work_units` cap. These do not bound total
process memory or elapsed time.

## Historical stand-ins

A value contract with a stand-in compiles a bounds program beside its own
program (the current evaluator's [semantic dependence policy](../crates/openbindings-json-schema-evaluator/README.md#results-and-semantic-dependence)
supersedes this historical implementation),
so preparing it takes a second compilation, and a pass that reaches a stand-in
takes two more: one over the contract's own entry in the bounds program, which
measures the pass's work, and one over a bound, within eight times that work
and 64 units more. On 2026-10-26, release builds of this revision and of
`c7f79d9` on macOS arm64 / Rust 1.99.0 measured these per-value checks,
the stand-in contract against the base build's no-verdict for the same value:

| Shapes | Values per shape | Median ratio | Worst ratio |
| --- | ---: | ---: | --- |
| 40 nests of 4 to 40 levels of `oneOf`, `if`, counted `contains` or a mix over a missing resource or a lookahead pattern, and 24 random nests 4 to 8 deep | 200 to 400 | 2.6 | 11.8 (2.2 → 26 µs, 40 nested `oneOf`) |
| 33 random nests 10 to 14 deep over missing resources and lookaheads | 200 | 1.1 | 13.1 (6.8 → 90 µs) |

Twenty-two nested `oneOf` keywords over a missing resource, whose bounds would
double a pass's work at every level, give the stand-in's no-verdict in 18 µs,
where the base build takes 4 µs. Preparing a value contract of 20,000 `oneOf`
branches beside a missing resource takes 409 ms and peaks at 259 MiB, where the
same contract with `null` in its place takes 224 ms and 226 MiB. An in-place
cycle's unfolding enumerates at most 1,024 copies in all: 900 disjoint dense
cycles of 10 schemas prepare in 0.58 s at every `program_bytes` from 48 MiB up,
and in 0.35 s below, where the bounds program does not fit.

## Document validation

The measurement source and generated inputs are archived in the 2026-11-09
test-reduction receipt under `moved/crates/openbindings/tests/`.

Each fixture has two warmups and five samples; the table reports the median.
Parsing and full document validation are timed. Fixture generation, result
destruction and assertions are outside the timer. Duplicate fixtures contain N
distinct names followed by the same N names. Reference fixtures contain N schemas
that each reference the final schema.

| Fixture | N | Input bytes | Median ms |
| --- | ---: | ---: | ---: |
| Duplicate members | 10,000 | 197,828 | 4.019 |
| Duplicate members | 20,000 | 417,828 | 5.494 |
| Duplicate members | 46,000 | 989,828 | 11.153 |
| Schema references | 10,000 | 348,942 | 11.691 |
| Schema references | 25,000 | 913,942 | 29.480 |
| Schema references | 40,000 | 1,468,942 | 47.743 |

Duplicate detection and object lookup use decoded names in sorted order, so their
work grows as `n log n` comparisons whatever names the input chooses, with no
secret seed. Caller byte and node limits still bound admission. These fixtures do
not characterize arbitrary schema evaluation or cold compilation.

### Memory at the default limits

`validate_document` admits up to 32 MiB, 1,000,000 nodes and 10,000 container levels.
Deeper documents require an explicit `JsonLimits::max_depth`. Historical deep
workloads recorded below predate this cap; the diagnostic memory probe now
selects an explicit raised depth to retain those workloads and their allowance.
Memory depends on node count and schema/identifier shape as well as byte
length. The [2026-11-14 Wasm measurements](workers.md#document-memory) include
a roughly 2 MB, million-node document reaching 52.25 MiB and a roughly 32 MiB
copied-identifier document reaching 209.438 MiB. Beyond the caller's own copy
of the input it allocates:

- The document's copy of its text, as long as the input. The owned entry
  points (`validate_document_owned`, `Document::parse_owned`, their
  `_with_limits` forms and `JsonValue::parse_owned_with_limits`) take the
  caller's buffer as the text and make no copy.
- The decoded text of its escaped strings, at most as long as the input, since
  no escape decodes longer than it is written. A string holding an unpaired
  surrogate escape keeps no decoded copy: its UTF-16 units are read from its
  token when asked for.
- The parsed tree: 32 bytes per node, 4 per array element or member name, 8 per
  escaped string, and for an object of 16 or more members a name index of 16
  bytes per member and one record per such object, 16 bytes on `wasm32` and 32
  on 64-bit targets.
- Validation state: 12 bytes per schema position and 8 per position still to
  visit, plus 4 per position once a same-document pointer is resolved; 8 bytes
  per resource and 4 per compared `$id` declaration; for compared identifiers,
  a 40-byte record per declaration and 16 bytes per query or fragment, and at
  most three 48-byte directories with an ordered index entry of at most 26
  bytes each, whatever the length of the identifier, since a directory holds a
  run of whole segments as a span of one `$id`'s text, plus once the text of a
  path whose removed dot segments separate its segments, plus each distinct
  first segment once, at most 42 bytes and its text; for a `uniqueItems` check,
  8 bytes per node of the array and, past 16 elements, 8 per element for its
  sorted positions; 9
  bytes per alias; and by default at most 4,096 findings
  and 8 MiB of their pointers. `ValidationLimits` selects other report-retention
  allowances without changing rule evidence. The pinned 0.2 schema's largest serialized OBI-02
  keyword/schema/details tuple is 202 bytes (201 in TypeScript), guarded by an
  exhaustive schema test with no runtime fact-size cap. A table of 4 bytes per node (8 when an
  unpaired surrogate occurs) is built once one finding's pointer has not fitted. The
  fixed checks read every string in place: they would escape U+E000 only beside
  an unpaired surrogate, and a document holding one fails OBI-01 before they
  run.
- The decoded text, the tree and the validation state grow by doubling, so
  each can hold up to twice what it needs, and while it grows, its old block as
  well. The text copied for compared identifiers grows in blocks instead: a
  new block is as large as the text before it, but no larger than the
  identifiers still to come can copy, and text once kept never moves, so no
  old block is held beside it.

These are requested bytes, counted as the
[diagnostic memory probe](../tools/diagnostic-memory-probe/README.md) counts
them: every reallocation holds its old block and its new one at once, whether
or not it moved. They are not resident memory, which adds allocator overhead
and leaves out capacity never touched. The probe's limits phase validates 34
documents, most filling the byte or node limit, with structures that grow these
terms, alone or beside an escaped string filling the bytes left. Among them are
one `$id` of 4 million segments (8 MiB)
and of 16.8 million (32 MiB), alone and beside identifiers declared twice; one
interrupted by dot segments; a 28 MiB authority read back by 150,000 relative
identifiers; 1,749 relative identifiers, each giving up a different number of
a long identifier's 5 million segments; a third of a million `$id`s that each
add directories, under a base or with authorities of their own, alone, in pairs
and with a query and fragment; a third of a million escaped `$id`s, each with
its own authority and a dot segment that makes its path a copy; and an
operation name, an extension name and an alias of U+E000 filling the limit.
The phase fails if a call exceeds 300 MiB, which bounds these documents, not
every document. On 2026-10-22 (macOS arm64, Rust 1.99.0, release build) the
largest, 333,320 escaped `$id`s, each with its own authority, a query, a
fragment and a dot segment that makes its path a copy, peaked at 256.0 MiB,
44.0 MiB below that, and every shape validated within 0.6 s.

The default byte limit was 64 MiB, at which the same shape peaks at
364.9 MiB. Halving it takes about 30% off that peak, since much of the
shape's memory is held for each of its 333,320 declarations, whatever their
length; the ceiling is therefore not a multiple of the byte limit. The default
is 32 MiB; it does not ensure that validation fits a particular container or
a Worker's 128 MB isolate. Set byte and node admission together using the
[Workers profile](workers.md#limits-to-set) for that host. A host
that admits larger documents raises `JsonLimits::max_bytes` (`limits.maxBytes`
in TypeScript) and gives its process the memory they take.

In WebAssembly the module's linear memory only grows, and a block freed inside
it stays resident until the allocator reuses it. A buffer that grows by moving
leaves its earlier storage resident beside it, where a native allocator would
return it to the system; this is why the identifiers' copied text grows in
blocks that never move. The module cannot read JavaScript's bytes, so the
TypeScript package copies the input into module memory once, and the document
takes that copy as its text through the owned entry points. Text input is
encoded straight into module memory, with no JavaScript copy of its UTF-8.
Through the package, in Node 22.19.0 on the same host, validating the shape
above at the default limit adds 247.2 MiB to the resident memory of a process
that has read the file, and 351.5 MiB at a 64 MiB limit. The package's tests
(`packages/typescript/test/wasm-memory.test.mjs`) validate the probe's two
copied-identifier documents, each in a fresh process, and fail if a call adds
more than 224 and 228 MiB of module memory respectively. The recorded growth
was 223.75 and 227.75 MiB, rounded up to the next MiB, leaving 0.25 MiB of
headroom per case. Module memory is the same on every run of one build;
growth beyond those ceilings fails.

The operating system's maximum resident set size of a process that reads a file
and validates it three times, including that process's own copy of the file,
compared with revision `ac50faf`, the median of three runs on 2026-10-22:

| Document | Bytes | Before | After |
| --- | ---: | ---: | ---: |
| 999,980 nested arrays around a string | 32 MiB | 315 MiB | 176 MiB |
| 499,990 invalid operation names | 6.4 MB | 342 MiB | 139 MiB |
| The same names beside a string | 32 MiB | 394 MiB | 191 MiB |
| 162,885 invalid 200-byte operation names | 32 MiB | 392 MiB | 113 MiB |
| 499,990 invalid operation names holding escapes | 32 MB | 635 MiB | 185 MiB |
| One escaped string | 32 MiB | 295 MiB | 103 MiB |
| One string with an unpaired surrogate escape | 32 MiB | 216 MiB | 66 MiB |
| 999,990 escaped strings | 33 MB | 305 MiB | 148 MiB |
| 999,980-element `allOf` beside an escaped string | 32 MiB | 568 MiB | 218 MiB |
| 999,980 aliases beside an escaped string | 32 MiB | 551 MiB | 227 MiB |
| 499,985 schemas beside an escaped string | 32 MiB | 500 MiB | 222 MiB |
| 249,990 absolute `$id`s beside an escaped string | 32 MiB | 422 MiB | 241 MiB |
| 333,320 `$id`s, each an authority and a directory, beside an escaped string | 32 MiB | 467 MiB | 228 MiB |
| The same with a query and fragment | 32 MiB | 464 MiB | 251 MiB |
| 333,320 relative directory `$id`s in pairs beside an escaped string | 32 MiB | 477 MiB | 249 MiB |
| 333,320 escaped `$id`s, each an authority and a copied path | 33 MB | 475 MiB | 271 MiB |
| The same with a query and fragment | 33 MB | 477 MiB | 297 MiB |
| One operation name of U+E000 | 32 MiB | 1,268 MiB | 73 MiB |
| One alias of U+E000 | 32 MiB | 1,246 MiB | 72 MiB |
| One extension name of U+E000 | 32 MiB | 263 MiB | 71 MiB |
| 10,000 nested relative `$id`s | 270 KB | 249 MiB | 12 MiB |
| 10,000 nested relative `$id`s, each beside a repeated one | 590 KB | 602 MiB | 37 MiB |
| One `$id` of 4 million segments | 8 MiB | 48 MiB | 23 MiB |
| One `$id` of 16.8 million segments | 32 MiB | 167 MiB | 72 MiB |
| The same beside identifiers declared twice | 32 MiB | 168 MiB | 71 MiB |
| One `$id` of 16.8 million segments and dot segments | 32 MiB | 136 MiB | 123 MiB |
| 199 relative `$id`s inside one of 300,000 segments | 1.1 MB | 607 MiB | 10 MiB |
| 1,500 relative `$id`s below a 1 MB authority | 1 MiB | 3,657 MiB | 10 MiB |

Before, each nested relative `$id` held its compared identifier spelled out,
twice, and every schema below it a further copy, so memory grew with the
square of the nesting: 166,000 nested `$id`s (4.5 MB) would have needed tens of
gigabytes, where validating them now allocates at most 76 MiB. A malformed
reference at each level of a 20,000-level schema chain (600 KB) took 5.9 s,
because each finding after the pointer allowance was spent measured its pointer
by walking to the root; it now takes 62 ms, and a 120,000-level chain 0.15 s.
Validating one `$id` of 33 million segments (64 MiB) took 0.50 s and now
takes 0.28 s; 199 relative `$id`s inside one of 300,000 segments took 0.68 s and
take 5 ms; one operation name of U+E000 filling 64 MiB took 1.02 s, copied with
each character doubled, and now takes 0.17 s. On the probe's frozen suite the largest
complete-validation peak fell from 17,949,677 to 8,738,243 bytes.

## Historical pattern matching

Patterns match on the regex crate's finite automata, in time linear in the
string, so there is no regex step allowance. In the benchmark, `[A-Z]+[0-9]+`
fails a 64 KiB string of `a` in 115 µs (420 µs on the former backtracking
matcher), and a 1 MiB string, which exhausted that matcher's default
2,000,000-step allowance (`regex-work-limit`), now fails in about 2 ms.
`^(a+)+$` decides strings of a million characters at the same linear cost. A
pattern with lookaround or a backreference that this engine cannot match runs
on a bounded backtracking matcher instead; its
[step charge](../crates/openbindings-json-schema-evaluator/PATTERN-WORK.md#backtracking-matcher)
stops an exponential search at the per-search ceiling without a verdict. Anchor
a pattern only when anchoring expresses the intended value contract.

## Wasm size

Build the bundled asset and measure its exact and compressed byte lengths:

```sh
npm --prefix packages/typescript run build:wasm
node --input-type=module <<'JS'
import { readFileSync } from 'node:fs';
import { gzipSync, brotliCompressSync, constants } from 'node:zlib';
import { createHash } from 'node:crypto';
const b = readFileSync('packages/typescript/src/wasm/openbindings_wasm_bg.wasm');
console.log('bytes', b.length, 'gzip-9', gzipSync(b, { level: 9 }).length,
  'brotli-11', brotliCompressSync(b, {
    params: { [constants.BROTLI_PARAM_QUALITY]: 11 },
  }).length);
console.log('sha256', createHash('sha256').update(b).digest('hex'));
JS
```

The 2026-11-14 build at `d02c04e9` is **6,834,247 bytes**, **1,980,832 bytes**
with gzip level 9 and **1,231,581 bytes** with brotli quality 11 (Node v22.23.0).
Its SHA-256 is `66c77231ed308e026b4f76ce9c28207d02c1cf6bf8ade2db691af4b4160ad5f8`.
The earlier 2026-10-24 measurement was 6,060,275 bytes, or 1,699,844 bytes with
gzip level 9 (`8be7fe3`: 6,010,809 and 1,681,221; `94b6991`: 7,445,434 and
1,951,593). Those compressed lengths describe the earlier assets; rerun the
commands above after a source or toolchain change.
The build uses the workspace release profile and removes the Wasm name section.
These lengths exclude JavaScript, declarations, runtime memory and host overhead.
`build-info.json` beside the generated asset records its source and tool identities.
Its `artifacts` map records SHA-256 hashes for every generated runtime `.js` and
`.wasm` file, including nested wasm-bindgen snippets, keyed by sorted relative
paths. Runtime qualification includes all these files and the facade JavaScript
in its asset hashes and byte counts.

## Allocation bounds

```sh
python3 tools/verify-diagnostics.py
```

The probe checks 69 large generated documents and 300 admitted corpus documents,
with three samples each; five corpus parse refusals remain recorded. Measurements
are incremental live System allocations. Parsing and warmed compilation are
excluded; complete validation uses fresh document owners. This measures neither RSS
nor Wasm capacity. Outputs are under `target/document-diagnostics`.

| Region | Observed maximum | Fixture-specific regression threshold |
| --- | ---: | --- |
| Fixed-schema validity | 17,573,888 bytes | 18 MiB |
| Fixed checks above that input's validity peak | 8,472,586 bytes | 10 MiB |
| Full validation above that input's validity peak | 8,797,823 bytes | 12 MiB |
| Prepared cheap value checks | 113 bytes | 65,536 bytes |

The absolute full-validation peak was 17,949,677 bytes. Value cases exercise
1,000- and 50,000-element arrays, directly, through a reference and under a work
cap. These are bounds
for the recorded fixtures, not all inputs. Document findings separately retain at
most 4,096 entries and 8 MiB of source pointers by default, adjustable with
`ValidationLimits` through `Document::validate_with_limits`. OBI-02 keyword/schema/details
tuples have a measured maximum of 202 serialized JSON bytes in the pinned 0.2
schema (201 in TypeScript). An exhaustive schema test guards this property;
there is no runtime fact-size cap. Value explanations use Original and share its evaluation storage and work
allowances; exhausted diagnostics preserve an established failure with
incomplete problems. See
[allocation methodology](../tools/diagnostic-memory-probe/README.md) and
[MSRV and stack qualifications](support.md).
