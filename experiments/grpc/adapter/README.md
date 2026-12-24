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
| `src/limits.rs` | What a schema may cost, whoever wrote it, counted before it is built. |
| `src/imports.rs` | Makes every file a type can see a direct import, before the pool is built (see [enum values](#enum-values-behind-public-imports)). |
| `src/editions.rs` | Descriptors with their editions and features, and each Editions file rewritten as proto2 with every setting explicit, because prost-reflect builds no other. |
| `src/finished.rs` | What a finished schema may have although the library refuses it, and the reverse (GRPC-D-09). |
| `src/undeclared.rs` | What the type names of a set mean: each written out in full, imported or not, missing imports dropped, and the messages marked that need a type nothing declares. |
| `src/proto_text.rs`, `src/editions_text.rs` | One `.proto` file as text (GRPC-D-08): read by protox-parse, which knows proto2 and proto3, after what it does not know is written another way, and put back afterwards. |
| `src/text_names.rs`, `src/text_check.rs` | What a compiler does with that text: names by protoc's rules, and the checks protoc makes. |
| `tests/text/` | Texts with what protoc 33.4 made of each. `python3 tests/text/judge.py tests/text/cases.txt` asks it again. |
| `src/wire.rs` | Takes out of a received message what protobuf reads as unknown and prost-reflect does not: a field with another wire type, and a closed enum's undeclared number. Turns the items of message sets into fields and back. |
| `src/descriptor.rs` | Native machinery: descriptors to a `DescriptorPool`, selector to `MethodDescriptor`, bound-closure range check. |
| `src/google_protobuf.binpb` | The files under `google/protobuf/` that protobuf distributes, for reading `content` and for imports a set leaves out. |
| `src/discover.rs` | Offline catalog and drift reports. Never dials and never edits a document. |
| `src/protojson.rs` | ProtoJSON between SDK `JsonValue`s and `DynamicMessage`s, with no JSON text. Its test module `map_choice` covers a map and a real `oneof`, in memory; `enum_imports` covers [enum values behind public imports](#enum-values-behind-public-imports), `enum_compiled_json` covers [JSON for the compiled set](#json-for-the-compiled-set), `value_gaps` covers [map keys, field masks and other value forms](#map-keys-field-masks-and-other-value-forms), and `value_presence` covers [JSON null and presence](#json-null-and-presence). |
| `src/protojson_oracle.rs`, `tests/oracle/` | Test only: what protobuf's own C++ library answers to the same values, where this crate departs from it and why, and the kind's own rows. |
| `tests/editions.rs`, `tests/editions/` | Sets protoc wrote in every syntax and mixed, and sets no compiler writes. |
| `src/protojson_examples.rs` | Test only: ordinary values through that conversion, both ways, in memory. |
| `src/address.rs` | GRPC-D-02 dial-address grammar. |
| `src/host.rs`, `src/tls.rs` | Host-supplied binding context (`Grant`) and the single transport/target decision; its TLS material. |
| `src/lookup.rs` | What a message needs beyond the reflected schema: `Any` types and extensions, asked for once for each binding. |
| `src/connect.rs` | The connection: name lookup, TCP, TLS, HTTP/2. One per RPC, and one per reflection resolution. |
| `src/budget.rs`, `src/bound.rs` | When the deadline falls; what the server sent, recorded before tonic reads it. |
| `src/adapt.rs` | A binding's `input` and `output`: member maps, and expressions through the host's `Evaluator`. |
| `src/call.rs`, `src/error.rs` | Adapter: one typed handle per declared method kind, one RPC per invocation; its outcomes. |
| `tests/loopback.rs` | Real gRPC over 127.0.0.1 against a synthetic `local.b1.Stock` server. |
| `tests/reflection.rs`, `attempt.rs`, `joint.rs` | Opt-in reflection against the embedded twin; the shared deadline; that deadline with the message bound. |
| `tests/transport_choice.rs` | What each location form sends, with and without a plaintext election, for the call and for reflection. |
| `tests/tls.rs` | Certificates, names, client identity and refusals against a listener that has TLS. One ignored test asks for a name and is for a sandbox without lookups. |
| `tests/outcomes.rs` | Scripted answers: what is the server's status and what is not, for the call and for reflection. |
| `tests/adaptation/` | The binding's `input` and `output` beyond the kind's own cases: evaluations without end, a slow reader, hosts that evaluate nothing. |
| `tests/input_ends.rs` | What the caller still gets when an input ends the call. |
| `tests/lookup.rs` | `Any` types and extensions asked for by reflection, and lookups that fail, stall or are given up. |
| `tests/connection.rs`, `sockets.rs` | A call or resolution that ends leaves no connection, whatever ends it. |
| `tests/metadata.rs`, `bounds.rs`, `acceptance.rs`, `syntax.rs` | Metadata grants, message bounds, regressions for both, declared `syntax`. |
| `tests/server_first.rs` | Bidirectional dispatch on output demand. |
| `tests/discovery.rs`, `wire_drift.rs`, `cross.rs` | Offline discovery and drift; drift on the wire; cross-corpus rows without sockets. |
| `tests/value_roundtrip.rs` | Ordinary values through the protobuf codec under a resolved descriptor, in memory; JSON is only rendered. |
| `tests/value_choice.rs`, `value_map.rs` | The same codec path for a message in a real `oneof` (no JSON) and for a `map<string, message>` (JSON only rendered). |
| `tests/value_outer.rs` | The same codec path for outer fields beside that `oneof` or map (no JSON). |
| `tests/relative_names.rs`, `RELATIVE-NAMES.md` | Relative message names behind public imports, offline. |
| `tests/enum_values.rs` | The same for enum fields, offline. |
| `tests/enum_compiled.rs` | The same enum fields in a set that `protoc` wrote, offline (see [the compiled set](#the-compiled-set)). |
| `tests/fixtures/`, `tests/cross/` | Conformant OBIs (`stock.obi.json`: `sources.rpc` plus four bindings; `stock.reflect.obi.json`: location only), drift data, the compiled enum set (`public_enum/`) and cross-corpus inputs. |
| `tests/schema_limits.rs` | What a server's schema may cost, in memory and time, and how its names are shown. |
| `../stock-server/` | The generated **test server**, a crate of its own because it needs `protoc`. The adapter has no generated client. |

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
| none | `binding.data.input` and `binding.data.output` (GRPC-P-67 to GRPC-P-73) |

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
  - A bad value once the RPC is open cancels it as a local failure, even if it is the
    first value of a bidirectional RPC opened on demand (decision 3). Every value that had
    arrived stands, delivered or not, and so does the server's own end if its answer was
    complete. Before the RPC is open the call is refused.
- **Adaptation.** A binding's `input` applies to each input value by itself, and `output` to
  each response message when its value would be given. A member map needs nothing from the
  host, and is checked against the request type when the binding is resolved. An expression
  needs an evaluator, `Grant::with_evaluator`: this crate brings none, and without one the
  binding is refused before anything is dialed. The evaluator runs on the calling thread for
  input and on the call's task for output, so its own limits have to bound it. A failed or
  stopped evaluation is a value that cannot be sent, or `Failed(Local(ResponseDecode(..)))`.
- **Output.** For server-streaming and bidirectional methods, each response message
  becomes one value as it arrives. Nothing is aggregated and the final status is not
  waited for. Bidirectional output never waits for input to close (test: reply before
  next input). A unary or client-streaming response is held until final status `OK`.
- **Outcome.** `Completed` means the server sent status `OK`. `Failed(Status { code, message })`
  is a status the server itself sent. Its message is a local diagnostic: `Display` bounds and
  escapes it, `Debug` leaves it out, and a host masks what it knows to be secret with
  `ServerText::masked_by` before it shows the text. `Failed(NoStatus(..))` means the RPC was
  sent and ended without a status: connection lost, stream reset, an answer that is not gRPC,
  or none. `Failed(Local(..))` is locally originated (cancel, abandoned input, deadline, input
  rejection, message bounds, response decode, cardinality, compression or framing, and no
  connection). `Failed(Refused(..))` means nothing was dispatched.
- **Not done:** no implicit schema evaluation, no retries, no registry or aggregate.
  Context is never forwarded beyond what the host supplied.

## Native ProtoJSON versus JSON text

ProtoJSON semantics come from prost-reflect's parser under its default options, and its
printer for the types with a text form of their own. `src/protojson.rs` prints the rest and adds
what the library does not check: required fields, closed enums, one field under two names, and
fields that share a JSON name.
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
  Non-finite results are refused, in quotes as well.
- **Descriptor content:** the same path into `google.protobuf.FileDescriptorSet`.
  **Interim conversion, labelled:** that dynamic message is then transcoded through
  protobuf binary into the structures of `src/editions.rs` for the pool builder.
- **Output:** wire bytes, then `DynamicMessage`, then the printer above feeding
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
   yields an item that makes the encoder fail, which resets the HTTP/2 stream with `CANCEL`,
   once what had arrived is read.
5. **Target point.** The location's host and port must equal the one destination the
   grant authorizes, an address or a DNS name, or the call is refused as
   `DestinationMismatch`. `Grant::replacing(target, ..)` sends to its own target instead of
   the location, for the call and for reflection. The target needs a scheme. The kind text
   leaves open what a `grpcs://` location then requires. Here it still requires TLS: a
   `grpc://` target is refused, unless the grant elects TLS (`effective_scheme` in
   `src/host.rs`, and nowhere else). A name never stands for the address it resolves to, nor the
   reverse. A granted name is looked up at dispatch, within the deadline, and its addresses
   are tried in order, the next after 250 ms or a failure. `Grant::with_addresses` lets the host
   say where a destination is reached instead. That moves the socket only: name, certificate,
   authority, credentials and consent stay those of the destination.
6. **Transport point.** `grpcs://` is always TLS. A client identity, a server name or
   `elect_tls()` makes `grpc://` and a bare address TLS too. A CA does not: whom to trust is
   the host's own setting. An election of plaintext beside any election of TLS is refused as
   `TransportConflict`. Without either, a bare address is refused and `grpc://` is plaintext.
   Transport is decided before the destination, in one synchronous step before anything is
   dialed, shared by the call and reflection. A TLS failure ends the call; nothing is sent
   in plaintext after it. Without a CA the operating system's trust decides, as in `ob`.
   The authority sent is the target's host and port, whatever name is verified.
7. **Single-response kinds.** The message is held until the final status and is read only on
   `OK`. Any other status decides, also over a message that cannot be read, and zero or more
   than one message is then a local `ResponseCardinality` failure.
8. **Deadline is required.** It runs from dispatch, rides as `grpc-timeout` and is also
   enforced locally. Expiry cancels the RPC, unless its whole answer had arrived. What has
   arrived stands, however late the caller reads it: every whole message of a stream as a
   value, and the status if the answer was complete. Under `attempt` with a location-only source,
   one instant fixed at the first poll covers both reflection and the call. A host that does
   the two separately gives both the same instant with `resolve_reflecting_until` and
   `authorize_until`. If it passes before the RPC is opened, the call is refused
   (`Refusal::DeadlineElapsed`), as it is when no connection is made. After that it is a
   local failure, and what the server did is unknown.
9. **Metadata.** Only explicitly granted entries are sent: key grammar enforced,
   `grpc-` refused, binary only under `-bin`. Transport-owned keys (such as `te`,
   `content-type`, `connection` and `host`) and values that are empty, not printable ASCII or
   have a space at either end are refused at the grant. `Debug` shows keys, never values. tonic still adds its own
   protocol headers (`te`, `content-type`, `grpc-timeout`), and this crate its `user-agent`.
10. **Bounds.** Input nesting is limited to 100 levels (protobuf's default recursion
    limit). Messages are limited to 4 MiB unless the grant says otherwise, and exceeding
    that is a local refusal or failure, never a server status. Both channels hold one
    buffered item. Output values use the SDK's default `JsonLimits`; the native builder
    caps nesting at 128.
11. **Reflection is separately authorized.** `Grant::authorize_reflection()`
    covers the metadata added so far; metadata added later refuses reflection before
    dialing. `v1` is tried first, and `v1alpha` only when the server says it does not
    implement `v1`, by its own status `UNIMPLEMENTED` or by HTTP 404 without one, decided in one place (`Access::run`). The closure is limited to 4,096
    files and 16 MiB encoded, without comments, against a hostile server and far above any honest
    service we know of. A source pull reads the comments, so they count there. One answer is
    limited like any message (decision 10), and a server that sends every file at once can reach
    that first. Building the schema has a thread of its own and ends the wait at the deadline. A reflected binding can be authorized only under the same grant or a clone of
    it.
    A type that an `Any` names, or an extension that an input names or a response numbers,
    is asked for when a message needs it, under the same grant and within the call's
    deadline. An input that needs one is refused before the bound RPC opens. A unary or
    server-streaming call then reports the refusal through its outputs.
    A schema from a server and one in `content` have the same two further bounds: 350,000
    declarations, counted before they are decoded, and 64 MiB of full names, counted before
    they are made (`src/limits.rs`). Beyond them the adapter does not support the schema.
12. **One connection per RPC.** It is made at dispatch and closed when the RPC ends, at the
    latest one second later if the server no longer reads. Nothing is dialed or sent twice.
    `localhost` is `::1`, then `127.0.0.1`, and is not looked up (RFC 6761, 6.3). A certificate
    is still verified for the name.
13. **Metadata from a server** is limited to 16 KiB for each block of headers or trailers, as
    HTTP/2 counts it, and the server is told. Beyond it the call ends without a status, also
    where trailers over the limit held one, and `NoStatus::Protocol` or `NoStatus::OwnLimit`
    says that this side stopped.
14. **The status in the trailers counts whatever the HTTP status is** (GRPC-P-52), and also
    under a content type that is not gRPC's, where the kind leaves it open. A page from a proxy is read to its end for that, and none of it is kept. It ends
    the call at the deadline if it does not end before.

## Unsupported forms and limitations

All of these are refused before dispatch unless noted:

- A set whose files import one another in a cycle, which protobuf does not allow, and a set whose
  public imports, written out as direct imports, would copy more than 16 MiB of file names. So is
  a set whose files import so many files that import many that the pool builder would need more than
  20 million lookups.
- Location-only sources through `resolve`. Reflection needs `resolve_reflecting` or
  `attempt` (decision 11).
- Proxies; connection reuse between calls.
- `.proto` text over 1 MiB, with brackets more than 100 deep, or with more fields times number
  ranges in one message than 20 million. Its names count as those of a set do, and those that
  options use may cost 128 MiB of tries. `tests/text/cases.txt` names the few texts that protoc
  takes and this adapter refuses, each as `differs:`.
- A method that reaches a message of an edition after 2024, or a message set that the schema extends
  with number 1 or one above 536,870,911, which prost has no room for. A received item with such a
  number is left out like any unknown field if nothing declares it. A reflecting server is asked
  first, and if it declares the item the response fails. One that reaches a type
  nothing declares is refused by the kind as well (GRPC-P-15).
- A number other than 0 for a `google.protobuf.NullValue`.
- Custom options are dropped from a set, whatever their value.
- An enum without a value, and a field number from 19000 to 19999, which protobuf keeps for itself:
  prost-reflect refuses the whole set, though GRPC-D-09 does not.
- **A caller that leaves about 10,600 very small messages unread loses the call.** h2 closes the
  connection then, to guard against a server that floods it with tiny frames: each unread DATA frame
  below 256 bytes costs what it lacks to 256, and all of them together may cost 2.5 MiB. The caller
  still gets every value that arrived, 10,573 messages of 9 bytes in the measured case, and then
  `NoStatus::OwnLimit`, never an end that looks complete. h2 has a setting that would lift the
  limit, `data_frame_budget`, but hyper does not offer it.
- **A server built with tonic sees a cancelled input as ended.** The adapter resets a call that is given
  up with CANCEL, gRPC's code for it, and tonic's server gives its handler that as the ordinary end of
  the request stream, whichever client cancelled. A server that must not act on an incomplete upload
  needs a last message that says it is complete.
- Compressed messages are not read. No compression is offered.
- Reflection asks for one file at a time, so a server that never sends imports along costs
  one round trip for each.
- Leading and trailing metadata and status details are not surfaced, as the candidate
  specifies.
- The SDK's invocation bridge is not duplicated. Values are not checked against
  operation schemas.

## Running

From this directory, with Rust 1.88 or later and `protoc` on `PATH`:

```sh
cargo test --locked
```

The first build fetches the locked crates and the pinned SDK revision. Once they are fetched,
add `--offline`. The tests bind 127.0.0.1 only.

`python3 faults.py` puts each of a list of deliberate faults into the code, one at a time, and
passes only if the test that guards against it then fails. The workflow `grpc-experiment.yml`
runs the tests on Linux and Windows and the faults on Linux.

### Enum values behind public imports

A file sees what it imports and everything those imports pass on with `import public`, over any
number of links. prost-reflect 0.16.5, used alone, follows one public link and stops. Over two
links it refuses the fully qualified name that `protoc` writes, and it binds a relative name to a
type of the same name in an outer package with no error. Its walk also never ends over a cycle of
public imports.

`src/imports.rs` corrects this for embedded and reflected sets alike, with the published crate
unmodified: before the pool is built, each file gets a direct import of every file it sees, and the
public marks are dropped. The meaning of the set does not change. Once a prost-reflect release
follows every public link and ends on a cycle, the module can go.

The tests use one schema where the correct enum is `demo.cart.Shade` (`BLUE = 1`), two public links
away, and `demo.Shade` (`BLUE = 2`) is also visible:

| Tests | Descriptor set | Checks |
| --- | --- | --- |
| `src/imports.rs` | import lists only | which files each file sees; cycles, bad marks and hostile sizes |
| `tests/enum_values.rs` | written by hand | which enum is bound, for three spellings |
| `enum_imports` in `src/protojson.rs` | written by hand | which values cross as JSON, both ways |
| `tests/enum_compiled.rs` | written by `protoc` | which enum is bound |
| `enum_compiled_json` in `src/protojson.rs` | written by `protoc` | which values cross as JSON, both ways |
| `a_reflected_type_two_public_imports_away_is_bound` in `tests/reflection.rs` | written by `protoc`, served by reflection | which enum is bound |

[`tests/RELATIVE-NAMES.md`](tests/RELATIVE-NAMES.md) covers the same rule for messages.

#### The compiled set

`tests/fixtures/public_enum/compiled.hex` is a hex dump of the 523 bytes that libprotoc 33.4 wrote
for the five `.proto` files beside it. The tests never run `protoc`; only the build script
of the test server needs it. To regenerate the set and compare it with the fixture, run this from
this directory with libprotoc 33.4. It changes nothing in the repository:

```sh
protoc --version
compiled="$(mktemp)"
protoc --include_imports --descriptor_set_out="$compiled" \
  -Itests/fixtures/public_enum tests/fixtures/public_enum/case.proto
od -An -v -tx1 "$compiled" | sed -e 's/[[:space:]]*$//' -e '/^$/d' > "$compiled.hex"
diff -b "$compiled.hex" tests/fixtures/public_enum/compiled.hex
```

`protoc` warns that `outer.proto` is unused, which is expected: the correct `Shade` is not in it.
`diff` should print nothing.

### Map, oneof and value tests

42 tests cover maps, real `oneof`s and ordinary values: 11 in the `map_choice` library module
and 31 in four companion files. The six `value_gaps` tests are counted separately, under
[map keys, field masks and other value forms](#map-keys-field-masks-and-other-value-forms), and so
are the five `value_presence` tests, under [JSON null and presence](#json-null-and-presence).

| Tests | Count | Path | Described in |
| --- | --- | --- | --- |
| `map_choice` in `src/protojson.rs` | 11 | adapter JSON, both ways | [Oneof and map coverage](#oneof-and-map-coverage) |
| `tests/value_choice.rs` | 6 | codecs, no JSON | [Oneof and map coverage](#oneof-and-map-coverage) |
| `tests/value_map.rs` | 7 | codecs, JSON only rendered | [Oneof and map coverage](#oneof-and-map-coverage) |
| `tests/value_outer.rs` | 8 | codecs, no JSON | [Outer fields](#outer-fields-beside-a-oneof-or-map) |
| `tests/value_roundtrip.rs` | 10 | codecs, JSON only rendered | [Ordinary value coverage](#ordinary-value-coverage) |

To run all 42 from this directory, with Rust 1.88 or later, `protoc` on `PATH` and the locked
dependencies already fetched:

```sh
cargo test --locked --offline --lib protojson::map_choice::
cargo test --locked --offline --test value_choice --test value_map --test value_outer --test value_roundtrip
```

Check the counts as well as the exit status: a filter that matches nothing also succeeds.

All 42 work in memory. None makes an RPC, so a pass says nothing about what a gRPC service
accepts or returns. They use only prost and prost-reflect: this crate has no harness for a peer
built on another protobuf implementation. Three separate C++ programs were run on a few other values
(see [C++ observations](#c-observations-outside-this-crate)).

### Ordinary value coverage

Two files check ordinary values against hand-written wire bytes: `tests/value_roundtrip.rs` and
`src/protojson_examples.rs`, whose own tests are not among the 42 above. They take different
paths, and neither dials.

- **Codec** (`tests/value_roundtrip.rs`): wire bytes to and from `DynamicMessage`, under a
  descriptor from `GrpcBinding::resolve`, checked against hand-written prost-derived types
  (`Level`, and `Nesting`, which holds one), except the unpacked `int64` case, which is only
  decoded. JSON is rendered from the message, never read into one, and not through
  `src/protojson.rs`.
- **Adapter** (`src/protojson_examples.rs`): `input_message` (`JsonValue` to message) and
  `json_from_message` (wire bytes to `JsonValue`), the functions `src/call.rs` uses. The
  descriptor comes from `descriptor::pool`, with no OBI or `resolve`, and no prost-derived
  type is compared.

To run only these two, split-message cases included, from this directory, with Rust 1.88 or
later, `protoc` on `PATH` and the locked dependencies (the pinned SDK revision included) already
fetched:

```sh
cargo test --locked --offline --lib protojson_examples::
cargo test --locked --offline --test value_roundtrip
```

| Case | Codec | Adapter |
| --- | --- | --- |
| JSON names; enum names; exact 64-bit integers | yes, rendered only | yes, both ways |
| Optional scalar or enum: explicit default kept, absent omitted | yes | yes |
| Singular message: empty (`52 00`, `{"remark":{}}`) kept, absent omitted | yes | yes; `null` reads as absent here, unlike in the `google.protobuf.Value` field `setting` under [JSON null and presence](#json-null-and-presence) |
| Repeated messages: order and duplicates | yes | yes |
| Repeated messages: an empty element keeps its place | no | yes |
| Singular message split across wire records: merged | yes; JSON from the merged wire only | yes, wire to JSON only |
| Wire fields out of order | yes | interleaved message fields only |
| Unpacked `int64` | decoded only | no |
| Real `oneof` of a string and an `int32`; `bytes` | no | yes |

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
  Neither covers a message in a `oneof` or map (see below), or enums or unknown fields across
  the records of a split message.
- **Independence.** `prost-reflect` is built on `prost`, so the codec comparison is not fully
  independent. The hand-written bytes and values are the stronger check.
- **Schemas.** Neither checks a value against an operation schema.

### Oneof and map coverage

`tests/value_choice.rs` and `tests/value_map.rs` take the codec path only, in memory. Each
hand-written wire is read by two codecs:

- **prost's own codec**, into prost-derived types declared by hand in the test file. They are
  not generated and never consult a descriptor. Each `Level` declares every field of its
  widened schema; only `Picked`, the message inside the `oneof`, is partial.
- **prost-reflect**, into a `DynamicMessage` under the descriptor that `GrpcBinding::resolve`
  builds from the document's embedded content. This is not gRPC Server Reflection.

The independence limit above applies here too. To run only these two, under the same
conditions as above:

```sh
cargo test --locked --offline --test value_choice
cargo test --locked --offline --test value_map
```

| Case | Message in a real `oneof` (`value_choice.rs`) | `map<string, message>` value (`value_map.rs`) |
| --- | --- | --- |
| Later record of the same case or key | merges with the earlier one | replaces the earlier value |
| Later empty record of the same case or key | clears nothing | replaces the value with an empty one |
| Another case or key in between | another case discards the earlier message; switching back starts empty | another key's value is untouched |
| Empty message | its case is still selected | the entry is still present |
| `optional` scalar set to zero inside the message | present | present |
| JSON | none | rendered only |

Map entries have no order on the wire, so map encodings are compared as values, never as
bytes. In all four companion files `GrpcBinding::resolve` reads the embedded descriptor set
through `src/protojson.rs`, but the test messages never pass through it. Neither file here dials
or checks a value against an operation schema. Each one's opening comment lists the shapes it
does not cover.

The `map_choice` module in `src/protojson.rs` takes the adapter path: `input_message` and
`json_from_message`, in memory, under a descriptor from `descriptor::pool`. Ten of its 11 tests
use one `StockLevel` that has both fields; the names test has a small schema of its own. They
cover:

- **Presence:** `held = 0`, an empty `picked`, an empty map value and `title = ""` are kept both
  ways; an absent `held` is not emitted.
- **Map entries:** two entries keep their own values, in either wire order.
- **Exclusivity:** the descriptor puts `picked` and `title`, and no other field, in one real
  `oneof`. When a wire sends both in turn, only the last is emitted, and switching back to
  `picked` does not restore its earlier fields.
- **Split `picked`:** records with no other choice between them are emitted as one `picked`. A
  later `held = 0` replaces the earlier value, and an empty record clears nothing.
- **Repeated map key:** the last value is emitted whole, even if empty, with nothing merged from
  the earlier one. Another key keeps its value.
- **Outer fields:** the outer `count` and `held = 0` are emitted beside inner fields of the same
  names, in three record orders beside `picked` and one beside the map. Neither level supplies a
  field that only the other has.
- **Names:** inside map values, `optional` and `oneof` fields such as `reserved_count` and
  `short_name` are emitted in lowerCamelCase, and that JSON is read back as the same message.

A consumer of the JSON sees only the final value, not that a switch, split or repeated key
happened. JSON input cannot express a split. Not tried in this module: JSON input that names both
choices, repeats a key or uses the original proto names; a message that sets both the map and a
choice; malformed wires; and size or nesting limits. It also has no OBI, `resolve`, RPC, operation
schema or generated type, says nothing about unknown fields, and does not show that a service
accepts these values. To run only this module, under the same conditions as above:

```sh
cargo test --locked --offline --lib protojson::map_choice::
```

### Outer fields beside a oneof or map

`tests/value_outer.rs` checks that the outer `count` and `optional` `held` are unaffected by a
`oneof` or map beside them, whose messages have fields of the same names and numbers. It reads
the two schemas from the `LEVEL` constants in `value_choice.rs` and `value_map.rs`, and uses the
same two codecs, in memory. The independence limit above applies.

| Case | Beside the `oneof` | Beside the map |
| --- | --- | --- |
| Outer `count = 9` and a present `held = 0`, sent before, after and around the field | kept with each case, an empty message and no selection | kept with two entries, an inner `held = 0`, an empty value and no entries |
| A field set only inside | not present outside | not present outside |
| Change on the wire, outer records in between | same-case records still merge; switching to `title`, or there and back, keeps the outer values | a later record of the key still replaces the value; the outer values and the other key are kept |
| Change made on the decoded value, then encoded | switching there and back keeps the outer values | replacing one entry keeps the outer values and the other key |

To run all 8 tests, or only the 4 for either field, under the same conditions as above:

```sh
cargo test --locked --offline --test value_outer
cargo test --locked --offline --test value_outer -- selection switching_the_case
cargo test --locked --offline --test value_outer -- entry map_entries
```

Not covered:

- JSON in either direction, the conversion in `src/protojson.rs` for these messages, RPCs, and
  operation schemas.
- Outer values other than `count = 9` and `held = 0` (each also absent in the second row), or an
  outer field sent twice.
- A `oneof` and a map in the same message, clearing a selection or removing an entry, deeper
  nesting, and unknown fields.
- Exact encodings: what each codec writes is read back and compared as a value, not as bytes.

### Map keys, field masks and other value forms

The six `value_gaps` tests in `src/protojson.rs` take the adapter path in memory: `input_message`
(JSON to wire) and `json_from_message` (wire to JSON). Wires and JSON are written by hand, and what
the adapter encodes is compared byte for byte. Two of the tests check these values both ways:

| Test | JSON | Wire |
| --- | --- | --- |
| `int64_map_keys_beyond_binary64_cross_both_ways` | `{"levels":{"9007199254740993":4}}` | `0a 0b 08 81 80 80 80 80 80 80 10 10 04` |
| the same | `{"levels":{"-9007199254740993":4}}` | `0a 0d 08 ff ff ff ff ff ff ff ef ff 01 10 04` |
| `a_field_mask_path_changes_case_both_ways` | `{"mask":"unitCost"}` | `0a 0b 0a 09 75 6e 69 74 5f 63 6f 73 74` |

- **Keys:** `levels` is a `map<int64, uint32>`. The keys are ±(2^53 + 1), which binary64 cannot hold.
  Every digit is kept, and the value 4 stays a JSON number.
- **Mask:** the path is `unit_cost` on the wire and `unitCost` in JSON. It is data: the message
  declares no such field, and nothing checks the path against a message.

The other four tests:

- **Durations, both ways:** `1.5s` is emitted as `1.500s` and `-0.5s` as `-0.500s`. Both spellings of
  each are read as the same wire.
- **Timestamps, both ways:** `2024-01-01T00:00:00Z` is `0a 06 08 80 81 c8 ac 06`, and
  `2024-01-01T00:00:00.500Z` is `0a 0c 08 80 81 c8 ac 06 10 80 ca b5 ee 01`. The input
  `2024-01-01T01:00:00.500+01:00` is read as that second wire. The wire keeps no offset, so the
  output is always in `Z`.
- **Non-finite floats, output only:** a `float` `NaN` or `Infinity` and a `double` `-Infinity` are
  emitted as strings.
- **Base64:** URL-safe or unpadded input is read as the same bytes, which are emitted in the padded
  standard form.

To run them, under the same conditions as above:

```sh
cargo test --locked --offline --lib protojson::value_gaps::
```

Not covered by `value_gaps`:

- **Keys:** other key types, the `int64` limits, and more than one entry or a repeated key.
- **Masks:** no path, several paths, a dotted path, a name that does not survive the change of case,
  and `"unit_cost"` as the JSON spelling.
- **Timestamps:** range limits, malformed strings, other fraction lengths, times before 1970, and
  offsets that are negative or change the date.
- **Other forms:** duration limits or malformed strings, non-finite input, and malformed base64.
- **Context:** an OBI, `resolve`, reflection, an RPC or an operation schema. The descriptor is written
  by hand, with local copies of `Duration`, `FieldMask` and `Timestamp`.

#### C++ observations, outside this crate

Three separate C++ programs were run, each with `protoc` 33.4 and the protobuf headers of the same
release. None is bundled with this crate and no Cargo target runs them, so the commands in this file
do not reproduce these results.

**Keys and masks.** The first program's log shows 44 checks passed and none failed. There are 11 for
each value: 3 on a message built in C++, 4 from bytes and 4 from JSON.

| Value | Checks | Matching Rust test |
| --- | --- | --- |
| The two `int64` keys in the table above | 22 | yes |
| The mask path in the table above | 11 | yes |
| `{"entries":{"9007199254740993":"ok"}}`, a string value | 11 | none |

For the two `int64` keys and the mask path, C++ wrote the same bytes and JSON as in the `value_gaps`
table, and read both. It also accepted the mask spelling `"unit_cost"` in JSON. That is an
observation, not one of the 44 checks: the log does not show what was decoded, and no Rust test
tries it.

**Timestamps.** The second program is an independent control that uses generated C++ code. Its log
shows 30 checks passed and none failed: 11 for the whole second and 19 for the half second. C++
wrote the same bytes and JSON as the Rust test expects, and read both, the `+01:00` input included.
Four of the 19 cover `2024-01-01T00:00:00.5Z`, which is read as the same half second and written back
as `.500Z`; no Rust test tries that spelling.

**Null and presence.** The third program also uses generated C++ code, for a message with the same two
fields as in [JSON null and presence](#json-null-and-presence). Its log shows 100 checks passed and
none failed:

| Message | Checks | Matching Rust case |
| --- | --- | --- |
| Neither field, from `{}` and `{"limit":null}` | 15 | yes |
| `setting` null, with `limit` omitted or null | 15 | yes |
| `setting` `"x"`, with `limit` omitted or null | 15 | only with `limit` omitted; the 4 checks from `{"setting":"x","limit":null}` have none |
| `setting` `"x"` and `limit` 7 | 11 | yes |
| `setting` null and `limit` 7; `setting` 1.5; `setting` `false`; `limit` 0 | 44 | none |

For the matching cases, C++ wrote the same bytes and JSON as the Rust tests expect, and read both. The
Rust case with `limit` 7 alone has no C++ check, and neither does the typed `None`.

The C++ programs never exchanged data with the Rust tests; they agree only on the same constants.
Durations, non-finite floats and base64 have no C++ check.

### JSON null and presence

The five `value_presence` tests in `src/protojson.rs` check what JSON `null` means in two fields of one
proto3 message: `google.protobuf.Value setting = 1` and `optional int32 limit = 2`. In `setting`,
`null` is a present value. In `limit`, it is the same as leaving the field out. All work in memory.

| JSON input | Wire | JSON output |
| --- | --- | --- |
| `{}` | empty | `{}` |
| `{"limit":null}` | empty | `{}` |
| `{"setting":null}` | `0a 02 08 00` | the same |
| `{"setting":null,"limit":null}` | `0a 02 08 00` | `{"setting":null}` |
| `{"setting":"x"}` | `0a 03 1a 01 78` | the same |
| `{"limit":7}` | `10 07` | the same |
| `{"setting":"x","limit":7}` | `0a 03 1a 01 78 10 07` | the same |

| Test | Checks |
| --- | --- |
| `control_the_typed_peer_and_the_json_keys_are_as_written` | the table itself, without the adapter: a hand-written prost type writes and reads each wire, and each JSON text has the members it should |
| `null_is_sent_as_present_only_in_the_value_field` | `input_message`: field presence, exact bytes, and the same value read back by the prost type |
| `a_null_member_is_answered_only_for_a_present_null_value` | `json_from_message`: an absent field has no member, never a `null` one |
| `a_none_written_as_null_is_present_only_in_the_value_field` | a Rust `None` serialized as `null`: present in `setting`, absent in `limit` |
| `explicit_null_and_absence_return_as_the_same_bytes_through_their_own_answer` | wire to JSON and back to wire in one continuous trip, from the two wires below |

So a typed caller that means to leave a `Value` field unset must omit the member, not write `null`.

**Continuous trip:** the other four tests never join the two directions. The fifth passes the JSON
value from `json_from_message` itself, not a copy of its text, straight to `input_message`, and
requires the starting bytes back:

| Start | JSON in between | Bytes back |
| --- | --- | --- |
| explicit null, `0a 02 08 00` | `{"setting":null}` | `0a 02 08 00` |
| both fields absent, empty | `{}` | empty |

A `Value` with no kind set (`0a 00`) is outside the assertions: no `value_presence` test tries it, so
a pass says nothing about it.

To run the five, under the same conditions as above:

```sh
cargo test --locked --offline --lib protojson::value_presence::
```

Not covered by `value_presence`:

- **Other continuous trips:** any start but the two above, and JSON to wire and back to JSON.
- **Other values:** a `Value` with no kind set, or holding a number, boolean, object or list; and
  `null` inside a `Struct`, list, map, `oneof`, wrapper or `Any`.
- **Other combinations:** `setting` null beside a present `limit`, `setting` `"x"` beside a null
  `limit`, and an explicit `limit` of 0.
- **Context:** an OBI, `resolve`, reflection, an RPC or an operation schema. The descriptor is written
  by hand, with a local copy of `struct.proto`.
- **Independence:** the prost type uses prost's own codec, on which prost-reflect is built. The
  hand-written bytes are the stronger check. The
  [C++ observations](#c-observations-outside-this-crate) come from another implementation, but they
  do not run the adapter.
