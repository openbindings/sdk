# Document findings allocation qualification

Run `python3 tools/verify-diagnostics.py` with the offline toolchain environment.
The standalone crate isolates allocator instrumentation from the safe SDK
workspace. The generator produces 67 exact 1 MiB documents,
adds two finding-count/pointer-retention controls, and selects 377 corpus document
inputs. The probe records parser refusals and checks the SDK's version refusal
for a corpus input marked `not-assessed`. Every assessed, parsed input has three samples. No vendored source is modified.

The probe separately measures:

- Cold location-map compilation, including the library's initially populated caches.
- Library validity alone for OBI-02 and the localized OBI-10 nodes.
- The production OBI-02 location walk on established failures, with original source
  coordinate materialization. Its callback retains positions under the same count
  and pointer allowances; collector bookkeeping is included in the next measure.
- Fixed checks with findings and original locations, each check dropped before the
  next while retaining admitted source positions.
- Complete public document validation, using a fresh parsed owner for every sample
  so cached validation cannot replace work.

Parsing, the isolated-check schema index, warmed compilation and receipt encoding
are outside the measured regions. Complete validation includes its native checks,
index/proof/report construction. Numbers are incremental live System allocation
above each call's baseline, not RSS, allocator reservations or Wasm memory. A
reallocation counts as holding its old block and its new one at once, whether or
not it moved, so peaks are conservative.

## Regression bounds and reason

On this frozen input suite, validity must stay at or below **18 MiB**. Fixed checks
with guidance must stay below that input's measured validity peak **plus 10 MiB**;
complete document validation must stay below validity **plus 12 MiB**. These are
regression thresholds for these inputs and this implementation, not universal
bounds for arbitrary documents or value explanations.

The location walk keeps depth frames and one child candidate list, never a library
error tree or a vector of all instance children. Its schema plan is fixed at
compilation. By default retained findings are capped at 4,096 and aggregate source pointers
at 8 MiB; `ValidationLimits` allows callers to choose other retention allowances. The pinned 0.2 schema's largest OBI-02 keyword/schema/details tuple is
199 serialized JSON bytes (198 in TypeScript), guarded by an exhaustive schema
test without a runtime fact-size cap. Facts are included in the SDK measurement. The fixture-specific thresholds remain unchanged. The 10 MiB
allowance leaves 2 MiB for traversal/collection/name scratch
on this suite; the complete SDK allowance adds 2 MiB for native checks and reports.
The separately capped validity baseline also detects increases in the fixed schemas' validity allocation cost.

The verifier rejects diagnostic API calls in the two fixed-check modules. It also
requires exact agreement between validity-only and fixed-check verdicts/refusals
for every sample.

## Reference report pointers

The verifier also runs `tests/reference_report_bytes.rs`, a separate test binary
whose global allocator refuses live allocations above 256 MiB. Its conformant
long-key and shared-long-target documents contain 20,000 references. Both public
inspection routes retain exactly eight entries totaling 8 MiB, then stop. Removing
the report bound hits the allocator ceiling before the unbounded report can
retain about 20 GiB. The binary also runs the existing reference-inspection
fixtures unchanged and checks UTF-16 keyword suffixes and unresolved locations.

Successful pointer measurement is linear in retained pointer content (at most
8 MiB), plus the first omitted entry's paths and constant per-entry work. Traversal stops there, so no suffix of deep
omitted references is repeatedly walked and no per-source size table is needed.
The measure is relative to the source root and uses constant scratch space.
Pointer construction retains its existing ancestor scratch and output cost.

## Near misses

The fixed checks have no work budget: their patterns run on the library's
finite-automaton engine. The near-miss phase (`src/near_misses.rs`) validates
near misses of the SemVer pattern (dotted and plain pre-release shapes), the native reference
scheme prefix and the meta-schemas' anchor and identifier patterns at
1 MiB and 8 MiB, after compiling the checks and warming the matcher caches. For
each shape, validity alone and the check with findings must use no more peak
bytes and no more allocations at 8 MiB than at 1 MiB. A backtracking matcher
keeps a saved position per character it may retreat over and fails this; the
finite automaton allocates the same few hundred bytes at both sizes. Complete
document validation is recorded beside them but not bounded here: its native
rules and finding locations are outside the fixed checks. Run the phase alone
with `--near-misses-only`.

