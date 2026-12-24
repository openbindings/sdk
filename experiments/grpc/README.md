# gRPC experiments

Isolated trials of a first-party gRPC binding kind for the OpenBindings 0.2 preview. They
are development evidence, not packages: every crate is `publish = false`, and nothing here
is a release, a conformance claim or an adopted design. The adapter reads only the private
test kind `local.grpc.ac13` and refuses the unpublished `openbindings.grpc@1`.

| Directory | Crate | What it tries |
| --- | --- | --- |
| [`adapter/`](adapter/README.md) | `grpc-kind-trial` | Resolves one binding from its descriptors and runs its RPC over loopback, with opt-in Server Reflection and offline drift reports. |
| [`bridge/`](bridge/README.md) | `grpc-sdk-bridge-trial` | Puts the sibling adapter behind the SDK's `BindingInvoker`. |
| [`stock-server/`](stock-server/src/lib.rs) | `grpc-stock-server-trial` | The generated server that the tests of both call. |
| [`protobuf-shared/`](protobuf-shared/README.md) | `protobuf-shared-trial` | Exploratory: one protobuf mapping under simulated gRPC, gRPC-Web and Connect framing. |

## Provenance

- **Spec:** the companion branch is `codex/grpc-development` in `openbindings/spec`, based
  on `21c16bc`. The candidate text the adapter reads lives there.
- **SDK:** the crates pin their SDK git dependencies to `aa7bffa2`, in the manifests and
  the locks. They test that revision, not the surrounding checkout.

## Replay

Requirements: Rust 1.88 or later, `protoc` on `PATH`, and network access or a populated
Cargo cache for the locked crates and the pinned SDK revision. Only the tests need `protoc`:
the libraries `adapter/` and `bridge/` build without it. Each crate is its own workspace, and
all but `stock-server/` have their own `Cargo.lock`, so run each one separately. From `experiments/grpc/`:

```sh
(cd adapter && cargo test --locked)
(cd bridge && cargo test --locked)
(cd protobuf-shared && cargo test --locked && cargo run --locked --example three_envelopes)
```

`bridge/` builds against `../adapter` and reads its fixture in place, and the tests of both
build `../stock-server`, so keep the directories side by side. The adapter and bridge tests use this computer's addresses only. The
`protobuf-shared` tests open no sockets.

## Limitations

- **TLS and names are tested on one computer only.** The adapter supports both, but nothing
  here has reached another machine, a public certificate authority, a real name server, a
  proxy or a load balancer.
- **Schema coverage.** String `.proto` content is refused, and so is any descriptor set that
  carries an Editions file.
- **Bridge.** It does not reflect, so location-only sources are refused.
- **`protobuf-shared` is simulated framing only.** Its envelopes are bytes built in memory.
  It is no evidence about a real gRPC-Web or Connect peer.
- **Scope of this checkpoint.** Later independent experiments are not part of it.

Each crate's README lists its decisions and limits in full.
