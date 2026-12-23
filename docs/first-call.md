# Call an operation in Rust

The application in `main` sends one integer, closes its input and reads until
the invocation succeeds or fails. It receives a value before it knows whether
the call succeeded. The echo provider below `main` makes the example runnable.

## Application

Use `openbindings` and `openbindings-invocation` from the same
[checkout](rust-first-use.md) and Tokio with `rt` and `macros`. Tokio drives
this example. The SDK leaves the choice of runtime to the host.

1. Check the document and obtain a conformant interface. This establishes
   document conformance. The application can separately [assess each
   value](document-to-typed-result.md) before sending or using it.
2. Supply a provider and name the operation. The invoker selects the sole
   supported binding in this example.
3. Send the one value this caller has and close its input. Only `close()`
   finishes input. A function that returns before it, for example at the `?`
   after `send`, drops the handle, and that cancels the call: the provider
   never takes part of the input for all of it. Closing input
   leaves output open. For multiple inputs, [drive both sides
   concurrently](invocation.md) so that a full queue can drain.
4. Read each output and check the terminal result. This caller collects its
   small result in memory. A caller can also process each value as it arrives
   and handle a later failure.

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
    let texts: Vec<_> = outputs.iter().map(JsonValue::text).collect();
    assert_eq!(texts, ["7"]);
    println!("outputs: {}", texts.join(", "));
    Ok(())
}

// Provider for this example. A host can supply its own implementation.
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
```

## Provider

The SDK ships no built-in kinds. Here `Echo` advertises support for
`example.echo@1`, requires no context and echoes each input unchanged. The
assertion about one output follows from this provider and the example input.
The invocation itself permits zero or more values in either direction.

An application can use a provider supplied by its environment in place of
`Echo`. See [writing a kind implementation](writing-a-kind.md) for the provider
side and [handling every outcome](document-to-typed-result.md) for typed
output and failure handling.
