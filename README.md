# OpenBindings SDK

Read, validate and author OpenBindings interface documents in Rust or TypeScript.
Inspect operations and their bindings, then validate caller-facing values against
an operation's input or output schema. The TypeScript package uses the
same Rust engine through WebAssembly.

The packages are an unpublished `0.2.0-alpha.1` working draft. Depend on a
checkout of this repository as [first use in Rust](docs/rust-first-use.md) shows,
or [build the TypeScript archive](docs/REPLAY.md#build-the-npm-archive) and
install it as its [guide](packages/typescript/README.md) shows. Registry releases of `@openbindings/sdk` belong to the legacy
implementation; see [current integration boundaries](docs/migration.md) when
selecting a dependency.

## Try a call locally

The [document call example](examples/document-call/) follows a request from
the alias `repeat` to the `echo` operation and checks the reply. It supplies
its own provider, so you can try the call without a service account. From the
repository root with Rust 1.88 or later:

```sh
cargo run --locked --manifest-path examples/document-call/Cargo.toml
```

Expect `count: 7`. The [walkthrough](docs/document-to-typed-result.md) also
covers missing context, validation findings and calls that finish without
the expected output. For a first look at the document alone, start below.

## Read an operation in Rust

```rust
use openbindings::{Conformance, validate_document};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let validation = validate_document(
        br#"{"openbindings":"0.2.0","operations":{"lookup":{"aliases":["find"]}}}"#,
    )?;
    assert_eq!(validation.report().conclusion, Conformance::Conformant);
    let conformant = validation.conformant().ok_or("document is not conformant")?;
    let operation = conformant.operation_identified_by("find").ok_or("operation is missing")?;
    assert_eq!(operation.key(), "lookup");
    for operation in conformant.operations() {
        // Each view is one operation, in key order; aliases are None when absent.
        let aliases: Vec<_> = operation.aliases().into_iter().flatten().collect();
        println!("{}: {aliases:?}", operation.key());
    }
    Ok(())
}
```

`validate_document` judges the bytes as they are: text that is not JSON is an
OBI-01 violation in the report, located like any other finding, and only an
unsupported version is an `Err`.

## Start with a task

- [Check a value against an operation's schema](docs/rust-first-use.md) in Rust.
- [Call an operation](docs/first-call.md) through a kind implementation, then
  [handle every outcome](docs/document-to-typed-result.md) of the call.
- [Validate documents and values in TypeScript](packages/typescript/README.md),
  in Node, a browser or a Worker.
- [Discover an interface document over HTTP](docs/http-discovery.md).
- [Write a kind implementation](docs/writing-a-kind.md) for a protocol, with its
  [tested external example](examples/kind-adapter/README.md).

## Crates

The `openbindings` crate holds document semantics, exact JSON, immutable authoring
and operation lookup. The companions are optional:

- [value evaluation](crates/openbindings-json-schema-evaluator/README.md), the
  default JSON Schema evaluator, and
  [evaluator qualification](crates/openbindings-schema-evaluator-test-support/README.md)
  for a caller's own;
- [invocation](crates/openbindings-invocation/README.md): kind implementations,
  operation identification and binding selection;
- [kind description and source checking](crates/openbindings-kind-description/README.md);
- [source pulling](crates/openbindings-source-pull/README.md): additions and
  reports against an original document;
- [schema comparison](crates/openbindings-schema-comparison/README.md): normalized
  identity, directional compatibility and interface checks;
- [HTTP discovery](crates/openbindings-http-discovery/README.md): acquiring and
  publishing interface documents;
- [shared context](crates/openbindings-context/README.md) for the companions above.

Kind implementations supply the meaning of source and binding data; the SDK ships
none. Applications choose providers, execution permission and acquisition policy.

## Limits and compatibility

Parsing, document conformance and value validation are separate steps. A prepared
schema can still return no-verdict for a value. The document crate never fetches schema
references. Document validation works without an operation value evaluator;
[the evaluator guide](docs/schema-evaluators.md) explains that boundary.

Rust requires 1.88. The 256 KiB document stack regression is qualified on the
development toolchain; older supported compilers may need larger debug stacks.
TypeScript owners require explicit disposal for timely release. Long synchronous
Wasm work belongs in a Worker when the caller needs responsive cancellation.
The Rust interface APIs are provisional. In TypeScript, only invocation has one,
a [candidate entry](packages/typescript/README.md#invocation-candidate) that
includes no provider for any kind and no transport.

## Reference

- [Documents, values and schemas in Rust](docs/rust-reference.md)
- [API reference](docs/api-reference.md) for Rust and TypeScript, and the
  [invocation lifecycle](docs/invocation.md)
- [Capabilities and limits](CAPABILITIES.md), [host support](docs/support.md) and
  [performance measurements](docs/performance-boundaries.md)
- [Evaluator integration](docs/schema-evaluators.md)

Validation and explicit assessment are both the assessment of OpenBindings §10.
Both apply the same 16 document rules; only the supplied resources differ.
Entry names and aliases must be nonempty. An operation may repeat an alias
or use its own key as an alias. Different operations cannot share a name.

Default validation resolves local native references. For a supplied snapshot,
use Rust `assess` or TypeScript `assessDocument`. An omitted
resource leaves a lookup unresolved. State confirmed absence explicitly.
Keep native resources separate from JSON Schema resources. Supplying either
performs no network access.

Applied specification revision: `424df1ab89a2092d27be92c62ec532baa7e278ae`.
Package and specification versions are independent.

Repository build and verification instructions are in
[the maintainer guide](docs/maintainers.md).
