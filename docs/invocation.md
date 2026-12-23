# Invocation lifecycle

Start with [call an operation](first-call.md) for the shortest call, and
[handle every outcome](document-to-typed-result.md) for a complete application
with an in-process kind implementation.

An invocation is an attempt to carry out an operation through a realization.
It need not succeed or deliver any value. An invocation pattern is one way
software can carry out invocations. The project's binding-invoker and
operation-invoker interfaces are one voluntary pattern, and software can use
other patterns for the same binding.

Binding context is information a realization uses for an invocation through a
binding, apart from the operation's input and output values and the source and
binding declarations. A credential and a chosen server are examples. The kind of
the binding's source governs its meaning. A request can omit it. Some bindings
need it to proceed, and others use none.

`BindingInvoker` runs an explicitly named binding from an owned conformant
interface. Import `BindingInvokerExt` to call its checked methods directly.
`OperationInvoker` describes operation invocation; `DefaultOperationInvoker<P>`
provides the SDK implementation. It identifies operation keys/aliases, applies the
caller's binding choice and delegates to its binding invoker. Both return
an invocation with separate input, output and control handles.

Kind implementations implement `handle_invoke` and `handle_preflight`. The checked
methods belong to a blanket implementation and cannot be overridden. Calling the
public hooks explicitly bypasses those checks. Routers forward hooks to their
selected kind implementations with the same I/O, so checks and channels are not duplicated.
Custom binding limits are supplied to `invoke_with_limits` or `preflight_with_limits`;
invalid limits are local `BoundaryFailureKind::InvalidLimits` failures.

Third-party `OperationInvoker` implementations can construct an `Invocation` with
`Invocation::new(limits, control, start)`. The closure receives connected `ProviderIo`
and local cancellation only when output is first polled. The constructor handles
the streaming lifecycle. The implementer resolves the operation and delegates
the exchange. `OperationRequest::admit` checks address shape
without serialization. The full handle and its input/output/control split are retained.

## Call an operation

The [complete walkthrough](document-to-typed-result.md) constructs a kind implementation,
prepares schemas, sends input, observes the terminal and decodes a typed output.
Use `DefaultOperationInvoker::new(provider)` and `invoker.invoke(request, control)`
for a lazy call. Schema assessment is an independent application choice.

Requests own the original `ConformantDocument`, address and optional binding
context as an opaque `openbindings_context::Context`. No source/binding carrier
is copied or sliced on the provider's behalf. A draft must establish conformance before becoming a request;
opaque document data still obeys document admission. Wire decoding rejects malformed
outer fields, and context in which any object repeats a decoded member name, through
local `BoundaryFailure`, separately from invocation terminals.

`OperationRequest::operation(interface, name)` requires a sole invocable candidate.
`selection(interface, name, keys)` selects the first invocable listed binding, after
checking that **every** key belongs to the operation. Repeated keys are permitted.
`binding(interface, key)` derives the operation and bypasses binding selection.
No preference, deprecation flag, key order or registration order silently breaks
ambiguity. The optional native `CanActOnKind` facet supplies routing knowledge;
it is not a portable kind-description query. `BindingInvokerExt` needs no facet.
`DefaultOperationInvoker` construction and configuration need only
`BindingInvoker`; `invoke`, `preflight` and the
`OperationInvoker` implementation require `BindingInvoker + CanActOnKind`,
even for an explicit binding. A provider without routing knowledge implements
`can_act_on` as `false`, never a blanket `true`. Operation-name selection then
fails closed with `ERR_BINDING_NOT_FOUND`; explicit bindings are unaffected.

## Driving, closure and cancellation

The output handle alone polls provider work. Sending input
accepts into a bounded queue; it does not start or advance the provider. Poll
streaming input submission and output consumption concurrently. Dropping a pending
input send does not submit its value. Dropping a pending output read releases that
caller's wake registration while keeping the invocation reusable.

