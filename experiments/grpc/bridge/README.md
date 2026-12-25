# grpc-sdk-bridge-trial (isolated experiment)

The sibling adapter (`../adapter`, crate `grpc-kind-trial`) behind the Rust SDK's ordinary
roles at `aa7bffa2`: `Bridge` is a `BindingInvoker`, `Puller` is a `SourcePuller`. The crate is
`publish = false` and has its own `[workspace]`. The kind is the private test identifier
`local.grpc.ac13`. Calls go to loopback addresses only.

## Host and context

`Host::new(reach, deadline)` holds the host's limits and rules, and what the kind leaves to the
host. It holds no metadata. That belongs to one attempt, arrives as its context and goes with it,
so the context of one caller or registration cannot reach another.

| Host setting | Meaning |
| --- | --- |
| `Reach::Only(address)`, `Reach::AnyLoopback` | Where calls may go, also when context names another address |
| `with_addresses(address_of)` | In place of `Reach`: calls go to the destinations that have an address here, and to no others. Only the connection goes there. TLS, credentials and consent stay those of the destination |
| `watching(watch)` | Before each call starts, `watch` gets its `Sent`. After the host has given the attempt up, for a deadline or a signal, that says whether the call may have been sent. It says nothing about reflection |
| `deadline`, `with_max_message_bytes` | The longest time of one RPC, and the largest message |
| `with_reflection(rule)` | `Reflection::SameServer` lets the server that the source names be asked for its schema with no question. The default, `Reflection::Ask`, lets none |
| `asking(f)` | Whom to ask about a server the rule does not cover, by its address. Without it the answer is no |
| `with_trust(pem)` | Whose certificates are trusted, instead of the computer's own authorities |
| `with_client_certificate(server, chain, key)` | A client certificate for one server, presented when context asks for it |
| `with_evaluator(evaluator)` | What evaluates the expressions in a binding's `input` and `output`. Without it such a binding is refused |

Context has the form that the kind's section 9.6 gives it:

| Context member | Meaning |
| --- | --- |
| `server` | `{"baseUrl"}`, the address to call instead of the source's `location` |
| `transport` | `{"tls"?, "serverName"?, "clientCertificate"?}`, at least one |
| `credentials` | Metadata by destination. Only the entry for the server that is called is read |
| `metadata` | An object of strings, or of arrays of strings for a repeated name. Values of `-bin` names are base64 |
| `timeout` | How long the whole invocation may take, such as `"2.5s"`, reflection and waiting for input included. Never more than the host's deadline |

A value of another form is refused, and other members have no meaning.

A source that names a bare `host:port` needs `transport` or `server`. Without either, the call
reports `CONTEXT_REQUIRED` with a message and a schema, before anything is dialed and before the
host is asked. If the schema is there and shows that an input already given cannot be sent, the
call is refused instead. `handle_preflight` gives the same answer.

A caller cannot agree to reflection. A call that needs it where the host does not agree is refused.

Reflection asks `grpc.reflection.v1`, and `v1alpha` only if the server ends `v1` with
`UNIMPLEMENTED`. It carries the attempt's own metadata. A source with a schema is never reflected.

## Source pull

`Puller` offers every method of a source as an operation named `package.Service.Method`, with
input and output schemas for ProtoJSON's form of the messages. A source with a schema is read as it
is written, without dialing. A source with only an address is read by reflection if the host agrees.
`Puller::comparing` also compares a recorded schema with its server. The recorded schema stays
what bindings mean, and differences are notices.

- One named schema for each message and enum, under its full protobuf name. What a schema cannot
  state is a `lossy` row naming the fields, such as that only one field of a `oneof` can be set.
- Author edits are kept. A row says that an entry reads otherwise, with a proposal.
- A method whose schema cannot be stated, or that needs a key the document uses otherwise, is
  omitted with the reason. The reflection and health services are left out.
- A `lossy` row names up to 20 fields, those nearest to the method first, and says when there are
  more.
- An answer larger than a JSON document may be here (32 MiB) is refused as `TooLarge`. The interface
  has no way to ask for some of the methods, so the error says to give a schema with only the
  services that are needed, or to bind those methods by hand.
- A service that the server lists without a schema is named, and the pull is not called complete.
- Streaming methods carry a notice, since an operation has nowhere to say how many values it takes.

## How a call runs