## Pattern forms

The evaluator writes each pattern in a form for its linear-time engine that
spells every set out, so a 10,002-byte pattern of 5,000 `\S` has a 955,002-byte
form. The pattern phase (`src/patterns.rs`) prepares contracts holding such
patterns: 380 of them, as many as `Limits::total_pattern_bytes` admits, one
more, one repeated 380 times, and one more than it admits as
`patternProperties` names. Each preparation, and checking `{}` when it
prepares, must add no more heap at its peak than preparing the same document
with the patterns as annotations, plus the default total and three times the
per-pattern limit for the form being written and its shared copy. Run the
phase alone with `--patterns-only`.

## Compiled patterns

The same phase bounds the memory the regex crate builds for a contract's
compiled patterns, which share `Limits::total_pattern_memory` (64 MiB). It
prepares 40 and 300 `patternProperties` names of the form `^.{1,10000}N$`, each
compiling to about 13.2 MiB, which need more together than the memory leaves
and must refuse with `pattern-total-memory-limit` in under 2 s (each needs more
than its equal part, which takes about 0.2 s to establish), adding no more at
their peak than three times the memory divided among them to the same
document with the names as property names.
Four such names must prepare and decide a value, keeping no more than the
pattern memory and peaking within twice it. One hundred names whose automata
fill the lazy DFA's cache (`[01]*1[01]{20}zN`), checked against a 64 KiB key of
random bits, must add no more than the pattern memory at their peak.

## Run matchers

The same phase prepares 380 distinct literal patterns of 10,002 bytes
(`^tNNNx` and 9,995 `a`, 3.8 MB), which the run matcher matches without an
automaton. A run matcher holds 104 bytes, a step for each change of set and a
byte for each byte of literal text, 10,128 bytes here, and
`Limits::total_pattern_memory` counts them. Preparing the patterns must keep no
more than the same document with the patterns as annotations, those bytes and
512 bytes for each `pattern` keyword's compiled node and site (about 400
measured), and peak within that and the default `total_pattern_bytes` for the
forms preparation keeps while it reads them; a value that reaches one must
satisfy it. These patterns once kept about 1 MB each, 380 MB in all.

## Default admission limits

The limits phase (`src/limits.rs`) retains 34 historical workloads at the default
byte and node limits (32 MiB and 1,000,000 nodes). The SDK now defaults to 10,000
container levels; this phase explicitly raises `max_depth` to `usize::MAX` to
preserve its deep workloads and their allocation allowance. Its output phase
label stays `default-limits` for comparison with earlier samples. Most workloads
fill the byte or node limit with structures document validation builds: a million nested
arrays around a long
string; half a million invalid operation entries, alone and beside a string
filling the byte limit; a million escaped strings; one escaped string and one
string with an unpaired surrogate escape filling the limit; a million-element
`allOf`, a million aliases, a half-million-member object, half a million
schemas and a quarter million absolute `$id`s, each beside an escaped string
filling the remaining bytes; half a million invalid operation entries with names holding
escapes, filling the limit; a third of a million `$id`s that each add
directories, under a base or with authorities of their own, alone, in pairs and
with a query and fragment, each beside an escaped string filling the remaining
bytes; a third of a million escaped `$id`s, each with its own authority and a
dot segment that makes its path a copy, alone and with a query and fragment;
an operation name, an extension name and an alias of U+E000, the
character fixed checks escape beside encoded unpaired units, filling the limit,
and the operation name beside an unpaired unit; 166,000 nested relative `$id`s,
and 70,000 of them
each declaring a repeated `$id`; one `$id` of 4 million segments (8 MiB) and of
16.8 million (32 MiB), each alone and beside two identifiers declared twice; one
`$id` interrupted by dot segments throughout; a 28 MiB authority read back by
150,000 relative `$id`s; 1,749 relative `$id`s, each giving up a different
number of a long `$id`'s 5 million segments; and a malformed reference at every
level of a 120,000-level schema chain. Each `validate_document_with_limits` call must add at
most **300 MiB** of live allocation above the caller's input, and must reach its
expected conclusion. The largest, a third of a million escaped `$id`s with
copied paths, a query and a fragment, adds 256.0 MiB, 44.0 MiB below that. The
ceiling is not a multiple of the byte limit: at the former 64 MiB default the
same shape adds 364.9 MiB, since much of its memory is held for each
declaration, whatever its length. This bounds these shapes, not every document.
Run the phase alone with `--limits-only`. The phase passes the caller's input
by reference; handed over through `validate_document_owned_with_limits` with the same limits, the
documents allocate one copy of the input less, 224.3 MiB at the largest. The
TypeScript package's `test/wasm-memory.test.mjs` holds the module memory that
validating the two copied-identifier documents adds to what it adds now.

