# Pinned current invocation fixtures

These byte-exact sources target interfaces revision
`2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5` and historical OpenBindings specification revision
`0a4a37e387b86b12966c1470b4345da2065ca414`.

| Fixture | SHA-256 |
| --- | --- |
| `binding-invoker-0.1.json` | `fa35427619365c24911c0de24f7f35e6a9388ea60eb4fa081c9cc6db12bc465b` |
| `operation-invoker-0.1.json` | `cf81a6684a0c2c95a3354b864e6b074e9a33510e4dd426a4ca7599c39064dd7c` |
| `conformance/exchange/cancelling.json` | `388ee63e25fc808885c1802fb8985aad489ea6a646cb56da2a7bd87b77bb292d` |
| `conformance/exchange/completing-input.json` | `e4fc04bd92ba05cc9c4d91c67d157ad89e3168fd1fa78f2d0cf8984994b1f2a8` |
| `conformance/exchange/context.json` | `2db6bab1404a32797d32c06bc5afaeaf594348b3f435be7666298dfdbd95964b` |
| `conformance/exchange/end-of-stream.json` | `c8ea51ed719eb624099cc3674c697d6f833c2f22afd4e717d88c0c90807287ce` |
| `conformance/exchange/exact-numbers.json` | `19d66c15d3ab0edde086612f8f54be3987f496427262c3eed65aa7d7c074fd55` |
| `conformance/exchange/fixture.schema.json` | `1cee6c8af4fa2de04b73d40d5b71327da8111bc384cfd125aeb2b339f2a8f731` |
| `conformance/exchange/input-closed.json` | `adf92fa15c1a0cad189d903acace4da34f57786b5e6420d8cde0319b38e8e618` |
| `conformance/exchange/late-input.json` | `166af304d06328227ec84b21bd80d7143fef61afab17f000eec5621dc2dd8380` |
| `conformance/exchange/no-answer.json` | `dac6a9817c6164fe4dff41a054af7b4f92404f56713ca9913f4adcb789a08a41` |
| `conformance/exchange/outcome.json` | `1d4ec6f7e37bcd1f834ba86782b70608e643d742477e6e97562424b2aecd1046` |
| `conformance/exchange/preflight.json` | `66d237a16d0a754d0013e689f99b7ff0200da3e225eeb81ab3a4f1947044169d` |
| `conformance/exchange/reading-the-answer.json` | `ee55b40133c09b8a43b5257b1c6440ee11edc8fcd8b5ff8aa03b56acebf87452` |
| `conformance/exchange/selected-binding.json` | `4b92b7cb48920ec46bff24139e83bec1693951c47d11c7f9d96c0d8070896b2f` |
| `conformance/exchange/unreadable-value.json` | `9c501af8e6ae009b39629275d3f21f7d5dc6bed89d6e2544397fba275b217479` |
| `conformance/exchange/values.json` | `9c974ec6061483cf7b98350edd67dd796db34fa20c743b9d8df1ce491d419bc8` |
| `conformance/selection/automatic-resolution.json` | `6c8009a5e83c910e74756a6dd497183adaf0239718a65520a0f2cb1bf0e1ba61` |
| `conformance/selection/default-supported.json` | `f13429bb6ade26e14fab664bae0020e399f31eac0cd6b8edc16f9be273f5d791` |
| `conformance/selection/explicit-binding.json` | `ba2e39597dfa15448052a195835f79cb5028b4c4c4070b2739e25e17b5b577bb` |
| `conformance/selection/override-selection.json` | `12d6e91b627e238516a57b52ec5b59e543babd9b250feb1e6ade23a76e8ad2e0` |

The twenty published selection cases run through selection, invocation and preflight.
The published message exchange cases need a carrier of frames, which this crate
does not have. They run against the TypeScript entry's serving and delegating
sides in `packages/typescript/test/invocation-exchange.test.mjs`. The archived frame-correspondence experiment consumed the current
interface snapshots; its adapter and native lifecycle policies are SDK choices.
The previous kind-support query is absent from the current invocation contract.
Kind description is a separate companion obligation, not a passing invocation
case. Original previous-revision fixtures and test adjudication are retained in
the migration receipts; no old interface compatibility is promised.