- `can_act_on(kind)` is `kind == PROTOTYPE_KIND`. It does no other routing.
- `handle_invoke` builds the attempt's grant, resolves the binding, reflects if it must, and
  authorizes the call, before any input is read. It does nothing else to the source or binding data. The method kind the adapter returns picks
  the path:
  - **Unary / server-streaming:** read SDK input until its graceful end. Zero values
    become `None`, and one value becomes `Some`, as the adapter's
    `Option<&JsonValue>`. SDK input is then closed, so the SDK emits `InputClosed`,
    and the adapter is started. A second value refuses the attempt with
    `ERR_REFUSED` before the adapter is started, so nothing is opened or sent. No
    diagnostic is reported, because the adapter was not consulted. Cancellation
    while input is open is never end of input: the SDK suspends reads and drops the
    future, and nothing is dispatched. No idle bound applies before dispatch.
  - **Client-streaming / bidirectional:** each SDK input is forwarded to
    `Inputs::send` as it is received. A graceful SDK end of input becomes
    `Inputs::close()`, which half-closes. The adapter's outputs, relayed concurrently,
    decide the terminal. Output never waits on input.
  - **Bidirectional startup:** once authorized, the bridge makes one read that does not
    wait. A value the SDK already holds goes through the adapter's first-value check
    before dispatch, and an input end it already holds becomes `Inputs::close()`. With
    nothing held, the first output poll opens the RPC with input open and no request
    message, so a server that speaks first is heard. Nothing is dialed until the SDK
    output is polled.
  - Each `Event::Output` is committed with `ProviderOutput::send` as it arrives.
    Nothing is buffered beyond the SDK and adapter bounds.

How a call ends, by the candidate text's sections 9.4 and 12:

| The caller gets | When |
| --- | --- |
| `Complete` | The server ended the call with `OK` |
| `CONTEXT_REQUIRED` | The attempt lacks something named above. Nothing was dialed |
| `ERR_REFUSED` | The call was never opened, and that is known: bad data, context or first input, a second value for a method that takes one, a failed reflection, or no connection |
| `openbindings.grpc.status` | The server itself ended the call with another status |
| `openbindings.grpc.response` | What the server sent cannot become the values that the method promises |
| `ERR_EXECUTION_FAILED` | Anything else. Whether the method ran is not known |

The adapter's exact outcome is the attempt's local diagnostic, `AdapterOutcome`. No gRPC status
code or text leaves with the error.

Not done: retries, schema validation and aggregation. Everything the grant does not
name stays with this side.

## Tests

The OBI is `../adapter/tests/fixtures/stock.obi.json`, read in place with the port
substituted. The tonic server is generated in
`../stock-server` and listens on 127.0.0.1. The grant is the listener's exact
`SocketAddr`; the scheme makes the connection plaintext. All data is synthetic.

`tests/reflection.rs` covers context, consent, a host's evaluator, reflection and pull from a server, and compares what
the peer logged with what the caller got. `tests/pull.rs` covers pull from a recorded schema.
`examples/stock_peer.rs` is the same service as a program that says what it sees, for trying `ob`
and graphs against it.

Each test in `tests/sdk_bridge.rs` runs the direct adapter and then
`DefaultOperationInvoker::new(Bridge)`, invoked **by operation name**, so the SDK
really does select through `CanActOnKind` and delegate to `handle_invoke`.

All waits are bounded at 5 s. A send `Ok` means the value was queued, nothing more.
Server receipt is asserted only from the server's own records: call counts and the
exchange end it observed (`half-closed`, `cancelled`, `reset`, `failed`). tonic's server takes a
reset with CANCEL for a finished input, so the peers look at the request body below it
(`../adapter/tests/input_end`). `cancelled` is a reset with exactly that code.

| Test | Compared |
| --- | --- |
| `operation_selection_delegates_unary_and_matches_direct` | `select` → `lookup.rpc`. The first frame names `lookup.rpc`. Output text is identical to the direct call. `undelivered_inputs == Some(0)`. Absent input (close only) gives the same `Failure::Status(NotFound)` as direct, shown as `openbindings.grpc.status`. |
| `explicit_authority_mismatch_is_refused_before_dispatch` | Grant on port+1: `ERR_REFUSED`, diagnostic equals direct `DestinationMismatch`, server calls = 0. No input is consumed. |
| `bidirectional_reply_arrives_before_the_next_input` | Each reply is read before the next send while SDK input is open. The output sequence equals direct. The server sees a half-close. |
| `empty_half_close_matches_direct` | Collect with zero inputs gives `{}` then Complete. Exchange gives Complete, and the server sees a half-close. |
| `late_failure_keeps_earlier_output` | Output `a` stands, then `openbindings.grpc.status` with the diagnostic `Status(FailedPrecondition)`, same as direct. The server reports `failed`. |
| `cancel_and_output_drop_reset_rather_than_half_close` | `InvocationControl::cancel` gives `ERR_CANCELLED`, and dropping the SDK output also cancels. In both, the server sees a reset with CANCEL, matching direct `Outputs::cancel`. |
| `dropping_unclosed_input_resets_the_call_directly_and_through_the_sdk` | Direct: `Local(InputAbandoned)`. SDK: `ERR_CANCELLED`, no diagnostic. In both the server sees a reset with CANCEL. |

`tests/single_input.rs` covers unary and server-streaming end of input. Each
case runs for `lookup` and for `watch`. The synthetic peer records accepted
connections, calls, calls that arrive before a close marker the test sets just
before `close()`, and calls that carry the grant's synthetic `authorization`
credential. The only wall-clock window is `HOLD` (500 ms), during which output is
driven while input stays open.

