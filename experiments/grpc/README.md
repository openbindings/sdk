# gRPC experiments

Isolated trials of a first-party gRPC binding kind for the OpenBindings 0.2 preview. They
are development evidence, not packages: every crate is `publish = false`, and nothing here
is a release, a conformance claim or an adopted design. The adapter reads only the private
test kind `local.grpc.ac13` and refuses the unpublished `openbindings.grpc@1`.

| Directory | Crate | What it tries |
| --- | --- | --- |
| [`adapter/`](adapter/README.md) | `grpc-kind-trial` | Resolves one binding from its descriptors and runs its RPC over loopback, with opt-in Server Reflection and offline drift reports. |
| [`bridge/`](bridge/README.md) | `grpc-sdk-bridge-trial` | Puts the sibling adapter behind the SDK's `BindingInvoker`. |
| [`protobuf-shared/`](protobuf-shared/README.md) | `protobuf-shared-trial` | Exploratory: one protobuf mapping under simulated gRPC, gRPC-Web and Connect framing. |

## Provenance

- **Spec:** the companion branch is `codex/grpc-development` in `openbindings/spec`, based
  on `21c16bc`. The candidate text the adapter reads lives there.
- **SDK:** this directory is based on `openbindings/sdk` at `46f53365`. The crates
  deliberately pin their SDK git dependencies to `66da8938`, in the manifests and the
  locks. They therefore test that revision, not the surrounding checkout.

## Replay

Requirements: Rust 1.88 or later, `protoc` on `PATH`, and network access or a populated
Cargo cache for the locked crates and the pinned SDK revision. Each crate is its own
workspace with its own `Cargo.lock`, so run each one separately. From `experiments/grpc/`:

```sh
(cd adapter && cargo test --locked)
(cd bridge && cargo test --locked)
(cd protobuf-shared && cargo test --locked && cargo run --locked --example three_envelopes)
```

`bridge/` builds against `../adapter` and reads its proto and fixture in place, so keep the
directories side by side. The adapter and bridge tests bind 127.0.0.1 only. The
`protobuf-shared` tests open no sockets.

## Limitations

- **No secure transport.** The adapter refuses every `grpcs://` location, whatever the
  grant elects, and has no TLS or mutual-TLS support.
- **Loopback only.** The host grants one exact loopback address. DNS names and other
  destinations are refused.
- **Schema coverage.** String `.proto` content is refused, and so is any descriptor set that
  carries an Editions file.
- **Bridge.** It does not reflect, so location-only sources are refused. Dropping unclosed
  SDK input reaches the adapter as a normal end of input, not as abandonment.
- **`protobuf-shared` is simulated framing only.** Its envelopes are bytes built in memory.
  It is no evidence about a real gRPC-Web or Connect peer.
- **Scope of this checkpoint.** Later independent experiments are not part of it.

Each crate's README lists its decisions and limits in full.
