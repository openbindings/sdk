# TypeScript reference

The reference behind the [TypeScript guide](../packages/typescript/README.md).
That page initializes the SDK, validates a document and checks values; this page
says what each result means and how to go further.

## Documents and results

`Document.parse` retains an inspectable, immutable document. Both
`document.validate()` and `validateDocument(bytes)` return `DocumentValidationResult`.
A `DocumentValidation` carries the report and, on its `conformant` branch, a
caller-owned `ConformantDocument`. Dispose that owner after use. The `report`
branch has no proof. A `version-refused` result carries a `VersionRefusal`. Only a version no published text governs yields the corpus outcome `not-assessed`. A refusal of another published line means a line this build does not implement.

`Conformance` names the report conclusion and `VersionDecision` the result of
`checkVersion`. `ExactJson` and `ExactMember` distinguish exact source-backed
values from ordinary JavaScript values. `Document.create()` is the named factory
for a new draft behind a private handle constructor. `asDocument()` acquires an
independent owner and `intoDocument()` transfers ownership. `InputFailure` is
returned as data so callers can narrow a parse result by its status. Its
`error.kind` is `invalid-utf8`, `byte-order-mark`, `syntax`, or `limit`.
`unknown` is the fallback for a future parser category.

`validateDocument`, `Document.parse`, `parseJson`, `evaluateJson` and
`explainJson` take JSON text or UTF-8 bytes as a `Uint8Array`, including one made
in another realm such as a worker or a vm context. Text holding a literal unpaired
UTF-16 unit throws a standard `TypeError` with `.code` `unpaired-surrogate`
instead of returning a result, as does a key, name or URL holding one; write such
a unit as a JSON `\u` escape or pass exact bytes. `operations()` returns detached, runtime-frozen `Operation`
records in lexical key order. Fields such as `key`, `aliases` and `tags` are direct reads;
optional fields preserve absence as `undefined`. `operation(key)` selects an exact
operation key; `operationIdentifiedBy(name)` also accepts aliases. Both return `undefined`
when absent. `proof.inputSchema(operation.key)` and `proof.outputSchema(operation.key)`
acquire contextual `Schema` owners when declared. Pass an evaluator to `prepare(evaluator)` to obtain an owned validator or a structured preparation refusal. Handle each result before
validating a value. Every result narrows on `status`. A value result's is
`satisfies`, `fails`, `undefined` (the specification gives the value no defined
validity), `no-verdict` (the SDK could not answer) or `input-error` when ordinary
JavaScript data cannot be admitted.
`evaluate` reads a string as a JSON string value; check JSON text or bytes, such as
a request body, with `evaluateJson` or `explainJson` (with problems), which admit them as `parseJson` does.
Admission uses the default limits and precedes cancellation observation; malformed
JSON remains an `input-error` even when the signal is already aborted.

## Initialization

