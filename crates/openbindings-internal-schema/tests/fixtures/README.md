# Fixed-pattern ECMAScript oracle

The fixed checks' five patterns must match exactly as ECMAScript's `u`-mode
RegExp does. `fixed-pattern-ecma.mjs` generates a 60,000-string corpus from a
seed (versions, names, identifiers and random pieces, with line terminators,
astral characters, unpaired surrogates and the fixed-string presentation's
private-use marker) and records, for each pattern, V8's
`new RegExp(pattern, "u").test(string)` result per string, with the Node and V8
versions that computed them. `../support/ecma_patterns.rs` regenerates the same
corpus, checks its digest and compares the shipped engine through every keyword
that can carry a pattern; the TypeScript suite's `fixed-pattern-ecma.test.mjs`
derives the recorded results from V8 again on every run. Regenerate the fixture
with `node crates/openbindings-internal-schema/tests/fixtures/fixed-pattern-ecma.mjs --write`.

| Fixture | Evidence owner | SHA-256 |
| --- | --- | --- |
| `fixed-pattern-ecma.json` | V8 12.4.254.21-node.56 (Node v22.23.0) | `01d07869da1f4a8e24f26122137cbbf2ecf02f028d8c826a9c9b2d24a8b357d1` |
| `fixed-pattern-ecma.mjs` | SDK generator | `8800b069cabd4cdee0c9b06b4e82484831517a321c771469515e00f81c6abf20` |
