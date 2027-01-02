# Writing a kind implementation

OpenBindings describes operations in a JSON interface document. An operation
says what input and output values mean. A binding declares one
realization of that operation and names its source. The source's `kind`
identifies the rules for interpreting the source's and binding's `data`.
A kind can describe a protocol, an embedded catalog, or a fixed local inventory.
A kind is an exact, opaque, non-empty string, such as `example.memory@1`.

A Rust kind implementation supplies the protocol behavior through the SDK's
optional interface traits. The project calls packaged kind implementations kind
adapters, such as the OpenAPI kind adapter. The application
constructs it with host configuration, chooses which binding to invoke or source
to pull, supplies context, and decides which document edits to adopt.
The SDK supplies checked calls and exact JSON. Applications supply kind-specific
transports, credential storage and routing, and decide retries.

This page targets the current unpublished `0.2.0-alpha.1` SDK and its interface
revision `2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5`. The document model is
OpenBindings 0.2. The [example crate](../examples/kind-adapter/README.md) contains
every Rust block below, with tests. Its fictional in-memory protocol needs no
network. It builds for native Rust and `wasm32-unknown-unknown`.

## Choose the interfaces

Implement only the interfaces your kind implementation supports. Invocation alone does not
require a descriptor, checker or puller. A catalog may describe kinds without
invoking anything. Each trait uses associated future types that can borrow the
kind implementation; none requires an async runtime, `Send` or `Sync`.

| Implement | Hooks | Application imports and calls |
| --- | --- | --- |
| `BindingInvoker` | `handle_invoke`, `handle_preflight` | `BindingInvokerExt`: `invoke`, `preflight` |
| `KindDescriptor` | `handle_list_kinds`, `handle_describe_kind` | `KindDescriptorExt`: `list_kinds`, `describe_kind` |
| `SourcePuller` | `handle_pull_source` | `SourcePullerExt`: `pull_source` |
| `SourceChecker` | `handle_check_source` | `SourceCheckerExt`: `check_source` |

The extension traits have SDK-owned blanket implementations. Applications use
them for admission, cancellation and result checks. Calling a hook directly
bypasses those checks. A router forwarding an already checked invocation to a
selected kind implementation calls its hook with the same `ProviderIo`, avoiding a second
invocation channel.

Every checked call also has a `*_with_limits` form, with limits as its last
argument. Invocation uses `InvocationLimits`, pull uses `PullLimits`, and
queries and source checks use `DescriptionLimits`. These bound SDK handoffs
and checks, not protocol work, transport buffering or all memory held by a call.
Choose separate bounds for those in the kind implementation and host. Parse incoming JSON
with explicit `JsonLimits` when the default admission policy is unsuitable;
limits on an already constructed request cannot undo its parsing allocations.
Default JSON admission allows 10,000 container levels; a recursive kind implementation decoder
or schema walker needs its own depth bound (or an iterative traversal).

`DescriptionLimits` bounds request and response bytes and the listed-kind count.
`PullLimits` also bounds indexed entries and uses labels, relationship work and
relationship allocation reservations. Building the pulled document uses the
original document's JSON limits. See the [pull limits](../crates/openbindings-source-pull/README.md)
for the current defaults and the scope of that accounting.

`invoke` and `preflight` return an immediate `Result` for local admission and a
lazy invocation or future for execution. Pull, description and source-check
calls return futures whose local checks also happen when polled. A missing
binding becomes `ERR_BINDING_NOT_FOUND` before the hook runs. A missing source
fails the checked pull before its hook runs.

`BindingInvoker` executes an explicitly addressed binding and does not validate
operation input or output schemas. Applications that want operation-name or
alias resolution and binding selection use `DefaultOperationInvoker::new(provider)`.
Applications can [evaluate values separately](document-to-typed-result.md).
Implement the separate `CanActOnKind::can_act_on` routing facet for that
composition. It is not a portable kind-support query. An explicit binding call
does not consult it. See [invocation](invocation.md) for the application side.

## Stage 1: define the kind and invoke it

Our kind is `example.memory@1`. Source data is exactly
`{"channel":"local"}`; binding data is exactly `{"mode":"echo"}`. It echoes
zero or more exact JSON input values, in order, until input closes. It offers
one operation, `echo`, with no declared input or output schema. The data refers
to nothing else in the document. There is no external transport or context
requirement. These are this fictional kind's rules.

Start an external library crate. The example's [manifest](../examples/kind-adapter/Cargo.toml)
uses version dependencies on `openbindings`, `openbindings-invocation`,
`openbindings-kind-description` and `openbindings-source-pull`, and an empty
`[workspace]` to keep it outside the SDK workspace. Packages are unpublished;
the repository verifier supplies local Cargo patches and verifies resolution
against the workspace lockfile. Do the same for an exact source checkout rather
than assuming a registry release has this API. With the SDK checked out at
`../sdk`, the verifier's patches are:

```toml
[patch.crates-io]
openbindings = { path = "../sdk/crates/openbindings" }
exact-json-value = { path = "../sdk/crates/exact-json-value" }
openbindings-internal-schema = { path = "../sdk/crates/openbindings-internal-schema" }
openbindings-internal-cancellation = { path = "../sdk/crates/openbindings-internal-cancellation" }
openbindings-context = { path = "../sdk/crates/openbindings-context" }
openbindings-invocation = { path = "../sdk/crates/openbindings-invocation" }
openbindings-source-pull = { path = "../sdk/crates/openbindings-source-pull" }
openbindings-kind-description = { path = "../sdk/crates/openbindings-kind-description" }
```

The following blocks build one `src/lib.rs` in order. The small construction
helpers use checked exact JSON composition. Their `expect` calls suit this
bounded demonstration. A kind implementation accepting arbitrary external content should
propagate parse, conversion and carrier admission failures through its native
error type instead of panicking.

<!-- guide:setup -->
```rust
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
    InvocationError, ProviderIo,
};
use std::{
    collections::BTreeMap,
    fmt,
    future::{Future, Ready, ready},
    pin::Pin,
};

pub const KIND: &str = "example.memory@1";

#[derive(Default)]
pub struct Memory;

pub struct AdapterError(pub &'static str);
impl fmt::Debug for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdapterError { .. }")
    }
}
impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("kind implementation could not complete")
    }
}
impl std::error::Error for AdapterError {}

#[cfg(not(target_arch = "wasm32"))]
type InvokeFuture<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send + 'a>>;
#[cfg(target_arch = "wasm32")]
type InvokeFuture<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("valid example JSON")
}
fn object<const N: usize>(fields: [(&str, JsonValue); N]) -> JsonValue {
    // The checked serializer preserves nested exact values, including wide numbers.
    JsonValue::from_serializable(&BTreeMap::from(fields)).expect("bounded example object")
}
fn string(text: &str) -> JsonValue {
    JsonValue::string(text).expect("scalar string")
}
fn matches(data: Option<JsonValue>, expected: &str) -> bool {
    data.is_some_and(|value| value.semantic_eq(&json(expected)) == Some(true))
}
fn source_ok(source: &openbindings::Source) -> bool {
    source.kind() == KIND && matches(source.data(), r#"{"channel":"local"}"#)
}
```

A conformant document satisfies the field and relationship rules in OpenBindings. It does not prove
that a kind implementation understands the kind or its data. Inspect the binding, its
source and their data, and reject unsupported forms before doing work. The
binding invoker must not infer adaptation from an operation declaration. If a
kind needs operation schemas for adaptation, its binding data must express the
references to them.

<!-- guide:invoke -->
```rust
fn admit(request: &BindingRequest) -> Result<(), InvocationError> {
    let binding = request
        .interface
        .binding(&request.binding)
        .ok_or_else(InvocationError::binding_not_found)?;
    if !source_ok(&binding.source()) || !matches(binding.data(), r#"{"mode":"echo"}"#) {
        // This kind defines a fixed code and never copies rejected data into errors.
        return Err(InvocationError::new("example.memory.invalid-data", None).unwrap());
    }
    Ok(())
}
impl BindingInvoker for Memory {
    type Invoke<'a> = InvokeFuture<'a>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;

    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        mut io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(async move {
            admit(&request)?;
            while let Some(value) = io.next().await {
                io.send(value).await?;
            }
            Ok(())
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        request: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(admit(&request).map(|()| None))
    }
}
impl CanActOnKind for Memory {
    fn can_act_on(&self, kind: &str) -> bool {
        kind == KIND
    }
}
```

Returning `Ok(())` ends invocation successfully. Returning `Err` ends it
unsuccessfully. Do not send an extra terminal as an output value. This preflight
checks the addressed data and returns `None` (no prediction). Preflight must not consume
input, emit output, dispatch the requested operation or spend its approval.
A future invocation still resolves its own needs and can fail or ask for context.

