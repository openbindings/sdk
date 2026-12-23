# grpc-kind-trial (isolated prototype)

This crate is an isolated prototype of a first-party gRPC binding kind for the
OpenBindings 0.2 preview. It reads the unreleased `openbindings.grpc` candidate (the
pre-kind draft in `openbindings/spec` at `21c16bc`) after migrating that candidate to
source `kind`/`data`. It is `publish = false` and has its own `[workspace]`. There is no
CLI. Nothing here is a publication, a conformance claim or a production adoption.

The candidate's proposed identifier `openbindings.grpc@1` is kept only for draft
discussion. The crate reads exactly one kind, the private test identifier
`local.grpc.ac13` (`PROTOTYPE_KIND`). It refuses every other kind, the candidate
identifier included.

## Layout

| Path | Role |
| --- | --- |
| `src/resolve.rs` | Binding interpretation: `GrpcBinding::resolve(&openbindings::Binding)`, with no host, runtime or network. Also the opt-in `resolve_reflecting`, `attempt`, and `authorize`. |
| `src/reflect.rs` | Server Reflection for location-only sources. |
| `src/descriptor.rs` | Native machinery: descriptors to a `DescriptorPool`, selector to `MethodDescriptor`, bound-closure range check. |
| `src/discover.rs` | Offline catalog and drift reports. Never dials and never edits a document. |
| `src/protojson.rs` | ProtoJSON between SDK `JsonValue`s and `DynamicMessage`s, with no JSON text. |
| `src/protojson_examples.rs` | Test only: ordinary values through that conversion, both ways, in memory. |
| `src/address.rs` | GRPC-D-02 dial-address grammar. |
| `src/host.rs` | Host-supplied binding context (`LoopbackGrant`) and the single transport/target decision. |
| `src/budget.rs`, `src/bound.rs` | When the deadline falls; the message bound as a local decision. |
| `src/call.rs`, `src/error.rs` | Adapter: one typed handle per declared method kind, one RPC per invocation; its outcomes. |
| `tests/loopback.rs` | Real gRPC over 127.0.0.1 against a synthetic `local.b1.Stock` server. |
| `tests/reflection.rs`, `attempt.rs`, `joint.rs` | Opt-in reflection against the embedded twin; the shared deadline; that deadline with the message bound. |
| `tests/transport_choice.rs` | What each location form sends, with and without a plaintext election, for the call and for reflection. |
| `tests/metadata.rs`, `bounds.rs`, `acceptance.rs`, `syntax.rs` | Metadata grants, message bounds, regressions for both, declared `syntax`. |
| `tests/server_first.rs` | Bidirectional dispatch on output demand. |
| `tests/discovery.rs`, `wire_drift.rs`, `cross.rs` | Offline discovery and drift; drift on the wire; cross-corpus rows without sockets. |
| `tests/value_roundtrip.rs` | Ordinary values through the protobuf codec under a resolved descriptor, in memory; JSON is only rendered. |
| `tests/fixtures/`, `tests/cross/` | Conformant OBIs (`stock.obi.json`: `sources.rpc` plus four bindings; `stock.reflect.obi.json`: location only), drift data and cross-corpus inputs. |
| `proto/stock.proto`, `build.rs` | Generates the **test server only**. The adapter has no generated client. |

The crate implements neither the SDK's binding-invoker nor its operation-invoker. It
uses only the `openbindings` document crate: `validate_document`, `ConformantDocument`,
`Binding`, `Source` and `JsonValue`. The `openbindings-invocation` crate and the core
spec are untouched.

## Data contract (migrated grammar)

| Pre-kind candidate | This prototype |
| --- | --- |
| source `bindingSpec: "openbindings.grpc@1"` | source `kind: "local.grpc.ac13"` |
| source `location` | `source.data.location` |
| source `content` | `source.data.content` |
| binding `selector` | `binding.data.selector` |

A document that still uses the stale fields is not a conformant OBI under the SDK
(OBI-02). The tests check this.

The carried meanings are kept:
- `location` is required and uses one of the three port-explicit forms.
- With embedded `content`, reflection is never consulted. Without it, `resolve` returns
  `NotCovered`; only `resolve_reflecting` and `attempt` reflect.
- The selector is `<fully-qualified-service>/<method>`, matched byte-exactly against
  the declared services. There is no case folding and no leading-dot form.
- The accepted schema range is checked per bound method's transitive message closure,
  so files outside it are inert.

## Behavior

- **Shape.** The method descriptor alone decides it: `Unary`, `ServerStreaming`,
  `ClientStreaming` or `Bidirectional` (`Interaction`). Operations carry no cardinality.
  A test changes only `serverStreaming` in the carried set and gets a different shape.
- **Route.** The route is built from the resolved descriptor
  (`/<service full name>/<method>`), never from the selector text or a hardcoded name.
