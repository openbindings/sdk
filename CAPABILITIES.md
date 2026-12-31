# Capabilities and limits

Use this SDK to read, validate, author and inspect OpenBindings interface
documents, and to evaluate caller-facing values against their input/output schemas.
Start with a working example in the [Rust guide](docs/rust-first-use.md) or
[TypeScript guide](packages/typescript/README.md).

## Documents and exact values

The SDK applies OpenBindings `release/0.2` at `ca72aff78afb614333b7109383aa0b5036ae535c`.
It checks the document rules and reports met, violated or
inconclusive evidence where applicable. A parsed document keeps its exact bytes
and supports immutable edits that return a new revision; validation that establishes every rule yields a
conformant document. A single well-formed declaration outside the supported line
yields a version refusal. Only a version no published text governs yields the corpus outcome `not-assessed`. A refusal of another published line means a line this build does not implement. A repeated
`openbindings` member declares no version and violates OBI-01. Conformance checks a document independently of the truth of its author claims
about examples, binding realization and idempotence, dependency consumption, and
correspondence. A binding makes no claim about availability.

Exact JSON retains numeric tokens, escaped UTF-16, duplicate-member evidence,
unknown fields and original source locations. Batched edits target exact JSON
Pointers and preserve untouched bytes and opaque values. Checked conversion of ordinary application
data refuses unsupported or inexact representations. Conversion cannot restore
precision already lost by the application. Document conformance rejects an escaped
unpaired surrogate in any member name or string value as OBI-01, including opaque
content and embedded schemas. OBI-02 through OBI-16 then do not apply. Escaped
surrogate pairs and noncharacters remain permitted. Draft inspection, caller
values and supplied schema resources still retain unpaired UTF-16 units exactly,
and so do the JSON Pointers that locate their nodes.

