# Pinned current invocation fixtures

These byte-exact sources target interfaces revision
`7ddca5aee480a31ae814a3f6a3425081f3bf46c3` and OpenBindings specification revision
`e045514233b6c7ae33ef48f4fa8203b583168f23`.

| Fixture | SHA-256 |
| --- | --- |
| `binding-invoker-0.1.json` | `68292630652021cf1659e471c6a37fb37263cefa1da0b277a9a9616c84d269c4` |
| `operation-invoker-0.1.json` | `bd805e27436efe40ec0156f45be6a0a97dcded24c90f76972459426f7d89b5aa` |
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