A successful `send` acknowledges acceptance, not delivery to the provider.
Keep `let control = call.control()` before splitting, or use `output.control()`.
After the invocation ends, `control.undelivered_inputs()` returns `Some(count)`
for accepted values never returned by a provider receive, including on `Complete`,
error or cancellation. It returns `None` while the invocation is unsettled.
For example, if two sends succeed and the provider receives only the first
before completing, the count is `Some(1)`. The walkthrough checks it even on success. Delivery alone does not establish processing or effects.

Caller input closure finishes the input and drains previously accepted values.
Dropping the input handle while input is still open cancels the attempt instead,
and releases the accepted values that the provider has not received. To send no
value, close input; `let (_, output) = call.split()` drops it. Provider input closure
declines further values and may emit `InputClosed` while output continues. Terminal
settlement suppresses an undelivered closure notice.
Providers may split `ProviderIo`; its input has both an async `next` and a Stream
implementation, and its output `send` commits only when that live emission completes.
Dropping an uncommitted emission withdraws it.

Committed outputs remain ordered before the terminal. An output alone never
establishes success. After `Complete` or `Error`, subsequent reads return `None`.
`InvocationControl` observes the winning terminal and local evidence without
retaining or polling provider work. Local cancellation affects only that attempt;
external cancellation synchronously revokes its shared handoffs. Dropping output
cancels and releases its future. `InvocationControl::cancel` settles the attempt.
The provider future is never polled again and is dropped at the output handle's next poll or when that handle
is dropped. A kind implementation cannot await cancellation in that future
and then run async cleanup. Synchronous `Drop` cleanup can release resources;
work requiring async cleanup must be owned separately. The cancellation token is
useful for detached work and for synchronous loops that check it cooperatively.
Checked finite source-pull and kind-description calls use the same drop model.
None of these operations promises rollback.

`InvocationLimits` bounds input/output queue capacity and terminal encoding bytes.
`max_value_bytes` is optional and defaults to `None`: invocation adds no size cap
on already parsed input or output values. Set `Some(bytes)` to apply a delivery
policy, including `Some(0)` to refuse every value. This check does not bound parsing
allocations or retained parent JSON arenas. JSON parsing independently retains its
32 MiB default byte limit. Error encoding checks its byte budget before extending
the serialization buffer; it does not bound allocations already made by the provider.
Sixty-four SDK I/O credits per outer output poll bound cooperative progress,
including graceful EOF. Already blocked polls consume no
credits. Arbitrary provider CPU is outside that cooperative I/O bound.

## Optional assessment of operation values

Each declared schema describes **one value**. It says nothing about the number
of values or where to stop an exchange. Neither invoker evaluates it. A
`Complete` terminal says that execution succeeded. It makes no claim about
schema satisfaction. Kinds still enforce their own adaptation and protocol
requirements, so sending a value does not guarantee a service will accept it.

1. Resolve the operation with `operation_identified_by` or read
   `binding.operation()` from the selection. Use the same document snapshot
   for assessment and invocation.
2. For each direction you need, get `operation.input()` or `operation.output()`.
   When present, call `schema.prepare(&evaluator, &external_schemas)` once and
   retain the resulting `PreparedSchema`. A preparation failure gives no verdict
   about any value.