Default parsing admits 32 MiB, 10,000 container levels and 1,000,000 nodes.
These defaults can exceed a Worker's isolate memory ceiling; use the smaller
admission and preparation allowances in the [Workers guide](docs/workers.md).
Rust `JsonValue::parse_prefix` also admits one exact value from a byte buffer,
returning its exclusive end offset or a distinct `JsonPrefixError::Incomplete`.
At EOF the host uses whole-text admission on an incomplete remainder. The host
owns separators and I/O and doubles retained input before retrying Incomplete,
unless EOF or a limit is reached first. Prefix calls inspect only the first
value and constant lookahead. The `_with_limits` form applies
the same allowances to the prefix through the value end, excluding trailing
whitespace and subsequent input. The TypeScript facade does not expose it.
`validate_document` uses the same defaults, including 10,000 container levels. These
admission limits are a setting at `validate_document_with_limits`,
`Document::parse_with_limits` and `JsonValue::parse_with_limits` (`JsonLimits`),
and at TypeScript's `validateDocument`, `Document.parse` and `parseJson`
(`limits`). `Document::from_json` takes a value already admitted and checks it
against no limit; the defaults apply to its later edits. `Document::new`, `JsonValue::parse`,
`JsonValue::string` use the defaults, as do TypeScript's `Document.create()`, `ExactJson.from`,
`evaluateJson` and a prepared schema's `evaluate` and `explain` of an ordinary
value. `Publication::from_bytes` uses whole-document validation admission,
including the default 10,000-container nesting cap.
A document keeps the limits it was admitted under, and its edits apply them to
the edited document. HTTP discovery raises only the byte limit, to its configured
body bound; a body past the default node or nesting limit comes back undetermined
and can be admitted by validating it again with larger limits through
`validate_document_with_limits`. Only Rust's client can set other limits for the
request itself, with `ClientOptions::json_limits`. Schema preparation
has separate footprint, schema nesting, cooperative SDK work and explicit SDK storage reservation
bounds through `PreparationLimits` (`max_schema_depth`, `max_sdk_work_units`,
`max_sdk_reservation_bytes`). Schema nesting counts schemas below a schema position
or supplied resource root, 256 by default; a deeper reached schema refuses with
`schema-depth-limit`. Work is optional and off by default (`None`);
explicit SDK storage keeps a 512 MiB default allowance for storage held at once.
That exceeds a Worker's 128 MB ceiling. TypeScript accepts smaller allowances
under `PrepareOptions.preparationLimits`, and `{ limits }` on `ExternalSchemas`
registration. The allowance bounds SDK reservations, not Wasm growth or all
dependency allocations; the [Workers measurements](docs/workers.md#preparation-memory)
show clean refusals and the remaining limits of this accounting.
A time bound belongs to the caller through cancellation or `Some(work_units)`.
See the host-specific [250 ms suggestion](docs/performance-boundaries.md#limits-principle-november-2026).
These are not allocator-wide or CPU accounting for
dependencies and custom callbacks. Dependency construction needs separate
structural admission and measured resource qualification,
plus the selected evaluator's capability and execution limits. Parser-limit
findings use `byte-limit`, `depth-limit` or `node-limit` and describe the limit
without API advice. The [Rust reference](docs/rust-reference.md#validate-a-document)
explains how to choose admission limits. Ordinary Rust Serde conversion has a 128-container
ceiling. Document reports retain at most 4,096 findings and 8 MiB of pointers by
default. `ValidationLimits` and `Document::validate_with_limits` select other
retention allowances. Truncation leaves rule evidence intact. OBI-02 findings include the failing keyword in the derived
schema, its origin and optional facts, as documented in the
[API reference](docs/api-reference.md#document-finding-codes).

Reference inspection works on drafts, including missing or malformed version
declarations, under 0.2's rules and throughout the admitted depth. Unsupported
versions and duplicate names produce incomplete reports. `resource_root` names
the site's resource origin, absent exactly for the document resource. A
caller-selected retained-text allowance, 8 MiB by default, can stop inspection
with `reference-report-bytes`. Match `ReferenceReport::Complete { references }`
or `Incomplete { retained, limitation }` before consuming observations.
`ReferenceLimits` is accepted by the `_with_limits` reference methods. Its bound on
indexed schemas, `max_schema_nodes`, has no TypeScript setting.
See [reference inspection](docs/api-reference.md#schemas-and-value-results) for
completion, resources and accounting details.

## Schema evaluation

The `openbindings` crate exposes an original, proof-owned `Schema` and a generic `SchemaEvaluator`
seam. Preparation borrows the schema, explicit immutable external resources,
limits and caller control. `PreparedSchema<E::Validator>` owns the resulting
validator. The seam requires neither `Send` nor `Sync` and performs no resource
acquisition. The document crate supplies no value verdict, even for a Boolean schema.
See the [evaluator integration guide](docs/schema-evaluators.md).

TypeScript applications also choose their evaluator at preparation. Import the optional
default before initialization to run the complete value check inside Wasm.

```ts
import { defaultEvaluator } from "@openbindings/sdk/json-schema-evaluator";

const prepared = schema.prepare(defaultEvaluator);
```

A Node or browser application can supply a worker module exporting `prepare`.
The [example module](packages/typescript/examples/true-only.mjs) returns a local
validator or a structured capability refusal. Use the core Wasm asset for this path.

```ts
import { workerEvaluator } from "@openbindings/sdk";

const evaluator = workerEvaluator(new URL("./true-only.mjs", import.meta.url), { timeoutMs: 1000 });
const prepared = await resources.prepare("urn:example:input", evaluator);
```

Both paths preserve original schema resolution, exact instance values and the four
value outcomes. See the [TypeScript reference](docs/typescript-reference.md#evaluate-values)
for ownership, failure handling and deadlines.

The optional [default evaluator](crates/openbindings-json-schema-evaluator/README.md)
retains an Original semantic plan and, for an admitted subset, a compiled
jsonschema validator. Outcome checks may use the compiled lane; Explain always
uses Original. Every evaluator and preparation limit is enforced on whichever
lane decides a value, so setting one selects no lane. The [execution policy](crates/openbindings-json-schema-evaluator/README.md#execution-paths)
explains value selection, cancellation and storage accounting. Explain reports a
failed `anyOf` or `oneOf` with each alternative's problems, or with the
alternatives a `oneOf` value satisfied. At the shared 100-problem cap, failed
alternatives can retain partial lists and mark the explanation incomplete.

Results are `Satisfies`, `Fails`, `Undefined` and `NoVerdict`. Undefined requires
semantic dependence on a known undefined result. Missing content, unsupported
features, exhausted limits and cancellation alone do not establish it. Original
reasoning tracks validity and evaluated properties/items; unresolved recursive
components can remain conservative. Finite passing tests do not establish
unrestricted recursive completeness.

The evaluator preserves exact numeric comparisons and ECMA-262 11th-edition
Unicode-pattern semantics within its supported subset. Optional format assertion
is disabled. Standard draft-07, 2019-09 and 2020-12 external resources and supported
custom vocabularies retain their own dialect interpretation. Preparation failure
is separate from a per-value result; replacing external resources requires new
preparation. Prepared owners retain the original schema environment.

Explicit limits cover SDK work and reservations, not all dependency allocations,
CPU time or process RSS. Explanations have bounded original-location evidence;
missing detail does not weaken an established failure. See the evaluator guide
for the supported profiles and individual limits. Historical measurements and
qualification scopes are recorded in [performance boundaries](docs/performance-boundaries.md).

## Schema comparison

The optional [comparison companion](crates/openbindings-schema-comparison/README.md)
implements normalized identity, directional compatibility and interface checking
from `OB-2020-12` profile 0.1 at interfaces revision
`2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5`. It preserves optional
slots, exact numbers/strings, opaque keyword values and union multiplicity. Comparison resolves references under OpenBindings §7 with caller-supplied roots,
bases and resources. The comparison code handles `$id` independently of the
document validator and performs neither fetching nor value evaluation. Its identity answer
is profile identity, not general schema equivalence or a verified reuse claim.

The comparison fixture harness passes 72 ordinary and 15 JSON-text identity groups,
plus all 226 ordinary and 32 exact directional groups, with no skipped groups. Directional verdicts distinguish compatible,
incompatible and indeterminate; interface checking retains each in-scope required operation. The SDK
records each accepted match and selected realization or consumption flow, skipped
slots and comparison failures. No accepted match produces a single missing
operation comparison with no role.
Cancellation returns an error; exhausted allowances remain slot failures.
Callers choose summary treatment of failures;
`Verdict::collapse` takes verdicts only. Reusable `ComparisonContext`s index
documents lazily and keep completed indexing after successful work. Non-identical oneOf and retained allOf positions stop directionally. Compatible
proves inclusion; incompatible dominates indeterminate with the profile's local
vacuity exception. Retained applicator references compare
normalized targets, a reference beside `unevaluatedProperties` or `unevaluatedItems`
stays beside them, and a `$dynamicRef` compares the target its dynamic scope selects.
`$defs` retention is local to each schema subtree. Exact
empty schemas do not alone keep definitions. Unsatisfiable merges become empty
schemas at every position. Finite flowing values can prove inclusion through
exact literal checks, with const/enum intersections and the profile boundaries. Reference-rule identity lets pullers
keep same-spelled accounted references as leaves and ask whether remaining drift
lies only behind unaccounted targets. The caller supplies accounting.
Enum intersections deduplicate exact values in first-occurrence order.
Identity covers guarded reference cycles, including renamed definitions. A
changed recursive target leaves its closing reference indeterminate. A definite
failure elsewhere still decides incompatible. Unguarded cycles and merges
through cycles remain unresolved and fail normalization in identical mode.
Missing references, resource exhaustion and cancellation are failures. Defaults are
no work cap (`max_work: None`), 64 MiB conservative reservations for storage held
at once and depth 128. The caller chooses a time bound through cancellation or
`Some(work_units)`. Scratch drops after each slot; shared indexes, normalized
targets and retained reports stay charged. The depth
ceiling cannot be raised. Plain-name anchors and nested resource bases are supported.
Comparison remains independent of OpenBindings conformance.

## HTTP discovery and kind implementations

HTTP discovery acquires an interface document from an origin's well-known route,
or from an explicit document URL, with bounded decoded bytes and an
optional attempt deadline that the caller sets. It retains the final retrieval URI
after redirects. A client can use it with the returned bytes for 0.1 relative
references. OpenBindings 0.2 uses no retrieval base. A 304 is an HTTP status
the caller can use with its cache. Publication serves a conformant document's immutable bytes
and refuses a document that uses native references. Applications own
authentication, additional network policy and credentialed CORS. Browser Fetch
limits what redirect and network facts the SDK can observe. See
[HTTP policy](docs/http-discovery.md).

Invocation and [kind description/source checking](crates/openbindings-kind-description/README.md)
are optional Rust companions. Operation invocation names its selected binding
on the first frame. Operation preflight returns the key and its advisory
challenge. An ambiguous binding choice reports the invocable candidates.
A binding provider can report a typed diagnostic to its local host. The host
can read it from the binding or operation invocation's control after completion.
Kind descriptions retain per-operation support claims and disclose check, pull and invoke execution;
source checks require an explicit call and never acquire context or retry by
themselves. Shared Context admission refuses repeated decoded member names at
every depth, including objects inside arrays. This is SDK policy, since the
context document is silent on duplicates; it follows OBI-01's parser-differential
reason. Exact carriers retain allowed output members, numbers, strings and
absent-versus-null data. Neither a description nor a checked source proves document
conformance, availability or permission to execute. Default carrier handoff bounds
are 32 MiB per request/response and 100,000 listed kinds; they do not bound work
inside a provider. Source checks answer with an entry, a rejection or a context
challenge. Native provider failures are unsuccessful completions.

Kind implementations supply source interpretation, binding behavior and acquisition
policy in separate projects. Applications choose providers; kinds remain exact
opaque strings in OpenBindings. No fixed registry or universal kind-support claim follows
from installing the SDK.

In TypeScript, the separate entry `@openbindings/sdk/invocation` of the unpublished
package is a candidate for binding and operation invocation. First await
`initialize()` from `@openbindings/sdk` once per realm. Invocation shares
the document SDK's Rust/Wasm JSON parser. The entry provides

- `BindingInvoker`, the type that an application implements for its own kinds, with
  `invokeBinding` and `preflightBinding` to call one
- `DefaultOperationInvoker`, which finds the operation, selects the binding and
  calls that provider in the same process
- `RemoteOperationInvoker`, `serveOperationInvoker` and `servePreflight`, which
  carry an operation invocation to another party and serve one, over a connection
  that the application adapts
- `interfaceView`, which prepares a conformant document for these calls.

**It contains no provider for any kind.** Nothing in the package can call an API
described by OpenAPI or a command described by Usage, and no transport is included.
Binding invocation is not carried between processes, only operation invocation.
The languages differ for an interface that uses native references. The Rust request
encoders refuse it. `RemoteOperationInvoker` sends the document's text alone, and the
receiver resolves the references with the resources it has, so its result can differ
from the caller's. Check `references` on the view first.
Kind description and source pulling have no TypeScript API. See the
[TypeScript guide](packages/typescript/README.md#invocation-candidate).

[Source pulling](crates/openbindings-source-pull/README.md) provides exact carriers,
original-document requests, borrowed providers and checked lazy callers.
Requests can carry a `keyPrefix` for the puller to apply; the SDK does not check
that the added keys carry it. A pull can answer with a
source context challenge in place of additions and a report.
On an unassessed entry, `judgedPartsCurrent`
records that every part the puller judged is current. The pull remains incomplete.
Any added or existing entry can carry `notices` about the source, including when the source
marks a bound target deprecated. These facts change no status or proposal.
The SDK checks mechanically knowable report relationships and OpenBindings conformance of a
prospective all-additions snapshot. It does not establish kind-owned fidelity,
offered-schema identity or opaque dependency closure, and it never applies
proposals. Default handoffs are 32 MiB; relationship indexing admits 100,000
entries/uses labels and 64 MiB of conservative reservations for storage held at
once. Relationship work is uncapped (`max_relationship_work: None`) by default;
the caller chooses a time bound through cancellation or `Some(work_units)`.
Per-check uses scratch and completed relationship indexes are released. These do not cover provider work or core prospective
rebuild/validation internals, which retain core limits. Cancellation is checked
around those synchronous core calls. These checks do not qualify an application
or kind implementation for deployment.

## Runtime qualifications

Rust requires 1.88. Fixed 256 KiB stack tests qualify development-toolchain code
generation, not every supported compiler or input. Older compilers may require
larger debug stacks. The [support policy](docs/support.md) records the MSRV test
exclusion and qualified hosts.

Cancellation is cooperative. A timer cannot preempt a blocking Rust poll or
synchronous Wasm call. Isolate expensive work when a hard deadline is needed.
Rust ownership and TypeScript disposal release retained objects; neither promises
an immediate reduction in allocator RSS or Wasm capacity.
