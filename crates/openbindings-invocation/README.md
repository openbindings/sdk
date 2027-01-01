# OpenBindings invocation

`INVOKE_BINDING` and `PREFLIGHT_BINDING` are the full pinned binding-invoker
operation keys for aliases and support claims. `CarrierError` and
`CarrierErrorKind` are re-exported with `Context` and `ContextChallenge`.

For the shortest application call, read
[call an operation](https://github.com/openbindings/sdk/blob/main/docs/first-call.md);
for explicit schema checks, failure handling and typed output, read
[handle every outcome](https://github.com/openbindings/sdk/blob/main/docs/document-to-typed-result.md).

For a complete protocol implementation walkthrough, read
[writing a kind implementation](https://github.com/openbindings/sdk/blob/main/docs/writing-a-kind.md).

`BindingInvoker` runs one binding of an owned conformant document.
`OperationInvoker` identifies operations, selects bindings and delegates the exchange.
`DefaultOperationInvoker::new(provider)` supplies that implementation over a
binding invoker. Neither invoker checks the operation's value schemas. A caller
can evaluate them separately before sending or using each value. A request can
also carry binding context: information the realization uses for this invocation,
apart from the operation's input and output values and the source and binding
declarations. The kind of the binding's source governs its meaning. A request can
leave it out. Some bindings cannot proceed without it, and others use none. The SDK chooses no
async runtime, registry, transport, credential store or retry policy.

In-process requests retain the complete proof, including any native
references. The current opening payload carries only the authored interface.
Call `to_json` before starting a transport. Both request encoders and binding
Serde serialization preserve local chains, including references reached through
operation examples. If resolution needs another document, the encoder refuses
before writing. The local error is `UnsupportedNativeReferences` at
`/interface`. Both decoders require the authored document to suffice. Unused native
registrations, JSON Schema references and opaque data still round-trip by value. Native
selection for transfer uses the default reference budget. If a proof made with
higher limits exceeds it, transfer stops with `EncodingLimit` at `/interface` on either side.
A processing limit establishes nothing about external resources.

Implement `handle_invoke` and `handle_preflight`, then import `BindingInvokerExt`
to call the checked `invoke` and `preflight` methods directly on your kind implementation.
These SDK-owned methods perform admission, cancellation and result checks;
calling a `handle_*` method explicitly bypasses those checks. Custom handoff
limits are arguments to `invoke_with_limits` and `preflight_with_limits`.
Invalid limits return `BoundaryFailureKind::InvalidLimits` before provider work.

The role's associated futures borrow the provider, so `BindingInvoker` is not a
trait object. A host routing among several kinds holds each invoker as a
`BoxBindingInvoker` (`Send` futures) or `LocalBoxBindingInvoker` (local futures).
Both implement `BindingInvoker` and `CanActOnKind`, so checked calls and
`DefaultOperationInvoker` work over them; each call allocates its future once.

This implementation targets the binding-invoker and operation-invoker **0.1**
interfaces at revision `2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5`, independently of
OpenBindings **0.2** and the package version.

```rust
use openbindings::{Document, JsonValue};
use openbindings_invocation::{BindingInvokerExt, BindingInvoker, BindingRequest,
    CancellationToken, ContextChallenge, InvocationError, OutputEvent, ProviderIo};
use std::{future::{Future, Ready, ready}, pin::Pin};

struct Echo;
impl BindingInvoker for Echo {
    type Invoke<'a> = Pin<Box<dyn Future<Output=Result<(), InvocationError>> + Send + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(&'a self, request: BindingRequest, mut io: ProviderIo,
        _: CancellationToken) -> Self::Invoke<'a> {
        Box::pin(async move {
            // This example's kind echoes values. Real providers read the named
            // binding and its source from request.interface, following their kind.
            let _binding = request.interface.binding(&request.binding).unwrap();
            while let Some(value) = io.next().await { io.send(value).await?; }
            Ok(())
        })
    }
    fn handle_preflight<'a>(&'a self, _: BindingRequest, _: CancellationToken) -> Self::Preflight<'a> {
        ready(Ok(None))
    }
}
# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let interface = Document::parse(r#"{
  "openbindings":"0.2.0", "operations":{"echo":{}},
  "sources":{"s":{"kind":"example.echo"}},
  "bindings":{"b":{"operation":"echo","source":"s"}}
}"#)?.validate()?.conformant().unwrap();
let invoker = Echo;
let call = invoker.invoke(BindingRequest::new(interface, "b"), CancellationToken::new())?;
let (mut input, mut output) = call.split();
let sending = async move {
    input.send(JsonValue::parse("9007199254740993").unwrap()).await?;
    input.close();
    Ok::<_, openbindings_invocation::WriteError>(())
};
let receiving = async {
    while let Some(event) = output.next().await {
        match event {
            OutputEvent::Output(value) => assert_eq!(value.text(), "9007199254740993"),
            OutputEvent::InputClosed => (),
            OutputEvent::Complete => return Ok(()),
            OutputEvent::Error(error) => return Err(error),
            _ => (),
        }
    }
    Err(InvocationError::transport_closed())
};
let (sent, completed) = tokio::join!(sending, receiving);
completed?;
sent?;
# Ok(())
# }
```

The caller's **output handle alone drives** provider work. Poll
input submission and output consumption concurrently when either can block.
`Invocation` is `#[must_use]` because discarding the lazy owner runs no provider
work. Use `drop(invocation)` to abandon an attempt explicitly.
The annotation does not apply to input or other lifecycle handles.
Dropping output cancels the attempt and releases its future; input and control
handles retain no provider future. `InvocationControl::cancel` settles the
attempt. Its provider future is never polled again and is dropped at the output
handle's next poll or when that handle is dropped. Closing caller input finishes it and
drains accepted values. Dropping the input handle before that cancels the attempt too,
so an early `?` in the sending task never passes for finished input.
Closing provider input declines further values and may emit `InputClosed` while
output continues. Terminal completion suppresses an undelivered closure notice.
Committed values precede the terminal; an output value alone never establishes
success. Cancellation and failure promise no rollback.

Successful input `send` acknowledges queue acceptance. Retain `call.control()`
before splitting, or obtain `output.control()`, to read `undelivered_inputs()`:
`None` while unsettled, then `Some(count)` of accepted inputs never returned to
the provider by a receive operation. The count is stable after completion,
error or cancellation; delivery alone does not establish processing.

Providers may split `ProviderIo` into independently polled input/output handles.
Both input and output implement bounded handoff, and input also implements
`futures_core::Stream`.
A dropped pending output emission never commits its value. Finite per-poll I/O
credits bound SDK-mediated progress.
Arbitrary provider CPU remains the provider's cooperative responsibility.

`BindingRequest` and `OperationRequest` own the original `ConformantDocument`,
address and optional binding context as an opaque
`openbindings_context::Context`. Their JSON decoders admit closed opening
payloads and require document conformance. Context follows
the shared
[SDK admission policy](https://github.com/openbindings/sdk/blob/main/crates/openbindings-context/README.md):
an object anywhere in it that repeats a decoded member name is refused as
`DuplicateMember` at `/context`. Malformed requests return local
`BoundaryFailure`; well-shaped missing names or keys, including empty operation-invoker
`operation` and `binding` names, produce the appropriate invocation terminal.
The name grammar in OpenBindings OBI-04 excludes empty keys and aliases.
The binding-invoker carrier requires a nonempty binding name. Exact data preserves absence, null and original
number spelling. A document's opaque data still must satisfy the OpenBindings document rules.

Operation-name selection uses the provider's optional native `CanActOnKind`
facet. Every ordered selection key must belong to that operation, including keys
after the first usable choice. An explicit binding bypasses binding selection.
No preference, deprecation flag, key order or registration order silently chooses
among multiple candidates. This routing facet is not a portable kind-description
operation. Direct `BindingInvokerExt` calls need only `BindingInvoker` and do
not validate operation schemas. `DefaultOperationInvoker` construction,
configuration need only `BindingInvoker`. Its `invoke`, `preflight`
and `OperationInvoker` implementation need `BindingInvoker + CanActOnKind`,
even with an explicit binding.

Call `DefaultOperationInvoker::select(&interface, &address)` before loading
context you keep for each source. It returns an `openbindings::Binding`, with its
key, source and operation, using only the document, address and the provider's
`CanActOnKind::can_act_on`. It performs no schema work, context access or
provider invocation. Read `binding.source()`, load the context you keep for it,
then pass the selected key in `OperationRequest::binding(interface, binding.key())`
with that context to `invoke` or `preflight`. This explicit binding keeps the
later attempt on the source you loaded context for. Selection checks the whole
ordered list's operation membership before support queries. It does not admit
the address: an empty ordered list or an empty key in that list returns
`ERR_BINDING_NOT_FOUND`, while `invoke` and `preflight` reject those malformed
lists with a `BoundaryFailure`. The `select` method itself needs only
`P: CanActOnKind`.

The selected `Binding` identifies the actual operation. Read
`binding.operation().input()` or `binding.operation().output()` for a declared
per-value schema. Prepare a schema with the evaluator and resources you choose.
A successful invocation establishes neither that a check ran nor that values
satisfied their schemas. See the [typed example](https://github.com/openbindings/sdk/blob/main/docs/document-to-typed-result.md)
for one consumer policy.

Applications can route to several binding invokers by implementing the two
`handle_*` methods and forwarding the same `ProviderIo` to the chosen kind implementation.
Use the child's `handle_*` methods there so a second invocation is not created.
Implement `CanActOnKind` when invoking or preflighting through that router
with `DefaultOperationInvoker`.
The SDK provides no aggregate or registry.

Third parties can implement `OperationInvoker` directly. `Invocation::new` builds
the full lazy lifecycle from limits, cancellation and a closure receiving I/O;
it permits operation-owned error codes. The implementation resolves requests and
can use `OperationRequest::admit` for the SDK's local address checks.
Generic calls through the
`OperationInvoker` trait do not promise `Send`; concrete return types can be `Send`.

Binding preflight returns `None` for no prediction or `Some(ContextChallenge)`
with the shared `{message, schema}` challenge. Operation preflight selects as
invocation does and returns `OperationPreflightResult { binding, challenge }`.
It performs advisory work without validating values or dispatching the operation.
Read `InvocationOutput::next_frame` for the binding on the first frame, including
a completion or error before any output. A third-party operation invoker uses
`Invocation::with_selected_binding` to attach it. An unresolved choice among
multiple candidates carries their keys as `{"candidates":[...]}`. Ordinary errors carry no
prediction; `ERR_REFUSED` predicts refusal of the same input. Its optional reason
data has the shape defined by the source's kind. Checked invocation and preflight
preserve exact reason data and distinguish explicit null from absence. A later invocation
selects independently and may discover additional requirements. Context acquisition, approvals and retry policy belong to the host.

`InvocationLimits` bounds queue capacity and error encoding. Its optional
`max_value_bytes` defaults to `None`, so invocation adds no size cap on already
parsed values. Set `Some(bytes)` for a delivery policy; `Some(0)` refuses every
value. The check does not bound parsing allocations or retained parent JSON arenas.
JSON parsing retains its independent 32 MiB default byte limit. `InvocationError`
codes are nonempty Rust strings and therefore contain only Unicode scalar values;
decoding a code with an unpaired surrogate returns `CarrierErrorKind::UnpairedString`.
Unknown codes in that domain and exact error data remain unchanged, subject to
finite encoding limits and reserved-code admission. Providers
own the no-output/no-operation-effect guarantee of `CONTEXT_REQUIRED`; the SDK
rejects such a challenge after output has already committed.