3. Call `evaluate(&value)` or `explain(&value)` before sending an input or
   using an output. Distinguish `Satisfies`, `Fails`, `Undefined` and
   `NoVerdict`. A mismatch and an unavailable resource have different remedies.
   See [reading explanations](schema-evaluators.md#read-an-explanation).
4. Apply your policy. You can revise, omit or send an input, withhold or use
   an output, continue reading, close input or cancel. Keep driving output
   while sending a stream and remember that cancellation cannot undo effects.

The [typed example](document-to-typed-result.md) requires satisfaction.
A [streaming test](../crates/openbindings-invocation/tests/prepared_sharing.rs)
demonstrates omitting one input, correcting another, intentionally sending a
mismatch and assessing later outputs in the same exchange.

For a remote operation invoker, the outer exchange carries the inner frames as
values. Assessing a frame against its carrier schema does not assess the inner
operation value. Use the inner operation's schema for that question. An outer
delivery failure can leave the inner outcome unknown.

## Keep a stream in a long-lived task

An `Invocation` borrows its invoker. A function cannot create a local invoker
(or local `Arc`) and return that invocation. Move an `Arc` into a task and create
the invocation inside it, so the invoker lives for the whole stream. This Tokio
example submits one request value, closes input, and streams outputs and the
terminal event to `on_event`. Enable Tokio's `rt` feature.

```rust
use std::{error::Error, sync::Arc};
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvoker, CancellationToken,
    DefaultOperationInvoker, CanActOnKind, OperationRequest, OutputEvent};

fn spawn_stream<P>(
    invoker: Arc<DefaultOperationInvoker<P>>,
    request: OperationRequest,
    value: JsonValue,
    mut on_event: impl FnMut(OutputEvent) + Send + 'static,
) -> tokio::task::JoinHandle<Result<(), Box<dyn Error + Send + Sync>>>
where
    P: BindingInvoker + CanActOnKind + Send + Sync + 'static,
    for<'a> P::Invoke<'a>: Send,
{
    tokio::spawn(async move {
        let (mut input, mut output) = invoker.invoke(request, CancellationToken::new())?.split();
        input.send(value).await?;
        input.close();
        while let Some(event) = output.next().await {
            on_event(event);
        }
        Ok(())
    })
}
```

One value fits the default input queue before output is polled. Keep the returned
task handle to observe admission/send errors and task panics. The
callback should not block; a transport can forward events to its own bounded
channel. Bidirectional streams also need concurrent input submission and output
consumption inside the task. Providers whose futures are not `Send` need a local
task on their runtime instead of `tokio::spawn`.

## Context and advisory preflight

Context is an opaque object. The shared challenge is `{message, schema}`, where
schema is an object; message retains exact JSON string semantics. Providers own
kind-specific interpretation and the no-output/no-operation-effect guarantee of
`CONTEXT_REQUIRED`. The SDK rejects that challenge after an output has committed.
Acquisition, approval, credential storage and retry policy belong to the host.

`BindingInvoker` declares separate `Invoke` and `Preflight` future types. A provider
with no prediction returns `Ok(None)`; a known requirement
returns `Ok(Some(challenge))`. An error carries no prediction.
Both checked invocation entry points synchronously admit preflight requests, then return the advisory
future. Operation preflight selects exactly as invocation does and returns
`OperationPreflightResult { binding, challenge }`. It leaves dispatch and any later selection to a separate invocation.
`InvocationOutput::next_frame` reports the selected binding on the first frame,
including a terminal error or completion with no outputs. Later frames carry no
binding. Resolve an ambiguous choice using the keys in
`ERR_BINDING_SELECTION_REQUIRED` data under `candidates`.

The portable `InvocationError` carries only code and optional exact data, preserving
absence versus null. Only current interface/kind-owned codes have portable meaning.
Provider-supplied operation-layer identification and selection codes are rejected at the
provider boundary; `ERR_BINDING_NOT_FOUND` belongs to the binding interface and is
allowed. Local evidence and resource-policy findings never become portable data.

An application that keeps context for reuse keys each value by the exact
source entry it was acquired for: its source key, kind and exact data, preserving
absent data as distinct from JSON null. A change starts with no kept context and
requires acquiring what the producer asks for again. The two-kind host example's
[context store](../examples/kind-adapter/tests/host/context.rs) follows this rule.

`ERR_REFUSED` asserts that no observable effect of the requested operation occurred.
It may carry a reason whose shape the source's kind defines. Use
`InvocationError::new("ERR_REFUSED", Some(reason))` to attach exact reason data;
the no-effect assertion and caller retry policy still apply.