Cache parsed protocol artifacts and lookup plans across invocations using
[retained source-data handles](#caching-kind-data).

## Stage 2: describe the kind

A descriptor tells applications which kinds it understands, which operations
it supports for each kind, and the schemas for source and binding data.
`supports` contains operation keys, not Rust trait names. The current keys for
invocation, pull and source check are
`openbindings.binding-invoker.invokeBinding`,
`openbindings.source-puller.pullSource` and
`openbindings.kind-descriptor.checkSource`. In Rust, use
`openbindings_invocation::INVOKE_BINDING`, `openbindings_source_pull::PULL_SOURCE`
and `openbindings_kind_description::CHECK_SOURCE` for those keys. The descriptor
also exports `LIST_KINDS` and `DESCRIBE_KIND`; invocation exports
`PREFLIGHT_BINDING`. A descriptor with no source checker
makes no check claim and omits `check`.

A provider that lists `openbindings.binding-invoker.invokeBinding` for a kind
claims it can attempt invocation for that kind. Under the same configuration,
`can_act_on(kind)` should then return true. An omitted kind or support key makes
no claim. A provider may invoke kinds it never lists or describes. Selection
consults `can_act_on` directly. Whether a particular call succeeds also depends
on the binding, reachability and credentials.

The listing and description below share their support list. `pull` and `invoke`
disclosures are present exactly when their operation keys are supported.
Disclosures describe what happens and whether it runs something on the host that
source or binding data names. Starting a command to list MCP tools has
`pull.executes: true`; making an HTTP request to an already running service has
`invoke.executes: false`. Network access alone is not execution in this disclosure.
The application decides whether to authorize execution. Listing and describing
perform no operation under the kind.

Build both with the typed builders. `KindSummary::builder` and
`KindDescription::builder` check exactly what decoding the published JSON checks,
so a repeated claim or a claim without its disclosure fails at `build()` with the
same `CarrierError` a decoder reports. `SourceEntry::new` and
`CheckRejection::new` do the same for a source checker's answers.

<!-- guide:describe -->
```rust
use openbindings_kind_description::{
    DescribeKindRequest, InvokeDescription, KindDescription, KindDescriptor, KindSummary,
    PullDescription,
};

const SUPPORTS: [&str; 2] = [
    openbindings_invocation::INVOKE_BINDING,
    openbindings_source_pull::PULL_SOURCE,
];

impl KindDescriptor for Memory {
    type Error = AdapterError;
    type List<'a> = Ready<Result<Vec<KindSummary>, Self::Error>>;
    type Describe<'a> = Ready<Result<KindDescription, Self::Error>>;

    fn handle_list_kinds(&self, _: CancellationToken) -> Self::List<'_> {
        ready(Ok(vec![
            KindSummary::builder(KIND)
                .supports(SUPPORTS)
                .build()
                .unwrap(),
        ]))
    }
    fn handle_describe_kind(
        &self,
        request: DescribeKindRequest,
        _: CancellationToken,
    ) -> Self::Describe<'_> {
        if request.kind().as_str().as_deref() != Some(KIND) {
            return ready(Err(AdapterError("unsupported kind")));
        }
        let description = "Echo exact JSON through a local channel.";
        let invoke = "Echoes each input until input closes.";
        let pull = "Reads a fixed local inventory.";
        ready(Ok(KindDescription::builder(KIND, description)
            .supports(SUPPORTS)
            .invoke(InvokeDescription::new(invoke, false).unwrap())
            .pull(PullDescription::new(pull, false).unwrap())
            .source_data(json(r#"{"type":"object","properties":{"channel":{"const":"local"}},"required":["channel"],"additionalProperties":false}"#))
            .binding_data(json(r#"{"type":"object","properties":{"mode":{"const":"echo"}},"required":["mode"],"additionalProperties":false}"#))
            .build()
            .unwrap()))
    }
}
```

This example host requires its kind implementation to list and describe every kind it can
invoke. The test checks that host policy through the public APIs. It includes
the host's known kinds and one unknown kind.

<!-- guide:agreement -->
```rust
#[tokio::test]
async fn routing_agrees_with_published_invocation_support() {
    use kind_adapter::{KIND, Memory};
    use openbindings_invocation::{CanActOnKind, CancellationToken};
    use openbindings_kind_description::{DescribeKindRequest, KindDescriptorExt};

    use openbindings_invocation::INVOKE_BINDING as INVOKE;
    let adapter = Memory; // One configuration for all three queries.
    let kinds = adapter.list_kinds(CancellationToken::new()).await.unwrap();
    let names: Vec<_> = kinds
        .iter()
        .map(|summary| summary.kind().as_str().unwrap())
        .collect();
    // Include the implementation's known routing kind even if a broken listing omits it,
    // and a negative case outside its inventory.
    for kind in names
        .iter()
        .map(|name| name.as_ref())
        .chain([KIND, "example.unknown@1"])
    {
        let listed = kinds.iter().any(|summary| {
            summary.kind().as_str().as_deref() == Some(kind)
                && summary.supports().any(|operation| operation == INVOKE)
        });
        let description = adapter
            .describe_kind(
                DescribeKindRequest::new(kind).unwrap(),
                CancellationToken::new(),
            )
            .await;
        let described = match description {
            Ok(description) => {
                assert_eq!(description.kind().as_str().as_deref(), Some(kind));
                description.supports().any(|operation| operation == INVOKE)
            }
            Err(_) => {
                assert_eq!(kind, "example.unknown@1");
                false
            }
        };
        assert_eq!(adapter.can_act_on(kind), listed);
        assert_eq!(adapter.can_act_on(kind), described);
    }
}
```

Data schemas must actually describe the forms the kind accepts. Carrier
constructors check that these schemas are objects or booleans, but do not prove
JSON Schema validity. For example, an object containing `"type":5` is not
rejected on that basis. Test descriptions against your own admission rules.
Omitted `data` and explicit JSON null are different; this kind accepts neither.

Applications can check proposed data with the usual evaluator seam: supply a
description's `source_data()` or `binding_data()` value as an `ExternalSchema`
under a URI the caller chooses, build `ExternalSchemas`, then call
`resources.prepare(uri, &evaluator)`. That URI is the resource's retrieval identity
for relative references and diagnostics; its own `$id` governs when present.
Put referenced resources in the same set. Preparing the resource as its own root
preserves its `#/$defs/...` and `{"$ref":"#"}` meaning. Handle preparation failures
separately from data value outcomes. This does not construct an `openbindings::Schema` or
require a synthetic OBI.

`SourceChecker` is optional. The compiled
[KindCatalog checker](../examples/source-pull-consumer/src/kinds.rs)
implements it for two local kinds. Its hook accepts a
`CheckSourceRequest` containing `{kind, data?, context?}` and returns a
`CheckResult` or `CheckFailure`. A `CheckResult::Checked` carries the source
entry the kind stands behind, possibly completed or normalized as its rules
allow. It excludes the request's context. It changes no document and performs none
of the source's operations. Disclose any execution needed to check it before
the application calls `check_source`. The SDK checks carrier size and matching
request/response kinds; availability, trust and kind-specific validity remain
the kind's and application's responsibilities.

For example, checking `{"kind":"example.fixed@1"}` accepts
`{"kind":"example.fixed@1","description":"Checked local fixture source."}`.
Invalid embedded catalog data returns `CheckResult::Rejected` with the fixed
code `example.invalid-source` and fixed message
"The proposed source does not have this local kind's catalog carriage."
The checker constructs the entry from `kind`, optional `data` and its own
`description`; request `context` remains separate and is never copied back.
Its description says `check.executes: false` because it only reads supplied data.
A check that starts a source-named command must instead disclose `true`, even
though checking still must not perform the source's operations. The example's
[checker tests](../examples/source-pull-consumer/tests/checker.rs) exercise these
accepted and rejected entries through `check_source`.

## Stage 3: pull the source

Pull observes one source and projects what it offers into additions plus a
report against the original conformant document. It does not invoke the source's
operations. A kind can read embedded source data or use host transport to read
what the data names. Disclose execution needed to read the source with
`pull.executes`.

This small implementation compares absent or Boolean schema slots: absent
equals absent and differs from a Boolean schema. It leaves object-schema
comparison unsupported because profile normalization can fail, even when the
other slot is absent. It resolves `echo` through aliases, reports the existing
operation's key on reuse, and reports a conflict
when that operation has Boolean schemas. Object schemas instead produce an
implementation-unsupported omission or an unassessed existing entry. It accounts
for each existing binding of the pulled source. A recognized binding with
added Boolean operation schemas is stale
and gets a removal proposal. Unrecognized binding data is unmatched.

In the [Report contract](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/source-puller/README.md#report),
omitted `item` labels are `operations/<key>` or `schemas/<key>` using offered
keys; `existing` uses document keys in those forms, or
`operations/<key>/input` or `operations/<key>/output` for identifier declarations. In
`existing`, `through`, `references` and `alsoIdentifies`, a tilde in a key is written `~0`
and a slash `~1`. An `item` carries the key as it is. A conflict
carries `offered`, the operation shape or schema at `existing`; when they read
the same but differ behind references, `through` names `schemas/<key>` or
`operations/<key>/input` or `operations/<key>/output`. The compiled
[schema report](../examples/source-pull-consumer/tests/schema_report.rs) shows
current and stale schemas, a source entry, and such a conflict through a checked pull.

<!-- guide:pull -->
```rust
use openbindings_source_pull::{PullFailure, PullOutcome, PullRequest, PullResult, SourcePuller};

impl SourcePuller for Memory {
    type Error = AdapterError;
    type Pull<'a> = Ready<Result<PullOutcome, PullFailure<Self::Error>>>;

    fn handle_pull_source(&self, request: PullRequest, _: CancellationToken) -> Self::Pull<'_> {
        ready(
            pull(&request)
                .map(PullOutcome::Pulled)
                .map_err(PullFailure::Operational),
        )
    }
}

fn comparable(operation: &openbindings::Operation) -> bool {
    // Full profile normalization can fail even when the offered slot is absent.
    // This kind implementation compares only absent or Boolean schemas.
    operation
        .input()
        .into_iter()
        .chain(operation.output())
        .all(|schema| schema.json().view().as_bool().is_some())
}

fn pull(request: &PullRequest) -> Result<PullResult, AdapterError> {
    let interface = request.interface();
    let source = interface
        .source(request.source())
        .ok_or(AdapterError("missing source"))?;
    if !source_ok(&source) {
        return Err(AdapterError("unsupported kind or source data"));
    }
    let mut existing = Vec::new();
    let mut bound = false;
    for binding in interface.bindings().into_iter().flatten() {
        if binding.source_key() != request.source() {
            continue;
        }
        let recognized = matches(binding.data(), r#"{"mode":"echo"}"#);
        bound |= recognized;
        let operation = binding.operation();
        let mut remove = Vec::new();
        if operation.input().is_some() {
            remove.push(string("input"));
        }
        if operation.output().is_some() {
            remove.push(string("output"));
        }
        let mut entry = BTreeMap::from([("binding", string(binding.key()))]);
        let status = if !recognized {
            "unmatched"
        } else if !comparable(&operation) {
            entry.insert("reasonCode", string("example.memory.object-schema"));
            entry.insert(
                "message",
                string("This kind implementation does not compare object schemas."),
            );
            "unassessed"
        } else if remove.is_empty() {
            "current"
        } else {
            // This fixed protocol offers no schemas. Removal is an explicit proposal.
            entry.insert("change", string("dangerous"));
            entry.insert(
                "proposal",
                object([("remove", JsonValue::from_serializable(&remove).unwrap())]),
            );
            "stale"
        };
        entry.insert("status", string(status));
        existing.push(JsonValue::from_serializable(&entry).unwrap());
    }
    let mut additions = json("{}");
    let mut added = Vec::new();
    let mut omitted = Vec::new();
    if !bound {
        let operation = interface.operation_identified_by("echo");
        if let Some(operation) = &operation
            && !comparable(operation)
        {
            omitted.push(object([
                ("status", string("implementation-unsupported")),
                ("reasonCode", string("example.memory.object-schema")),
                (
                    "message",
                    string("This kind implementation does not compare object schemas."),
                ),
                ("item", string("operations/echo")),
                (
                    "existing",
                    string(&format!("operations/{}", operation.key())),
                ),
            ]));
        } else if let Some(operation) = &operation
            && (operation.input().is_some() || operation.output().is_some())
        {
            // Absent schemas differ from present schemas, even a Boolean true schema.
            omitted.push(object([
                ("status", string("conflict")),
                ("reasonCode", string("example.memory.schema-conflict")),
                (
                    "message",
                    string("The existing operation declares schemas."),
                ),
                ("item", string("operations/echo")),
                (
                    "existing",
                    string(&format!("operations/{}", operation.key())),
                ),
                ("offered", json("{}")),
            ]));
        } else {
            let key = format!("echo.{}", request.source());
            if interface.binding(&key).is_some() {
                return Err(AdapterError("generated binding key is occupied"));
            }
            let operation_key = operation.as_ref().map_or("echo", |value| value.key());
            let binding = object([
                ("operation", string(operation_key)),
                ("source", string(request.source())),
                ("data", json(r#"{"mode":"echo"}"#)),
            ]);
            let bindings = object([(&key, binding)]);
            additions = if operation.is_some() {
                object([("bindings", bindings)])
            } else {
                object([
                    ("operations", json(r#"{"echo":{}}"#)),
                    ("bindings", bindings),
                ])
            };
            let mut entry = BTreeMap::from([
                ("binding", string(&key)),
                ("operation", string(operation_key)),
            ]);
            if operation.is_some() {
                entry.insert("reused", json("true"));
            }
            added.push(JsonValue::from_serializable(&entry).unwrap());
        }
    }
    PullResult::from_json(object([
        ("additions", additions),
        (
            "report",
            object([
                ("exhaustive", json("true")),
                ("added", JsonValue::from_serializable(&added).unwrap()),
                ("existing", JsonValue::from_serializable(&existing).unwrap()),
                ("omitted", JsonValue::from_serializable(&omitted).unwrap()),
            ]),
        ),
    ]))
    .map_err(|_| AdapterError("invalid generated pull result"))
}
```

This example fails the pull with a native error if its generated binding key
is occupied. A larger kind implementation needs a naming policy that can represent such
cases. The fixed operation name comes from the source's inventory, never from
the destination document. `openbindings::is_valid_name` checks names before you author
them; a protocol method such as `math/add` is not a valid operation key. Define
a stable mapping from protocol names and retain the protocol address in binding
data. See the [larger pull example](../examples/source-pull-consumer/README.md)
for nontrivial schema comparison and reconciliation.

## Source data, binding data and exact values

Source data describes the common source, such as an embedded catalog or an
address. Binding data describes the realization of one operation within that
source, such as its target and adaptation rules. Only the kind defines their
meaning. The document validator checks their JSON and the surrounding document.
No automatic source check or data-schema evaluation happens before invocation
or pull. Validate what you need in each hook, sharing that logic where useful.

Keep exact values as `JsonValue`. `JsonValue::parse` preserves number tokens,
including integers wider than binary64. `JsonValue::from_serializable` now
supports nested exact values in maps, arrays and serializable structs; the
`object` helper above uses that route. It checks unique members and limits,
with a recursive conversion ceiling of 128 containers. The exact parser has
separate limits. Avoid converting exact values through `serde_json::Value` or
`serde_json::json!`, which can lose wide-number precision. When working with
already encoded JSON, parse those bytes directly.

### Caching kind data

`Source::data()` clones a `JsonValue` handle, not its text. Retain that handle
and use `data.text()` as a cache key without a `String` copy. Shared snapshots
can first compare retained byte slices with `std::ptr::eq`; separately parsed
snapshots need content comparison. Keep the owning handle alive while using
that identity. Bound cache retention, include relevant configuration in the key,
and honor current limits on hits as well as misses. The
[cache-handle test](../examples/kind-adapter/tests/exact_data.rs) shows the
shared text through the public API.

### Reading exact JSON

`JsonValue::view()` gives a borrowed, cheap `JsonRef`. Use `get("field")` for
an object member and `at("/items/0")` for a JSON Pointer. `members()` iterates
`JsonMember { name, value }`; `elements()` iterates array values. Both return
`None` for the wrong container type. `number_text()` and `text()` borrow exact
number tokens and JSON spelling without floating-point conversion.
`as_number()` returns a `JsonNumberRef` that compares values exactly, reads an
`i64` or `u64` only when the value is that integer, and writes the value's one
plain decimal numeral with `canonical_text(max_len)`, for a protocol that needs
one spelling per number.
`as_str()` returns scalar text only: it is `None` for a non-string or a string
with unpaired UTF-16. Use `as_string()` to distinguish those cases and
`JsonStringRef::utf16_units()` when the protocol can preserve unpaired units;
otherwise reject them with fixed diagnostics. Member names follow the same rule.

`JsonRef::to_owned()` retains a `JsonValue` without reparsing, keeping the whole
source arena alive even for a small subtree. It does not detach that subtree's
storage. For a scalar `String`, use `as_str().map(Cow::into_owned)` after deciding
how the protocol treats unpaired units. The
[navigation example](../examples/kind-adapter/tests/exact_data.rs) compiles these
calls, including a wide number and an unpaired string.

These types are publicly re-exported. `cargo doc --no-deps -p openbindings -p <role crate>`
renders their full rustdoc pages, including `JsonRef`, `JsonMember` and
`JsonStringRef`; for example, use `openbindings-kind-description` as the role
crate. Open `target/doc/openbindings/index.html` and follow the type links.
See also the [API reference](api-reference.md).

### Schemas extracted from protocol artifacts

An OpenAPI, AsyncAPI or MCP artifact is not itself a JSON Schema resource.
A reference such as `https://example.test/openapi.json#/components/schemas/Node`
has undefined results under
[specification section 7.5](https://github.com/openbindings/spec/blob/3d58b8da34b8c6ee396778588bc609eaec3d394a/openbindings.md#75-notes-and-examples-informative).
Extract and translate the schema before the SDK evaluates or references it.
Two routes are shown in the compiled
[schema placement example](../examples/kind-adapter/tests/exact_data.rs):

- **Use its OBI position.** Put the definition at `schemas.Node`; change the
  operation's reference to `{"$ref":"#/schemas/Node"}`. A standalone self-reference
  `{"$ref":"#"}` becomes `{"$ref":"#/schemas/Node"}`; `#/$defs/Part` becomes
  `#/schemas/Node/$defs/Part` when that definition stays inside Node.
- **Give it an absolute resource identity.** Put
  `{"$id":"https://example.test/schemas/node", ...}` at `schemas.Node` and use
  `{"$ref":"https://example.test/schemas/node"}` from the operation. Its local
  `{"$ref":"#"}` and `#/$defs/Part` still resolve within that resource. A
  standalone schema can also be registered as `ExternalSchema { uri, document }`
  in `ExternalSchemas` and prepared by that resource URI.

Preserve existing resource identities and reference scope, and make referenced
resources available. Adding an `$id` alone does not repair an artifact-relative
`#/components/schemas/...` reference. Rewrite only schema positions, including
schemas of properties named `const`; never rewrite instance data inside `const`,
`enum` or examples just because it contains a member named `$ref`.

Hoist a recursive definition to a document-level `schemas` entry and include
that entry in the pull report, so reuse and existing-entry comparison can account for its
references as leaves. A target inside an operation's own `$defs` is not the
operation's input/output slot and has no separate report entry. The same accounted-reference rule governs reuse: compare the offered operation
and existing operation under the report accounting. Following an unaccounted reference compares the recursive targets by normalized
structure. An unguarded cycle or a merge through a cycle still fails normalization.

An application that keeps context keys it by the exact source entry: source key,
kind and exact data, with absent data distinct from JSON null. Changing any of
these starts with no kept context; acquire what the producer asks for again.

Secrets never go in documents or diagnostics. Keep credentials and approvals
in separately supplied `Context`, or host configuration with a clear
lifetime. Do not copy context into source data, binding data, reports,
descriptions, messages, error codes or error data. Redacted SDK `Debug` output
does not sanitize your own logs or serialization.

## Report failure at the right boundary

Invocation returns `InvocationError`: a nonempty code and optional portable
application data. `InvocationError::new` preserves unknown codes and distinguishes
absent data from JSON null. Define stable, fixed kind-specific codes for wrong
kind or unreadable data if the kind needs them. There is no universal wrong-kind
or invalid-kind-data code. This example uses `example.memory.invalid-data`.
Use `ERR_EXECUTION_FAILED` when no more specific governed meaning applies.

| Code | kind implementation obligation |
| --- | --- |
| `CONTEXT_REQUIRED` | Supply a valid challenge, before every output and every observable effect of the requested operation. |
| `ERR_REFUSED` | Assert no observable operation effect occurred. Use `InvocationError::refused()` only when that is true. It may carry a reason whose shape the source's kind defines, using `InvocationError::new("ERR_REFUSED", Some(reason))`. The reason repeats no document values, but a message that the document's author wrote for the caller is not one. |
| `ERR_CANCELLED` | Report caller cancellation, without promising rollback or remote termination. |
| `ERR_EXECUTION_FAILED` | Report failure with no cause, retry or dispatch-state claim. |
| `ERR_TRANSPORT_CLOSED` | The outer invocation transport ended before its terminal arrived. An ordinary underlying protocol failure does not automatically have this meaning. |
| `ERR_FRAME_PROTOCOL` | Report a malformed or invalid invocation frame sequence. |
| `ERR_BINDING_NOT_FOUND` | The named binding is absent; the checked call handles this. |

A kind implementation must not return the operation-invoker-owned codes
`ERR_OPERATION_NOT_FOUND` or `ERR_BINDING_SELECTION_REQUIRED`. Checked invocation
replaces these with `ERR_EXECUTION_FAILED` and records a local boundary finding.
The SDK cannot prove a no-effects claim. It also does not reject a kind implementation's
unsupported claim of cancellation, so test that your mapping is truthful.

Use `ContextChallenge::try_from` on an exact `{message, schema}` object and
`InvocationError::challenge` for missing binding context. The schema is an
object-form schema for the next attempt's context; mark secret properties
`writeOnly`. The challenge is a request, not permission to release credentials.
Use titled `oneOf` branches for alternatives and the optional `oauth2` annotation
on an access-token property, as the pinned context interface defines in
[the challenge](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/context/README.md#the-challenge)
and [the annotation](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/context/README.md#the-oauth2-annotation).
The application acquires values, decides whether to disclose them and starts a
new attempt. The SDK never acquires context or retries for you.

A provider that makes no prediction can use the one-line body
`ready(Ok(None))` with `Ready<Result<Option<ContextChallenge>, InvocationError>>`.
The [binding-invoker interface](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/binding-invoker/README.md)
states that `null` is always conformant, even when invocation will need context.
`None` means no prediction; it does not promise that invocation will proceed.

Preflight returns `Ok(Some(challenge))` when it predicts
context requirements. Returning a `CONTEXT_REQUIRED` error there is invalid and
becomes `ERR_EXECUTION_FAILED`. Checked invocation similarly rejects a challenge
after output. The kind implementation must enforce the before-effects guarantee itself.

Native transport errors, exception text, stacks, headers, protocol envelopes and
raw debugging evidence stay outside portable invocation error data unless a
governing rule explicitly defines them as application data. Use fixed safe codes;
keep native evidence within host-controlled diagnostics, excluding secrets.
`InvocationError` has no portable message field. Its `Display` and `Debug` print
only governed codes by name and hide unknown codes and all data. Read `code()`
explicitly for a provider-defined code. Do not embed user values in codes.

To explain a failure to the local host, call
`io.report_diagnostic(Arc::new(reason))` before returning the portable error.
The kind defines the type of `reason`. Implement `std::error::Error` and give
its `Display` a sentence for people that holds no credential and nothing the
kind retrieved, so a host can show or log it. Expose a native cause through
`source()`. A host that knows the kind can use `downcast_ref` to read typed
facts. Keep anything the kind retrieved in a bounded, typed field that the host
redacts before logging or sharing it. For example, the OpenAPI kinds let an
implementation give its host a failed response's status, `Retry-After` value
and bounded content (OA31-134); those facts belong to that kind's type, not to
the SDK.

After `io.split()`, either half can call `report_diagnostic`. Each report
replaces the previous one until the attempt settles. The host can read it
immediately through `call.control().diagnostic()` and keep that control to
read it after the terminal. Only the local host receives the diagnostic.

Pull and check answer with `PullOutcome::Challenge` or
`CheckResult::Challenge` when the source requires context. Both carry a
`ContextChallengeResult` with the shared `{challenge}` shape. A rejected source
check answers with `CheckResult::Rejected`, carrying `{rejection: {code, message}}`.
A native failure to complete uses `PullFailure::Operational` or
`CheckFailure::Operational`. Queries use their associated native error type.
`PullError` and `KindError` distinguish provider failures from local SDK checks.
A pull request's optional `keyPrefix` is available as `request.key_prefix()`.
The puller applies it to projected keys and their references before comparing
with the document. SDK wrapper `Display` prints its own layer and
exposes a native error through `source()` when it implements the corresponding
Rust trait. `Debug` hides payloads. Apply the application's disclosure policy
before printing native errors or chains; native formatting is provider-owned.

## Streaming output and input

`ProviderIo::send(value).await` emits one output; `next().await` receives one
input. Echo uses both repeatedly. A protocol can emit many outputs for one
input, consume many inputs, or close its input while continuing output. Use
`close_input()` to decline more input. Consumers can then receive
`OutputEvent::InputClosed` while output continues; see
[invocation](invocation.md#driving-closure-and-cancellation). `ProviderIo::split` gives independent
`ProviderInput` and `ProviderOutput` handles when the directions need separate
polling; the input handle also implements `futures_core::Stream`.

Always await sends and respect backpressure. Do not collect an unbounded result
stream before sending it. A pending send dropped before commitment does not
commit its value. Late failure leaves already delivered outputs in place. Only
the terminal `Complete` establishes success; `Error` establishes failure.

On the application side, only the output handle drives the kind implementation. Poll input submission and output consumption concurrently. Awaiting a send
while leaving output unpolled can stall the call. Closing input drains accepted
values; dropping output, or input that is still open, cancels the attempt. A kind
implementation therefore never reads broken-off input as finished input.
A successful input send means queue
acceptance, not processing. `InvocationControl::undelivered_inputs()` reports
accepted inputs never received by the kind implementation after settlement.

Default `InvocationLimits` allow one queued input, four queued outputs and
64 KiB for an encoded terminal error or advisory challenge. `max_value_bytes`
is `None` by default, so no extra size cap applies to already parsed values.
Set it explicitly when needed. An oversized error becomes
`ERR_EXECUTION_FAILED`; retain `call.control()` or `output.control()` to inspect
`boundary_failure()`. This finding stays local to the caller.

## Cancellation and cleanup

When a checked call observes cancellation, the kind implementation future is dropped and
never polled again. The SDK owns that race; the hook does not need to race its
token around each await. Async cleanup inside that future cannot run afterward.
Do not await `control.cancelled()` and then expect to await a cancel message or
flush a transport there. Synchronous `Drop` can release resources held by the
future. Dropping invocation output also releases the driver and kind implementation future.
Pull, description, check and preflight calls follow the same future-drop model.

The token passed to a hook belongs to that attempt. Invocation, preflight, pull,
description and source-check cancellation revoke it before releasing pending
provider work. None of these drops cancels the caller's token. The token
is useful for independently polled or detached work and for synchronous loops
that periodically test `is_cancelled()`. Those loops must still yield if the
host needs other tasks to run. The token cannot interrupt arbitrary synchronous
code, undo effects or guarantee remote cancellation. If a protocol requires an
async cancellation exchange, arrange host-owned work whose lifetime outlives
the dropped attempt and define its own cleanup policy.

The compiled [cleanup recipe](../examples/kind-adapter/tests/cleanup.rs) keeps a
synchronous guard in the provider future. Before work starts, the host supplies
an executor handle and ownership for cleanup. On drop, the guard moves the close
handle or connection into that owner's work: send a WebSocket close frame, reset
an HTTP/2 stream, or send an MCP cancellation notice. Disarm such a guard after
normal protocol completion. Cleanup has its own bounds and may fail; cancellation
does not certify that the peer received it.

If a transport task takes `ProviderInput`, dropping the invocation future no
longer drops that input. Pass the hook's cancellation token to the independently
polled task and stop it when the token is revoked; this token exists for exactly
that ownership split. The recipe tests cancellation while caller input stays
open. Its native cleanup uses a runtime task. A Worker uses host-owned local
work instead, such as a cleanup queue polled outside the attempt and kept alive
by the event context's `waitUntil` facility where available. An abort handle may
also signal the host transport synchronously. Dropping a local future alone
cannot keep an async close alive.

A caller ending a subscription by cancellation receives `ERR_CANCELLED` as the
normal ending of that choice. Outputs already committed still arrive before the
terminal when the caller continues draining output. Dropping output abandons that
drain; cancellation does not turn into `Complete`.

## Send and Wasm hosts

The interface traits impose no `Send` or `Sync` requirement on kind implementations, errors
or associated futures. This example chooses a boxed `+ Send` invocation future
on native targets and a local box on `wasm32`.
Concrete checked calls preserve `Send` when their captured kind implementation, future and
other state allow it. A thread executor may additionally require `Send` and
`'static`; satisfy those through ownership and composition, not a new SDK bound.

A local kind implementation can hold `Rc`, browser handles or other `!Send` state and use
`Pin<Box<dyn Future<Output = ...> + 'a>>`, without `+ Send`, for its associated
future. Poll it on a local executor. That choice erases `Send` even when a
particular native transport happens to be thread-safe. There are three useful
choices: always box with `Send` when supported; always use a local box; or expose
a named concrete future type that retains conditional `Send` from its fields.
The associated future slot cannot use unstable `impl Trait` in an associated
type on this SDK's stable Rust baseline. One local box in an erased multi-kind
host forces that host's shared future type to be local as well.

The compiled [generic transport example](../examples/kind-adapter/tests/transport.rs)
shows both shapes:

- `Transport::Exchange<'a>` borrows its transport under `Self: 'a`. The kind implementation's
  named `Exchange<T::Exchange<'a>>` future preserves conditional `Send` from its
  fields, with no `T: 'static` or separate `Fut: 'static` requirement.
- `Callback<S>` with `S: Fn(ProviderIo, CancellationToken) -> Fut` needs
  `Fut: 'static` for its borrowed boxed invocation future: `Self: 'a` constrains
  `S`, but cannot imply `Fut: 'a` for that separate parameter. This example uses
  `S: Sync`, `Fut: Send + 'static` and a `+ Send` box. Removing `Send` from the box
  loses it permanently, even if that particular callback returns a Send future.

For a host that spawns across threads, choose the named future with Send
transport state, or require Send at the boxed transport boundary and throughout
the kind implementation. Pass owned providers (often `Arc`) into spawned work to satisfy the
executor's lifetime requirements. For a Worker with local host handles, use the
same lifetime-generic seam with a local transport future, or a local box when
conditional Send is unnecessary. A target-specific alias that adds `Send` on
native targets and omits it on `wasm32` is another explicit policy; neither the
SDK nor the Wasm target chooses that policy for you. See `InvokeFuture` in the
[compiled kind implementation](../examples/kind-adapter/src/lib.rs).

`wasm32-unknown-unknown` does not itself require a `!Send` kind implementation. The plain
in-memory example could keep its `+ Send` future there. A browser or Workers transport
can use local futures for its host handles. Supply that transport through kind implementation
configuration, for example a generic transport type or host callback that
returns a local future. The kind implementation translates protocol requests and values;
the host performs permitted I/O. Assume no threads, native sockets or file
system. The SDK chooses no host transport or task-spawning mechanism.
a kind implementation generic over a transport documents which peer-response bounds its
transports must enforce, since only the transport can bound what it receives.

A Wasm build alone does not establish that an artifact will instantiate in a
particular host. Dependencies can introduce wasm-bindgen imports. A browser
integration should supply its generated glue; a Workers integration needs a
compatible module and host imports. Inspect imports and test the actual host.
This example's check builds Wasm but does not run browser or Workers transport.

## A host with two kinds

The [two-kind host](../examples/kind-adapter/tests/two_kinds.rs) registers the
memory kind implementation and a second local notice kind, then describes, checks, pulls,
preflights and invokes through public checked APIs. It includes:

- The SDK's boxed role twins, one slot type for every kind:
  `LocalBoxKindDescriptor`, `LocalBoxSourceChecker`, `LocalBoxSourcePuller` and
  `LocalBoxBindingInvoker`. The role traits' lifetime-generic associated futures
  prevent trait objects, so each twin implements its role trait with a boxed
  future and the checked calls work over it unchanged. This host polls on one
  thread. For a host that spawns across threads, `BoxKindDescriptor`,
  `BoxSourceChecker`, `BoxSourcePuller` and `BoxBindingInvoker` take only `Send`
  futures and are `Send + Sync` themselves. Each call through a twin allocates its
  future once; a statically linked host can instead dispatch through its own enum.
- A [`KindFault`](../examples/kind-adapter/tests/host/fault.rs) newtype implementing
  `Error` with fixed formatting and `source()` pointing to the native error. A twin
  takes the function that maps each kind's native error to the host's, here
  `KindFault::new`. `Box<dyn Error>` itself does not implement `Error` for the
  generic wrapper bounds. The test follows the source chain back to the kind implementation's
  error.
- A [registry and router](../examples/kind-adapter/tests/host/registry.rs) keyed
  by exact kind string. This host requires listing and description `supports`
  to match the registered roles and `can_act_on` before registration. Invocation forwards
  the selected hook with the existing `ProviderIo`.
- A [context store](../examples/kind-adapter/tests/host/context.rs) keyed by
  `(source key, kind, exact source data)`, retaining the data handle and
  distinguishing absent data from null. Changing a source's destination under
  the same key must not release previously stored context to it. The host does
  not interpret the data. When the host deliberately adopts a checked entry
  completed using that context, it can explicitly carry the context to the new
  entry; arbitrary document edits must not do so.

This is example host policy, not an SDK registry. Its local future type accepts
local kind implementations; a host that spawns across threads needs Send twins and bounds on
each forwarded associated future, as described above.

## Pull reports beyond the example

A `PullResult` must contain `additions` and `report`. Each additions map
(`operations`, `schemas`, `bindings`) is optional. The report requires
`exhaustive` and `added`; `existing` and `omitted` are optional. A non-exhaustive
report requires a `limitation` with nonempty `code` and `message`; an exhaustive
one must omit it.

Every added key must be new in its map. Operation keys must also avoid existing
aliases. Added bindings name the pulled source. Each has exactly one `added`
report entry naming its binding and operation by key. `reused: true`
means that operation existed and offered input and output compare identical
under the schema-comparison profile. Check all offered identifiers against keys
and aliases; more than one existing operation is a conflict. Do not rename an
offered operation or reshape its schemas to evade a collision.

Whenever a pull offers schemas, use the
[comparison companion](../crates/openbindings-schema-comparison/README.md):
exact JSON equality would falsely report an author's added description as drift.
The [compiled schema report](../examples/source-pull-consumer/tests/schema_report.rs)
uses `ComparisonContext::new(offered_root).schema(offered_schema)` with an
OBI-shaped root containing the offered `operations` and `schemas`, so its own
`#/schemas/...` references resolve against the offering, not the destination.
An exact `JsonValue` root suffices; no temporary validated `Document` is needed.
An arbitrary non-OBI object's `schemas` member is data, not a schema position.
Comparison inability is neither equality nor difference. Report an omitted
new offering as `implementation-unsupported` and a corresponding existing entry
as `unassessed` when you cannot judge it. Do not add a duplicate binding for a
current, stale or unassessed one. Schema and identifier conflicts belong in
`omitted` as `conflict`, carrying `existing` and `offered` evidence.

Match an existing binding to an offering by stable protocol identity, such as
an operation id or a fully qualified method name, never by array or iteration
position. Inserting an offering ahead of another must not create a second binding
for an operation already bound. The source-puller contract forbids that duplicate;
the SDK cannot detect it because it does not interpret binding data. The
[reordering test](../examples/source-pull-consumer/tests/identity.rs) inserts a new
offering before two existing ones and adds only the new identity.

Account for every existing binding naming the source, every schema the source
offers under an existing key, and the source itself when there is something to
report. `current` means the kind would write it unchanged; schema annotations
stripped by the comparison profile do not make it stale. `unmatched` means
nothing read corresponds to it; a partial read does not prove removal.
`unassessed` requires `reasonCode` and `message` and is no reason to delete it.
`stale` requires a proposal and a `breaking`, `dangerous` or `non-breaking`
change judgment. Use `dangerous` when classification is uncertain.

Source and binding data compare as JSON values. Reuse and existing-entry schema comparison
both need report context: a reference to a target accounted for by the report
stays a leaf, so its target's drift is reported once at that target. Other
references are followed; a difference only through a target the report does not
account for makes the entry unassessed. Use the comparison companion's
`identical_with_references(left, right, accounted_for, limits)` with a callback
that identifies targets your report accounts for. Its `ReferenceContext` exposes
`spelling()`, the original `schema()`, `resource()` and `base()`, so accounting can
distinguish equal spellings in different resources. It preserves same-spelled
accounted references as leaves and keeps their siblings and containing allOf
unmerged. If it returns false, compare again with `&|_| true`: a true answer then
means the entry differs only behind unaccounted targets, so report `unassessed`.
A normalization failure also provides no identity answer. Use
`identical_with_references_and_control` when cooperative cancellation is needed.
The larger pull example demonstrates these calls; the minimal example has no
references.

Binding proposals can change binding `data` and the operation's `input` and
`output`, or remove those slots with a nonempty `remove` array. Source proposals
can replace `data` or remove it with `remove: ["data"]`. A field cannot be set
and removed in the same proposal. Omission leaves a field unchanged; `data:null`
sets JSON null. Schema proposals carry `{schema}`. A proposal cannot
overwrite author-owned descriptions, aliases, preferences, idempotence or other
annotations. Unknown metadata does not propose an edit.

`omitted` distinguishes `excluded` under an identified kind rule, `invalid`
source content, `implementation-unsupported`, and `conflict`. An implementation
restriction is not a kind exclusion. `lossy` on an added entry is a nonempty
array of `{reasonCode, message, details?}` disclosures, one per fidelity loss.
Disclosure does not excuse an unsound binding. Report messages and details must
exclude secrets.

`report().is_complete()` means exhaustive, with no implementation-unsupported
omission and no unassessed existing entry. Conflicts, invalid or excluded items,
and disclosed losses do not make that condition false. The application can
require more. Completion is a producer claim, not proof of availability or
truthfulness.

### What goes in `uses`

On an added entry, `uses` lists the other additions the binding's data needs.
On a binding proposal, it lists the additions the proposed `data` needs. Use
`schemas/<key>`, `operations/<key>` or `bindings/<key>` labels, each naming an
addition, without duplicates or the binding itself. Only the kind can read those
needs inside binding data. List those needs and nothing else. Do not list what
a schema reference shows, and do not repeat what another addition needs in turn.

For example, if binding data names `ApiError`, list `schemas/ApiError`. If the
operation's output refers to `User`, and `User` refers to `Address`, leave both
out of `uses`. Their references already show the targets. A schema proposal is
`{schema}` and has no list of needs. An addition may exist for a proposal even
when no added binding needs it.

To keep part of a pull, choose added bindings by their literal keys. A binding
marked `reused` always needs the author's explicit choice, even when taking the
whole result. A `uses` label cannot make that choice. Omit each entry or
proposal that needs an unchosen binding, directly or transitively, and tell the
caller what was left out and why.

For each remaining choice, keep the binding, its operation when added and what
its `uses` names. Do the same for the bindings reached along the way. Follow
schema references through new and existing entries until nothing new comes in.
A `uses` label carries a literal key after its first slash. Escape the key when
making a JSON Pointer. Reference locations already use pointer escapes.

`validate_for` checks the prospective document containing all additions.
Its `references` report follows `$id` and anchors. Validate the actual selection
separately before adopting it.

The three recipes below form one module of the application, separate from the
kind implementation above, and need these imports:

<!-- guide:prelude -->
```rust
use openbindings::{
    ConformantDocument, Edit, JsonValue, ReferenceReport, ReferenceResolution, WorkControl,
};
use openbindings_source_pull::{
    Change, ExistingEntry, ExistingTarget, Proposal, PullLimits, PullRequest, PullResult,
};
use std::collections::{BTreeMap, BTreeSet};

/// What these application functions return on failure.
pub type Error = Box<dyn std::error::Error>;
```

<!-- guide:partial -->
```rust
// After validate_for, every uses label names an addition. Only bindings can
// need other bindings. Propagate each missing choice back through those edges.
fn blocked_bindings(
    result: &PullResult,
    chosen: &[&str],
) -> Result<BTreeMap<String, String>, Error> {
    let mut unknown: BTreeSet<_> = chosen.iter().copied().collect();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut pending = Vec::new();
    for added in result.report().added() {
        let key = added.binding().as_str().unwrap().into_owned();
        if !unknown.remove(key.as_str()) && added.reused() {
            pending.push((key.clone(), key.clone()));
        }
        for label in added.uses().into_iter().flatten() {
            if let Some(needed) = label.as_str().unwrap().strip_prefix("bindings/") {
                dependents
                    .entry(needed.to_owned())
                    .or_default()
                    .push(key.clone());
            }
        }
    }
    if !unknown.is_empty() {
        return Err("a selected binding is not an addition".into());
    }
    let mut blocked = BTreeMap::new();
    while let Some((key, reason)) = pending.pop() {
        if blocked.contains_key(&key) {
            continue;
        }
        for dependent in dependents.remove(&key).into_iter().flatten() {
            pending.push((dependent, reason.clone()));
        }
        blocked.insert(key, reason);
    }
    Ok(blocked)
}

// Keys in uses are literal after the first slash. Escape each key once when
// making a pointer. Reference locations already contain escaped tokens.
fn at(map: &str, key: &str) -> String {
    let token = key.replace('~', "~0").replace('/', "~1");
    format!("/{map}/{token}")
}

/// Keep chosen added bindings and what they reach.
pub fn keep_part(
    result: &PullResult,
    request: &PullRequest,
    bindings: &[&str],
    limits: &PullLimits,
    control: &dyn WorkControl,
) -> Result<ConformantDocument, Error> {
    keep_with_notice(result, request, bindings, limits, control, |notice| {
        eprintln!("{notice}")
    })
}

/// Exclude dependent roots before collecting their operations and other needs.
pub fn keep_with_notice(
    result: &PullResult,
    request: &PullRequest,
    bindings: &[&str],
    limits: &PullLimits,
    control: &dyn WorkControl,
    mut notice: impl FnMut(String),
) -> Result<ConformantDocument, Error> {
    // References resolve in the document holding every addition.
    let everything = result.validate_for(request, limits, control)?;
    let ReferenceReport::Complete { references } = everything.document().references() else {
        return Err("reference inspection stopped early".into());
    };

    let additions = result.additions();
    let is_addition = |pointer: &str| additions.value().value().at(pointer).is_some();
    let blocked = blocked_bindings(result, bindings)?;
    let mut wanted = Vec::new();
    for &key in bindings {
        if let Some(reason) = blocked.get(key) {
            notice(format!(
                "omitted binding {key:?} because reuse of {reason:?} was not chosen"
            ));
        } else {
            wanted.push(at("bindings", key));
        }
    }

    let mut seen = BTreeSet::new();
    while let Some(pointer) = wanted.pop() {
        // A reference into an addition keeps the whole entry.
        let entry = pointer.split('/').take(3).collect::<Vec<_>>().join("/");
        let root = if is_addition(&entry) { entry } else { pointer };
        if !seen.insert(root.clone()) {
            continue;
        }
        // An added binding needs its added operation and what its `uses` names.
        if root.starts_with("/bindings/")
            && let Some(added) = result
                .report()
                .added()
                .find(|added| at("bindings", &added.binding().as_str().unwrap()) == root)
        {
            if !added.reused() {
                wanted.push(at("operations", &added.operation().as_str().unwrap()));
            }
            for label in added.uses().into_iter().flatten() {
                let label = label.as_str().unwrap();
                let (map, key) = label.split_once('/').unwrap();
                wanted.push(at(map, key));
            }
        }
        // Everything this entry refers to, through additions and existing entries.
        let inside = format!("{root}/");
        for reference in &references {
            let from = reference.location.pointer.as_str().unwrap_or_default();
            if let (true, ReferenceResolution::Located { target, .. }) =
                (from.starts_with(&inside), &reference.resolution)
                && target.retrieval_uri.is_none()
            {
                wanted.push(target.pointer.as_str().unwrap().to_owned());
            }
        }
    }

    // `Edit::set` needs its parent, and one batch cannot create a map and fill it.
    let mut document = request.interface().document().clone();
    for map in ["schemas", "bindings"] {
        let prefix = format!("/{map}/");
        let needed = seen
            .iter()
            .any(|pointer| pointer.starts_with(&prefix) && is_addition(pointer));
        if needed && document.value().get(map).is_none() {
            document = document.edit(&[Edit::set(&[map], JsonValue::parse("{}")?)])?;
        }
    }
    let edits: Vec<Edit> = seen
        .iter()
        .filter_map(|pointer| Some((pointer, additions.value().value().at(pointer)?)))
        .map(|(pointer, value)| Edit::set_at(pointer.as_str(), value.to_owned()))
        .collect();
    if edits.is_empty() {
        return Ok(request.interface().clone());
    }
    let edited = document.edit(&edits)?.validate()?;
    edited
        .conformant()
        .ok_or_else(|| "the kept document does not conform".into())
}
```

This walk sets no work limits of its own, which suits a source you trust.

After checking a proposal's needs, copy its permitted fields and remove what
`remove` names. The edit helper below only translates fields. It does not
choose bindings or check dependencies.

<!-- guide:proposals -->
```rust
/// One proposal as document edits: what it carries, copied onto the existing
/// entry, and what its `remove` names. Unknown proposal metadata is not copied.
pub fn proposal_edits(request: &PullRequest, entry: &ExistingEntry) -> Vec<Edit> {
    proposal_writes(request, entry)
        .into_iter()
        .map(|(path, value)| {
            let path: Vec<&str> = path.iter().map(String::as_str).collect();
            match value {
                Some(value) => Edit::set(&path, value),
                None => Edit::remove(&path),
            }
        })
        .collect()
}

fn proposal_writes(
    request: &PullRequest,
    entry: &ExistingEntry,
) -> Vec<(Vec<String>, Option<JsonValue>)> {
    let mut writes = Vec::new();
    let mut write = |path: &[&str], value| {
        writes.push((path.iter().map(|part| (*part).to_owned()).collect(), value));
    };
    match (entry.target(), entry.proposal()) {
        (ExistingTarget::Binding(key), Some(Proposal::Binding(proposal))) => {
            let key: &str = &key.as_str().unwrap();
            let binding = request.interface().binding(key).unwrap();
            let operation: &str = &binding.operation_key();
            if let Some(data) = proposal.data() {
                write(&["bindings", key, "data"], Some(data));
            }
            if let Some(input) = proposal.input() {
                write(&["operations", operation, "input"], Some(input));
            }
            if let Some(output) = proposal.output() {
                write(&["operations", operation, "output"], Some(output));
            }
            for field in proposal.remove().into_iter().flatten() {
                match field.as_str().as_deref().unwrap() {
                    "data" => write(&["bindings", key, "data"], None),
                    field => write(&["operations", operation, field], None),
                }
            }
        }
        (ExistingTarget::Schema(key), Some(Proposal::Schema(proposal))) => {
            let key: &str = &key.as_str().unwrap();
            write(&["schemas", key], Some(proposal.schema()));
        }
        (ExistingTarget::Source(key), Some(Proposal::Source(proposal))) => {
            let key: &str = &key.as_str().unwrap();
            write(&["sources", key, "data"], proposal.data());
        }
        _ => {}
    }
    writes
}
```

For a whole pull, `take_non_breaking_updates` leaves all reuse unchosen.
Use `take_with_choices` to name the reused bindings to keep. Both omit
dependent proposals before combining writes and keep unrelated additions.

<!-- guide:updates -->
```rust
/// Take all eligible additions and non-breaking updates without choosing any reuse.
pub fn take_non_breaking_updates(
    result: &PullResult,
    request: &PullRequest,
    limits: &PullLimits,
    control: &dyn WorkControl,
) -> Result<ConformantDocument, Error> {
    take_with_choices(result, request, &[], limits, control, |notice| {
        eprintln!("{notice}")
    })
}

/// Choose reused bindings by key. Report each omitted binding or dependent proposal.
pub fn take_with_choices(
    result: &PullResult,
    request: &PullRequest,
    chosen: &[&str],
    limits: &PullLimits,
    control: &dyn WorkControl,
    mut notice: impl FnMut(String),
) -> Result<ConformantDocument, Error> {
    let everything = result.validate_for(request, limits, control)?;
    let blocked = blocked_bindings(result, chosen)?;
    let mut edits = Vec::new();
    for (key, reason) in &blocked {
        notice(format!(
            "omitted binding {key:?} because reuse of {reason:?} was not chosen"
        ));
        edits.push(Edit::remove(&["bindings", key]));
    }
    let mut writes: BTreeMap<Vec<String>, Option<JsonValue>> = BTreeMap::new();
    for (path, value) in result
        .report()
        .existing()
        .into_iter()
        .flatten()
        .filter(|entry| entry.change() == Some(Change::NonBreaking))
        .filter(|entry| {
            if let (ExistingTarget::Binding(key), Some(Proposal::Binding(proposal))) =
                (entry.target(), entry.proposal())
            {
                for label in proposal.uses().into_iter().flatten() {
                    let label = label.as_str().unwrap();
                    if let Some(reason) = label
                        .strip_prefix("bindings/")
                        .and_then(|key| blocked.get(key))
                    {
                        notice(format!(
                            "omitted proposal for {:?} because reuse of {reason:?} was not chosen",
                            key.as_str().unwrap()
                        ));
                        return false;
                    }
                }
            }
            true
        })
        .flat_map(|entry| proposal_writes(request, &entry))
    {
        if let Some(previous) = writes.get(&path) {
            let agrees = match (previous, &value) {
                (None, None) => true,
                (Some(previous), Some(value)) => previous.semantic_eq(value) == Some(true),
                _ => false,
            };
            if !agrees {
                return Err(
                    "non-breaking proposals write different values to the same slot".into(),
                );
            }
        } else {
            writes.insert(path, value);
        }
    }
    edits.extend(writes.into_iter().map(|(path, value)| {
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        match value {
            Some(value) => Edit::set(&path, value),
            None => Edit::remove(&path),
        }
    }));
    let edited = everything.document().edit(&edits)?.validate()?;
    edited
        .conformant()
        .ok_or_else(|| "the edited document does not conform".into())
}
```

Two proposals can write one place when their bindings share an operation.
The recipe coalesces equal writes and refuses contradictory writes so the caller
can choose which to apply. To apply a proposal while keeping only part of a pull,
apply it first and inspect references in that edited document, since a report of
the original cannot see inside a proposal. Then start the steps above from its
proposed schemas and, for a binding proposal, what its `uses` names.

Existing binding entries use `references` to name what their data refers to in
the input document. That list also leaves out what schema references show in
turn. Follow those references to understand which changes reach the binding.

### What the SDK checks

`PullResult::from_json` checks carrier structure and local field relationships.
`pull_source` then checks request/source existence, handoff and relationship
limits, new keys, source attribution, added coverage, existing binding coverage,
operation keys, reuse placement and uses labels. It also
builds the pulled document with every addition and checks conformance to OpenBindings.
It returns `(result, pulled)`, retaining that proof and the original JSON
limits. The caller chooses whether to adopt it. The original remains unchanged
and stale proposals are not applied.

Both role crates return their own `CarrierError` struct from carrier admission.
Match its Copy, non-exhaustive `CarrierErrorKind` through `kind()` and inspect
`pointer()` for the location when known. Kind-description locates fixed fields
and support indices; source-pull carrier failures locate their enclosing report
row. Labels are available through `kind()` but omitted from both formatters,
including labels a caller constructs.

A relationship refusal carries a `RelationshipError` struct. Match its Copy,
non-exhaustive `RelationshipErrorKind` through `kind()`; `pointer()` identifies
the exact report row, including nested proposal failures. If two rows conflict,
the later row is identified. Missing coverage and additions with no report row
have no row pointer. `Display` omits the pointer. Keep the provider's result when
calling `validate_for` so the application can inspect the identified row.

<!-- guide:errors -->
```rust
#[test]
fn role_errors_expose_categories_and_locations() {
    use openbindings::{Document, JsonValue, NeverCancelled, Pointer};
    use openbindings_kind_description::{CarrierErrorKind, KindSummary};
    use openbindings_source_pull::{
        PullLimits, PullRequest, PullResult, PullValidationError, RelationshipErrorKind,
    };

    let error =
        KindSummary::from_json(JsonValue::parse(r#"{"kind":"example"}"#).unwrap()).unwrap_err();
    match error.kind() {
        CarrierErrorKind::MissingField("supports") => {
            assert_eq!(error.pointer().and_then(Pointer::as_str), Some("/supports"));
        }
        _ => panic!("refuse or propagate an unknown carrier category"),
    }

    let document = Document::parse(
        r#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"kind":"example"}}}"#,
    )
    .unwrap()
    .validate()
    .unwrap()
    .conformant()
    .unwrap();
    let request = PullRequest::new(document, "s");
    let result = PullResult::from_json(JsonValue::parse(
        r#"{"additions":{},"report":{"exhaustive":true,"added":[],"existing":[{"source":"s","status":"current"},{"schema":"absent","status":"current"}]}}"#,
    ).unwrap()).unwrap();
    let error = result
        .validate_for(&request, &PullLimits::default(), &NeverCancelled)
        .unwrap_err();
    match error {
        PullValidationError::Relationship(error) => match error.kind() {
            RelationshipErrorKind::ExistingTarget => assert_eq!(
                error.pointer().and_then(Pointer::as_str),
                Some("/report/existing/1"),
            ),
            _ => panic!("refuse or propagate an unknown relationship category"),
        },
        _ => panic!("refuse or propagate another validation failure"),
    }
}
```

It does not prove source exhaustiveness, faithful projection, schema identity
behind reuse, change judgments or needs hidden in binding data. It does not
reject every unused operation or schema addition; an addition can serve a
proposal without an added binding. Keep the report and additions honest. The SDK
conformance alone does not establish those kind-owned claims.

`PullResult::validate_for` performs the same validation for a supplied result
without dispatching a pull. It returns a conformant prospective document.
Check the author's choices before adopting any reused bindings. For partial adoption, insert only
the selected entries and their required additions. Apply proposal fields through
explicit document edits, then revalidate. Do not copy the entire proposal as a
binding or overwrite unrelated author fields.

## Run the application and tests

This test is a complete application flow. It chooses all additions, then invokes
the added binding. It uses Tokio only as a test executor; the kind implementation itself has
no runtime dependency.

<!-- guide:application -->
```rust
#[tokio::test]
async fn pull_then_invoke() -> Result<(), Box<dyn std::error::Error>> {
    use kind_adapter::Memory;
    use openbindings::Document;
    use openbindings_invocation::{
        BindingInvokerExt, BindingRequest, CancellationToken, InvocationError, OutputEvent,
    };
    use openbindings_source_pull::{PullRequest, SourcePullerExt};

    let original = Document::parse(
        r#"{
        "openbindings":"0.2.0", "operations":{},
        "sources":{"s":{"kind":"example.memory@1","data":{"channel":"local"}}}
    }"#,
    )?
    .validate()?
    .conformant()
    .ok_or("nonconformant document")?;
    let adapter = Memory;
    let request = PullRequest::new(original, "s");
    let (result, interface) = adapter
        .pull_source(request.clone(), CancellationToken::new())
        .await?
        .into_pulled()
        .expect("source pulled");
    assert!(result.report().is_complete());
    // This application chooses every addition. No stale proposal is applied.
    let call = adapter.invoke(
        BindingRequest::new(interface, "echo.s"),
        CancellationToken::new(),
    )?;
    let (mut input, mut output) = call.split();
    let sending = async move {
        input
            .send(openbindings::JsonValue::parse(
                "123456789012345678901234567890",
            )?)
            .await?;
        input.close();
        Ok::<(), Box<dyn std::error::Error>>(())
    };
    let receiving = async {
        let mut count = 0;
        while let Some(event) = output.next().await {
            match event {
                OutputEvent::Output(value) => {
                    assert_eq!(value.text(), "123456789012345678901234567890");
                    count += 1;
                }
                OutputEvent::Complete => {
                    assert_eq!(count, 1);
                    return Ok(());
                }
                OutputEvent::Error(error) => return Err(error),
                OutputEvent::InputClosed => (),
                other => panic!("unexpected {other:?}"),
            }
        }
        Err(InvocationError::transport_closed())
    };
    let (sent, received) = tokio::join!(sending, receiving);
    received?;
    sent?;
    Ok(())
}
```

Run `python3 tools/verify-kind-adapter.py --wasm` from the SDK root. It checks
that every Rust fence matches compiled source, tests the external crate, runs
format and strict Clippy checks, verifies locked dependency identities, and
builds the Wasm library. It uses offline resolution and the example's own
lockfile. Native tests cover exact values, repeat pull, alias reuse, conflicts,
removal proposals, errors, preflight, cancellation and limits. They also stream
1,000 values past queue capacity and exercise a local future containing `Rc`:
cancellation drops its guard without resuming async cleanup. Native compile checks
retain `Send` for the plain kind implementation's invocation and pull futures.

There is no public kind implementation conformance kit today. The evaluator test-support
crate tests schema evaluators, not kind implementations. `Invocation::new` gives an
operation-invoker implementation the SDK's invocation lifecycle; it runs a
provider, it does not check one. Use checked calls in your own tests and the pinned interface
fixtures as shape/reference examples; passing carrier admission alone does not
prove behavior. Start with the [invocation tests](../crates/openbindings-invocation/tests),
[pull tests](../crates/openbindings-source-pull/tests) and
[description tests](../crates/openbindings-kind-description/tests).

For a real kind implementation, test streamed input and output beyond queue capacity,
backpressure, late errors, abrupt transport closure and dropping pending work.
Test challenges before output and effects, ordinary preflight failures,
wrong-kind and malformed data, absent versus null, wide numbers and safe errors.
Test report coverage, aliases, repeated pulls, removal and unassessed entries,
comparison inability, losses, opaque dependencies and author-field preservation.
Run both native and Wasm builds and exercise any actual host transport separately.

## Mistakes to check before publishing

- Do not wait for cancellation and then await cleanup in the dropped future.
- Do not compose exact values through ordinary floating-point JSON values.
- Never use input-chosen content or its hashes as hash-table keys: wasm32 has
  no secret seed; use `BTreeMap`, `BTreeSet` or sorted sequences.
- Use operation keys in reports, and `is_valid_name` for generated names.
- Check that `can_act_on` is true for each kind that claims `invokeBinding`.
- Treat comparison inability as a gap, and a dropped schema as a removal proposal.
- Read fixed SDK categories with `Display`; inspect fields and accessors explicitly
  for values. Apply your disclosure policy before printing native cause chains.
- Retain invocation control when diagnosing rejected or oversized errors.
- Build for Wasm, then verify the host imports and local-future requirements.

For the full current contracts, read the pinned
[binding invocation](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/binding-invoker/README.md),
[kind description](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/kind-descriptor/README.md) and
[source pull](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/source-puller/README.md)
publications. Interface and SDK versions are independent.
