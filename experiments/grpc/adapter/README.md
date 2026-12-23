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
| `src/protojson.rs` | ProtoJSON between SDK `JsonValue`s and `DynamicMessage`s, with no JSON text. Its test module `map_choice` covers a map and a real `oneof`, in memory; `enum_imports` covers [enum values behind public imports](#enum-values-behind-public-imports), `enum_compiled_json` covers [JSON for the compiled set](#json-for-the-compiled-set), `value_gaps` covers [map keys, field masks and other value forms](#map-keys-field-masks-and-other-value-forms), and `value_presence` covers [JSON null and presence](#json-null-and-presence). |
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
| `tests/value_choice.rs`, `value_map.rs` | The same codec path for a message in a real `oneof` (no JSON) and for a `map<string, message>` (JSON only rendered). |
| `tests/value_outer.rs` | The same codec path for outer fields beside that `oneof` or map (no JSON). |
| `tests/relative_names.rs`, `RELATIVE-NAMES.md` | Relative message names behind public imports, offline, with one ignored test for a known case that silently binds the wrong type (see [limitations](#unsupported-forms-and-limitations)). |
| `tests/enum_values.rs` | The same for enum fields, offline, with four ignored tests: three bind the wrong enum and one is refused (see [enum values](#enum-values-behind-public-imports)). |
| `tests/enum_compiled.rs` | The same enum fields in a set that `protoc` wrote, offline, with one ignored test: the valid set is refused (see [the compiled set](#the-compiled-set)). |
| `tests/fixtures/`, `tests/cross/` | Conformant OBIs (`stock.obi.json`: `sources.rpc` plus four bindings; `stock.reflect.obi.json`: location only), drift data, the compiled enum set (`public_enum/`) and cross-corpus inputs. |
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

- **Not refused, silently wrong type:** a relative type name (no leading dot) in an embedded
  descriptor set can bind to the wrong message or enum with no error. In the known case, the
  intended type is visible only through one chain of two public imports, and a type of the same
  name in an outer package is also visible. prost-reflect 0.16.5 misses the second public import
  and binds the outer type. In the message test, `note` is then encoded as field 2 instead of
  field 1. In the enum tests, `BLUE` is sent as 2 instead of 1, and a correct 1 is read as an
  unnamed number (see [enum values](#enum-values-behind-public-imports)). This is unresolved.
  The silent case needs a set that still holds the relative name; the tests write theirs by hand.
  `protoc` writes fully qualified names, and the set that libprotoc 33.4 wrote for the enum
  layout is refused whole instead (see [the compiled set](#the-compiled-set)). Reflected sets use
  the same pool builder but are not tested for this.
  [`tests/RELATIVE-NAMES.md`](tests/RELATIVE-NAMES.md) has the workarounds and the untested
  forms. It describes messages, but its workarounds have the same effect on these enum fields:
  a direct import of the declaring file binds the intended enum with either spelling, and a
  fully qualified name behind two public imports is refused.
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

From this directory, with Rust 1.88 or later and `protoc` on `PATH`:

```sh
cargo test --locked
```

The first build fetches the locked crates and the pinned SDK revision. Once they are fetched,
add `--offline`. The tests bind 127.0.0.1 only.

### Enum values behind public imports

16 tests check enum fields whose type is two public imports away. Seven are controls and nine are
ignored known limitations. All work in memory. The correct enum is `demo.cart.Shade`
(`BLUE = 1`); the wrong one is `demo.Shade` (`BLUE = 2`).

| Tests | Count | Descriptor set | Checks |
| --- | --- | --- | --- |
| `tests/enum_values.rs` | 6 | written by hand | which enum is bound |
| `enum_imports` in `src/protojson.rs` | 5 | written by hand | which values cross as JSON |
| `tests/enum_compiled.rs` | 3 | written by `protoc` | which enum is bound |
| `enum_compiled_json` in `src/protojson.rs` | 2 | written by `protoc`; the control edits it | which values cross as JSON |

The first 11 are described first. The other 5 are under [the compiled set](#the-compiled-set).

Run these from this directory, with Rust 1.88 or later, `protoc` on `PATH` and the locked
dependencies already fetched. First check which prost-reflect is selected:

```sh
cargo tree --locked --offline -i prost-reflect
```

`prost-reflect v0.16.5` alone is the published crate, which `Cargo.lock` selects. A path after it
means a local copy; the version number does not tell the two apart.

**Default.** Both commands should pass, with either copy:

```sh
cargo test --locked --offline --test enum_values
cargo test --locked --offline --lib protojson::enum_imports::
```

| Command | Expected |
| --- | --- |
| `--test enum_values` | 2 passed, 0 failed, 4 ignored |
| `--lib protojson::enum_imports::` | 2 passed, 0 failed, 3 ignored |

**Known-red probes.** These run only the ignored tests, which assert the correct answer. Run them
separately, because Cargo stops at the first failing test target:

```sh
cargo test --locked --offline --test enum_values -- --ignored
cargo test --locked --offline --lib protojson::enum_imports:: -- --ignored
```

| Command | Published 0.16.5 | Local copy of 0.16.5 |
| --- | --- | --- |
| `--test enum_values -- --ignored` | 0 passed, 4 failed | 4 passed, 0 failed |
| `--lib protojson::enum_imports:: -- --ignored` | 0 passed, 3 failed | 3 passed, 0 failed |

The local copy is a separate experiment. It is not in this directory, not selected and not
qualified for adoption.

A nonzero exit alone proves nothing. With the published crate, each of these seven failures must be
the test's final `left == right` assertion, with the values below: on its `left` line, except the
sent bytes, which are in the assertion message. The binding tests must show the same enum, or the
same missing name, for `adapter` and `prost-reflect alone`:

| Binding test (`known_limitation_two_public_hops_…`) | Published 0.16.5 | Correct |
| --- | --- | --- |
| `singular_binds_the_inner_enum`, `repeated_…`, `map_…` | `Ok("demo.Shade { BLUE = 2 }")` | `Ok("demo.cart.Shade { BLUE = 1 }")` |
| `fully_qualified_binds_the_inner_enum` | `Err`: `name 'demo.cart.Shade' is not defined` (the adapter prefixes `content: `) | `Ok("demo.cart.Shade { BLUE = 1 }")` |

| Value test (`known_limitation_two_public_hops_…`) | Published 0.16.5: sent | Published 0.16.5: JSON from the correct wire | Correct wire | Correct JSON |
| --- | --- | --- | --- | --- |
| `singular_crosses_blue` | `08 02` | `{"tone":1}` | `08 01` | `{"tone":"BLUE"}` |
| `repeated_crosses_blue` | `12 03 02 00 02` | `{"tones":[1,"UNKNOWN",1]}` | `12 03 01 00 01` | `{"tones":["BLUE","UNKNOWN","BLUE"]}` |
| `map_crosses_blue` | `1a 07 0a 03 73 6b 79 10 02` | `{"named":{"sky":1}}` | `1a 07 0a 03 73 6b 79 10 01` | `{"named":{"sky":"BLUE"}}` |

So these seven are six wrong enums and one refusal. Any other failure is a different problem,
including a panic at `a valid descriptor set`, `refused:` or a decode error.

These 11 do not cover reflected sets, live calls, a set that `protoc` wrote, or values under the
fully qualified spelling behind two public imports. The correct wires are written by hand and
checked against prost's own codec, on which prost-reflect is built, so that check is not fully
independent.

#### The compiled set

`tests/enum_compiled.rs` reads `tests/fixtures/public_enum/compiled.hex`, a hex dump of the 523
bytes that libprotoc 33.4 wrote for the five `.proto` files beside it. The tests never run
`protoc`; only this crate's build script needs it, for the test server. Under the same conditions
as above:

```sh
cargo test --locked --offline --test enum_compiled
cargo test --locked --offline --test enum_compiled -- --ignored
```

| Command | Published 0.16.5 | Local copy of 0.16.5 |
| --- | --- | --- |
| `--test enum_compiled` | 2 passed, 0 failed, 1 ignored | the same |
| `--test enum_compiled -- --ignored` | 0 passed, 1 failed | 1 passed, 0 failed |

- **Controls:** the set holds all five files, with every reference to the enum written as
  `.demo.cart.Shade`; and the adapter and prost-reflect alone agree, either on the correct values
  or on a refusal that names `demo.cart.Shade`. With the published crate the second passes on
  the refusal, so it does not show that the set binds.
- **Known limitation:** `known_limitation_two_public_hops_compiled_set_binds_the_inner_enum`
  asserts the correct enum and wire for `tone`, `tones` and `named`. With the published crate it
  must fail at its final assertion, with `Err("name 'demo.cart.Shade' is not defined")` for both
  `adapter` and `prost-reflect alone`. This test reads the adapter's reason
  without the `content: ` prefix.

This is a visible refusal of a valid set, not the silent wrong enum, which needs a relative name.
`protoc` did not write one here.

These three tests do not put an `Ask` through the adapter's JSON conversion; that is tested
[separately](#json-for-the-compiled-set). Neither covers reflected sets or live calls, and both
use one small schema and one `protoc` version.

To regenerate the set and compare it with the fixture, run this from this directory with
libprotoc 33.4. It changes nothing in the repository:

```sh
protoc --version
compiled="$(mktemp)"
protoc --include_imports --descriptor_set_out="$compiled" \
  -Itests/fixtures/public_enum tests/fixtures/public_enum/case.proto
wc -c < "$compiled"
shasum -a 256 "$compiled"
od -An -v -tx1 "$compiled" | sed -e 's/[[:space:]]*$//' -e '/^$/d' > "$compiled.hex"
diff -b "$compiled.hex" tests/fixtures/public_enum/compiled.hex
```

`protoc` warns that `outer.proto` is unused, which is expected: the correct `Shade` is not in it.
The size should be 523, the SHA-256
`a132d7d48ae5ee17f7ad5faec06b3518bf74e39e74a47f6c462c3e19c19b9027`, and `diff` should print
nothing. `sed` drops the trailing spaces and blank line that macOS `od` writes, which
`git diff --check` rejects. `diff -b` ignores the column spacing, which differs between `od`
versions, but not the bytes. To replace the fixture on purpose, copy `"$compiled.hex"` over it.

##### JSON for the compiled set

The `enum_compiled_json` module in `src/protojson.rs` takes the same `compiled.hex` through the
adapter's own conversion: `input_message` (JSON to wire) and `json_from_message` (wire to JSON).
Each of these six pairs is checked in both directions:

| Field | JSON | Wire |
| --- | --- | --- |
| `tone` | `{"tone":"BLUE"}` | `08 01` |
| `tone` | `{"tone":2}` | `08 02` |
| `tones` | `{"tones":["BLUE","UNKNOWN","BLUE"]}` | `12 03 01 00 01` |
| `tones` | `{"tones":[2,"UNKNOWN","BLUE"]}` | `12 03 02 00 01` |
| `named` | `{"named":{"sky":"BLUE"}}` | `1a 07 0a 03 73 6b 79 10 01` |
| `named` | `{"named":{"sky":2}}` | `1a 07 0a 03 73 6b 79 10 02` |

The correct enum has no name for 2, so it stays a number. In the wrong enum 2 is `BLUE`, so a set
bound to that enum would fail every pair.

Under the same conditions as above, the control and then the known-red probe:

```sh
cargo test --locked --offline --lib protojson::enum_compiled_json::
cargo test --locked --offline --lib protojson::enum_compiled_json:: -- --ignored
```

| Command | Published 0.16.5 | Local copy of 0.16.5 |
| --- | --- | --- |
| `--lib protojson::enum_compiled_json::` | 1 passed, 0 failed, 1 ignored | the same |
| `--lib protojson::enum_compiled_json:: -- --ignored` | 0 passed, 1 failed | 1 passed, 0 failed |

- **Control:** `control_with_a_direct_import_added_every_shape_crosses` edits the set in memory so
  that `case.proto` also imports `near.proto` directly. No second public import is then needed,
  and all six pairs cross both ways with either copy. This checks the pairs and the conversion. It
  says nothing about the set as `protoc` wrote it.
- **Known limitation:** `known_limitation_compiled_set_crosses_every_shape` uses the unedited set.
  With the published crate it must panic with
  `REFUSED: content: name 'demo.cart.Shade' is not defined`. The set is refused before any value
  is converted, so this is not a wrong value. A failure at the final comparison instead means that
  the set was bound and a value is wrong. With the local copy, all six pairs cross both ways.

So no value has crossed under the unedited set with the published crate. The pass with the local
copy does not change that copy's status: it is a separate experiment, not selected here and not
qualified for adoption.

Limits: the module has no OBI, `resolve`, reflection, RPC or typed peer. The pairs are written by
hand, and each map has one entry.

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

To run all six, only the two in the table, or the whole library, under the same conditions as above:

```sh
cargo test --locked --offline --lib protojson::value_gaps::
cargo test --locked --offline --lib -- value_gaps::int64_map_keys value_gaps::a_field_mask
cargo test --locked --offline --lib
```

Counts with the `Timestamp` test included, with published prost-reflect 0.16.5:

| Run | Expected | Basis |
| --- | --- | --- |
| all six | 6 passed, 0 failed, 0 ignored, 85 filtered out | recorded run |
| only the two | 2 passed, 0 failed, 0 ignored, 89 filtered out | counted from the source |
| whole library | 87 passed, 0 failed, 4 ignored | recorded run |

That run's log names no commit. It gives SHA-256
`2d9f14beec866c3cfdfdfbe90f27e4a4fc57aff702b48bb457674e59e3744937` for `src/protojson.rs` and the
same `Cargo.lock` hash as below, but none for the other files in `src/`. The counts apply only to
that source, from before `value_presence`. For the counts with that module, see
[JSON null and presence](#json-null-and-presence).

**Historical counts.** Except where a later run is named, the rest of this section, up to the list of
what `value_gaps` does not cover, is about commit `13836f88`, from before the `Timestamp` test. Its
counts do not include that test:

| Run at `13836f88`, with published prost-reflect 0.16.5 | Expected | Basis |
| --- | --- | --- |
| all five | 5 passed, 0 failed, 0 ignored, 85 filtered out | recorded run |
| only the two | 2 passed, 0 failed, 0 ignored, 88 filtered out | counted from the source |
| whole library | 86 passed, 0 failed, 4 ignored | recorded run |

This earlier run's log names no commit either. It gives SHA-256 hashes for `src/protojson.rs` and
`Cargo.lock` that match `13836f88`, but none for the other files in `src/`, which hold 46 of the 90
library tests and the descriptor code that `value_gaps` uses. So the hashes do not show that the
whole run used that commit.

To repeat the checks on exactly that commit, run this from this crate's directory in a Git checkout
that has the commit, under the same conditions as above. It tests a temporary copy of the committed
crate, so uncommitted changes have no effect:

```sh
(
  set -e
  commit=13836f88fb9f4b0a520494f239f139a16e5eaec8
  copy="$(mktemp -d)"
  git archive --format=tar --output="$copy.tar" "$commit"
  tar -xf "$copy.tar" -C "$copy"
  cd "$copy"
  shasum -a 256 src/protojson.rs Cargo.lock
  cargo tree --locked --offline -i prost-reflect
  cargo test --locked --offline --lib protojson::value_gaps::
  cargo test --locked --offline --lib
)
```

The hashes should be the two in the earlier log:

```text
6d845515576585df71e473c4cd86392ca9f0eaa00617df986780f6c9c8a5eea2  src/protojson.rs
dc5d25c67089f4ab00b159a98b0b06dcc645f4e996d59b0d9d3119b81a0078dd  Cargo.lock
```

`cargo tree` should show `prost-reflect v0.16.5` with no path after it. Matching counts are a new
result for that commit; they do not show which source the earlier run used. To test another commit,
change `commit` and do not expect these hashes or counts. The copy and its `.tar` file stay in the
temporary directory until you delete them.

The 90 library tests in the earlier run are listed here. The later run has 91: the same groups, with
6 in `value_gaps`. The first run with `value_presence` has 95: those 91 and its own 4. The current run
has 96, with 5 in `value_presence`.

| Where | Tests |
| --- | --- |
| `src/protojson.rs`: `map_choice` 11, `enum_imports` 5, `enum_compiled_json` 2, `value_gaps` 5 | 23 |
| `src/protojson.rs`: `tests` 8, `more` 4, `width` 9, mostly on exact integers and float rounding | 21 |
| `src/protojson_examples.rs` | 14 |
| `bound` 9, `budget` 4, `discover` 14, `host` 5 | 32 |

In all four runs, the four ignored tests are the known enum limitations: three in `enum_imports` and one in
`enum_compiled_json`.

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

To run the five, or the whole library, under the same conditions as above:

```sh
cargo test --locked --offline --lib protojson::value_presence::
cargo test --locked --offline --lib
```

Current counts, with published prost-reflect 0.16.5. The two `value_gaps` rows are for the commands
[above](#map-keys-field-masks-and-other-value-forms), whose filtered-out counts change:

| Run | Expected | Basis |
| --- | --- | --- |
| all five | 5 passed, 0 failed, 0 ignored, 91 filtered out | recorded run |
| whole library | 92 passed, 0 failed, 4 ignored | recorded run |
| all six `value_gaps` | 6 passed, 0 failed, 0 ignored, 90 filtered out | counted from the source |
| only the two in the `value_gaps` table | 2 passed, 0 failed, 0 ignored, 94 filtered out | counted from the source |

That run's log names no commit. It gives SHA-256
`facad46c08fe654c6e166ff6229a2d44ef6c10b9374ff18ba1ebea744cc6c263` for `src/protojson.rs` and the
same `Cargo.lock` hash as above, but none for the other files in `src/`. The counts apply only to
that source.

**Historical counts,** from the run before the fifth test was added, also with published
prost-reflect 0.16.5:

| Run | Expected | Basis |
| --- | --- | --- |
| all four | 4 passed, 0 failed, 0 ignored, 91 filtered out | recorded run |
| whole library | 91 passed, 0 failed, 4 ignored | recorded run |
| all six `value_gaps` | 6 passed, 0 failed, 0 ignored, 89 filtered out | counted from the source |
| only the two in the `value_gaps` table | 2 passed, 0 failed, 0 ignored, 93 filtered out | counted from the source |

This earlier run's log names no commit either. It gives SHA-256
`501e8a535203fdb46d6f5cea74ba470efe5fd6414d737fa9a6347447c8517d1f` for `src/protojson.rs` and the
same `Cargo.lock` hash as above, but none for the other files in `src/`. The counts apply only to
that source.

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
