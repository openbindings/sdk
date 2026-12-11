# Call an operation in Rust

Validate a document, prepare one of its operations and call it with one value.
This page shows the shortest correct call. [Handling every outcome](document-to-typed-result.md)
is the reference behind it: it decodes typed output and handles each failure the
call can report.

Add `openbindings-invocation` from the same checkout to the
[first-use dependencies](rust-first-use.md), and Tokio with `rt` and `macros`.
Tokio only drives this example; the SDK needs no runtime.

The SDK ships no kinds, so the program defines a stand-in for one: the
fictional `example.echo@1` returns every input unchanged. A real application uses
the implementation for its kind instead, and the four numbered steps stay the same.

```rust
use openbindings::{Document, ExternalSchemas, JsonValue};
use openbindings_invocation::{
    BindingChoice, BindingInvoker, BindingRequest, CancellationToken, ContextChallenge,
    DefaultOperationInvoker, InvocationError, CanActOnKind, OutputEvent, ProviderIo,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use std::{
    error::Error,
    future::{Future, Ready, ready},
    pin::Pin,
};

const DOCUMENT: &str = r#"{
  "openbindings":"0.2.0",
  "operations":{"echo":{"input":{"type":"integer"},"output":{"type":"integer"}}},
  "sources":{"local":{"kind":"example.echo@1"}},
  "bindings":{"echo.local":{"operation":"echo","source":"local"}}
}"#;

// This kind implementation echoes every input.
struct Echo;
impl BindingInvoker for Echo {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;

    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        mut io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(async move {
            while let Some(value) = io.next().await {
                io.send(value).await?;
            }
            Ok(())
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(Ok(None))
    }
}
impl CanActOnKind for Echo {
    fn can_act_on(&self, kind: &str) -> bool {
        kind == "example.echo@1"
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    // 1. Admit the document and establish its conformance.
    let validation = Document::parse(DOCUMENT)?.validate()?;
    let interface = validation.conformant().ok_or("document is not conformant")?;
    // 2. Prepare the operation's input and output schemas.
    let adapter = Echo;
    let invoker =
        DefaultOperationInvoker::new(&adapter, DefaultEvaluator::new(), ExternalSchemas::default());
    let prepared = invoker.prepare(interface, "echo", &CancellationToken::new())?;
    // 3. Call through the operation's one binding: send one value, then close the input.
    let call = prepared.invoke(&adapter, BindingChoice::Sole, None, CancellationToken::new())?;
    let (mut input, mut output) = call.split();
    input.send(JsonValue::integer(7)).await?;
    input.close();
    // 4. Read outputs until the call completes or fails.
    let mut outputs = Vec::new();
    loop {
        match output.next().await {
            Some(OutputEvent::Output(value)) => outputs.push(value),
            // The service answered with a value that fails the output schema.
            // Use it, or stop here if only validated values will do.
            Some(OutputEvent::Unvalidated { value, .. }) => outputs.push(value),
            Some(OutputEvent::Complete) => break,
            Some(OutputEvent::Error(error)) => return Err(error.into()),
            Some(_) => (),
            None => return Err(InvocationError::transport_closed().into()),
        }
    }
    let texts: Vec<&str> = outputs.iter().map(JsonValue::text).collect();
    assert_eq!(texts, ["7"]);
    println!("outputs: {}", texts.join(", "));
    Ok(())
}
```

What each step does:

1. `validate()` refuses only an unsupported version. Any other problem is a
   finding in the report, and only a conformant document can be called.
2. `prepare` identifies the operation by name or alias and prepares its declared
   schemas. Keep the prepared operation to call it again.
3. The input is checked against the input schema before the kind implementation receives it,
   and each output against the output schema before you receive it.
4. An output is not success on its own: the call has succeeded only at
   `Complete`. An `Error` carries a code that says what happened.

Next:

- [Handling every outcome](document-to-typed-result.md): each failure, the table
  of error codes and decoding output into Rust types.
- [Invocation](invocation.md): streams of values, cancellation and context.
- [Writing a kind implementation](writing-a-kind.md): a real kind implementation in place of
  the stand-in.
