# OpenBindings SDK

Read, validate and author OpenBindings interface documents in Rust or TypeScript.
Inspect operations and their bindings, then validate caller-facing values against
an operation's input or output schema. The TypeScript package uses the
same Rust engine through WebAssembly.

The packages are an unpublished `0.2.0-alpha.1` working draft. Depend on a
checkout of this repository as [first use in Rust](docs/rust-first-use.md) shows,
or build the TypeScript archive as its [guide](packages/typescript/README.md)
shows. Registry releases of `@openbindings/sdk` belong to the legacy
implementation; see [current integration boundaries](docs/migration.md) when
selecting a dependency.

## Read an operation in Rust

```rust
use openbindings::{Conformance, validate_document};

let validation = validate_document(
    br#"{"openbindings":"0.2.0","operations":{"lookup":{"aliases":["find"]}}}"#,
)?;
assert_eq!(validation.report().conclusion, Conformance::Conformant);
let conformant = validation.conformant().ok_or("document is not conformant")?;
let operation = conformant.operation_identified_by("find").ok_or("operation is missing")?;
assert_eq!(operation.key(), "lookup");
for operation in conformant.operations() {
    // Each view is one operation, in key order; aliases are None when absent.
    let aliases: Vec<&str> = operation.aliases().into_iter().flatten().collect();
    assert_eq!((operation.key(), aliases), ("lookup", vec!["find"]));
}
# Ok::<(), Box<dyn std::error::Error>>(())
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
  operation selection and per-value schema checks;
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
The Rust interface APIs are provisional. TypeScript does not expose these APIs.

## Reference

- [Documents, values and schemas in Rust](docs/rust-reference.md)
- [API reference](docs/api-reference.md) for Rust and TypeScript, and the
  [invocation lifecycle](docs/invocation.md)
- [Capabilities and limits](CAPABILITIES.md), [host support](docs/support.md) and
  [performance measurements](docs/performance-boundaries.md)
- [Evaluator integration](docs/schema-evaluators.md)

The explicit Rust `assess_native_draft` and TypeScript `assessNativeDraft` APIs
apply [draft revision `cdca0c620570c3f1672d1d75d6058fb90560dba1`](https://github.com/openbindings/spec/tree/cdca0c620570c3f1672d1d75d6058fb90560dba1).
Use them for native references and the updated name and alias rules, even
for documents that contain no references. Register native resources separately
from JSON Schema resources. Neither registration performs network access.

Default validation retains the earlier by-value rules for compatibility.
Applied specification revision: `0a4a37e387b86b12966c1470b4345da2065ca414`.
Package and specification versions are independent.

Repository build and verification instructions are in
[the maintainer guide](docs/maintainers.md).