The `./http-discovery` entry sets the package-wide Node range
`^22.23.0 || ^24.17.0 || >=26.2.0`. Its client needs undici to reject
truncated chunked responses. Outside HTTP discovery, only the shared Wasm
initializer calls `fetch`, for URL, string and Request inputs and the default
browser asset. [nodejs/undici#5273](https://github.com/nodejs/undici/pull/5273)

Call and await `initialize()` before using the SDK. In Node ESM it reads the
installed package's Wasm asset independently of the working directory. Browser
modules load the asset relative to the package module. Hosts with compiled Wasm
imports pass a `WebAssembly.Module` to `initialize(module)`. Choose
`@openbindings/sdk/core.wasm` for documents, invocation and custom evaluation, or
`@openbindings/sdk/openbindings.wasm` for the default evaluator. Each SDK instance uses one asset.

Preserve the generated JavaScript module layout under `dist/wasm`, including
nested `snippets` modules. The build's `dist/wasm/build-info.json` records every
runtime artifact by relative path and SHA-256.

Hosts that restrict entropy to active requests must initialize inside an allowed
request context. [The workerd example](../packages/typescript/examples/workerd-service.mjs) shows this.
Initialization is shared across concurrent calls. Loading and entropy failures
reject with `SdkError`, as does a WebAssembly module that is not this package's,
which is refused before it is instantiated; retry after correcting the host
condition. `initialize(input)` awaits a promised input only while no module is
established: on the first start and on retries after it fails. A rejection
there, including a `WebAssembly.RuntimeError`, is a retryable
`wasm-initialization` failure with its cause retained. A call that joins a
pending initialization, or comes after a successful start, including trap
recovery, ignores its input without awaiting it. The SDK then never observes
that promise, so handle its rejection yourself.

A `WebAssembly.RuntimeError` from SDK Wasm execution, including an allocation trap, becomes `SdkError`
with code `wasm-trap` and fixed text: `The OpenBindings WebAssembly instance
trapped and can no longer be used.` Return from the failed operation. On the
next request, call and await `initialize()` again. It starts a fresh instance
from the last successfully initialized compiled module. Concurrent callers
share that attempt. If the first start itself traps, a call without input reuses
its compiled module and a call with input can correct the bootstrap source.
Operations during recovery still throw `wasm-trap`.
After recovery, old owners throw `SdkError` with code `disposed-handle` and can
be disposed safely. Reparse documents and prepare schemas from retained input.
Detached reports, entry records and copied bytes remain usable.

For Cloudflare Workers, follow the
[Workers guide](workers.md)
for admission, `preparationLimits`, evaluation work, disposal and recovery from
Wasm traps. The defaults can exceed the isolate's memory ceiling; local workerd
does not enforce the platform's memory or CPU limits.

## Exact values and editing

Use JSON text or UTF-8 bytes for exact numbers such as `9007199254740993`.
`parseJson` retains tokens; `ExactJson.from` checks ordinary JavaScript input and
cannot restore precision already lost to a JavaScript number. An `ExactJson`'s
`text` getter returns its exact JSON text (a property, where Rust has `text()`),
and `schema.json()` returns a schema's exact value as an `ExactJson` owner to
dispose. Nonfinite numbers,
undefined opaque values, bigint, cycles, sparse arrays and accessors are refused.
Those failures throw standard `TypeError` with a stable `.code` such as
`non-finite-number`, `unsupported-value`, `cyclic-value` or `accessor-property`.
Ordinary admission limits throw `RangeError` with `byte-limit`, `node-limit` or
`depth-limit`, retaining fixed messages. `evaluate` and `explain` return the same
cause codes as `parseJson` and `evaluateJson`, including limits reached by nested
exact owners. `input-limit` is reserved for an admission limit whose cause the
bridge does not identify. Caller-thrown exceptions pass through unchanged. `ExactJson.metadata.kind` has the exported
`JsonKind` union: `"null" | "boolean" | "number" | "string" | "array" | "object"`.
TypeScript ordinary conversion permits 10,000 nested containers and refuses
10,001; Rust's ordinary Serde conversion permits 128 and refuses 129. These
language-specific conversion depths are unchanged; exact parsing uses `JsonLimits`.

Edit a `Document` through `set(pointer, value)`, `remove(pointer)` or an atomic
`edit([{ op: "set", pointer, value }, { op: "remove", pointer }])` batch. Paths use
RFC 6901 and address the revision before the batch. `set` at an existing path
replaces the whole member; it does not merge fields or refuse an occupied key.
Before adding an operation, check its proposed key and each proposed
alias against existing keys and aliases with `proof.operationIdentifiedBy(name)`,
then edit that same document revision. Each edit returns a new `Document`; the original stays unchanged. Dispose each acquired owner independently. A path may hold an unpaired
UTF-16 unit, so a finding's pointer addresses the member it reports. A batch crosses the bridge
once, including nested exact values, splices once and reads the result once. `parseJson` values
keep exact decimal spellings. Untouched bytes, formatting and member order remain
exact; sibling insertions coalesce with compact punctuation. `EditError.code`
identifies a refusal and the document remains unchanged. The admission limits
the document was parsed with apply. Renaming operations leaves reference updates
to the caller.

Use `Document.create()` and exact path edits for construction. Set a whole namespace
when it is absent; edits do not fabricate intermediate containers. A single batch
can construct related namespaces while retaining unrelated bytes:

```typescript
using changed = document.edit([
  { op: "set", pointer: "/operations", value: { run: { input: true } } },
  { op: "set", pointer: "/dependencies", value: { dep: { operation: "run" } } },
  { op: "set", pointer: "/sources", value: { local: { kind: "custom" } } },
  {
    op: "set", pointer: "/bindings",
    value: { local: { operation: "run", source: "local" } },
  },
  { op: "set", pointer: "/name", value: "Example" },
]);
```

All pointers address the original revision. JSON input can contain borrowed exact
owners; callers retain and dispose them. `EditError.inputPointer` identifies a
refused ordinary input inside the edit batch, without inventing source coordinates.
The [inspection/editing example](../packages/typescript/examples/inspect-edit.ts) demonstrates exact edits
and typed reads after conformance. `Operation`, `Source`, `Binding`, `Dependency`
and `Example` are detached readonly record types. Follow relationships through the
live proof, for example `proof.source(binding.sourceKey)` and
`proof.operation(dependency.operationKey)`. `proof.operationBindings(operation.key)`
and `proof.examples(operation.key)` return records too. Use the pure
`acceptsKind(dependency, kind)` helper to check a dependency's any-of constraint on kind. Exact payloads remain owners:
`operationValue`, `bindingValue`, `sourceValue`, `dependencyValue`, `exampleValue`,
`sourceData`, `bindingData`, `exampleInput` and `exampleOutput` are proof queries
addressed by key (and an operation-local example key where needed).

`ConformantDocument` is a separate class with infallible reads and no setters.
`asDocument()` creates an independent immutable document owner. `intoDocument()` consumes the
proof: every alias of that proof becomes disposed and later reads fail lifecycle
checks. Independently retained proofs and schemas keep their certified revision. Detached
entry records remain readable; further queries need a live proof.
`toBytes()` copies the current exact bytes. Dispose every acquired owner.

## Limits and diagnostics

Bytes past the byte limit, and text with more UTF-16 units than the limit
allows bytes, cross into Wasm only as the prefix that establishes the refusal
and its byte coordinates. Other text over the limit crosses whole before its
UTF-8 is counted: at most three times the limit. Inputs within the limit cross
unchanged.

`validateDocument`, `Document.parse` and `parseJson` admit 32 MiB of UTF-8,
1,000,000 nodes and 10,000 container levels by default. Pass
`{ limits: { maxBytes, maxNodes, maxDepth } }` to admit larger or smaller input,
as Rust's `JsonLimits` does; unspecified entries keep those defaults.
`Json.parse` of `./invocation` uses the same parser with a depth limit of
10,000 levels and no byte or node limit. Bound untrusted text before parsing.
Past the depth cap, `validateDocument` is undetermined with `depth-limit`;
raise `maxDepth` to validate deeper documents. Validation memory
grows with the document, so raise them only where the process has the memory.
Malformed limits or options throw `SdkError` with code `invalid-json-limits`.
Other validated core options and budgets likewise use their own `invalid-*-options`
or `invalid-*-limits` category for malformed objects, including inherited options.
Use plain objects or objects with a null prototype. Registration limit refusals
use fixed TypeScript-facing text and retain code `resource`.
A document keeps the limits it was parsed with (`limits`): its edits
apply them to the edited document, as Rust's do, whatever route writes
the value. `discover` raises only the byte limit, to `maxDocumentBytes`; a body
past the default node or depth cap comes back undetermined with `node-limit` or
`depth-limit`; `validateDocument` with a larger `maxNodes` or `maxDepth`,
respectively, admits it. `Document.create()`, `ExactJson.from`,
`evaluateJson` and a prepared schema's `evaluate` and `explain` of an ordinary
value use the defaults. To evaluate a value beyond those defaults, admit it with
`parseJson` and explicit limits, then pass the resulting `ExactJson` to `evaluate`.

## Evaluate values

Import the default evaluator before `initialize()` for synchronous Rust/Wasm checks.

```ts
import { initialize } from "@openbindings/sdk";
import { defaultEvaluator } from "@openbindings/sdk/json-schema-evaluator";

await initialize();
const result = schema.prepare(defaultEvaluator);
if (result.status === "ready") {
  using validator = result.schema;
  console.log(validator.explainJson("7"));
}
```

For an application evaluator, export `prepare` from an ES module. This example
implements the Boolean `true` schema. Preparation declines other schemas.

```ts
import type { SchemaEvaluator } from "@openbindings/sdk";

export const prepare: SchemaEvaluator["prepare"] = async (root) => {
  if ((await root.value()) === "true")
    return { evaluate: () => ({ status: "satisfies" }) };
  return { kind: "unsupported-capability", details: { capability: "true-only" }, origin: root.origin };
};
```

Compile the module as `true-only.js`. In the application, choose it at preparation.

```ts
import { workerEvaluator } from "@openbindings/sdk";

const evaluator = workerEvaluator(new URL("./true-only.js", import.meta.url), { timeoutMs: 1000 });
const setup = await resources.prepare("urn:example:input", evaluator);
if (setup.status === "ready") {
  using validator = setup.schema;
  console.log(await validator.evaluateJson("9007199254740993"));
}
```

Each successful preparation owns one dedicated browser Worker or Node worker thread.
A host that cannot start one, such as Cloudflare Workers, gets the preparation refusal
`implementation`; there, choose `defaultEvaluator`.
The application supplies the executable module URL. Schema references only consult
immutable registered resources and packaged schemas. The worker's `root` exposes original
text, dialect, base, origin, and asynchronous `subschema`, `resolve` and `dynamicAnchor`
queries backed by the Rust environment. Use the returned static target and dynamic-anchor
name to apply dynamic scope. Apply OpenBindings §5.5 wherever evaluation reaches, including
optional `format` as annotation and ECMA-262 patterns with Unicode semantics. A resource
whose root omits `$schema` uses JSON Schema 2020-12.

`evaluate(value, detail)` on the application's validator receives exact JSON token text.
The SDK checks admission, cancellation and duplicate members first. Return one of the four
`ValueOutcome` variants. For `"outcome"`, a failure carries an empty problem list and
`problemsComplete: false`. For `"explain"`, report established problems in original coordinates.
Incomplete diagnostics preserve an established failure.

A thrown exception or malformed reply yields an `implementation` preparation failure or an
`evaluator-failure` no-verdict. `timeoutMs` bounds each worker call, including startup and
time waiting behind an earlier call. A deadline returns `limit-exceeded` with resource or
code `evaluator-timeout`. An in-flight abort returns `cancelled`. Both terminate that worker.
Prepare again for a fresh validator. Dispose the prepared owner to release the worker and
its schema environment. The synchronous default path runs within Wasm and accepts its own work budgets.

Named schemas live in the document's top-level `schemas` map. A document-local
reference starts at that document root:

```json
{
  "openbindings": "0.2.0",
  "schemas": {
    "Item": {
      "type": "object",
      "required": ["sku"],
      "properties": { "sku": { "type": "string" } }
    }
  },
  "operations": {
    "lookup": { "input": { "$ref": "#/schemas/Item" } }
  }
}
```

To explain JSON text, admit it with `parseJson`, pass its exact value to
`explain`, and dispose the value after the synchronous call. Passing the text
directly to `explain` evaluates a string value:

```typescript
import { parseJson, type PreparedSchema } from "@openbindings/sdk";

function explainText(prepared: PreparedSchema, text: string) {
  const parsed = parseJson(text, {
    limits: { maxBytes: 4 * 1024 * 1024, maxNodes: 250_000, maxDepth: 10_000 },
  });
  if (parsed.status !== "parsed") return parsed;
  try {
    return prepared.explain(parsed.value);
  } finally {
    parsed.value.dispose();
  }
}
```

External schemas are explicit and immutable. Pass `ExternalSchemas` to
`schema.prepare(evaluator, { resources })`; no reference causes a fetch. A prepared schema
retains the meaning of that resource snapshot, so replacing resources requires a
new preparation. Retain the prepared owner for repeated evaluation. It survives
disposal of the handles used to create it and may retain immutable original sources.

Preparation failure is distinct from every value outcome. A ready schema may
return `satisfies`, `fails`, `undefined` or `no-verdict`. Missing content and
unsupported capabilities do not establish undefinedness; a result can still be
proved through independent assertions. A known undefined predicate participates
in applicator and annotation dependence. Required format assertion and supported
custom vocabularies use the original schema's dialect. An unavailable required
meta-schema can prevent schema admission and fail preparation before any value
is evaluated. See the
[evaluator guide](../crates/openbindings-json-schema-evaluator/README.md)
for supported semantics and remaining limitations.

The optional entry exports `EvaluatorLimits` and `evaluatorLimits()`.
Pass partial overrides to `schema.prepare(defaultEvaluator, { limits })`.

| Setting | Default | Scope |
| --- | --- | --- |
| `evaluationSdkWorkUnits` | `null` | Cooperative SDK evaluation work units; no caller-selected cap by default |
| `schemaResources` | `null` | Additional reached-resource count bound |
| `patternBytes` | 1 MiB | One pattern and its expanded form |
| `patternDepth` | 32 | Pattern group nesting |
| `totalPatternBytes` | 4 MiB | Unique normalized pattern forms across both pattern keywords |
| `totalPatternMemory` | 64 MiB | Immutable pattern-program representation |
| `evaluationSdkReservationBytes` | 48 MiB | Original cumulative SDK storage reservations; compiled peak scratch admission |

Evaluation and explanation may establish a verdict through the compiled
jsonschema lane, at any limits. Explanation uses Original diagnostics after
failure and preserves that verdict if diagnostics exhaust their allowance.
Every evaluator limit is enforced on whichever lane decides a value, so changing
one selects no lane. Compiled checks observe cancellation before and after the
synchronous backend call.
See the [execution policy](../crates/openbindings-json-schema-evaluator/README.md#execution-paths).

Each Original value evaluation starts a fresh evaluation allowance. Verdict and diagnostic
passes share what remains; diagnostic exhaustion preserves an established failure
with incomplete problems. Required custom-meta evaluation debits its own evaluation
allowance and the shared preparation allowance, so either exhaustion can return a
preparation failure. Reservation bytes are SDK estimates, not exact allocator
requests, live heap or immutable pattern-program size.

The original schema environment also has preparation footprint, work and
allocation bounds, exposed by `PrepareOptions.preparationLimits` with Rust's
`PreparationLimits` defaults.
Preparation work is uncapped by default and memory keeps a 512 MiB conservative
allowance for storage held at once, releasing completed scratch. It is not a
Wasm memory ceiling. A time bound is the application's choice; a parent can
terminate a browser Worker or Node worker thread running this synchronous
facade. A timer in the same Cloudflare isolate cannot interrupt it.
`preparationLimits()` returns a fresh frozen default snapshot:
`maxSchemaNodes: 100_000`, `maxSchemaDepth: 256`, `maxIdentityBytes: 8_388_608`,
`maxSdkWorkUnits: null`, `maxSdkReservationBytes: 536_870_912`.
`maxSchemaDepth` counts schemas, not JSON containers, below the schema position or
supplied resource root that holds them; a deeper reached schema refuses with the
limit resource `schema-depth-limit`.
Pass partial overrides to `Schema.prepare` or `ExternalSchemas.prepare` under
`preparationLimits`. All numeric values must be nonnegative 32-bit integers; only
work accepts `null`. Registration takes the same budgets through
`new ExternalSchemas(entries, { limits, signal })` or
`resources.with(uri, value, { limits, signal })`. Each call chooses its own
policy. Registration counts each distinct retained source once, follows index
capacity and releases traversal and normalization scratch. Its allowance includes
the supplied JSON arena; preparation can reuse that already registered arena.
The [Workers guide](workers.md) measures the entire recipe with these
registration options. Preparation returns a refusal; registration throws `SdkError` with code
`resource`. Supplied owners remain usable after either refusal. See the dated Rust [host-specific 250 ms suggestion](performance-boundaries.md#limits-principle-november-2026).
Original evaluation work covers traversal, predicate work and nontrivial logical reasoning;
simple Boolean identities add no proof-work unit. Growing loops retain cooperative
checks, and fast results do not reset shared preparation budgets.
Its fixed-width accounting agrees with native evaluation for caps both targets
can express. With `evaluationSdkWorkUnits: null`, counter overflow cannot report
a work limit. Numeric limit options retain their existing 32-bit range.
`patternSearchWorkUnits` defaults to 250,000,000 SDK work units per uncancellable
pattern search. A larger charge returns `no-verdict` with
`pattern-search-work-limit`. Finite anchored searches charge only the positions
they can inspect. Unanchored searches may establish a match in a bounded prefix;
an inconclusive prefix returns the same limit code. Assertions still see the
complete input. Raise the ceiling or set it to `null` to remove it. Every lane
enforces it, and changing it selects no lane.
The cumulative `evaluationSdkWorkUnits` cap remains `null` by default.
Budgets are not deadlines or process-memory measurements. Original uses
original schema locations and explicit evaluation frames, with a fixed supported
maximum of 64 distinct symbolic effects per proof. The retired `stackBytes` and
`compileJsonDepth` options are rejected. Host-specific stack and performance
qualification remains part of the alignment work. Exact `multipleOf`
retains an arithmetic capability bound. Exact equality preserves unpaired UTF-16
units, while unsupported Unicode-text operations return a typed inability.

`evaluate` requests the outcome. An established failure has no problems and
`problemsComplete: false`. `explain` collects established failing assertions
at original locations, with additional allocation and work, up to 100 problems,
counting those nested in alternatives.
Once the cap is full, further child traversal stops and diagnostics are incomplete.
`problemsComplete` is true only when all reportable failures were collected;
missing witnesses, cancellation or exhausted diagnostic limits leave it false
without changing the failure verdict. `allOf` collects problems from its failing
branches. Failed `anyOf`, `oneOf` and `not` report the applicator itself, without
listing branch assertions as independent problems. A failed `anyOf`, or a `oneOf`
that no alternative satisfied, has `details` of kind `"alternatives"`: `problems`
holds one list per retained alternative in the schema's order, each with that alternative's
problems, nested the same way, so you can follow the closest alternative to its
deepest failing location. A `oneOf` that several alternatives satisfied has kind
`"matched"` with their zero-based `alternatives` indexes. Nested lists fill
breadth first and stop 30 deep. At each depth, unions that fit get slots
before wider unions. Branches with evidence share slots one per unfinished
list per round, in schema order. Empty lists preserve indexes and use only
storage. Cut lists keep the deepest collected problems, breaking ties in
collection order. Shortened and omitted lists leave `problemsComplete` false.
`details` contains schema
facts: missing required member names, expected types, numeric and size bounds,
and complete enum choices. Bounds and choices are exact original JSON token
strings; do not convert them to `Number`. Tied missing-member problems retain
required-array order. Keywords without a matching variant, such as `const`,
`pattern`, `multipleOf` and `additionalProperties`, have no details; pattern text
stays out. Facts that cannot fit the diagnostic storage allowance or be
represented exactly are omitted and leave `problemsComplete` false. Enum lists
are never partial. Messages stay fixed SDK text. Rejected instance values are
never copied into facts or messages. Rust diagnostic `Display` and `Debug` remain value-free. SDK error messages contain
fixed categories and constants; read fields and accessors explicitly for values.
A native cause or host exception can contain private data, so apply your
disclosure policy before printing one.

Serializing whole problems into a public response sends schema facts. An app
with a private schema should forward only `instance` and `code`.

A problem's `instance` is relative to the exact value passed;
`schema.retrievalUri` and `schema.pointer` identify the original schema source.
`value.locate(problem.instance)`, `ConformantDocument.locate(problem.schema)` and
`ExternalSchemas.locate(problem.schema)` compute source coordinates on demand, returning `undefined` when no node or
matching source is available.
Keep the corresponding source owner when coordinate lookup is needed.
Messages are advisory; use result tags, codes and rule evidence for control flow.
Result records may gain properties: read the properties needed by the application.

A document finding's `status` describes its evidence, not an error severity.
`"met"` records positive evidence for that check; it is not a validation
failure or necessarily the final aggregate status of its rule. `"violated"` records a violation and
`"inconclusive"` records a check that could not be settled; `"not-applicable"`
means an earlier prerequisite prevents the rule from applying. Use the report's
`conclusion` and `rules` for conformance, rather than treating every
entry in `findings` as an error.

Document findings use exact JSON Pointers and UTF-8 byte coordinates in the assessed revision.
A pointer keeps a member name's unpaired UTF-16 unit, as a JavaScript string can,
and is null for parser syntax errors and admission limits. Transport a pointer
exactly with `JSON.stringify(pointer)` and recover it with `JSON.parse(text)`.
Rust exports the same JSON string-token form with `Pointer::to_exact_json()`;
ordinary Rust Serde instead replaces unpaired units with U+FFFD and can select
a different draft member. Render
pointers as text and convert byte offsets before selecting text in a JavaScript
editor. OBI-02 findings carry `keyword`, `schema: SchemaOrigin` and optional
`details: ValueProblemDetails` from the derived schema. Its `retrievalUri` is
`https://openbindings.com/schema/openbindings-0.2.0.json`; the pointer identifies
the failing keyword. Required details name one missing member per finding in
schema-array order, and type details list all expected types. Disallowed members
use the finding pointer and `additionalProperties`, with no rejected name or value
in details. Failed `anyOf` and `oneOf` stay at their applicator without branch
facts; findings never carry `"alternatives"` or `"matched"`. Selected entries use the schema for their required role. `pattern` and `uniqueItems`
also have no detail variant. Numeric/size bounds and complete enum choices use
exact schema JSON token strings. Document validation does not evaluate example or caller values.

Admission limits emit `byte-limit`, `depth-limit` or `node-limit` for every rule,
with the parser offset and null pointer. Messages contain plain limit explanations,
without API advice. To admit more, call `validateDocument` with a larger
`limits.maxBytes`, `limits.maxDepth` or `limits.maxNodes`, respectively.

By default findings are capped at 4,096 and 8 MiB of generated source-pointer text.
`document.validate({ limits: { maxFindings, maxPointerBytes } })` overrides retention;
`validationLimits()` returns a frozen copy of the defaults. The signature is
`document.validate(options?: ValidationOptions)`, where `ValidationOptions` has
an optional `limits: Partial<ValidationLimits>`. Calls without options or without
`limits` use the cached default assessment. Unknown option names are rejected.
Zero allowances still assess every rule and preserve the conclusion. Custom
reports leave default validation unchanged.

Reference inspection requires a completion choice:

```ts
const report = document.references({ limits: { maxReportBytes: 16 * 1024 * 1024 } });
if (report.complete) {
  for (const reference of report.references) console.log(reference.keyword);
} else {
  // A diagnostic prefix cannot serve as the inventory for a rename.
  console.log(report.retained.length, report.limitation.code);
}
```

Only the complete branch has `references`; the incomplete branch has `retained`
and a required `limitation`. `referenceLimits()` returns the default 8 MiB text
allowance. This is separate from JSON admission and inventory protection.

The pinned 0.2 schema's
largest serialized `[keyword, schema, details]` tuple is 201 bytes in TypeScript
JSON (202 in Rust JSON). An exhaustive schema test guards this fixed property;
there is no runtime fact-size cap. `findingsTruncated` records count and
source-pointer omissions, leaving rule evidence available. The [editor example](../packages/typescript/examples/editor.html)
shows source correction, Worker scheduling and coordinate conversion.

Parsing, inspection, preparation and value validation run synchronously. An
`AbortSignal` cannot preempt same-thread Wasm. The
[browser Worker owner](../packages/typescript/examples/worker-owner.mjs) and its
[browser worker](../packages/typescript/examples/worker.mjs) demonstrate termination and recovery with
the browser Worker API.
For Node `node:worker_threads`, run the [Node parent](../packages/typescript/examples/worker-parent-node.mjs)
and [Node worker](../packages/typescript/examples/worker-node.mjs) pair:

```sh
node node_modules/@openbindings/sdk/examples/worker-parent-node.mjs
```

Each worker initializes its own SDK module instance with `await initialize()`.
The Node worker checks a value and posts plain data back. SDK owners stay in
the worker and are disposed there.

The [service lifecycle example](../packages/typescript/examples/service-lifecycle.mjs) selects the active
schema after request body I/O, including replacements installed while reading.
Kind-description and source-pull providers are Rust companion APIs; invocation
is a TypeScript candidate (see [Invocation candidate](#invocation-candidate)).
The [Source Puller companion](../crates/openbindings-source-pull/README.md)
reads `judgedPartsCurrent` on unassessed entries and `notices` on added or existing entries.

## Retained size and error coordinates

`Document.retainedBytes()` estimates the current shared snapshot heap bytes for
source, parsed nodes and built indexes/caches. Charge clones and proofs once;
`proof.asDocument()` acquires the shared snapshot. Later lookups can grow caches,
so call again afterwards. The estimate excludes allocator overhead, separately
owned resources and validators, process-wide packaged schemas, and Wasm memory
growth. It reads existing sizes without adding parse or validation work.

Parse failures carry `error.line` and `error.byteColumn`, one-based coordinates
in original UTF-8 bytes. A byte column is not a JavaScript UTF-16 column. Only a
refusal of input that has no source text (an edit batch) reports line 1, column 1.

The HTTP discovery entry exports `ResponseMetadata`, `Publication`, `endpoint`
and the Rust constants `WELL_KNOWN_PATH`, `MEDIA_TYPE`, `ACCEPT`,
`COMPANION_VERSION`, `APPLIED_COMPANION_REVISION`, `DEFAULT_MAX_DOCUMENT_BYTES`
and `MAX_REDIRECTS`. `DiscoveryOptions` configures a call to `discover()`.
The TypeScript entry has no client object. The `cancelled` result carries its status.

External-schema registration errors have code `resource`. Their `details.kind`
is `invalid-identity`, `repeated-identity`, `duplicate-members`, `limit` or
`cancelled`. A limit also gives its name in `details.resource`.

## Invocation candidate

`@openbindings/sdk/invocation` is a candidate entry of this unpublished
package; nothing here describes a released API. Its values are `Invocation`,
`InvocationInput`, `InvocationOutput`, `InvocationControl`, `ProviderIo`,
`invocationLimits`, `COMPLETE`, `errorOutcome`, `Json`, `Context`,
`ContextChallenge`, `InvocationError`, `SettledError`, `isBoundaryFailure`,
`interfaceView`, `DefaultOperationInvoker`, `invokeBinding`,
`preflightBinding`, `RemoteOperationInvoker`, `serveOperationInvoker` and
`servePreflight`. The [TypeScript guide](../packages/typescript/README.md#invocation-candidate)
walks through real use with a tested example, which is
[invocation-example.mts](../packages/typescript/test/invocation-example.mts).

Before using invocation, await `initialize()` from `@openbindings/sdk`
once in each realm, including on a peer that only handles frames. The
document and invocation entries share the initialized Wasm instance.
See [Initialization](#initialization) for asset selection and recovery.

### Proof and view

`interfaceView(proof)` takes a live `ConformantDocument` and returns a frozen
`ProvenInterfaceView` built eagerly from the proof's own entries. It holds no
proof or owner and needs no disposal; the caller keeps and disposes the proof,
at any time after the call. It throws `TypeError` code `document-conformance`
for anything but a proof-shaped value, passes SDK errors through (a released
proof throws `disposed-handle`), throws code `proof-invariant` when the proof
breaks an adapter assumption and `RangeError` code `depth-limit` when binding
or source data nests deeper than 10,000 containers. Every owner it acquires is
released before it returns or throws.

`text` is the original text, decoded from the proof's bytes. Binding records
carry `data` and `sourceData` as exact `Json`, `undefined` when absent and
distinct from JSON `null`. `operationBindings(operation)` lists candidates in
the core's UTF-8 byte order, as Rust selection sees them; that order carries no
preference.

`references` reports what the proof needed besides `text`:

- `retainsNativeChains`: the proof's own answer, true when it retains native
  reference chains. An explicit assessment always does; ordinary validation may
  too, for example after local references. It does not mean supplied
  resources were used.
- `used`: `usesNativeReferences`, some entry was reached through a native
  reference, local or external.
- `resources`: each supplied URI a native reference chain reached, once, in
  no meaningful order.
- `selfContained`: true only when every entry was found within `text` and
  every chain could be traced. It says nothing of JSON Schema references.

A proof establishes that the text conforms, nothing more. Invocation adds no
conformance check of its own, validates no input or output value against
operation schemas, never evaluates a challenge's schema and leaves binding data
to the binding invoker. A delegate sends `text` alone, never resources; the
serving host proves it again in `ServeOptions.admit`, so when `selfContained`
is false only a host holding the same representations at every listed URI
reaches the same entries, and the delegate cannot detect a host that holds
others. Whether to delegate is the caller's policy: the view grants no
authority.

### Attempts and terminals

`invoke` returns `{ status: "admitted", value }` or
`{ status: "refused", failure }`; a refusal is local, value-free and starts
nothing. An admitted attempt is lazy: its provider, and a delegate's single
`connect`, start on the first `output.next()`. It ends in exactly one
terminal, read from `output` after every committed output and from
`control.outcome()`:

| Terminal                         | Meaning                                                                                                   |
| -------------------------------- | --------------------------------------------------------------------------------------------------------- |
| `complete`                       | The provider completed. Every committed output precedes it.                                               |
| `ERR_OPERATION_NOT_FOUND`        | No operation key or alias equals the name.                                                                |
| `ERR_BINDING_NOT_FOUND`          | The binding is absent, outside the operation, or no accepted candidate is supported.                      |
| `ERR_BINDING_SELECTION_REQUIRED` | More than one supported candidate and no `selection`; `data.candidates` lists them. Nothing chooses. A list over `maxErrorBytes` ends `ERR_EXECUTION_FAILED` instead. |
| `CONTEXT_REQUIRED`               | The provider asks for binding context before any output or effect. Nothing retries with new context.      |
| `ERR_REFUSED`                    | The provider declined before any effect.                                                                  |
| `ERR_CANCELLED`                  | Cancelled or abandoned. No rollback or external stop is claimed.                                          |
| `ERR_EXECUTION_FAILED`           | Provider, host or boundary failure; effects may have happened. Details stay in `control`.                 |
| `ERR_TRANSPORT_CLOSED`           | The outer exchange ended before a terminal. The remote outcome is unknown.                                |
| `ERR_FRAME_PROTOCOL`             | A hop could not accept a frame, document or admission. A host's refused `admit` reaches the peer as this. |

Nothing is retried or replayed; trying again is a new attempt. Local evidence,
never sent to a peer, is in `control.boundaryFailure()` and
`control.diagnostic()`, which may hold private data.

### Delivery claims avoided

`InvocationInput.send` resolving `"accepted"` means the attempt's bounded
queue took the value, and a carrier's `"accepted"` means the carrier took the
frame. Neither establishes delivery. If the connector fails before returning a
carrier, the diagnostic can be its raw rejection value. Treat it as private.
After connection the delegate reports a frozen `RemoteInputEvidence` view. Its counts stay live until `control.outcome()`
returns a terminal outcome. At that point `written` counts input values the
carrier accepted and `unwritten` counts the others this hop received. The frame
contract cannot show which reached the remote provider.
Inspect `hasCause` and `cause` directly. Both are non-enumerable. A read or
write rejection recorded while the exchange is active sets `hasCause` even
when the rejection value is `undefined`. Use this flag to distinguish that
case from a clean end of the carrier without a terminal frame. A late
rejection cannot change the settled evidence.
`control.undeliveredInputs()` counts accepted values no local `receive`
returned; for a delegate that provider is the relay. Preflight answers are
advisory, and `null` is no prediction, not a promise.

### Cancellation and release

JavaScript has no drop and garbage collection releases nothing. Read output to
its terminal, or end the attempt with `output.abandon()` (which also drops
unread output), `control.cancel()` or the call's `signal`; breaking out of
`for await` abandons. Until output is read, `send` accepts only
`inputCapacity` values (default 1) and then waits, so send concurrently with
reading. Cancellation settles the terminal and aborts the provider's signal; it
cannot stop provider code already running, whose later `io` calls reject with
`SettledError`. A delegate holds its exchange until settlement and then calls
`carrier.abort()`, the only cancellation the remote sees. A preflight waits as
long as its carrier unless its signal aborts. A serving host must abort
`end.signal` when the exchange is gone, and nothing more is written. For a
caller that cancels and can still read the answer, stop the served call with a
signal of your own, so that it ends `ERR_CANCELLED`; the
[package guide](../packages/typescript/README.md#cancellation-and-release)
shows how. `serveOperationInvoker` resolves
once the exchange is over, with its attempt settled and `end.end()` called.
A `close` frame completes the peer's input. If `end.read()` gives undefined
while input is still open, the attempt settles `ERR_TRANSPORT_CLOSED`, because
a dead peer's TCP connection or pipe can end like a finished one. When the end
itself shows that the peer finished, as the end of a complete HTTP request does
and an aborted one does not, `end.read()` returns `{"kind":"close"}` there. A
peer can still cancel after it, so keep aborting `end.signal` when the exchange
is reset.

### Frame scanner and limits

Frames, `Json`, `Context` and error texts pass through a private wrapper
around the SDK's Rust JSON parser. The checks cover syntax, nesting up to
10,000 containers, raw lone surrogates and repeated member names where
refused. They preserve exact slices. Document conformance and schema checks
remain separate. `invocationLimits` defaults to one queued input,
four queued outputs, no per-value cap and 64 KiB errors. Without
`maxValueBytes`, only the carrier bounds an output frame, and the open frame,
which carries the whole interface, is bounded by no invocation limit: the
serving host bounds it, and bounds the synchronous Wasm work of proving it.

### Evidence and limits

The package ships no carrier or transport adapter. The proven-view and example
tests run the real core through the built entries over synthetic in-memory
carriers, the invocation suite runs against the built modules with a synthetic
routing view, and a Node test carries frames over TCP on 127.0.0.1 with
test-only framing. In-memory carriers never lose, reorder, delay or split
frames, so they show the lifecycle and frame contract, not network behavior.
WebSocket, `fetch`, `MessagePort` and pipe adapters are untested; browser,
dedicated Worker and workerd harnesses exist and have not been run. No
invocation has a timeout; deadlines are carrier policy.
