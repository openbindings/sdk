# Pinned current invocation fixtures

These byte-exact sources target interfaces revision
`c86799a3994aea2dd6bb722816f9573a41d37d20` and OpenBindings specification revision
`d5649f2481228d53e819a565bca3863d5c16a4bd`.

| Fixture | SHA-256 |
| --- | --- |
| `binding-invoker-0.1.json` | `198d585760cdfa63844f934db45e2d07e3707d61998c58304919727a2b0fb35f` |
| `operation-invoker-0.1.json` | `60358b0b32ea11cd9128e8dbfa1c5f27904fc01e1e07e9702581b971ff518415` |
| `conformance/selection/automatic-resolution.json` | `6c8009a5e83c910e74756a6dd497183adaf0239718a65520a0f2cb1bf0e1ba61` |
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
