# OpenBindings SDK for TypeScript

Parse, validate and author OpenBindings interface documents, inspect operations
and validate their caller-facing values. This package includes the Rust engine as
WebAssembly. Applications need no Rust toolchain.

Kind description, source pulling and binding/operation invocation are Rust
companion APIs. Their coverage claims and provider streams are not exported by
this TypeScript facade for document reading, editing and validation, value evaluation and HTTP discovery.

**Untrusted input.** Document operations and default evaluator calls use synchronous WebAssembly: no timer fires and no `AbortSignal` is aborted while
one runs, so nothing stops a call in progress. The SDK sets no default work limit, because no default can know your
inputs. Wherever documents or values come from outside, set `evaluationSdkWorkUnits` when you prepare with the default evaluator, and
JSON admission limits when you parse, as the first-use examples below do. Every evaluation lane enforces a work
limit, so setting one costs no lane change. The [Workers guide](https://github.com/openbindings/sdk/blob/main/docs/workers.md) gives measured
settings.

## First useful result

This `0.2.0-alpha.1` package is unpublished. Install a locally built archive;
registry releases use the legacy API. Build the archive from a checkout of this
repository with Rust 1.99.0 and its `wasm32-unknown-unknown` target,
wasm-bindgen-cli 0.2.129 and Node `^22.23.0 || ^24.17.0 || >=26.2.0`.
The `./http-discovery` client sets this range for the whole package. It needs
Node's bundled undici to reject truncated chunked responses. Outside HTTP
discovery, only the shared Wasm initializer calls `fetch`. Node reads the default
asset from disk. [Source replay](https://github.com/openbindings/sdk/blob/main/docs/REPLAY.md)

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
import { defaultEvaluator } from "@openbindings/sdk/json-schema-evaluator";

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
  const operation = proof.operationIdentifiedBy("find"); // operation key or alias
  if (!operation) return { status: "operation-missing" } as const;
  using schema = proof.inputSchema(operation.key);
  if (!schema) return { status: "no-input-schema" } as const;
  const setup = schema.prepare(defaultEvaluator, prepareOptions);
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
import { defaultEvaluator } from "@openbindings/sdk/json-schema-evaluator";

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
    operation = proof.operationIdentifiedBy("find");
    if (!operation) return { status: "operation-missing" };
    schema = proof.inputSchema(operation.key);
    if (!schema) return { status: "no-input-schema" };
    const setup = schema.prepare(defaultEvaluator, prepareOptions);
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

Each result narrows on `status`; handle it before using the value. The
[TypeScript reference](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md#documents-and-results)
lists every result shape.

## Browser resource management

Use `using` or `try`/`finally` with `dispose()` for timely release. Methods such as
`value()`, `schemas()`, `inputSchema()` and `outputSchema()` acquire independent owners.
Dispose every returned owner, including every value in a schema map. Documents,
proofs, `Schema`, `ExactJson` (including traversal cursors and yielded owners),
resource sets and prepared schemas retain storage. `retain()` acquires another
owner when work must outlive a scope.

`Operation`, `Binding`, `Source`, `Dependency` and `Example` reads return
detached, runtime-frozen records and frozen string arrays. They contain only declared
fields, have no handle, methods or document reference, survive proof disposal and
need no disposal. Each call makes fresh records, with no cache or lazy fields.
Navigation and exact payload queries require a live proof and map keys. A key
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

Call and await `initialize()` once before any other SDK call, as the examples
above do. The package runs on the Node versions listed above and in browsers
and Workers. Hosts that allow entropy only during a request, such as
Cloudflare Workers, initialize inside a request; follow the
[Workers guide](https://github.com/openbindings/sdk/blob/main/docs/workers.md).
After an `SdkError` with code `wasm-trap`, return from the failed operation and
call `initialize()` again on the next request. The
[TypeScript reference](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md#initialization)
covers asset loading, retries and recovery.

## Native references in the local draft

`validateDocument` and `Document.validate()` apply the same 16 rules with no
external registrations. They follow local references. To add a fixed resource
snapshot, use `assessNativeDraft` on exact input or call
`document.assessNativeDraft(options)` on a parsed consumer.

```ts
import { assessNativeDraft, initialize } from "@openbindings/sdk";

await initialize();
const result = assessNativeDraft(
  '{"openbindings":"0.2.0","operations":{"run":{"$ref":"urn:op"}}}',
  { resources: [{ uri: "urn:op", document: '{"aliases":["go"],"input":true}' }] },
);
if (result.status === "assessed") {
  using assessment = result.assessment;
  console.log(assessment.report.conclusion, assessment.report.complete);
  const chain = assessment.chain({ kind: "operation", key: "run" });
  console.log(chain?.site(1)); // urn:op, pointer ""
  using proof = assessment.conformant();
  console.log(proof?.operationIdentifiedBy("go")?.key); // run
  using schema = proof?.inputSchema("run");
  console.log(schema?.nativeUri, schema?.physicalLocation.pointer); // urn:op /input
} else {
  console.log(result.refusal);
}
```

Each registration pairs one exact fragmentless absolute URI with either
`document` (scalar text or a `Uint8Array`) or `absent: true` (confirmed
nonexistence). Omit unavailable addresses. Duplicate and malformed admitted
keys throw `SdkError`. Empty bytes, malformed JSON and JSON null remain
distinct inputs. Nothing is fetched. Supply JSON Schema resources separately
when preparing a schema. A schema with null retrieval URI uses its physical
embedding. Keep `schema.nativeUri` with that pointer to distinguish carriers.
`proof.locate()` inspects the consumer only.

A partial assessment can still prove invalidity. Inspect the frozen report's
evidence, completeness and contradiction flag even when findings are omitted.
Only established conformance yields a proof. Each assessment, acquired proof,
schema and exact value owns an independent lifetime. Dispose each one. A
chain borrows its owner, while returned sites and reports survive disposal.
`toBytes()` copies the original consumer, and `proof.asDocument()` returns
that consumer without its native proof. Reassess explicitly after edits.

Bound raw consumer size before calling, since even failed admission retains
the original bytes. See `nativeDraftLimits()` for defaults. Exceeding the
resource count or total URI and representation byte allowance declines the
whole set. Reached external lookups then lack evidence. Traversal limits
are independent of diagnostic retention. `retainedBytes()` estimates Rust
storage shared by a snapshot. It excludes JavaScript copies, allocator
overhead and Wasm capacity. Avoid counting shared owners twice.

## Use an application evaluator

Import the default evaluator before initialization to select the evaluator-enabled Wasm asset.
A custom evaluator uses the smaller core asset. In Node or a browser with dedicated workers,
put the application's `prepare` function in an ES module. The shipped
[true-only example](examples/true-only.mjs) prepares a validator for the Boolean schema
`true` and declines every other schema. Copy it beside the application module to run this example.

```js
import { initialize, workerEvaluator } from "@openbindings/sdk";

await initialize();
const evaluator = workerEvaluator(new URL("./true-only.mjs", import.meta.url), {
  timeoutMs: 1000,
});
const setup = await schema.prepare(evaluator);
if (setup.status === "ready") {
  try {
    console.log(await setup.schema.evaluateJson("9007199254740993"));
  } finally {
    setup.schema.dispose();
  }
}
```

Use `resources.prepare(uri, evaluator)` for a supplied schema. A worker that exceeds
the deadline returns a preparation limit or a value no-verdict.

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

Import `discover` and `Publication` from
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
`endpoint` to admit plain HTTP origins and HTTP-to-HTTP hops. Plain HTTP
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

## Reference

The [TypeScript reference](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md)
is behind this page:

- [documents and results](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md#documents-and-results):
  every result shape and how to narrow it;
- [initialization](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md#initialization):
  asset loading, entropy, retries and trap recovery;
- [exact values and editing](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md#exact-values-and-editing);
- [limits and diagnostics](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md#limits-and-diagnostics):
  admission limits and their refusals;
- [evaluate values](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md#evaluate-values):
  named schemas, resources, preparation limits, work units and diagnostics;
- [retained size and error coordinates](https://github.com/openbindings/sdk/blob/main/docs/typescript-reference.md#retained-size-and-error-coordinates).