- **Input.** One input value is one request message.
  - Unary and server-streaming `start` takes at most one value, and an absent input is
    the empty message. A bad input is refused before dispatch.
  - For streaming input, `close()` with no values sends zero messages.
  - A first streaming value supplied before dispatch is checked first. If it does not
    unmarshal or exceeds the message bound, it is refused and no RPC opens.
  - A bad value after dispatch cancels the RPC as a local failure, even if it is the
    first value of a bidirectional RPC opened on demand (decision 3). Delivered outputs
    stand.
- **Output.** For server-streaming and bidirectional methods, each response message
  becomes one value as it arrives. Nothing is aggregated and the final status is not
  waited for. Bidirectional output never waits for input to close (test: reply before
  next input). A unary or client-streaming response is held until final status `OK`.
- **Outcome.** `Completed` means status `OK`. `Failed(Status(code))` carries the code
  only. `Failed(Local(..))` is locally originated (cancel, abandoned input, deadline,
  input rejection, message bounds, response decode, response cardinality, transport).
  `Failed(Refused(..))` means nothing was dispatched.
- **Not done:** no implicit schema evaluation, no retries, no registry or aggregate.
  Context is never forwarded beyond what the host supplied.

## Native ProtoJSON versus JSON text

ProtoJSON semantics come from prost-reflect's parser and printer under their default
options:
- unknown fields are refused and there are no alternate coercions;
- `json_name` spellings are used;
- 64-bit integers are written as strings;
- enum names are written;
- defaults without presence are omitted.

None of this depends on a JSON text roundtrip:

- **Input:** SDK `JsonValue`, then this crate's serde `Deserializer` over `JsonRef`,
  then `DynamicMessage`. There is no text and no `serde_json::Value`. Integral
  fields take only exact in-range integers. Float and double tokens are rounded once, at
  the field's own width. Free-form numbers cross as exact u64/i64, or as binary64.
  Non-finite results are refused, with one gap: prost-reflect stores a quoted float or
  double numeral beyond the field's range as an infinity.
- **Descriptor content:** the same path into `google.protobuf.FileDescriptorSet`.
  **Interim conversion, labelled:** that dynamic message is then transcoded through
  protobuf binary into `prost_types::FileDescriptorSet` for the pool builder.
- **Output:** wire bytes, then `DynamicMessage`, then prost-reflect's serializer feeding
  `JsonValue::from_native`, the SDK's native builder, with no text. The SDK marks
  `from_native` as experimental. The text-producing fallback, `from_serializable`, is
  deliberately not used.

## Consequential decisions

These are the prototype's choices, open to change.

1. **Kind.** Only `local.grpc.ac13`, matched exactly. `openbindings.grpc@1` is refused
   because it is unpublished (PB-01).
2. **Closed data objects.** Unknown members of source `data` or binding `data` are
   refused, extending the family's loud unknown-input posture to the migrated data
   objects. The candidate is silent here because it predates `data`.
3. **Streaming startup.** A client-streaming RPC opens at the first valid value or at
   `close()`; awaiting output does not open it. A bidirectional RPC opens exactly once,
   at whichever comes first: a valid first value, `close()`, or the first poll of
   `Outputs::next` with input open and nothing sent. That poll sends no request message,
   so a server that speaks first is heard (revised candidate §8). A `next` future that is
   never polled opens nothing.
4. **Dropping unclosed `Inputs` cancels the RPC.** It never half-closes, so a partial
   input sequence is never presented as complete. Implementation: the request stream
   yields an item that makes the encoder fail, which resets the HTTP/2 stream.
5. **Target point not implemented.** The location's dial address must equal the host's
   authorized loopback `SocketAddr`, or the call is refused as `DestinationMismatch`.
   DNS hosts are refused because nothing is ever resolved.
6. **Transport point.** `grpcs://` is always TLS, and a plaintext election never
   downgrades it (revised candidate §4). There is no TLS transport, so `grpcs://` is
   refused as `TransportNotCovered` with or without the election. A bare address needs
   the election; `grpc://` does not. Transport is decided before the destination, in one
   synchronous step before anything is dialed, shared by the call and reflection.
7. **Single-response kinds.** The value is held and delivered only on final status `OK`.
   Zero or more than one response message is a local `ResponseCardinality` failure.
8. **Deadline is required.** It runs from dispatch, rides as `grpc-timeout` and is also
   enforced locally. Expiry cancels the RPC. Under `attempt` with a location-only source,
   one instant fixed at the first poll covers both reflection and the call. If it has
   passed, the call is not dispatched and ends as a local `DeadlineElapsed`.
9. **Metadata.** Only explicitly granted entries are sent: key grammar enforced,
   `grpc-` refused, binary only under `-bin`. Transport-owned keys (such as `te`,
   `content-type`, `connection` and `host`) and empty or non-printable ASCII values are
   refused at the grant. `Debug` shows keys, never values. tonic still adds its own
   protocol headers (`te`, `content-type`, `grpc-timeout`, `user-agent`).
