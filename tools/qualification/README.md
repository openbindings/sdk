# Pinned qualification fixtures

Use this directory to check the Rust and TypeScript readers against the
same examples. The [local corpus](inputs/spec/conformance/) contains a
subset of the specification repository. For links outside that subset,
[read the original tree](https://github.com/openbindings/spec/tree/424df1ab89a2092d27be92c62ec532baa7e278ae/conformance)
at the revision in `native-revision.txt`. Refresh the inputs through
the revision workflow below so their recorded digests remain reproducible.

Both readers apply the revision in [native-revision.txt](native-revision.txt).
The authority check ties it to the applied specification and companion pins.
The package job checks out that revision with history, checks its derived schema and corpus
digest, and replays all 662 cases through Rust and Node. It also checks that
the original 513 inputs are preserved and only the expected verdicts change.

The package job also runs `replay/native-faults.py` on a temporary copy.
It first compares the unmodified observer with the copy under inactive
switches. Six changes to native resolution must each fail a designated
document fixture and the expected number of assessments. Removing the
default meta-schemas or bypassing contained identifiers must fail the
specified value scenarios. The job keeps the observations for each
designated failure in the `native-faults` artifact. No switch is compiled
into the distributed packages.

The frozen compatibility corpus is copied from revision 0a4a37e387b86b12966c1470b4345da2065ca414: 373 document cases and 140 scenarios (513 total). The public-API observer and independent Python judge preserve exact text/base64 carriage and include deliberately wrong-result controls. Generated observations are ignored. The evaluator kit still carries its historical 1,566-case source; the migration adjudication assigns 1,546 value cases and 20 document-admission cases. Applying that adjudication to the evaluator runner is separate from this document-admission checkpoint.

Keep the original cases and inventory in `inputs/spec` and `inputs/blueprint`.
`replay/corpus.py` reads the original expectations with `historical_cases()`.
The default replay uses `load()` to apply 20 checked naming revisions.
Sixteen cases now conform and four retain relationship violations.
`replay/native-parity.py` checks the exact requests and complete expected
delta against the current corpus. Fault probes deliberately restore each
former naming restriction and require the exact 14 name and two alias failures.

To move the applied specification to a commit that keeps the schema and the
conformance corpus, fetch a local specification clone that has full history, then run:

```sh
python3 tools/apply-spec-revision.py FULL_COMMIT SPEC_REPOSITORY
```

The commit must be on the clone's `origin/release/0.2` and come after the applied
one. The script rewrites every declaration, including the CI checkout, in a
temporary copy and runs the checks that need no build there. It changes this tree
only when all of them pass, and then every file or none. Read the prose difference
it names and correct any SDK documentation that no longer matches.
If the schema or corpus differs, it refuses the move. Review and update the bundled
schema, current corpus digest and expected delta together with the declarations.
Use a full specification checkout containing the historical commit for
`node tools/verify-spec.mjs . SPEC_CHECKOUT FULL_REVISION --self-test`.
The check reads historical files directly from Git and compares the embedded
schema to the applied checkout. The replay compares the same embedded file.

The inputs directory contains only the pinned specification snapshot and inventory,
plus the independent container-finding regression cases. Historical migration
ledgers and one-off receipts are maintained outside the product. The evaluator
kit in `crates/openbindings-schema-evaluator-test-support/fixtures` contains the
frozen raw cases and the admission/expectation policies consumed by native and
browser replay. These policies remain live contract inputs.

Check and explain every case through the public evaluator API:

```sh
cargo run --locked -p openbindings-json-schema-evaluator --example replay
```

The live allocation thresholds and generators are described in
`../diagnostic-memory-probe/README.md`.

The default verifier replays the native corpus and checks the exact source
location of the unpaired member name in OBI-01 case 23. After building the
TypeScript package, replay both observers without a network listener:

```sh
python3 tools/qualification/replay/production-corpus.py --binary PATH_TO_NATIVE_OBSERVER --typescript
```

The package CI job and `tools/verify.py --browser` run this comparison.
Parity includes all findings and source coordinates. The comparison normalizes
Rust/TypeScript field spelling and excludes only the TypeScript observer's extra
setup tags and the native observer's truncation field; shared cap tests cover the
latter in Node and the installed package.


Independent container failures have five additional public regression cases in
`inputs/container-findings-cases.json`, outside the unchanged specification corpus
inventory. `replay/check-container-findings.py --binary PATH` replays them through
native and TypeScript APIs and compares complete findings, including coordinates.
These cases check complete container findings without changing the frozen corpus.

`static_reference_defects.rs` and `static-reference-defects.test.mjs` read the
same packaged evaluator fixtures (`tests/fixtures/reference-{matrix,completions}.json`).
Set `REFERENCE_RECEIPT` to separate output paths when running each, then run:

```sh
python3 tools/qualification/replay/check-reference-completions.py native.json typescript.json
```

The default verifier checks the native receipt and the fixture digests.
`tools/verify.py --browser` also compares the TypeScript receipt. The adjudication
ledger preserves the reviewed baseline digests and pins the current bytes
separately. The 0.2 SDK migration renamed the budget key in one case in each
fixture. The matrix's 1,086 cases and 1,262 concrete-completion cases retain their
IDs. `reference-current-oracle.json` records their current obligations:
194 original admission negatives, 2,072 preserved/adjudicated S/F values,
50 independently adjudicated former semantic gaps, 30 genuinely unavailable
external-content cases, and two explicit-budget controls. Concrete replacement
and ordering rows use their concrete S/F expectations, not inherited undefined
labels. The oracle is not generated from current evaluator observations.

Known local defects are evaluated per value; preparation failure is not used as
an undefined verdict. Available annotation-producing applicators remain coupled
with validity, and missing content is not assigned an invented source origin.
`semantic-soundness.json` and `semantic-limits.json` retain independent review
counterexamples alongside the unchanged corpus. Rust/TypeScript parity is a
separate gate and requires a freshly built Wasm artifact.