| Test | Asserted |
| --- | --- |
| `accepted_value_dispatches_only_after_sdk_close` | Over `HOLD` with input open: peer records all 0, no frame, input not closed. After close: values equal direct, Complete, one connection and one call, 0 calls before the close, credential sent once, `undelivered_inputs == Some(0)`. |
| `close_with_no_value_is_the_empty_message` | `openbindings.grpc.status`, with diagnostic `Failed(Status(NotFound))` equal to direct. One call, after the close. |
| `second_value_is_refused_before_any_connection` | Default capacity. The second send is accepted (`Ok`) and the terminal is `ERR_REFUSED`. 0 connections, 0 calls, credential never sent, no diagnostic, `undelivered_inputs == Some(0)`. |
| `values_after_the_second_stay_undelivered` | `input_capacity = 3`, three values accepted, then close: `ERR_REFUSED`, peer all 0, `undelivered_inputs == Some(1)` (the third value is released unread). |
| `cancellation_after_an_accepted_value_dispatches_nothing` | One value is accepted with input still open, then `cancel` or an output drop, then a late close. Result: `ERR_CANCELLED`, `undelivered_inputs == Some(0)`, and after a further `HOLD` the peer records are all 0. |

`tests/gate_start.rs` covers bidirectional startup and the transport refusals. Its peer
greets before reading, and records accepted connections, RPCs, notes, credentials and
how each exchange ended.

| Test | Asserted |
| --- | --- |
| `dispatch_waits_for_output_demand_then_greets_before_any_value` | Nothing is dialed before output is polled. Polling alone brings the greeting, with no note sent and input still open. A value queued earlier is sent only on demand, and its echo follows the greeting. |
| `greeting_then_interleaved_input_half_closes_once` | After the greeting, each value is echoed before the next is sent. One RPC, one half-close. |
| `late_failure_after_greeting_keeps_earlier_output` | The greeting and `a` stand, then `openbindings.grpc.status`. One RPC, no replay. |
| `cancellation_before_first_demand_dials_nothing_and_after_greeting_resets` | Cancelled before demand: `ERR_CANCELLED`, peer untouched. Cancelled after the greeting: the peer sees a reset with CANCEL. |
| `prequeued_malformed_first_value_never_dials_despite_demand` | A malformed value queued before demand gives `ERR_REFUSED`, and the peer is untouched. |
| `bad_grants_refuse_on_demand_without_dialing` | `grpcs://` with a plaintext election, and an authority mismatch: `ERR_REFUSED`, diagnostic equal to direct, queued values undelivered, nothing dialed. The same election over `grpc://` reaches the peer. |

`tests/server_first.rs` compares server-first startup with the direct adapter, including
held first values, half-close, cancellation, drops and failures. `tests/cancel_first_poll.rs`
fixes one interleaving: a cancellation that completes during the bridge's first poll
dispatches nothing.

## Dropped input

Only `close()` finishes input, for the adapter's `Inputs` and for the SDK's
`InvocationInput`. Dropping either one while input is open ends the call without a
half-close. The two report it differently:

- **Direct:** the terminal is `Local(InputAbandoned)`.
- **Through the SDK:** the attempt is cancelled before the bridge learns of it. The
  terminal is `ERR_CANCELLED` and there is no adapter diagnostic. The RPC is reset when
  the provider future is dropped, on the next output poll or when the output is dropped.

## Other observed differences (framing, not semantics)

- After its terminal, the SDK returns `None`. The adapter instead repeats its terminal.
- Unary and server-streaming attempts emit `InputClosed` once SDK input has ended,
  just before dispatch. The tests skip `InputClosed`.
- Unary and server-streaming attempts are not dispatched while SDK input stays open.
  The grant's deadline counts from dispatch, so a caller that never closes holds the
  attempt undispatched until it closes or cancels. Whether to bound that wait is
  undecided.
- A second unary/server-streaming value is read by the bridge, so it counts as
  delivered in `undelivered_inputs`, and it is never sent. Values queued beyond the
  second (only possible when `input_capacity > 1`) are released unread and counted.
- After `cancel`, the RPC is cancelled only when the provider future is dropped: on the
  next output poll or when the output is dropped (SDK README). It does not happen
  synchronously inside `cancel`.
- Client-streaming still dispatches at the first value or at close, and SDK output
  polling adds no earlier dispatch. For bidirectional, polling with nothing held is the
  demand that dispatches.
- The SDK documents no promise that a read that does not wait returns a value it already
  holds. If one were missed, the RPC would open first, and a bad first value would then be
  a failure instead of a refusal before dispatch.

## Not covered

- Client-streaming with values goes through the same code path but is not compared
  value by value.
- Not exercised through the bridge: client-streaming first-input refusal and later-input
  rejection (mapped as in the table), and explicit-binding or ordered-selection addressing.
- `Send`: the `Invoke` future is declared non-`Send`, to avoid assuming the adapter's
  handles are `Send`. So `BoxBindingInvoker` is not exercised; only
  `LocalBoxBindingInvoker` would apply.

## Running

From this directory, with the siblings `../adapter` and `../stock-server` in place and `protoc` on `PATH`:

```sh
cargo test --locked
```

The first build fetches the locked crates and the pinned SDK revision. The tests bind
127.0.0.1 only.