## Recorded results

The verifier writes fresh raw allocation and timing samples to
`target/document-diagnostics/memory.jsonl`; `summarize.py` writes
`target/document-diagnostics/allocation-samples.json`. Historical samples and
migration receipts are archived outside the product. The current generators and
allocation assertions remain the acceptance contract.

## Independent container checks and default values

Container projections neutralize the six descending applicators' child constraints
while retaining their selectors and evaluated-position coverage. All other
constraints, including `required`, `uniqueItems`, size constraints and `anyOf`, run
on the original container through `is_valid`. Local direct references point to
container projections; references inside non-descending constructs still resolve
to the original schemas. Projections are added under a fresh definition in the
same pinned root, leaving that root's assertions intact. A container failure is
retained even if children fail. The probe includes the additional cached
compilation cost; per-document allocation thresholds remain unchanged.

The allocation runner now also prepares default value contracts outside the
measured region and validates arrays of 1,000 and 50,000 elements three times each.
Ordinary and referenced failures use an `anyOf` whose second branch fails at
every element, directly and through a `$ref`, so building the library's errors
would allocate for each element; the work-capped case checks an integer array schema under a
1,000-unit evaluation cap, which reading the elements exhausts, and retains its
expected no-verdict. Each call must use
at most **65,536 bytes** of incremental live allocation. This is a focused
regression threshold for prepared type decisions, not a universal value bound.

The mutation experiment archived in the 2026-11-09 test-reduction receipt
checked the allocation controls by replacing a former evaluator validity call
with eager error construction in an isolated source copy. Its historical source
needle no longer names the current evaluator. The maintained allocation controls
remain in `src/values.rs` and run with this probe.

The `--semantic-only` lane exercises both the compiled-to-semantic path and direct
semantic evaluation with 100 KB and 1 MB original keys and instance strings.
The four oversized-origin runs keep a 64 KiB program allowance and must remain
Undefined without inventing a truncated origin. The two pattern runs use 8 MiB
and must satisfy; matching 64 KiB controls must report a resource limit before
building the bounded matcher. All eight runs must add less than 128 KiB
allocator-live peak bytes. Inputs and preparation
precede each baseline. These checks catch temporary source-pointer and UTF-16
copies; they do not claim a process RSS bound or include caller-owned input.

The `--recursive-only` lane measures the recursive proof state for closed OR
components of four and eight nodes and annotation producers with 32 or 512
properties. Each case runs cold and warm against the same prepared owner at
64 KiB and 8 MiB program allowances. The low allowance must refuse truthfully;
the larger allowance must establish the adjudicated result, except that the
512-property case also demonstrates the default proof-variable limit. A separate
512-property control supplies a 4 MiB stack allowance and must satisfy. The SDK's
default limits are unchanged. Every call must retain zero bytes after dropping its
result and peak within twice its program allowance. These are regression bounds
for the measured cases, not universal bounds or a matched performance comparison.
