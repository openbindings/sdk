# OpenBindings SDK for TypeScript

Parse, validate and author OpenBindings interface documents, inspect operations
and validate their caller-facing values. This package includes the Rust engine as
WebAssembly. Applications need no Rust toolchain.

Kind description and source pulling are Rust companion APIs. Their coverage
claims are not exported by this TypeScript facade for document reading, editing
and validation, value evaluation and HTTP discovery. Binding and operation
invocation uses the separate `./invocation` entry (see
[Invocation](#invocation)).

**Untrusted input.** Document operations, invocation JSON checks and default evaluator calls use synchronous WebAssembly. No timer fires and no `AbortSignal` is aborted while
one runs, so nothing stops a call in progress. The SDK sets no default work limit, because no default can know your
inputs. Wherever documents or values come from outside, set `evaluationSdkWorkUnits` when you prepare with the default evaluator, and
JSON admission limits when you parse documents, as the first-use examples below do.
Bound incoming invocation frames at the carrier before parsing. Every evaluation lane enforces a work
limit, so setting one costs no lane change. The [Workers guide](https://github.com/openbindings/sdk/blob/main/docs/workers.md) gives measured
settings.

## First useful result

Install the SDK in your project and run the packaged example.

```sh
npm install --save-exact @openbindings/sdk@0.2.0
node node_modules/@openbindings/sdk/examples/first-use-node.mjs
```

For an offline install, use the [source build instructions](https://github.com/openbindings/sdk/blob/main/docs/REPLAY.md#build-the-npm-archive)
and install the resulting `openbindings-sdk-0.2.0.tgz` by path.

It needs Node `^22.23.0 || ^24.17.0 || >=26.2.0` and no Rust toolchain. The
`./http-discovery` client sets this range for the whole package. It needs
Node's bundled undici to reject truncated chunked responses. Outside HTTP
discovery, only the shared Wasm initializer calls `fetch`. Node reads the default
asset from disk. If you have no archive,
[Build the npm archive](https://github.com/openbindings/sdk/blob/main/docs/REPLAY.md#build-the-npm-archive)
shows how to make one from the SDK's source.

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

`evaluate` gives the verdict alone. Its failure has no problems. `explain` adds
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

## Native references

`validateDocument` and `Document.validate()` apply the same 16 rules with no
supplied resources. They follow local references. To add a fixed resource
snapshot, use `assessDocument` on exact input or call
`document.assess(options)` on a parsed consumer.

```ts
import { assessDocument, initialize } from "@openbindings/sdk";

await initialize();
const result = assessDocument(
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

Each supplied resource pairs one exact fragmentless absolute URI with either
`document` (scalar text or a `Uint8Array`) or `absent: true` (confirmed
nonexistence). Omit unavailable addresses. Duplicate and malformed admitted
keys throw `SdkError`. Empty bytes, malformed JSON and JSON null remain
distinct inputs. Nothing is fetched. Supply JSON Schema resources separately
when preparing a schema. A schema with null retrieval URI uses its physical
embedding. Keep `schema.nativeUri` with that pointer to distinguish carriers.
`proof.locate()` inspects the consumer only.

A partial assessment can still prove invalidity. Inspect the frozen report's
rule statuses, completeness and contradiction flag even when findings are omitted.
Only established conformance yields a proof. Each assessment, acquired proof,
schema and exact value owns an independent lifetime. Dispose each one. A
chain borrows its owner, while returned sites and reports survive disposal.
`toBytes()` copies the original consumer, and `proof.asDocument()` returns
that consumer without its native proof. Reassess explicitly after edits.

Bound raw consumer size before calling, since even failed admission retains
the original bytes. See `assessmentLimits()` for defaults. Exceeding the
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
import { Document, initialize, workerEvaluator } from "@openbindings/sdk";

await initialize();
const evaluator = workerEvaluator(new URL("./true-only.mjs", import.meta.url), {
  timeoutMs: 5000,
});
const parsed = Document.parse(
  '{"openbindings":"0.2.0","operations":{"store":{"input":true}}}',
);
if (parsed.status !== "parsed") throw new Error(parsed.status);
let proof, schema, prepared;
try {
  const checked = parsed.value.validate();
  if (checked.status !== "conformant") throw new Error(checked.status);
  proof = checked.document;
  schema = proof.inputSchema("store");
  const setup = await schema.prepare(evaluator);
  if (setup.status !== "ready") throw new Error(setup.status);
  prepared = setup.schema;
  const result = await prepared.evaluateJson("9007199254740993");
  console.log(result.status);
} finally {
  prepared?.dispose();
  schema?.dispose();
  proof?.dispose();
  parsed.value.dispose();
}
```

The SDK shares compiled WebAssembly code with the evaluator worker through
structured cloning. Under the same deadline an isolated Rust instance checks
diagnostic pointers, nonblank labels, ascending alternative indexes, numeric
bounds and enum token syntax. Labels use Unicode whitespace as in Rust,
so U+0085 alone is blank and U+FEFF alone is content. The original JavaScript
strings stay intact, including unpaired UTF-16 units. An evaluator that uses
the SDK itself can still initialize its own core or evaluator-enabled asset.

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
    case "unsupported-native-references":
      console.log("conformant, but discovery does not support its references");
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

## Invocation

`@openbindings/sdk/invocation` implements the optional project invocation pattern.
It invokes bindings and operations locally and delegates operation calls to a
remote operation invoker. The root entry does not re-export it.

Import `initialize` from `@openbindings/sdk` and await `initialize()` once in
each process or Worker before using invocation. This also applies when you
only forward frames or serve a peer. Invocation JSON uses the same Rust/Wasm
engine as document operations. If you already initialized the SDK in this
realm, you can use it directly. See [Initialization](#initialization) for
request-scoped hosts and recovery.

An attempt ends in exactly one terminal, `complete` or a portable
`InvocationError`. Local admission is separate from that terminal: `invoke` and
`preflight` return `{ status: "refused", failure }` for a malformed request,
options or limits, and never throw for them. `Json` holds exact JSON text in
plain JavaScript and needs no disposal. It is not the Wasm-owned `ExactJson`.
A request's `context` holds binding context: information the realization uses for
this invocation, apart from the operation's input and output values and the source
and binding declarations. The kind of the binding's source governs its meaning.
The field can be `undefined`, as in the example below. Some bindings need context
to proceed, and others use none.
`Context` may hold secrets: it is carried by value and its `toString` is redacted.

### Use

1. Prove the document with the root entry: `validateDocument`, or
   `assessDocument` with supplied resources. Bound admission as described
   under "Untrusted input".
2. Call `interfaceView(proof)`. It returns a detached, frozen routing view: the
   exact text, the alias namespace, binding records with exact binding and
   source data, and each operation's candidates in the core's order. It holds no
   proof, needs no disposal and survives the proof, so the proof can be
   disposed as soon as it returns.
3. Implement a `BindingInvoker` with `canActOn(kind)` for the source kinds you
   serve and wrap it in `DefaultOperationInvoker`. It resolves an alias, filters
   candidates by `canActOn` and honors an ordered `selection`. With more than
   one supported candidate and no selection it ends
   `ERR_BINDING_SELECTION_REQUIRED` listing them, and chooses nothing.
4. To delegate, construct `RemoteOperationInvoker({ connect })`. It sends the
   view's text, the address and the context unchanged and selects nothing; the
   remote names the binding. Your `connect` adapts a WebSocket, streamed
   `fetch` body, `MessagePort` or pipe to `FrameCarrier`, one exchange per
   attempt. A serving host adapts each connection to `FrameServerEnd` and calls
   `serveOperationInvoker(invoker, end, { admit })`. `admit` is required and
   has no default: it receives the peer's exact text and returns an
   `InterfaceView`, or a `BoundaryFailure` to refuse the document. A
   `close` frame completes the peer's input. If `read()` gives undefined while
   input is still open, the attempt ends `ERR_TRANSPORT_CLOSED`. When the
   end itself shows that the peer finished, as the end of a complete HTTP
   request does, return `{"kind":"close"}` from `read()` there.

### Example

This example proves a document, routes an alias locally, delegates the same
call to a serving host, cancels a third attempt explicitly and keeps every
value exact. It is `packages/typescript/test/invocation-example.mts` in the
SDK checkout, whose tests compile it with `strict`, run it through the package
entries and check that this block matches it byte for byte. Its `pipe` is a synthetic in-memory
carrier standing in for a transport adapter; it is not a transport.

```ts
import { initialize, validateDocument } from "@openbindings/sdk";
import {
  COMPLETE,
  DefaultOperationInvoker,
  Json,
  RemoteOperationInvoker,
  interfaceView,
  serveOperationInvoker,
  type BindingInvoker,
  type CanActOnKind,
  type Connect,
  type InterfaceView,
  type OperationAddress,
  type OperationInvoker,
} from "@openbindings/sdk/invocation";

await initialize();

const KIND = "example.echo@1";
const DOCUMENT = `{
  "openbindings": "0.2.0",
  "operations": { "echo": { "aliases": ["repeat"] } },
  "sources": {
    "mine": { "kind": "${KIND}", "data": {"scale": 1.0e+2} },
    "theirs": { "kind": "example.other@1" }
  },
  "bindings": {
    "echo.mine": { "operation": "echo", "source": "mine", "data": {"id": 9007199254740993} },
    "echo.theirs": { "operation": "echo", "source": "theirs" }
  }
}`;

/** Prove `text` under admission limits and adapt the proof. The view is detached, so the proof is released at once. */
function viewOf(text: string) {
  const checked = validateDocument(text, {
    limits: { maxBytes: 1 << 20, maxNodes: 100_000 },
  });
  if (checked.status !== "conformant") return undefined;
  try {
    return interfaceView(checked.document);
  } finally {
    checked.document.dispose();
  }
}

/** Binding invoker for KIND: sends the binding's and its source's exact data, then echoes each input. */
const echo: BindingInvoker & CanActOnKind = {
  canActOn: (kind) => kind === KIND,
  handlePreflight: async () => ({ kind: "answer", challenge: null }),
  async handleInvoke(request, io) {
    const record = request.interface.binding(request.binding);
    if (record?.data) await io.send(record.data);
    if (record?.sourceData) await io.send(record.sourceData);
    for (let value; (value = await io.receive()) !== undefined; )
      await io.send(value);
    return COMPLETE;
  },
};

/** One direction of a synthetic in-memory exchange. A test double, not a transport. */
function pipe() {
  const items: string[] = [];
  const waiters: ((item: string | undefined) => void)[] = [];
  let closed = false;
  return {
    write: async (item: string): Promise<"accepted" | "closed"> => {
      if (closed) return "closed";
      const waiter = waiters.shift();
      if (waiter) waiter(item);
      else items.push(item);
      return "accepted";
    },
    read: async (): Promise<string | undefined> =>
      items.length > 0
        ? items.shift()
        : closed
          ? undefined
          : new Promise((resolve) => waiters.push(resolve)),
    end: () => {
      closed = true;
      for (const waiter of waiters.splice(0)) waiter(undefined);
    },
  };
}

/** Each attempt gets its own serving host over two pipes; a real Connect adapts a WebSocket, stream or port. */
function connectTo(
  invoker: OperationInvoker,
  exchanges: Promise<unknown>[],
): Connect {
  return () => {
    const inbound = pipe();
    const outbound = pipe();
    const lost = new AbortController();
    const end = {
      read: inbound.read,
      write: outbound.write,
      end: outbound.end,
      signal: lost.signal,
    };
    exchanges.push(
      serveOperationInvoker(invoker, end, {
        // The host proves the peer's text itself: the caller's proof never travels.
        admit: (text) =>
          viewOf(text) ?? { kind: "invalid-request", pointer: "/interface" },
      }),
    );
    return {
      write: inbound.write,
      end: inbound.end,
      read: outbound.read,
      abort: () => {
        lost.abort();
        inbound.end();
        outbound.end();
      },
    };
  };
}

/** Run one attempt to its terminal. Reading output drives the provider. */
async function call(
  invoker: OperationInvoker,
  view: InterfaceView,
  address: OperationAddress,
  value: Json,
) {
  const admission = invoker.invoke({
    interface: view,
    address,
    context: undefined,
  });
  if (admission.status === "refused") throw new Error(admission.failure.kind);
  const { input, output, control } = admission.value;
  try {
    // "accepted" is local acceptance, not delivery. One value fits the default inputCapacity before any read.
    await input.send(value);
    input.close();
    let binding: string | undefined;
    const values: string[] = [];
    for (let frame; (frame = await output.next()) !== undefined; ) {
      binding ??= frame.binding;
      if (frame.event.kind === "output") values.push(frame.event.value.text);
    }
    const outcome = control.outcome();
    return {
      binding,
      values,
      status: outcome?.kind === "error" ? outcome.error.code : outcome?.kind,
      evidence: control.diagnostic(),
    };
  } finally {
    output.abandon(); // After the terminal this only releases; before it, it cancels.
  }
}

async function example() {
  const view = viewOf(DOCUMENT);
  if (view === undefined) throw new Error("not conformant");
  // An alias, routed by kind: "echo.mine" is the only binding `echo` can act on.
  const address: OperationAddress = { kind: "operation", name: "repeat" };
  const value = Json.of("[9007199254740993, -0, 1.00]");
  const echoes = new DefaultOperationInvoker(echo);
  const local = await call(echoes, view, address, value);

  // A delegate sends `view.text` only: delegate when the text alone yields the same entries.
  if (!view.references.selfContained) throw new Error("not self-contained");
  const exchanges: Promise<unknown>[] = [];
  const remote = new RemoteOperationInvoker({
    connect: connectTo(echoes, exchanges),
  });
  const delegated = await call(remote, view, address, value);

  // Explicit cancellation before any read: nothing connects, and the accepted value is undelivered.
  const admission = remote.invoke({
    interface: view,
    address,
    context: undefined,
  });
  if (admission.status === "refused") throw new Error(admission.failure.kind);
  const { input, output, control } = admission.value;
  await input.send(value);
  control.cancel();
  const last = await output.next();
  const cancelled = {
    status: last?.event.kind === "error" ? last.event.error.code : undefined,
    undelivered: control.undeliveredInputs(),
  };

  await Promise.all(exchanges); // Every serving host has finished its exchange.
  return { local, delegated, cancelled, connections: exchanges.length };
}
```

To run it in a project with the locally built archive installed, save it as an
`.mts` module and add `console.log(await example())`. Run it with Node's
TypeScript type stripping enabled.
Both `local` and `delegated` select `echo.mine`, end `complete` and return
`{"id": 9007199254740993}`, `{"scale": 1.0e+2}` and
`[9007199254740993, -0, 1.00]` with every token as written; `JSON.parse` would
change all three. `delegated.evidence` is
`{ kind: "remote-input-evidence", written: 1, unwritten: 0 }`. `cancelled` is
`{ status: "ERR_CANCELLED", undelivered: 1 }`, and `connections` is 1: the
cancelled attempt never connected.

### What the proof establishes and what the host owns

The proof establishes that the text conforms; `interfaceView` reads only the
proof's own entries and has no second document reader. Invocation adds no
conformance check, validates no input or output value against operation
schemas, never evaluates a challenge's schema and does not interpret binding
data. Your binding invoker does that.

`view.references` reports what the proof needed besides `text`. `retainsNativeChains` is the
proof's own answer: it retains native reference chains. An explicit
assessment always does, and ordinary validation may too, for example after
local references. `resources` lists the supplied URIs a selection reached,
and `selfContained` is true only when every entry was found within the text. A
delegate sends the text alone, never resources, and the host proves it again in
`admit`. Local native references travel unchanged. A reference that needs another
representation stops preflight and invocation before either carrier is called.
The receiving adapter checks the same condition before admission. Registered
resources that no entry reaches, JSON Schema references and opaque data do
not create a native dependency. The caller still decides whether to delegate.
Native selection at this boundary uses the default processing budget.
Exhausting this budget or the depth allowance for the outgoing interface
is a local `frame-resource-limit` at `/interface`. On the receiving
side it produces `ERR_EXECUTION_FAILED` before the host admits a request.

The serving host owns admission limits on the peer's text, which is
synchronous Wasm work; the open frame carries the whole interface and no
invocation limit bounds it. It owns everything `admit` creates, authentication
and credentials, which stay in carrier configuration while `Context` travels to
the remote operation, and frame size: without `maxValueBytes`, only the carrier
bounds an output frame. A refused document reaches the peer as
`ERR_FRAME_PROTOCOL`. If `admit` throws or is missing, the host reports its own
`ERR_EXECUTION_FAILED`. `servePreflight(invoker, { admit })` serves preflight as
a unary `PreflightCarrier`.

### Private frame scanner

Frames, `Json`, `Context` and error texts use the SDK's Rust JSON parser
through a private wrapper. Checks cover syntax, nesting up to 10,000
containers, raw lone surrogates and repeated member names where a frame,
the interface's top level or a `Context` refuses them. Exact slices preserve
number spellings and member order. The host still checks document conformance
and any applicable schemas separately. Bound untrusted frame sizes at the
carrier before synchronous parsing begins.

Each wrapped payload has its own depth budget. For example, all 10,000 levels
are available both to an output value and to data inside an error. Local
handoffs retain the admitted value. A wire frame crosses into the engine as
UTF-8 once. The engine returns field names and offsets into the caller’s text.
Checking an additional condition such as uniqueness throughout a context
can require another scan.

When a frame scan ends a live invocation, malformed JSON gives
`ERR_FRAME_PROTOCOL`. If the scanner exceeds its nesting limit first, it
stops before checking the rest of the frame and reports `ERR_EXECUTION_FAILED`.
When the delegate rejects an incoming frame for excess depth, it records
`frame-resource-limit` in `control.boundaryFailure()`. Earlier output stands
and the operation may already have had effects. After input closes, the
serving host discards late input, including a value too deep to scan.

`servePreflight` makes the same distinction when scanning the request.
A delegate that receives malformed JSON in a preflight reply reports
`ERR_EXECUTION_FAILED`. A lost reply gives `ERR_TRANSPORT_CLOSED`.

### Delivery claims it avoids

`input.send` resolving `"accepted"` means the local bounded queue took the
value. A carrier's `"accepted"` means the carrier took a frame. Neither is
delivery. A failed connection can leave a raw, private rejection value in
`control.diagnostic()`. After connection a delegate exposes `RemoteInputEvidence`
there. The view is frozen but its counts update until `control.outcome()` reports
settlement. Read `hasCause` and `cause` directly for a read or write rejection
observed while the exchange was active. They are non-enumerable because a
rejection can carry private information. `written` counts input values
the carrier accepted, and the frame contract cannot
show what the remote provider received. `control.undeliveredInputs()` counts
accepted values no local `receive` returned; for a delegate, the relay is that
provider.

Nothing is retried or replayed. `ERR_TRANSPORT_CLOSED` means the exchange ended
before a terminal and the remote outcome is unknown. `ERR_CANCELLED` claims no
rollback or external stop, and `ERR_EXECUTION_FAILED` may follow effects.
Trying again is a new attempt and the caller's choice. A preflight answer is
advisory: a later invocation selects again.

### Cancellation and release

JavaScript has no drop, and garbage collection releases nothing:

- An attempt is lazy. Provider work, and a delegate's connection, start on the
  first `output.next()`. Before that only `inputCapacity` values (default 1)
  are accepted, and a further `send` waits for output to be read, so send
  concurrently with reading. An attempt never read never connects.
- Read output to its terminal, or end it with `output.abandon()`, which also
  drops unread output, `control.cancel()` or the call's `signal`. Breaking out
  of `for await (const event of call.output)` abandons.
- Cancelling settles the terminal and aborts the provider's `signal`; it cannot
  stop provider code already running. Providers should honor `signal`; their
  later `io` calls reject with `SettledError`.
- A delegate holds its exchange until the attempt settles, then calls
  `carrier.abort()`, the only cancellation the remote sees: there is no cancel
  frame. A preflight waits as long as its carrier unless its signal aborts.
  Invocation, HTTP discovery and worker evaluation use `AbortSignal.any`
  to observe caller cancellation even when another listener stops the event.
  Where unavailable they use Node’s `addAbortListener` or a browser’s dependent
  signal from constructing a local `about:blank` Request. Constructing this
  signal starts no fetch. Dispatching an event alone does not cancel a call.
  Use the caller’s AbortController to cancel. On Node without signal
  composition, competing listeners that keep re-registering during synthetic
  dispatch can delay notification until a microtask. Separate SDK copies
  cannot coordinate their listener order during nested dispatch.
  In hosts providing only ordinary events, avoid
  stopping propagation. A suppressed notice can otherwise leave a pending
  operation waiting until another handoff or its configured deadline.
- A serving host must abort `end.signal` when the exchange is gone: its
  connection was lost, or the caller ended it and nobody is left to answer. The
  attempt is cancelled and nothing more is written.
  `serveOperationInvoker` resolves once the exchange is over, with its attempt
  settled and `end.end()` called; release what `admit` created by then.
- Dispose SDK owners as elsewhere in this README. Views, records, `Json` and
  errors need no disposal.

Some callers cancel and can still read the answer. One that sends a signal to a
process is an example: the process can still write its standard output. Such a
caller expects `ERR_CANCELLED`, so do not abort `end.signal`. Stop the served
call instead:

```js
import { initialize } from "@openbindings/sdk";
import { serveOperationInvoker } from "@openbindings/sdk/invocation";

await initialize();

/** Serve one exchange. Abort `stop` when the caller cancels and can still read the answer. */
export function serveUntilStopped(invoker, end, options, stop) {
  const stoppable = {
    invoke: (request, call) =>
      invoker.invoke(request, {
        ...call,
        signal: AbortSignal.any([call.signal, stop]),
      }),
    preflight: (request, call) => invoker.preflight(request, call),
  };
  return serveOperationInvoker(stoppable, end, options);
}
```

In that process, `process.once("SIGTERM", () => stop.abort())` on an
`AbortController` named `stop` is enough, with `stop.signal` as the last
argument. Output already sent stands, and a call that already ended keeps its
result. Before the `open` frame there is no call to cancel: nothing is answered
unless one still arrives, and otherwise the exchange ends when `read()` does or
when you abort `end.signal`. This block is in `test/serve-until-stopped.test.mjs` in the SDK
checkout, which runs it and checks that both copies match byte for byte.

### Evidence and limits

The package ships no provider for any kind, no carrier and no transport adapter.
`test/invocation-example.test.mjs` and `test/invocation-proven.test.mjs` in the
SDK checkout run the real core through the built entries
over synthetic in-memory carriers. The invocation suite runs at least 211
cases against the built modules with a synthetic routing view, and a Node test
runs frames over TCP on 127.0.0.1 with test-only framing. In-memory carriers
never lose, reorder, delay or split frames, so they show the lifecycle and
frame contract, not network behavior. WebSocket, `fetch`, `MessagePort` and
pipe adapters are untested, and the browser, dedicated Worker and workerd
harnesses have not been run. The message exchange cases of the project's
interfaces run against both sides in `test/invocation-exchange.test.mjs`. No invocation has a timeout; deadlines are
carrier policy.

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
