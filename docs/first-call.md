# Call an operation in Rust

Validate a document, choose an operation and call it with one value.
This page shows the shortest correct call. [Handling every outcome](document-to-typed-result.md)
is the reference behind it: it decodes typed output and handles each failure the
call can report.

Use `openbindings` and `openbindings-invocation` from the same
[checkout](rust-first-use.md) and Tokio with `rt` and `macros`.
This call uses no evaluator. Tokio drives the example. The SDK requires no runtime.

The SDK ships no kinds, so the program defines a stand-in for one: the
fictional `example.echo@1` returns every input unchanged. A real application uses
the implementation for its kind instead, and the four numbered steps stay the same.

```rust
use openbindings::{Document, JsonValue};
use openbindings_invocation::{
    OperationRequest, BindingInvoker, BindingRequest, CancellationToken, ContextChallenge,
    DefaultOperationInvoker, InvocationError, CanActOnKind, OutputEvent, ProviderIo,
};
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
    // 2. Choose the provider and address the operation.
    let invoker = DefaultOperationInvoker::new(Echo);
    let request = OperationRequest::operation(interface, "echo");
    // 3. Start one attempt and close input after sending one value.
    let call = invoker.invoke(request, CancellationToken::new())?;
    let (mut input, mut output) = call.split();
    input.send(JsonValue::integer(7)).await?;
    input.close();
    // 4. Read outputs until the call completes or fails.
    let mut outputs = Vec::new();
    loop {
        match output.next().await {
            Some(OutputEvent::Output(value)) => outputs.push(value),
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
2. The request names the operation. The invoker selects its sole supported binding.
3. The input goes to the kind implementation. The invoker forwards values in both
   directions without evaluating the operation schemas. If a check matters, the
   application can [assess each value](document-to-typed-result.md) before
   sending or using it.
4. An output is not success on its own: the call has succeeded only at
   `Complete`. An `Error` carries a code that says what happened.

Next:

- [Handling every outcome](document-to-typed-result.md): each failure, the table
  of error codes and decoding output into Rust types.
- [Invocation](invocation.md): streams of values, cancellation and context.
- [Writing a kind implementation](writing-a-kind.md): a real kind implementation in place of
  the stand-in.
