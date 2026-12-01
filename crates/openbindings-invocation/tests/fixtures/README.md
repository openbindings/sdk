# Pinned current invocation fixtures

These byte-exact sources target interfaces revision
`8be6f6837f90da7091e5496a1686e34bf3b57c15` and OpenBindings specification revision
`c1419c9fc3ae5a00c2b83da710c11bf67dab7934`.

| Fixture | SHA-256 |
| --- | --- |
| `binding-invoker-0.1.json` | `7a11e00efe0e12d4ecba800b8f2a0d06649398773c9d1799bf704e8dde7baf1f` |
| `operation-invoker-0.1.json` | `2e2ce049207e2dc03873a246e43513638593aa9ac06be379df76fa3041ba69cc` |
| `conformance/selection/automatic-resolution.json` | `deb5a6c6ff58e12bed35441993816dadcdf5d451f99ec721f097ce60d8c59a18` |
| `conformance/selection/default-supported.json` | `f13429bb6ade26e14fab664bae0020e399f31eac0cd6b8edc16f9be273f5d791` |
| `conformance/selection/explicit-binding.json` | `ba2e39597dfa15448052a195835f79cb5028b4c4c4070b2739e25e17b5b577bb` |
| `conformance/selection/override-selection.json` | `12d6e91b627e238516a57b52ec5b59e543babd9b250feb1e6ade23a76e8ad2e0` |

The twenty published selection cases run through plain invocation, prepared
invocation, and preflight. The archived frame-correspondence experiment consumed the current
interface snapshots; its adapter and native lifecycle policies are SDK choices.
The previous kind-support query is absent from the current invocation contract.
Kind description is a separate companion obligation, not a passing invocation
case. Original previous-revision fixtures and test adjudication are retained in
the migration receipts; no old interface compatibility is promised.
