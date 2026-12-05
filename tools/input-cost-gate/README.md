# Input cost gate

A standalone, unpublished public-API consumer that holds the SDK's allocation
cost on caller-supplied input to frozen budgets. Like the other allocation
probes, it keeps its counting global allocator outside the SDK workspace, which
forbids unsafe code. The allocator forwards every request unchanged to `System`
and counts successful requests and requested bytes.

Run from the SDK root:

```sh
cargo test --release --locked --manifest-path tools/input-cost-gate/Cargo.toml --test cost_gate
```

`tools/verify.py` runs it on arm64 macOS, the platform its budgets were
calibrated on (Rust 1.99.0, release profile). Other targets can lay out and
grow storage differently, so the verifier skips the gate elsewhere rather than
report a calibration difference as a regression.

## What it checks

[`families.tsv`](families.tsv) lists 112 input families. Each names the public
entry point it measures and a grid of sizes along one input dimension: JSON
depth, keys and escapes, prefix and sequence framing, documents, validation and
edits, schema registration, preparation, evaluation, explanation and
comparison, source pull, kind description, invocation and HTTP discovery bodies. The
`cost-sample` executable builds one family at one size in a fresh process and
measures the public call three times.

For each family, [`tests/cost_gate.rs`](tests/cost_gate.rs) pairs a small and a
large size at least 100 times apart. At both sizes it requires the expected
outcome and absolute ceilings on allocation requests and requested bytes. The
ceilings are the calibrated counts plus 15%, plus two requests or 64 bytes; a
zero stays zero. Growth from the small to the large size must stay within
`(large / small)^1.2`, so a change from linear to quadratic allocation fails even
inside the absolute headroom. Further tests require every catalog family to have
a gate, check documented limits and defaults on both sides of their boundary,
hold the published cheap-value heap qualification, and cap six finite SDK work
counts and the cancellation checks of a depth-128 comparison.

Elapsed time is recorded by `cost-sample` but never compared. The gate covers the
sampled shapes and dimensions only. It does not bound CPU work that allocates
nothing, cold first use, concurrent owners, whole-process memory, stack depth or
caller-supplied providers and evaluators.

## Changing a budget

A failure names the family, size and counter. When an SDK change deliberately
alters allocation, print the new observations and update that family's row in
`tests/cost_gate.rs` by the same rule, saying why in the commit:

```sh
cargo run --release --locked --manifest-path tools/input-cost-gate/Cargo.toml --bin cost-sample -- json-keys 2048
cargo run --release --locked --manifest-path tools/input-cost-gate/Cargo.toml --bin cost-work
```

`cost-sample FAMILY SIZE` prints three JSON rows with `calls`, `bytes`, peak
live bytes, cancellation checks and the outcome. `cost-work` prints the smallest
completing and largest refused finite work allowance for the six work-capped
families.
