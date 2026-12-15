# The OpenBindings document crate

Parse, validate, inspect and author OpenBindings interface documents in Rust.
Exact JSON values preserve numeric tokens, source locations and the distinction
between an absent field and JSON null.

```rust
use openbindings::{Conformance, validate_document};

let validation = validate_document(
    br#"{"openbindings":"0.2.0","operations":{"lookup":{"aliases":["find"]}}}"#,
)?;
assert_eq!(validation.report().conclusion, Conformance::Conformant);
let conformant = validation.conformant().ok_or("document is not conformant")?;
let operation = conformant.operation_identified_by("find").ok_or("operation is missing")?;
assert_eq!(operation.key(), "lookup");
# Ok::<(), Box<dyn std::error::Error>>(())
```

`validate_document` checks all document rules on the bytes as given and returns
evidence as met, violated or inconclusive where applicable. Text that is not JSON
is an OBI-01 violation in the report, with its location. Only established
conformance produces a `ConformantDocument`, with infallible typed field reads
and operations that hand out schemas. An unsupported specification
version is a separate refusal.

In a Rust Worker service, validate documents and prepare schemas inside request
handling, following the [Worker service rule in the support table](https://github.com/openbindings/sdk/blob/main/docs/support.md).

To author, create an OBI with `Document::new()` or parse exact JSON with
`Document::parse`, which retains a snapshot for inspection, including invalid
editor drafts, and refuses text that is not JSON as an `InputError`;
`Document::validate` then assesses that snapshot under its retained limits.
Default parsing and direct validation use the same `JsonLimits::default()`. Edits borrow the original and return a new immutable snapshot: use RFC 6901
`set` and `remove` with exact JSON values. Set a complete map when absent;
editing does not fabricate intermediate containers.
`edit(&[Edit])` commits one atomic batch with one splice and one parse. Sibling
insertions coalesce in batch order; untouched bytes remain exact. The byte budget
is checked before allocating replacement bytes. Final parsing enforces the JSON limits retained by the document. Both successful and failed batches leave the original document unchanged. Retain the returned document to use an edit.

A `ConformantDocument` has infallible reads and no mutable access. Use
`document()` for exact draft reads, or consume it with `into_inner()` to keep the underlying snapshot. Clones, views, validation reports and proofs retain their own revision;
editing another owner cannot change them. Positions refer to each revision's
current bytes, available from `as_bytes()`. Duplicate-member input remains
inspectable but is refused by editing and conformance proof. Typed entries are acquired
only from a `ConformantDocument`.

The [Rust first-use guide](https://github.com/openbindings/sdk/blob/main/docs/rust-first-use.md)
shows value validation, and the
[Rust reference](https://github.com/openbindings/sdk/blob/main/docs/rust-reference.md#edit-an-opaque-value)
an exact opaque-member edit.

## Value schemas and limits

Document validation applies the derived JSON Schema (OBI-02) and the JSON Schema
2020-12 meta-schemas (OBI-10).
Operation value validation requires an explicit `SchemaEvaluator`, including for `true`, `false` and empty schemas.
Select the optional `openbindings-json-schema-evaluator` or implement the trait.
A conformant operation's `input()` and `output()` return its `Schema`s, or
`None` when it declares none. Named schemas come from `ConformantDocument::schema`.
`prepare(&evaluator, &external_schemas)` borrows explicit inputs
and returns `Result<PreparedSchema<E::Validator>, PreparationFailure>` with default
preparation limits and no cancellation. Use `prepare_with_control` for explicit
limits or cancellation. The crate does
not depend on the evaluator companion. Original schema inventory and resolution
are available through `SchemaEnvironment`; evaluator projections remain private.
`ResourceIdentity` implements `Eq` and `Hash` by environment allocation and
resource index. It can key a hash map or set; URI spelling alone is not identity.

Retain a prepared schema and handle satisfies, fails, undefined and no-verdict for
each value. Preparation failure judges no value. Parse exact JSON text or bytes
with `JsonValue::parse` or `parse_with_limits`, then call `evaluate(&value)`.
Admission failure is separate from the four value outcomes. `explain` requests
diagnostics for the same verdict. Undefined establishes semantic dependence on a
known undefined result; no-verdict means the implementation could not answer.
Preparation work is optional and off by default (`max_sdk_work_units: None`);
a time bound is the caller's choice through `WorkControl` cancellation or
`Some(work_units)`. The 512 MiB reservation allowance bounds conservative
estimates of memory held at once. Collection capacities and shared owners are
charged at their storage lifetimes; fixed dependency construction uses a
version-bound profile qualified against requested live heap. Dropped scratch is released and retained
indexes/programs stay charged. External registration uses the same accounting:
each distinct source arena is counted once, both index walks follow vector
capacity, and temporary indexes are released before continuing. Selected
subtrees use the flat parser's capacity profile when detached. Registration's
counting-allocator qualification lives in `tests/registration_accounting.rs`.
See the dated
[host-specific 250 ms suggestion](https://github.com/openbindings/sdk/blob/main/docs/performance-boundaries.md#limits-principle-november-2026).
Each preparation is independent. Ownership and thread-safety follow the concrete
validator; the default evaluator shares compiled state when cloned.

For input buffers containing several values, `JsonValue::parse_prefix(input)`
returns the first exact value and its exclusive token-end offset.
`JsonPrefixError::Incomplete` means the boundary is unknown; `Invalid(InputError)`
reports an admission failure. At known EOF use `JsonValue::parse_with_limits` on
an incomplete remainder to accept a final number or obtain its ordinary refusal.
Impossible prefixes return `Invalid` immediately. After `Incomplete`, retain the
buffer. For files or batches whose producers keep writing, append at least the
current buffer length before retrying, unless EOF or a limit is reached first,
to keep cumulative parsing work linear. Waiting for that growth can stall a peer
that sends one message and waits for a reply. Retrying on every read avoids that
wait but reparses from the start each time and can make cumulative work quadratic.
For newline-delimited JSON or MCP over stdio, find the protocol delimiter and
parse the complete message once. The host owns separators and I/O. The
[sequence example](https://github.com/openbindings/sdk/blob/main/crates/openbindings/examples/json_sequence.rs)
implements that geometric rule with bounded reads and whitespace separators.
`parse_prefix_with_limits` applies the same byte, depth and node allowances as
`parse_with_limits` through the first value end. Calls inspect only that value
and constant lookahead, preserving invalid UTF-8 in later buffered bytes.

The crate performs no resource acquisition, binding selection or invocation. Source
and binding data remain opaque. Kind implementations interpret them outside
the OpenBindings specification. Document conformance establishes the validity of
the document itself. Separate checks can establish binding behavior and whether
an example satisfies its schema.

Default JSON admission allows 32 MiB, 10,000 container levels and 1,000,000 nodes:
`Document::parse`, `Document::parse_owned` and `JsonValue::parse` apply all three.
`validate_document` and `validate_document_owned` apply all three defaults too.
Past the depth cap, whole-document validation is undetermined with `depth-limit`.
A host that needs other limits passes `JsonLimits` to
`validate_document_with_limits`, `Document::parse_with_limits` or
`JsonValue::parse_with_limits`, raising `max_depth` for deeper documents. A document keeps the limits it was admitted under
(`Document::limits`) for its edits.
Checked ordinary Serde conversion has a 128-container ceiling. Exact parsing is
the route for existing JSON tokens. Findings retain at most 4,096 entries and
8 MiB of pointers by default. `Document::validate_with_limits` takes
`ValidationLimits` (set `max_findings` and `max_pointer_bytes` on its default) to select other allowances,
including zero. Every rule's evidence and the conclusion remain independent of
retention. Custom reports leave the cached default report unchanged.

Reference inspection returns `ReferenceReport::Complete { references }` or
`ReferenceReport::Incomplete { retained, limitation }`. Match the completion case
before reading the inventory; complete traversal can still contain unresolved
references. `ReferenceLimits::max_report_bytes` sets retained text through
`references_with_limits` or `references_with_resources_and_limits`, with the
8 MiB default unchanged. This is a text allowance, not a total heap bound.

OBI-02 also carries `keyword`, `schema` (a `SchemaOrigin` in
`https://openbindings.com/schema/openbindings-0.2.0.json`) and optional `details`
using `ValueProblemDetails`. Required facts name one missing member per finding;
type facts list expected types. Disallowed members use their source pointer and
`additionalProperties`, without copying their names or values into details.
Failed `anyOf` and `oneOf` report at the applicator, without branch facts; unlike
value explanations, findings never carry `Alternatives` or `Matched` details.
Selected entries use the schema for their required role, so the finding can identify the exact failing field.
`pattern` and `uniqueItems` also have no detail variant. Numeric and size bounds
use exact schema token strings; enum facts contain the complete choices.
The pinned 0.2 schema's largest serialized keyword/schema/details tuple is 202
bytes. An exhaustive schema test guards this property; no runtime fact-size cap
is needed. Finding-count and source-pointer truncation leave rule evidence intact. Use codes and evidence
for program logic. Messages are advisory; locations refer to the assessed revision's UTF-8 bytes.

This unpublished package requires Rust 1.88. The 256 KiB document stack regression
is qualified on the development toolchain, not on every supported compiler.
See [support](https://github.com/openbindings/sdk/blob/main/docs/support.md) and
[performance](https://github.com/openbindings/sdk/blob/main/docs/performance-boundaries.md).

## Reference

Use the crate's type and method documentation for ownership, error and limit
interfaces. The [API reference guide](https://github.com/openbindings/sdk/blob/main/docs/api-reference.md)
explains how to build the full reference locally.

## Document finding codes

`Finding.code` uses the stable identifiers below in Rust and TypeScript document
conformance reports. Read it together with `rule` and `status`; one code can
apply to several rules. These are document findings, separate from input/edit
errors and schema-instance value problems. Input limits emit inconclusive findings
for all rules at the parser offset with no pointer. Their messages explain the
reached limit without API advice. To admit more, use `validate_document_with_limits`
with a larger `JsonLimits::max_bytes`, `max_depth` or `max_nodes`, respectively.
An unfinished check against the derived schema or the meta-schemas emits an inconclusive finding for its rule.
The other codes describe violations. Unsupported declared versions are separate
refusals, not finding codes.

| Code | Rule | Meaning |
| --- | --- | --- |
| `bom` | OBI-01 | JSON text begins with a forbidden byte-order mark. |
| `colon` | OBI-01 | An object member name is not followed by a colon. |
| `comma-or-close` | OBI-01 | A container needs a comma or its closing delimiter. |
| `escape` | OBI-01 | A string contains an invalid JSON escape. |
| `exponent` | OBI-01 | A number exponent lacks a required digit. |
| `fraction` | OBI-01 | A decimal point lacks a following digit. |
| `literal` | OBI-01 | A token does not spell `true`, `false` or `null`. |
| `number` | OBI-01 | A number token violates JSON number syntax. |
| `object-key` | OBI-01 | An object needs a quoted member name. |
| `string-control` | OBI-01 | A string contains an unescaped control character. |
| `trailing-token` | OBI-01 | Content follows the complete JSON value. |
| `unicode-escape` | OBI-01 | A Unicode escape lacks four hexadecimal digits. |
| `unterminated-string` | OBI-01 | A string lacks its closing quote. |
| `utf8` | OBI-01 | Source bytes are not valid UTF-8. |
| `value` | OBI-01 | A JSON value is required at this position. |
| `duplicate-member` | OBI-01 | An object repeats a decoded member name. |
| `unpaired-surrogate` | OBI-01 | A member name or string contains an unpaired UTF-16 surrogate. |
| `byte-limit` | OBI-01 through OBI-16 | The byte admission limit leaves rule evidence inconclusive, at the parser offset. |
| `depth-limit` | OBI-01 through OBI-16 | The container nesting admission limit leaves rule evidence inconclusive, at the parser offset. |
| `node-limit` | OBI-01 through OBI-16 | The JSON node admission limit leaves rule evidence inconclusive, at the parser offset. |
| `schema-mismatch` | OBI-02, OBI-10 | The document violates the derived schema (OBI-02), or a contained schema violates the meta-schemas (OBI-10). |
| `schema-check-inconclusive` | OBI-02, OBI-10 | The check against the derived schema (OBI-02) or the meta-schemas (OBI-10) cannot establish a result. |
| `semver` | OBI-03 | The `openbindings` member is not a SemVer 2.0.0 string. |
| `missing-version` | OBI-03 | The required `openbindings` member is absent. |
| `name-grammar` | OBI-04 | An entry key, operation alias or example key violates the name grammar. |
| `duplicate-operation-name` | OBI-05 | A key or alias identifies two different operations. |
| `unknown-operation` | OBI-06, OBI-08 | A binding or dependency operation reference does not name an operation key. |
| `unknown-source` | OBI-07 | A binding source reference does not name a source key. |
| `schema-dialect` | OBI-09 | A contained schema declares a dialect other than JSON Schema 2020-12. |
| `absolute-schema-id` | OBI-11 | A schema `$id` at an OBI position is not an absolute URI. |
| `reference-type` | OBI-11 | A document-resource schema reference is not a string. |
| `reference-form` | OBI-11 | A document-resource reference is not a valid absolute or same-document URI-reference. |
| `reference-target` | OBI-12 | A reference into the document or a contained resource identifies no contained schema. |
| `duplicate-anchor` | OBI-13 | A plain name is declared repeatedly in the document resource. |
| `duplicate-schema-id` | OBI-13 | Contained schemas declare the same compared identifier. |
| `document-dynamic-anchor` | OBI-14 | A dynamic anchor appears outside an identified schema resource. |
| `expected-object` | OBI-02 | In explicit assessment, an entry or selected terminal must be an object. Ordinary validation uses `schema-mismatch` for the same type fact. |
| `reference-shape` | OBI-15 | A native reference needs a string `$ref` and allows only extension siblings. |
| `reference-uri` | OBI-15 | The reference needs a fragment alone or an absolute URI. |
| `reference-pointer` | OBI-15 | The decoded fragment must be a JSON Pointer. |
| `absent-resource` | OBI-16 | The supplied evidence confirms absence. |
| `missing-target` | OBI-16 | The pointer selects no physical value. |
| `reference-cycle` | OBI-16 | The selection repeats a reference on this path. |

A partial assessment can still establish non-conformance. Check `complete`
and `contradiction` independently. Explanations with no specific rule appear
in `observations` and share both retention limits with `findings`. Joint
contradictions use `empty-sources`, `empty-operations` or `incompatible-roles`.
Incomplete lookups use `unavailable`, `hop-limit`, `reference-byte-limit`,
`work-limit` or `resource-limit`. Explicit native assessment combines these
observations and per-rule findings in one list.

`Document::retained_bytes()` estimates the heap storage of a snapshot at the time
of the call, including original source, parsed nodes and built indexes/caches.
Clones and proofs share it: charge a snapshot once, reaching it through a proof's
`document()`. It reads existing capacities on demand, adds no parse/validate work,
and excludes allocator overhead, separately owned external resources and validators,
process-wide packaged schemas, and Wasm memory growth. Namespace/schema lookups
and location requests can grow caches; see its rustdoc for growth bounds.

`InputError::line()` and `byte_column()` report one-based lines and UTF-8 byte
columns, computed once on failure; nothing changes on success.

`PreparedSchema::retained_bytes()` returns the validator's optional heap estimate.
`SchemaValidator::retained_bytes()` defaults to `None`, so custom evaluators make
no size promise unless they override it. Accounting uses current storage only
when asked. Shared allocations are counted per owner; the estimate excludes
inline storage, allocator overhead and Wasm growth, and is neither resident
memory nor bytes freed by dropping one handle. The default evaluator reports
`Some` on its SDK lane and `None` for opaque compiled `jsonschema` storage.
