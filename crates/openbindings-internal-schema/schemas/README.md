# Bundled schemas

`openbindings.schema.json` is the derived schema OBI-02 applies. From the SDK
root, `tools/verify-spec.mjs` compares it byte-for-byte with
`openbindings.schema.json` in the checkout of the SDK's declared applied
specification revision, alongside the frozen qualification inputs. It also
requires the schemas that crate sources embed to be exactly the files it pins,
so the pin always covers the copy OBI-02 and OBI-10 use.

## JSON Schema 2020-12 meta-schemas

The dialect meta-schema and the seven vocabulary meta-schemas OBI-10 names
have the [JSON Schema 2020-12 publication](https://json-schema.org/draft/2020-12)
as their authoritative source. The bundled files must match the published
meta-schemas byte-for-byte or by exact JSON equality.

The JSON Schema Specification Authors publish them from
<https://github.com/json-schema-org/json-schema-spec>, whose contents are
licensed under the BSD 3-Clause License or the Academic Free License 3.0. At the
release the specification cites, that repository's README states the
"AFL or BSD" terms; its `LICENSE`, added in `51326f8090` (2022-07-12) and
unchanged since, names the two licenses' versions and is retained here verbatim
as `LICENSE-json-schema-spec` (SHA-256
`909b25a80d4945b21d3adb2fb17f90bf592e0274bdf117c069c088a8e44dc7b6`; the npm
package carries it as `licenses/JSON-SCHEMA-SPEC-LICENSE`).

These files were originally copied from the distribution carried by
`github.com/santhosh-tekuri/jsonschema/v6` v6.0.3. The acquisition history is
retained here with `LICENSE-jsonschema-go`. The document crate embeds the meta-schemas in a
value schema's bundle when a schema references one the document and its
resources do not declare.

| Bundled file | Published URL |
| --- | --- |
| `draft2020-12/schema.json` | <https://json-schema.org/draft/2020-12/schema> |
| `draft2020-12/meta/core.json` | <https://json-schema.org/draft/2020-12/meta/core> |
| `draft2020-12/meta/applicator.json` | <https://json-schema.org/draft/2020-12/meta/applicator> |
| `draft2020-12/meta/unevaluated.json` | <https://json-schema.org/draft/2020-12/meta/unevaluated> |
| `draft2020-12/meta/validation.json` | <https://json-schema.org/draft/2020-12/meta/validation> |
| `draft2020-12/meta/meta-data.json` | <https://json-schema.org/draft/2020-12/meta/meta-data> |
| `draft2020-12/meta/format-annotation.json` | <https://json-schema.org/draft/2020-12/meta/format-annotation> |
| `draft2020-12/meta/content.json` | <https://json-schema.org/draft/2020-12/meta/content> |

Publication confirmation (2026-10-13): all eight bundled files are exactly
JSON-equal (formatting differs) to the meta-schemas of the release the
specification cites, JSON Schema Core `draft-bhutton-json-schema-01` (June
2022), as tagged `draft-bhutton-json-schema-01` in
<https://github.com/json-schema-org/json-schema-spec>. Do not replace them with
the copies json-schema.org serves today: those come from the later `2020-12`
maintenance branch, where commit `5a164002` (2023-11-01) removed `$vocabulary`
from the seven vocabulary meta-schemas. That removal does not change any
validation result, because a vocabulary meta-schema's own `$vocabulary` takes
effect only when the schema is used as a dialect meta-schema, but it is not the
cited publication.

`DIGESTS.json` records the SHA-256 of each bundled meta-schema's exact bytes,
including whitespace and line endings, using paths relative to this directory.
`tools/verify-spec.mjs` requires all eight entries and checks every digest.
Update the recorded digests only after confirming publication equivalence.

Run the verifier and its negative regression harness from the SDK root:

```sh
node tools/verify-spec.mjs SDK_ROOT SPEC_CHECKOUT APPLIED_SPEC_COMMIT --self-test
```

The harness checks that an unmodified temporary copy passes, that changing
one byte of the derived schema or any meta-schema fails with a diagnostic
naming the file, that embedding a schema outside the pin or leaving a pinned
file unembedded fails, and that omitting a digest fails. CI runs this harness
with the pinned specification checkout.

## External draft-07 and 2019-09 resources

These additional dialects interpret supplied external resources; they do not
change OBI-10's fixed 2020-12 authority. Their exact official maintenance bytes
are pinned in `EXTERNAL-DIGESTS.json`, with immutable acquisition URLs and commits
in `EXTERNAL-SOURCES.json`. Draft-07 uses json-schema-spec commit
`20a3fee852db88519dcb3bb329b7a872ebad8953`; 2019-09 uses
`c8eb3d320f60eca7cfb18da25337a426ceb40eaa`. The same JSON Schema specification
license applies. `tools/verify-spec.mjs --self-test` checks both inventories.

The historical publication tags contain earlier versions: 2019-09's original
identifier pattern and unevaluated-properties shape differ from the corrected
maintenance schemas, and the later vocabulary meta-schemas omit their own
`$vocabulary`. The SDK uses the above exact official maintenance artifacts for
external dialects. Dependency-bundled copies are not authoritative; in particular,
the dependency's draft-07 copy relaxes the official enum-array restrictions.
Qualification receipts retain the comparisons. OBI's separately pinned 2020-12
meta-schemas remain byte-for-byte unchanged.

The local fixed checker cuts only recursive meta-schema edges into an
object/boolean check, then checks reached original schema positions separately.
The published schemas stored here are unmodified. Original-resource queries see
the published bytes, never the private checker localization.
