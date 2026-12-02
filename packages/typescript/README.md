# OpenBindings SDK for TypeScript

Parse, validate and author OpenBindings interface documents, inspect operations
and validate their caller-facing values. This package includes the Rust engine as
WebAssembly. Applications need no Rust toolchain.

Kind description, source pulling and binding/operation invocation are Rust
companion APIs. Their coverage claims and provider streams are not exported by
this TypeScript facade; the facade exposes document operations, value evaluation and HTTP discovery.

**Untrusted input.** Every SDK call is synchronous WebAssembly: no timer fires and no `AbortSignal` is aborted while
one runs, so nothing stops a call in progress. The SDK sets no default work limit, because no default can know your
inputs. Wherever documents or values come from outside, set `evaluationSdkWorkUnits` when you prepare a schema, and
JSON admission limits when you parse, as the first-use examples below do. A work limit selects the SDK's own
evaluation lane. The [Workers guide](https://github.com/openbindings/sdk/blob/main/docs/workers.md) gives measured
settings.

## First useful result

This `0.2.0-alpha.1` package is unpublished. Install a locally built archive;
registry releases use the legacy API. Build the archive from a checkout of this
repository with Rust 1.99.0 and its `wasm32-unknown-unknown` target,
wasm-bindgen-cli 0.2.129 and a Node version in `^22.23.0 || ^24.17.0 || >=26.2.0` ([source replay](https://github.com/openbindings/sdk/blob/main/docs/REPLAY.md)
lists the toolchain):

```sh
cd packages/typescript
npm ci --ignore-scripts
npm run build:wasm
npm run build
npm pack --ignore-scripts
```

`npm pack` writes `openbindings-sdk-0.2.0-alpha.1.tgz` in `packages/typescript`.
In your project, install the archive by its path in the SDK checkout, here
`path/to/sdk`, and run the packaged Node example:

```sh
npm install path/to/sdk/packages/typescript/openbindings-sdk-0.2.0-alpha.1.tgz
node node_modules/@openbindings/sdk/examples/first-use-node.mjs
```

The same workflow in TypeScript initializes the engine, validates a document,
resolves an alias and checks two values:

This example uses `using`. Node 22.23.0 cannot run that syntax directly.
Save it as `first-use.mts` and compile it with the TypeScript command below.

```ts
import { Document, type JsonInput } from "@openbindings/sdk";
import { initialize } from "@openbindings/sdk";

await initialize();

const documentText = `{
  "openbindings": "0.2.0",
  "operations": {
    "lookup": { "aliases": ["find"], "input": { "type": "integer" } }
  }
}`;

// Untrusted input: bound admission and evaluation work (see "Untrusted input").
const jsonLimits = { maxBytes: 4 * 1024 * 1024, maxNodes: 250_000 };
const prepareOptions = { limits: { evaluationSdkWorkUnits: 100_000_000 } };

function checkInput(input: JsonInput) {
  const parsed = Document.parse(documentText, { limits: jsonLimits });
  if (parsed.status !== "parsed") return parsed;
  using document = parsed.value;
  const checked = document.validate();
  if (checked.status !== "conformant") return checked;
  using proof = checked.document;
  const operations = proof.operations(); // detached frozen records, safe to return
  const operation = proof.resolveOperation("find"); // primary name or alias
  if (!operation) return { status: "operation-missing" } as const;
  using schema = proof.inputSchema(operation.key);
  if (!schema) return { status: "no-input-schema" } as const;
  const setup = schema.prepare(prepareOptions);
  if (setup.status !== "ready") return setup;
  using prepared = setup.schema;
  const result = prepared.explain(input); // narrow on result.status
  return { operations, result };
}

console.log(JSON.stringify(checkInput(7), null, 2));
console.log(JSON.stringify(checkInput("seven"), null, 2));
```

Compile and run it in your project after installing the SDK archive:

```sh
npm install --save-dev typescript@5.9.3
npx tsc --strict --target ES2022 --module NodeNext --moduleResolution NodeNext --lib ES2022,DOM,ESNext.Disposable --outDir build first-use.mts
node build/first-use.mjs
```

`evaluate` is the yes/no check. Its failure has no problems. `explain` adds
instance pointers, problem codes and available schema details.

For plain JavaScript on Node 22.23.0, use `try`/`finally` and `dispose()`, as
the shipped `.mjs` examples do. This complete example needs no compile step:

```js
import { Document, initialize } from "@openbindings/sdk";

await initialize();

// Untrusted input: bound admission and evaluation work (see "Untrusted input").
const jsonLimits = { maxBytes: 4 * 1024 * 1024, maxNodes: 250_000 };
const prepareOptions = { limits: { evaluationSdkWorkUnits: 100_000_000 } };

function checkInput(input) {
  const parsed = Document.parse(
    '{"openbindings":"0.2.0","operations":{"lookup":{"aliases":["find"],"input":{"type":"integer"}}}}',
    { limits: jsonLimits },
  );
  if (parsed.status !== "parsed") return parsed;
  let proof, operation, schema, prepared;
  try {
    const checked = parsed.value.validate();
    if (checked.status !== "conformant") return checked;
    proof = checked.document;
    operation = proof.resolveOperation("find");
    if (!operation) return { status: "operation-missing" };
    schema = proof.inputSchema(operation.key);
    if (!schema) return { status: "no-input-schema" };
    const setup = schema.prepare(prepareOptions);
    if (setup.status !== "ready") return setup;
    prepared = setup.schema;
    return { result: prepared.explain(input) };
  } finally {
    prepared?.dispose();
    schema?.dispose();
    proof?.dispose();
    parsed.value.dispose();
  }
}

console.log(JSON.stringify(checkInput(7), null, 2));
console.log(JSON.stringify(checkInput("seven"), null, 2));
```

For a browser, serve the installed package directory over HTTP and open
[examples/first-use.html](examples/first-use.html). TypeScript 5.9.3 is qualified
with target ES2022 and `"lib": ["ES2022", "DOM", "ESNext.Disposable"]`, in Node
projects too: `ESNext.Disposable` types `using`, and the declarations use web
platform types that `DOM` declares, such as `Response`, `URL`, `AbortSignal` and
`WebAssembly`. An older compiler minimum has not been qualified.

`Document.parse` retains an inspectable, immutable document. `validate()` returns a
`DocumentValidation`, as Rust's `validate()` does: a `conformant` branch carrying a
`ConformantDocument`, or a version refusal or conformance report.
`validateDocument(bytes)` returns a plain `DocumentReport` union, with no proof
and nothing to dispose: `{ status: "report", report }` or
`{ status: "version-refused", refusal }`; narrow on `status` before reading the
report. `validateDocument`, `Document.parse`, `parseJson`, `evaluateJson` and
`explainJson` take JSON text or UTF-8 bytes as a `Uint8Array`, including one made
in another realm such as a worker or a vm context. Text holding a literal unpaired
UTF-16 unit throws a standard `TypeError` with `.code` `unpaired-surrogate`
instead of returning a result, as does a key, name or URL holding one; write such
a unit as a JSON `\u` escape or pass exact bytes. `operations()` returns detached, runtime-frozen `Operation`
records in lexical key order. Fields such as `key`, `aliases` and `tags` are direct reads;
optional fields preserve absence as `undefined`. `operation(key)` selects an exact
primary key; `resolveOperation(name)` also accepts aliases. Both return `undefined`
when absent. `proof.inputSchema(operation.key)` and `proof.outputSchema(operation.key)`
acquire contextual `Schema` owners when declared. `prepare()` returns an owned `PreparedSchema` or a structured preparation
refusal. Handle each result before
validating a value. Every result narrows on `status`. A value result's is
`satisfies`, `fails`, `undefined` (the specification gives the value no defined
validity), `no-verdict` (the SDK could not answer) or `input-error` when ordinary
JavaScript data cannot be admitted.
`evaluate` reads a string as a JSON string value; check JSON text or bytes, such as
a request body, with `evaluateJson` or `explainJson` (with problems), which admit them as `parseJson` does.
Admission uses the default limits and precedes cancellation observation; malformed
JSON remains an `input-error` even when the signal is already aborted.

## Browser resource management

Use `using` or `try`/`finally` with `dispose()` for timely release. Methods such as
`value()`, `schemas()`, `inputSchema()` and `outputSchema()` acquire independent owners.
Dispose every returned owner, including every value in a schema map. Documents,
proofs, `Schema`, `ExactJson` (including traversal cursors and yielded owners),
resource sets and prepared schemas retain storage. `retain()` acquires another
owner when work must outlive a scope.

Canonical `Operation`, `Binding`, `Source`, `Dependency` and `Example` reads return
detached, runtime-frozen records and frozen string arrays. They contain only declared
fields, have no handle, methods or document reference, survive proof disposal and
need no disposal. Each call makes fresh records, with no cache or lazy fields.
Navigation and exact payload queries require a live proof and primary keys. A key
used with another proof selects that proof's revision.

A forgotten `Schema` or `ExactJson` acquired from a document keeps its **whole
document in Wasm memory**, even after the proof and document handles are disposed,
until that owner is disposed or finalized. Finalizers are best effort; entry records
do not have this pinning cost. Released Wasm capacity can be reused but does not shrink.

For `using` in a browser without `Symbol.dispose`, load the SDK from a separate
application module after this bootstrap. Static imports run before statements:

```js
if (Symbol.dispose === undefined) {
  Object.defineProperty(Symbol, "dispose", { value: Symbol("Symbol.dispose") });
}
await import("./app.js");
```

Apply the bootstrap separately in each Worker that uses `using`. The SDK leaves
global symbols to the application. Finalizers are best effort; disposal releases
owners but does not promise shrinking process memory or Wasm capacity.

## Initialization

The package runs on Node `^22.23.0 || ^24.17.0 || >=26.2.0`, the first releases whose bundled
undici rejects a chunked body cut short as its connection closes
([nodejs/undici#5273](https://github.com/nodejs/undici/pull/5273)) instead of handing `discover` the prefix
as a complete body.

Call and await `initialize()` before using the SDK. In Node ESM it reads the
installed package's Wasm asset independently of the working directory. Browser
modules load the asset relative to the package module. Hosts with compiled Wasm
imports pass a `WebAssembly.Module` to `initialize(module)`; the asset export is
`@openbindings/sdk/openbindings.wasm`.

Preserve the generated JavaScript module layout under `dist/wasm`, including
nested `snippets` modules. The build's `dist/wasm/build-info.json` records every
runtime artifact by relative path and SHA-256.

Hosts that restrict entropy to active requests must initialize inside an allowed
request context. [The workerd example](examples/workerd-service.mjs) shows this.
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
[Workers guide](https://github.com/openbindings/sdk/blob/main/docs/workers.md)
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
Before adding an operation, check its proposed primary key and each proposed
alias against existing keys and aliases with `proof.resolveOperation(name)`,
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
The [inspection/editing example](examples/inspect-edit.ts) demonstrates exact edits
and canonical reads after conformance. `Operation`, `Source`, `Binding`, `Dependency`
and `Example` are detached readonly record types. Follow relationships through the
live proof, for example `proof.source(binding.sourceKey)` and
`proof.operation(dependency.operationKey)`. `proof.operationBindings(operation.key)`
and `proof.examples(operation.key)` return records too. Use the pure
`acceptsKind(dependency, kind)` helper for kind filters. Exact payloads remain owners:
`operationValue`, `bindingValue`, `sourceValue`, `dependencyValue`, `exampleValue`,
`sourceData`, `bindingData`, `exampleInput` and `exampleOutput` are proof queries
addressed by primary key (and an operation-local example key where needed).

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
`schema.prepare({ resources })`; no reference causes a fetch. A prepared schema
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
[evaluator guide](https://github.com/openbindings/sdk/blob/main/crates/openbindings-json-schema-evaluator/README.md)
for supported semantics and remaining limitations.

`prepare({ limits })` accepts these evaluator budgets; omitted fields use
`evaluatorLimits()`:

| Setting | Default | Scope |
| --- | --- | --- |
| `evaluationSdkWorkUnits` | `null` | Cooperative SDK evaluation work units; no caller-selected cap by default |
| `schemaResources` | `null` | Additional reached-resource count bound |
| `patternBytes` | 1 MiB | One pattern and its expanded form |
| `patternDepth` | 32 | Pattern group nesting |
| `totalPatternBytes` | 4 MiB | Unique normalized pattern forms across both pattern keywords |
| `totalPatternMemory` | 64 MiB | Immutable pattern-program representation |
| `evaluationSdkReservationBytes` | 48 MiB | Original cumulative SDK storage reservations; compiled peak scratch admission at defaults |

At default limits, evaluation and explanation may establish a verdict through
the compiled jsonschema lane. Explanation uses Original diagnostics after
failure and preserves that verdict if diagnostics exhaust their allowance.
Changing any evaluator limit selects Original. Compiled checks observe
cancellation before and after the synchronous backend call.
See the [execution policy](https://github.com/openbindings/sdk/blob/main/crates/openbindings-json-schema-evaluator/README.md#execution-paths).

Each Original value invocation starts a fresh evaluation allowance. Verdict and diagnostic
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
The [Workers guide](../../docs/workers.md) measures the entire recipe with these
registration options. Preparation returns a refusal; registration throws `SdkError` with code
`resource`. Supplied owners remain usable after either refusal. See the dated Rust [host-specific 250 ms suggestion](https://github.com/openbindings/sdk/blob/main/docs/performance-boundaries.md#limits-principle-november-2026).
Original evaluation work covers traversal, predicate work and nontrivial logical reasoning;
simple Boolean identities add no proof-work unit. Growing loops retain cooperative
checks, and fast results do not reset shared preparation budgets.
Its fixed-width accounting agrees with native evaluation for caps both targets
can express. With `evaluationSdkWorkUnits: null`, counter overflow cannot report
a work limit. Numeric limit options retain their existing 32-bit range.
`patternSearchWorkUnits` defaults to 250,000,000 SDK work units per Original
pattern search. A larger charge returns `no-verdict` with
`pattern-search-work-limit`. Finite anchored searches charge only the positions
they can inspect. Unanchored searches may establish a match in a bounded prefix;
an inconclusive prefix returns the same limit code. Assertions still see the
complete input. Raise the ceiling or set it to `null` to remove it. Changing it from the Wasm-provided
default selects Original; explicitly supplying the default preserves routing.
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
holds one list per alternative in the schema's order, each with that alternative's
problems, nested the same way, so you can follow the closest alternative to its
deepest failing location. A `oneOf` that several alternatives satisfied has kind
`"matched"` with their zero-based `alternatives` indexes. Nested lists stop 30 deep;
one problem's alternatives are attached whole or not at all, and cut detail leaves
`problemsComplete` false. `details` contains schema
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
with a private contract should forward only `instance` and `code`.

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
`conclusion` and per-rule `evidence` for conformance, rather than treating every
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
`details: ValueProblemDetails` from the published fixed schema. Its `retrievalUri` is
`https://openbindings.com/schema/openbindings-0.2.0.json`; the pointer identifies
the failing keyword. Required details name one missing member per finding in
schema-array order, and type details list all expected types. Disallowed members
use the finding pointer and `additionalProperties`, with no rejected name or value
in details. Failed `anyOf` and `oneOf` stay at their applicator without branch
facts; findings never carry `"alternatives"` or `"matched"`. The pinned OBI-02 schema contains `anyOf` only. `pattern` and `uniqueItems`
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
source-pointer omissions, leaving rule evidence available. The [editor example](examples/editor.html)
shows source correction, Worker scheduling and coordinate conversion.

Parsing, inspection, preparation and value validation run synchronously. An
`AbortSignal` cannot preempt same-thread Wasm. The
[browser Worker owner](examples/worker-owner.mjs) and its
[browser worker](examples/worker.mjs) demonstrate termination and recovery with
the browser Worker API.
For Node `node:worker_threads`, run the [Node parent](examples/worker-parent-node.mjs)
and [Node worker](examples/worker-node.mjs) pair:

```sh
node node_modules/@openbindings/sdk/examples/worker-parent-node.mjs
```

Each worker initializes its own SDK module instance with `await initialize()`.
The Node worker checks a value and posts plain data back. SDK owners stay in
the worker and are disposed there.

The [service lifecycle example](examples/service-lifecycle.mjs) selects the active
schema after request body I/O, including replacements installed while reading. Public TypeScript invocation, kind-description and
source-pull providers and custom evaluator callbacks are not provided.

## HTTP discovery and reference

Initialize the SDK, then discover a document at your server's origin:

```ts
import { initialize } from "@openbindings/sdk";
import { discover } from "@openbindings/sdk/http-discovery";

await initialize();
const origin = "https://example.com";
const result = await discover(origin);
try {
  switch (result.status) {
    case "found":
      console.log("found a conformant document");
      break;
    case "absent":
      console.log("absent (404)");
      break;
    case "gated":
      console.log("gated (401 or 403)");
      break;
    case "transport-error":
      console.log("transport error:", result.error.kind);
      break;
    default:
      console.log("discovery did not establish a conformant document");
  }
} finally {
  // Non-conformant and undetermined results can also own a document.
  if ("document" in result) result.document?.dispose();
}
```

Import `discover` and `DiscoveryPublication` from
`@openbindings/sdk/http-discovery`. When the document's URL is already known,
`fetchDocument(url, options)` fetches and validates it with the same options and
policy; its path and query address the resource, and its fragment is not sent.
Discovery uses Fetch with a default 1 MiB
decoded body limit. An attempt has no deadline unless you pass `timeoutMs`; a
host that needs a bound sets it. Where the host exposes
redirect responses, as Node does, the SDK checks every hop before dispatching it
and calls a supplied Fetch callback once per hop, so the callback scopes
credentials to each URL's origin; with the default policy, browsers follow
redirects under their own policy and the SDK checks the final URL. Only a 404 from
`discover` means absence; `fetchDocument` reports a 404 as `http-status`. 401 and
403 mean gated discovery. Dispose returned document owners. Publication
copies conformant document bytes and defaults to CORS `*`; application middleware owns
authentication and credentialed CORS.

HTTP is admitted only for literal IPv4 127/8 or IPv6 ::1 by default, excluding
names such as `localhost`. Pass `{ allowHttp: true }` to `discover` or
`discoveryEndpoint` to admit plain HTTP origins and HTTP-to-HTTP hops. Plain HTTP
exposes requests, credentials and documents to network observation and
modification. HTTPS-to-HTTP redirects remain refused. With this option enabled,
a browser or Worker that hides a redirect gets a `redirect-policy`
`transport-error`, without automatic following, even if earlier discoveries used
follow mode. Hosts that expose hops, including Node, check each one. Host
mixed-content, CORS and network restrictions still apply; a rejected Fetch
request returns a network `transport-error`. The default behavior is unchanged.

See [HTTP policy](https://github.com/openbindings/sdk/blob/main/docs/http-discovery.md),
[capabilities](https://github.com/openbindings/sdk/blob/main/CAPABILITIES.md),
[migration](https://github.com/openbindings/sdk/blob/main/docs/migration.md) and
[the API reference](https://github.com/openbindings/sdk/blob/main/docs/api-reference.md).

`Document.retainedBytes()` estimates the current shared snapshot heap bytes for
source, parsed nodes and built indexes/caches. Charge clones and proofs once;
`proof.asDocument()` acquires the shared snapshot. Later lookups can grow caches,
so call again afterwards. The estimate excludes allocator overhead, separately
owned resources and validators, process-wide packaged schemas, and Wasm memory
growth. It reads existing sizes without adding parse or validation work.

Parse failures carry `error.line` and `error.byteColumn`, one-based coordinates
in original UTF-8 bytes. A byte column is not a JavaScript UTF-16 column. Only a
refusal of input that has no source text (an edit batch) reports line 1, column 1.
