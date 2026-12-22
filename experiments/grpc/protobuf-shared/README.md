# protobuf-shared-trial

An isolated experiment, not a package, transport or adoption proposal. It asks what native
gRPC, gRPC-Web and Connect can share once each carries protobuf binary.

- `src/lib.rs`: `correspond`, the one shared function. It resolves a selector in a borrowed
  `DescriptorPool` and maps a native value, or one message's binary, through protobuf binary.
  It depends on `prost` and `prost-reflect` only.
- `src/framing/`: one small control per protocol, over opaque payload bytes.
- `tests/shared.rs`, `examples/three_envelopes.rs`: offline, over a synthetic schema.

## Run

From this directory, with `protoc` on `PATH`:

```sh
cargo test --locked
cargo run --locked --example three_envelopes
cargo tree --locked -e normal   # the shared code's own dependencies
```

The first build fetches the locked crates and the pinned SDK revision, a test dependency
only. The tests and the example open no sockets. The crate has no path dependencies.

## Synthetic envelopes, not peers

Every envelope is bytes built in memory. The tests show that one payload maps the same way
out of each layout. They show nothing about a real gRPC, gRPC-Web or Connect
implementation: no HTTP, headers, trailers on a wire, negotiation, compression, flow
control, cancellation or deadlines. The adapter's loopback tests remain the only peer
evidence, and only for native gRPC.

The Connect legs carry protobuf binary. The current Connect candidate covers the JSON codec
and excludes the binary one and gRPC-Web, so those legs are protocol evidence outside it.

## What is shared and what is not

| Shared | gRPC | gRPC-Web | Connect |
| --- | --- | --- | --- |
| Selector grammar and byte-exact match | | | |
| Message type for each side; method kind | | | |
| Value ↔ protobuf binary: 64-bit integers, bytes, presence | | | |
| Five-byte prefix (layout only) | every message | every message | streaming only; unary is bare |
| | outcome in HTTP/2 trailers | outcome in a final `0x80` frame | unary: HTTP status and JSON error; streaming: `error` in a final `0x02` JSON frame |
| | refusal and cancellation timing | its own | its own |
| | | | JSON-codec rules, including refusal of unknown response members; descriptorless mode |

Limits the tests pin:

- `message` is the complete form. A native type older than the descriptor silently loses
  fields that `message` and `payload` keep.
- prost-reflect 0.16.5 discards an undeclared field placed directly in a map entry, so
  `undeclared` cannot report it.
- A native type whose fields happen to be wire-compatible with the wrong message is not
  detected. Binary carries no type name.

Left open: `Any` and extensions, float exactness, and whether undeclared fields in a binary
response are refused or dropped. `correspond` reports the last and decides nothing.

## Exploratory suggestion: extract the protobuf text

This is input to a later discussion, not a decision or a spec change. Section and rule
numbers refer to the `openbindings.grpc` candidate in `openbindings/spec`.

Move the protobuf correspondence out of `openbindings.grpc` into one protobuf-owned
normative text, and have the gRPC and Connect candidates both cite it. Today Connect reaches
its schema layer, and even its protobuf pins, through a gRPC document.

The seam already exists: the *Protobuf correspondence* column of the table in gRPC §9.

| Move | Stay in gRPC | Stay in Connect |
| --- | --- | --- |
| §3 string and object carriages, parse pins, load gate, schema range (D-01) | §3 source data and reflection (D-04, P-01) | descriptorless mode |
| §5; §6 embedded content as the artifact | §4 dial address; §6 staleness | base URL and routing |
| §7 grammar and exact match (D-03) | §7 binding `data` closure (D-05) | its own `data` closure |
| §8 kinds, caller-facing values, end of input, response count, coverage | §8 exchange column, stream lifecycle | its exchange, including unary versus streaming |
| §9.1 mapping; §9.2 rendering and one value per message; §9.7 | §9.1 refusal timing; §9.2 delivery; §9.3–§9.6 | refusal timing; unknown JSON response members; outcomes |
| protobuf and ProtoJSON pins | gRPC pin | Connect pin |

1. Move the text without changing its meaning. The three questions left open above stay
   open and get one home.
2. Split the rules that mix both subjects (P-03, P-04, P-05, P-08), and record where each
   old rule ID went.
3. Give Connect its own refusal and cancellation timing. It now borrows gRPC §9.1's, which
   is exchange text and would not move.
4. Migrate Connect to `kind`/`data` separately. It is still a pre-kind draft, and doing both
   at once would hide any change of meaning.
5. Do not extract the five-byte prefix. It is upstream protocol text with different flags in
   each protocol, and Connect unary does not use it.

The trial supports the split only this far: the left column's selector match and binary
mapping run with no protocol input. Carriages, range and JSON rendering are not exercised
here. The name, identifier and form of the extracted text are not decided by this trial.
