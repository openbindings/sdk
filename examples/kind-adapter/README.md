# Kind implementation example

The [kind implementation author guide](../../docs/writing-a-kind.md) builds this external
crate in stages. `example.memory@1` is a fictional in-memory protocol: source
data is exactly `{"channel":"local"}`, binding data is exactly
`{"mode":"echo"}`, and each input is returned unchanged until input closes.
It has no transport, network, threads or file access. Its fixed inventory offers
`echo` without input or output schemas. Its binding data needs no other
additions, so added entries and binding proposals omit `uses`. Schema references,
when present in another kind, show their own targets and belong outside `uses`.

`Memory` implements binding invocation, advisory preflight, kind description and
source pull. It does not offer source checking. A test checks that `can_act_on`
agrees with the listed and described `invokeBinding` support claims. The pull handles repeated calls,
alias reuse, Boolean-schema conflicts and removal proposals. Object schemas
produce explicit comparison gaps. It fails with a native
error when its generated binding key is occupied. This bounded demonstration
uses assertions for construction of its own JSON; a kind implementation accepting arbitrary
external content should return admission failures through its native error type.

The private `InvokeFuture` alias in [lib.rs](src/lib.rs) chooses a `Send` box on
native targets and a local box on wasm32 for the same kind implementation.
The native Send assertion and Wasm build check both choices.

From the SDK root, run:

```sh
python3 tools/verify-kind-adapter.py --wasm
```

Like the other external examples, the manifest uses version dependencies and a
separate workspace. The verifier copies it to `target/`, supplies local patches
for the unpublished SDK crates, and uses its committed lockfile offline. It
verifies the selected dependency identities against the SDK lockfile. It also
checks that all guide Rust blocks match the compiled source, runs tests and
strict Clippy, and builds the library for `wasm32-unknown-unknown`. Tokio is only
a native test dependency.

The Wasm check builds the library; it does not instantiate it in a browser or
Workers host. Host transport and host imports need separate integration tests.

Additional compiled guide recipes live in the native tests:

- [transport.rs](tests/transport.rs): a transport with a borrowed associated future,
  a callback with a separate `Fut: 'static`, and Send/local checks.
- [cleanup.rs](tests/cleanup.rs): host-owned asynchronous close work and token-aware
  transport input, tested with caller input still open and committed output pending.
- [exact_data.rs](tests/exact_data.rs): exact JSON navigation, retained cache handles,
  and references using OBI positions or absolute schema resource identities.
- [two_kinds.rs](tests/two_kinds.rs): two different kind implementations held through the SDK's
  boxed role twins, a kind-string router, registration checks, native error source
  chains and context keyed by the exact source entry. This host deliberately uses local
  futures; it adds no SDK registry.

For a worked source checker with accepted and rejected entries, see
[KindCatalog](../source-pull-consumer/src/kinds.rs) and its
[checked-call test](../source-pull-consumer/tests/checker.rs).
