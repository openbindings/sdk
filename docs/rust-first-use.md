# First useful result in Rust

Validate an interface document's bytes, read an operation and prepare its input
schema. Rust needs no runtime initialization. To call the operation, continue to
[call an operation](first-call.md).

In a Rust Worker service, validate documents and prepare schemas inside request
handling, following the [Worker service rule in the support table](support.md).

For an application using the library, add `openbindings = "=0.2.0"` to
your dependencies. For the example below with a source checkout named
`sdk`, use these dependencies (adjust the paths for extracted crate archives):

```toml
[dependencies]
openbindings = { path = "../sdk/crates/openbindings" }
openbindings-json-schema-evaluator = { path = "../sdk/crates/openbindings-json-schema-evaluator" }
serde = { version = "1.0.230", features = ["derive"] }
serde_json = "1.0.157"
```

For an offline build using sibling archives, the archive provider must also supply local
Cargo patches for the internal dependency closure; see the
[candidate procedure](release-candidate.md). [Source replay](REPLAY.md) is for
maintainers building and qualifying those artifacts.

Run the packaged examples:

```sh
cargo run -p openbindings-json-schema-evaluator --example first_use
cargo run -p openbindings-json-schema-evaluator --example replacement
```

The first example adds exact values and verdict handling. The replacement example
keeps old work usable while a new document and resource set are installed.
This caller diagnoses an unexpected document field, corrects it and prepares input.
It uses `serde_json` to render structured finding facts:

```rust
use openbindings::{validate_document, ExternalSchemas, JsonValue};
use openbindings_json_schema_evaluator::DefaultEvaluator;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{"openbindings":"0.2.0","operations":{"lookup":{"aliases":["find"],"inputSchema":{"type":"integer"}}}}"#;
    let validation = validate_document(text)?;
    for finding in &validation.report().findings {
        // Debug quotes and escapes the pointer, including any control characters.
        let pointer = finding.location.as_ref().and_then(|at| at.pointer.as_ref());
        println!("{}/{} ({:?}) at {:?}: {}",
            finding.rule, finding.code, finding.status,
            pointer.map(ToString::to_string), finding.message);
        if let Some(keyword) = &finding.keyword {
            println!("Schema fact: {}", serde_json::to_string(&(
                keyword, &finding.schema, &finding.details))?);
        }
    }
    if validation.report().findings_truncated {
        println!("More findings were omitted; rule evidence remains available.");
    }
    // Correct this known fixture's original source, not a normalized JSON value.
    let corrected = text.replace("\"inputSchema\":", "\"input\":");
    let validation = validate_document(corrected)?;
    let Some(proof) = validation.conformant() else {
        return Err(format!("document conformance: {:?}", validation.report().conclusion).into());
    };
    for operation in proof.operations() {
        let aliases: Vec<_> = operation.aliases().into_iter().flatten().collect();
        println!("operation {} (aliases {aliases:?})", operation.key());
    }
    let operation = proof.operation_identified_by("lookup").ok_or("operation is missing")?;
    let input = operation
        .input()
        .ok_or("operation has no input schema")?
        .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
        .map_err(|failure| failure.to_string())?;
    let value = JsonValue::parse("7")?;
    println!("value outcome: {:?}", input.evaluate(&value));
    // The cheap check says whether a value fails; explaining it says why.
    let seven = openbindings::JsonValue::parse(r#""seven""#)?;
    if let openbindings::ValueOutcome::Fails { problems, .. } = input.explain(&seven) {
        for problem in &problems {
            // The value and the document each find their side's line and
            // UTF-8 byte column when asked. Debug of the pointer text quotes it.
            let at = seven.locate(&problem.instance).ok_or("instance location")?;
            let schema = proof.locate(&problem.schema).ok_or("schema location")?;
            println!("{} at {:?} line {} (schema {:?} line {})", problem.code,
                problem.instance.to_string(), at.line,
                problem.schema.pointer.to_string(), schema.line);
        }
    }
    Ok(())
}
```

The program prints the findings for the misspelled `inputSchema` member, the
operation and its alias, the outcome for `7` and the problem that rejects
`"seven"`, with the line of the value and of the schema.

What it shows:

- `validate_document` judges the bytes as they are. Only an unsupported version
  is an `Err`; anything else wrong with the document is a finding in the report.
- Only a conformant document gives a `ConformantDocument`, whose reads cannot fail.
- `prepare` turns an operation's input schema into a validator once. `evaluate`
  reports satisfies, fails, undefined, or no verdict. `explain` also gives
  available diagnostics when the value fails.

Next:

- [Call an operation](first-call.md) through a kind implementation, then
  [handle every outcome](document-to-typed-result.md) of the call.
- [Documents, values and schemas in Rust](rust-reference.md): the reference
  behind this page, covering admission limits, value outcomes, reading errors,
  editing and diagnostics.
