# SDK architecture

The SDK follows the pinned OpenBindings document model and the independently
published interfaces. OpenBindings defines document semantics. Optional
companions define schema evaluation, HTTP discovery, comparison and interfaces.
The document crate depends on none of those companions. Source kind behavior is
outside the OpenBindings specification.

## Documents and original schemas

`Document` owns an immutable exact JSON snapshot, including editor drafts that do
not conform. `DocumentValidation` reports evidence for each document rule; only
established conformance produces a `ConformantDocument`. Its canonical `Operation`,
`Source`, `Binding`, `Dependency` and `Example` entries retain their originating
revision. Exact JSON preserves absent fields, null, numeric tokens and UTF-16 string
meaning. Typed domain entries are acquired from a conformant document.

Authoring uses explicit `set`, `remove` or atomic `edit` operations to produce a new
snapshot. Untouched bytes remain exact; edits do not fabricate missing containers.
Existing entries, proofs and schema owners keep their original revision. There are
no parallel detached authoring-part types or typed setter families.

An operation's `input()` and `output()` expose contextual `Schema` owners when a
schema is present. Named schemas come from `ConformantDocument::schema`.
`EvaluationRequest` selects a contained `Schema` or a supplied resource's retrieval
URI, with explicit immutable `ExternalSchemas`. Its owned `SchemaEnvironment` supplies original locations,
resource/profile inventories and typed reference queries. It does not fetch
missing content, rewrite the document or introduce a global resource registry.
Cached environment construction is scoped to the actual document/resource pair;
changing either cannot alter an existing prepared owner's meaning.

`SchemaEvaluator` prepares an owned `SchemaValidator`; `PreparedSchema` supplies
the caller-facing wrapper. Prepared owners survive their input owners. They may
retain immutable originals or prepared facts needed for evaluation and diagnostics;
there is no requirement that every implementation release original arenas during
preparation. Preparation failure is separate from each value's satisfies, fails,
undefined or no-verdict outcome. `Detail::Explain` requests bounded diagnostics.

`exact-json-value` implements exact storage and numeric operations.
`openbindings-internal-schema` supports fixed normative document checks and original
schema interpretation. These private implementation packages do not create new
public document concepts. Fixed document checks are available without an optional
value evaluator.

## Default evaluation implementation

The default evaluator is built on the SDK's internal crates as shared
implementation. Third-party evaluators use the public `SchemaEvaluator` contract;
`openbindings-schema-evaluator-test-support` qualifies that public contract.

The optional `openbindings-json-schema-evaluator` retains an Original semantic
plan over original locations and may additionally compile a projected subset
through unmodified jsonschema. Outcome checks use compiled evaluation when both
schema and value admission permit it. Explain uses the same verdict selection
and collects Original diagnostics after failure; diagnostic exhaustion preserves
the established verdict. Evaluator and preparation limits are enforced on whichever path decides a value and
select neither. Both paths preserve exact
primitive semantics and original reference meaning. See the
[evaluator execution policy](../crates/openbindings-json-schema-evaluator/README.md#execution-paths)
for selection and cancellation boundaries.

Original queries and pattern programs are immutable; mutable proof/search state
belongs to each value call. Compiled validators retain their backend state too.
Preparation controls are not retained in completed owners. SDK work/storage
budgets and dependency construction limits are distinct from total process
memory. The [dependency maintenance contract](../DEPENDENCY-MAINTENANCE.md)
records the implementation map and upgrade checks.

## Current interfaces

`openbindings-context` owns opaque context objects and the closed `{message, schema}`
challenge carrier. It performs no acquisition, schema evaluation, trust decision
or retry, and adds no OBI document fields.

`openbindings-kind-description` separates listing and description from explicit
source checking. Support claims are per operation; check descriptions disclose
whether the implementation executes operations. Checked callers preserve exact
carriers and distinguish rejection, context challenge and operational failure.
Describing a kind never triggers a source check.

`openbindings-source-pull` owns exact additions/reports, original-document requests,
borrowed `SourcePuller` implementations and checked calls. A provider projects the selected source
according to its kind. The checked entry point checks mechanical relationships and prospective
document conformance. The caller chooses and applies changes; proposals remain
unapplied. Generic checks cannot certify a provider's fidelity or opaque data's
complete dependencies.

`openbindings-schema-comparison` implements the adopted profile's normalized
identity, directional input/output comparison and interface-level checking with
explicit required/provided roles. Each side retains its original reference
context. Incompatible dominates indeterminate when verdicts collapse; comparison
failures stay separate from verdicts and remain available per operation. Identity
is a structural claim rather than general schema equivalence. Existing-binding drift uses the kind's would-write comparison under the
pinned source-puller rules: a difference only in annotations the identity profile
strips never makes an entry stale. Those annotations remain the author's.

`openbindings-invocation` provides `BindingInvoker`, `OperationInvoker` and
`DefaultOperationInvoker`. Checked invocation retains the original document and selected
keys. Operation invocation adds operation identification and binding
selection. Applications can evaluate each value independently.
Caller polling drives bounded streaming I/O;
providers own realization effects. Preflight is separate and advisory. Context
acquisition, permission and retries remain application decisions.

Async companions share scoped cancellation delivery through
`openbindings-internal-cancellation`. Finite calls and streaming invocation retain
their distinct lifecycles. There is no required runtime, blanket Send/Sync provider
bound, universal supported-kind verdict or detached binding carrier. Obsolete
inspection/synthesis interfaces are not preserved as compatibility layers.

## Hosts and HTTP discovery

`openbindings-http-discovery` separates portable origin/response policy,
caller-provided transport and immutable publication from its optional native HTTP
client. The TypeScript companion uses Fetch callbacks. Acquisition does not inject
a new base into schema interpretation.

`openbindings-wasm` is the private bridge for the TypeScript facade. Rust owns
semantic work and exact values; TypeScript supplies language-appropriate tagged
outcomes, checked conveniences and disposable owners. Its implementation modules
follow JSON, documents, schemas, diagnostics, ownership, runtime and optional HTTP
discovery. There is no second JavaScript schema engine or compatibility barrel.

Initialization is explicit and asynchronous; CPU calls are synchronous. Workers
provide interruption for bulk work. workerd initialization occurs in an active
request and can then be reused. The Rust interface companions are not exposed
through the bridge. TypeScript provides invocation in the separate entry
`./invocation`. Kind description and source pulling remain Rust APIs. Invocation
shares the Rust JSON parser and initialized Wasm instance with the root
entry. Rules that both languages apply there, such as selection, error codes,
limits and what closing input does, are Rust functions. `tools/emit-routing.rs`
evaluates them into `routing.ts`. Queues, promises and cancellation signals
are TypeScript. A test compares the invocation wrapper with the root JSON API
for exact text and error locations. Serving calls to a peer and delegating them, over frames, exist only
in TypeScript, because Rust has no carrier for frames yet. When it has one, the
rules that both languages then need move to Rust too. External source/archive consumers and actual host
probes qualify their stated scope; fixture bridges are not new public SDK APIs.

kind implementations, protocol clients and applications remain independent.
They supply source interpretation, kind soundness and effects. SDK qualification
does not establish their conformance or deployment readiness.