10. **Bounds.** Input nesting is limited to 100 levels (protobuf's default recursion
    limit). Messages are limited to 4 MiB unless the grant says otherwise, and exceeding
    that is a local refusal or failure, never a server status. Both channels hold one
    buffered item. Output values use the SDK's default `JsonLimits`; the native builder
    caps nesting at 128.
11. **Reflection is separately authorized.** `LoopbackGrant::authorize_reflection()`
    covers the metadata added so far; metadata added later refuses reflection before
    dialing. `v1` is tried first, and `v1alpha` only after status `UNIMPLEMENTED`. The
    closure is limited to 32 files. A reflected binding can be authorized only under the
    same grant or a clone of it.

## Unsupported forms and limitations

All of these are refused before dispatch unless noted:

- Location-only sources through `resolve`. Reflection needs `resolve_reflecting` or
  `attempt` (decision 11).
- String `content` (single-file `.proto` text).
- Secure destinations: every `grpcs://` location, and TLS or mutual-TLS material.
- DNS-named locations; non-loopback grants; target override.
- Any descriptor set carrying an Editions file, or a file with an explicitly empty
  `syntax`. The whole set is withheld, because prost-reflect 0.16.5 cannot build it.
  Groups and required presence are checked and refused per the candidate.
- **Wider than its cause:** a carried set that prost-reflect's pool builder rejects,
  such as one with a dangling type reference, refuses every binding of that source.
  The candidate's smallest-unit confinement is not implemented for that case.
- tonic can synthesize some statuses locally (for example on transport errors). Its
  deadline timer and an over-bound response are recognised and reported as local. Any
  other is reported as `Status` and cannot be told apart from a server status.
- Leading and trailing metadata and status details are not surfaced, as the candidate
  specifies.
- The SDK's invocation bridge is not duplicated. Values are not checked against
  operation schemas.

## Running

From this directory, with `protoc` on `PATH`:

```sh
cargo test --locked
```

The first build fetches the locked crates and the pinned SDK revision. The tests bind
127.0.0.1 only.

### Ordinary value coverage

Two test files check ordinary values against hand-written wire bytes. They take different
paths, and neither dials:

- **Codec** (`tests/value_roundtrip.rs`): wire bytes to and from `DynamicMessage`, under a
  descriptor from `GrpcBinding::resolve`, checked against hand-written prost-derived types
  (`Level`, and `Nesting`, which holds one), except the unpacked `int64` case, which is only
  decoded. JSON is rendered from the message, never read into one, and not through
  `src/protojson.rs`.
- **Adapter** (`src/protojson_examples.rs`): `input_message` (`JsonValue` to message) and
  `json_from_message` (wire bytes to `JsonValue`), the functions `src/call.rs` uses. The
  descriptor comes from `descriptor::pool`, with no OBI or `resolve`, and no prost-derived
  type is compared.

To run only these two, split-message cases included, from this directory, with `protoc` on
`PATH` and the locked dependencies (the pinned SDK revision included) already fetched:

```sh
cargo test --locked --offline --lib protojson_examples::
cargo test --locked --offline --test value_roundtrip
```

| Case | Codec | Adapter |
| --- | --- | --- |
| JSON names; enum names; exact 64-bit integers | yes, rendered only | yes, both ways |
| Optional scalar or enum: explicit default kept, absent omitted | yes | yes |
| Singular message: empty (`52 00`, `{"remark":{}}`) kept, absent omitted | yes | yes; `null` reads as absent |
| Repeated messages: order and duplicates | yes | yes |
| Repeated messages: an empty element keeps its place | no | yes |
| Singular message split across wire records: merged | yes; JSON from the merged wire only | yes, wire to JSON only |
| Wire fields out of order | yes | interleaved message fields only |
| Unpacked `int64` | decoded only | no |
| Real `oneof`; `bytes` | no | yes |

A peer may send a singular message field in several records. They are read as one message:

- A field set in only one record is kept, and repeated fields append in wire order.
- The last value of a singular scalar wins, even an explicit default. Without presence, that
  default is then omitted from the JSON.
- An empty record makes the message present but clears nothing.
- A message inside the split one merges by the same rules (codec only).
- Records of a repeated message field never merge: each is one element, even if empty
  (beside a split field, adapter only).

JSON input cannot express a split, so there is no JSON-to-wire case.

Outside these two files' coverage:

- **Calls.** Both work in memory, so neither shows a nested or split message crossing in an
  RPC. The adapter cases stop at the conversion functions.
- **Default overwrites.** Resetting a scalar without presence is checked only in the adapter
  file, for a string. The codec file resets an `optional` `int32` instead.
- **Other nested shapes.** The codec file nests two levels at most, the adapter file one.
  Neither covers a message in a `oneof` or map, or enums or unknown fields across the records
  of a split message.
- **Independence.** `prost-reflect` is built on `prost`, so the codec comparison is not fully
  independent. The hand-written bytes and values are the stronger check.
- **Schemas.** Neither checks a value against an operation schema.
