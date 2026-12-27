# Handle every outcome of a call

[Call an operation](first-call.md) shows the shortest correct call. This page is
the reference behind it: the same call with every failure handled separately, the
table of error codes, and output decoded into a Rust type.

An operation describes caller-facing input and output. A binding declares one
realization of the operation and names its source. The source's kind defines how a kind implementation interprets
source and binding data. The SDK ships no kind implementations. This example defines
`example.echo@1`: absent data, local execution, every input echoed unchanged.

The [external example crate](../examples/document-call/Cargo.toml) supplies all
dependencies. From the SDK checkout run:

```sh
cargo run --locked --manifest-path examples/document-call/Cargo.toml
```

For your own project, use the [first-use dependencies](rust-first-use.md), add
`openbindings-invocation` from the same checkout or archive set, and add Tokio
with `rt` and `macros`. Tokio here only drives the example; the SDK requires no
runtime. The complete `src/main.rs` below prints `count: 7`:

```rust
use openbindings::{Document, ExternalSchemas, JsonValue, ValueOutcome};
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
    DefaultOperationInvoker, InvocationError, OperationRequest, OutputEvent, ProviderIo,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use serde::Deserialize;
use std::{
    error::Error,
    future::{Future, Ready, ready},
    pin::Pin,
};

const DOCUMENT: &str = r##"{
  "openbindings":"0.2.0",
  "operations":{"echo":{"aliases":["repeat"],
    "input":{"type":"object","properties":{"count":{"type":"integer"}},"required":["count"]},
    "output":{"$ref":"#/operations/echo/input"}}},
  "sources":{"local":{"kind":"example.echo@1"}},
  "bindings":{"echo.local":{"operation":"echo","source":"local"}}
}"##;

// This fictional kind accepts absent source/binding data and echoes every input.
struct Echo;
impl BindingInvoker for Echo {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;

    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        mut io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(async move {
            let binding = request
                .interface
                .binding(&request.binding)
                .ok_or_else(InvocationError::binding_not_found)?;
            let source = binding.source();
            if source.kind() != "example.echo@1"
                || source.data().is_some()
                || binding.data().is_some()
            {
                return Err(InvocationError::refused()); // No operation effect occurred.
            }
            while let Some(value) = io.next().await {
                io.send(value).await?;
            }
            Ok(()) // The SDK emits Complete; outputs are values, not terminal frames.
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(Ok(None)) // No invocation or input consumption.
    }
}
impl CanActOnKind for Echo {
    fn can_act_on(&self, kind: &str) -> bool {
        kind == "example.echo@1"
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct Reply {
    count: u16,
}

async fn call(text: &str, input_text: &str) -> Result<Reply, Box<dyn Error>> {
    let draft = Document::parse(text).map_err(|e| format!("JSON admission: {e}"))?;
    let checked = draft.validate().map_err(|e| {
        // The application chooses to disclose the declaration here.
        format!(
            "unsupported version {:?}; supported {}",
            e.declared(),
            e.supported_line
        )
    })?;
    for finding in &checked.report().findings {
        let pointer = finding.location.as_ref().and_then(|at| at.pointer.as_ref());
        eprintln!(
            "{}/{} at {:?}: {}",
            finding.rule,
            finding.code,
            pointer.map(ToString::to_string),
            finding.message
        );
    }
    if checked.report().findings_truncated {
        eprintln!("Findings were truncated.");
    }
    let interface = checked
        .conformant()
        .ok_or_else(|| format!("document conformance: {:?}", checked.report().conclusion))?;
    let operation = interface
        .operation_identified_by("repeat")
        .ok_or("operation is missing")?;
    let adapter = Echo;
    // This application requires both checks. An absent declaration adds no check.
    let evaluator = DefaultEvaluator::new();
    let resources = ExternalSchemas::default();
    let input_check = operation
        .input()
        .map(|s| s.prepare(&evaluator, &resources))
        .transpose()
        .map_err(|e| format!("input preparation: {e}"))?;
    let output_check = operation
        .output()
        .map(|s| s.prepare(&evaluator, &resources))
        .transpose()
        .map_err(|e| format!("output preparation: {e}"))?;
    let value = JsonValue::parse(input_text).map_err(|e| format!("input JSON admission: {e}"))?;
    if let Some(check) = input_check {
        require_match("input", check.explain(&value))?;
    }
    let invoker = DefaultOperationInvoker::new(&adapter);
    let call = invoker
        .invoke(
            OperationRequest::operation(interface, operation.key()),
            CancellationToken::new(),
        )
        .map_err(|e| format!("request admission: {e}"))?;
    let receipt = call.control();
    let (mut input, mut output) = call.split();
    // One value fits the default queue. For streams, poll sending and receiving concurrently.
    input
        .send(value)
        .await
        .map_err(|e| format!("input send: {e}"))?;
    input.close();
    let mut values = Vec::new();
    while let Some(event) = output.next().await {
        match event {
            OutputEvent::Output(value) => {
                if let Some(check) = &output_check {
                    require_match("output", check.explain(&value))?;
                }
                values.push(value);
            }
            OutputEvent::InputClosed => (),
            OutputEvent::Complete => {
                if receipt.undelivered_inputs() != Some(0) || values.len() != 1 {
                    return Err("echo did not deliver one reply for the accepted input".into());
                }
                // Decode only after success. Schema satisfaction does not prove a u16 fits.
                return serde_json::from_str(&values[0].text())
                    .map_err(|e| format!("typed output decoding: {e}").into());
            }
            OutputEvent::Error(error) => {
                if let Some(challenge) = error.context_required() {
                    // Retain for host-controlled acquisition; never retry or disclose automatically.
                    let _context_schema = challenge.schema();
                    eprintln!("Context is required for a new attempt.");
                }
                if let Some(failure) = receipt.boundary_failure() {
                    eprintln!("{failure}");
                }
                eprintln!("undelivered inputs: {:?}", receipt.undelivered_inputs());
                return Err(error.into()); // Inspect code() using the table below; do not retry blindly.
            }
            _ => (),
        }
    }
    Err(InvocationError::transport_closed().into())
}

/// This consumer keeps mismatches separate from indeterminate results.
fn require_match(direction: &str, outcome: ValueOutcome) -> Result<(), Box<dyn Error>> {
    match outcome {
        ValueOutcome::Satisfies => Ok(()),
        ValueOutcome::Fails {
            problems,
            problems_complete,
            ..
        } => {
            eprintln!("fails; diagnostics complete: {problems_complete}");
            for problem in problems {
                eprintln!(
                    "instance={:?} code={} details={}",
                    problem.instance.to_string(),
                    problem.code,
                    serde_json::to_string(&problem.details)?
                );
            }
            Err(format!("{direction} mismatch").into())
        }
        ValueOutcome::Undefined { detail } => {
            Err(format!("{direction} undefined: {}", detail.code).into())
        }
        ValueOutcome::NoVerdict { detail } => {
            Err(format!("{direction} no verdict: {}", detail.code).into())
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let reply = call(DOCUMENT, r#"{"count":7}"#).await?;
    assert_eq!(reply, Reply { count: 7 });
    println!("count: {}", reply.count);
    Ok(())
}
```

This example chooses to require every declared check to pass. It resolves the
operation once and prepares both schemas in their original document scope. An
absent schema adds no check. Reuse these prepared schemas for subsequent
values or calls using the same document, resources and evaluation policy.

An input mismatch here prevents the attempt from starting. For an output
mismatch, the caller already has the value and chooses to stop reading. Dropping
the output handle cancels any remaining work. Earlier effects may persist.
A different caller could forward a mismatching input, keep an output with a
warning or continue to later values. These decisions require no new frames.

Only `Fails` establishes a mismatch. A preparation failure, `Undefined` or
`NoVerdict` has its own local diagnostic. For example, an unavailable resource
may prevent a verdict. None of these outcomes is an invocation terminal.

When you keep context per source, call
`invoker.select(&request.interface, &request.address)` before loading it.
Read the returned binding's `source()`, then use
`OperationRequest::binding(interface, binding.key()).with_context(context)`
for invocation or preflight. This keeps the attempt on the selected source.
A later operation-name selection runs independently.

The example handles JSON admission, unsupported version, document nonconformance
or undetermined conformance, missing operation, schema preparation errors, request admission, send failure, unsuccessful terminal and typed decoding
separately. `Document::parse` returns syntax errors; use `validate_document`
instead when syntax itself should appear as an OBI-01 report finding.
For a streaming writer, continue reading the terminal even if a send fails;
the terminal and local control carry the attempt's authoritative outcome.

Use `InvocationError::code()` to decide how your application handles a terminal:

| Code | Caller action and meaning |
| --- | --- |
| `ERR_OPERATION_NOT_FOUND`, `ERR_BINDING_NOT_FOUND` | Correct the address or available candidates; resolution failed before provider dispatch. |
| `ERR_BINDING_SELECTION_REQUIRED` | Choose a binding or an ordered list; multiple candidates remained. |
| `CONTEXT_REQUIRED` | Inspect `context_required()` and obtain approved context through the host before a fresh attempt. The provider asserts no output or observable operation effect. |
| `ERR_REFUSED` | Respect refusal; the provider asserts no observable operation effect. |
| `ERR_CANCELLED` | Treat the attempt as cancelled; cancellation promises no rollback or remote termination. |
| `ERR_EXECUTION_FAILED` | Inspect local boundary evidence if present; dispatch and effects are otherwise unspecified. |
| `ERR_TRANSPORT_CLOSED`, `ERR_FRAME_PROTOCOL` | Treat the exchange as failed; effects may already exist. |
| Other codes | Follow the governing kind's meaning; preserve the code and optional exact data without guessing retry safety. |

A provider can also report `ERR_BINDING_NOT_FOUND`; the SDK only establishes the
before-dispatch guarantee for its own resolution failures. No error automatically
retries. Use a fresh cancellation token per attempt; pass context when needed.

A successful output is not terminal success. This bounded echo example waits for
`Complete`, checks delivery and cardinality, then calls `serde_json::from_str` on
the exact output text. A `count` of 70000 satisfies the integer schema but cannot
fit `Reply::count`, so decoding still fails. Choose types that represent every allowed
output value. Use exact `JsonValue` fields when ordinary Rust types lose information.
For ongoing streams, decode each value while continuing to observe the terminal.

This walkthrough is for Rust. For TypeScript, see its [invocation candidate](../packages/typescript/README.md#invocation-candidate), [document validation](../packages/typescript/README.md#first-useful-result) and [value evaluation](typescript-reference.md#evaluate-values).

The [invocation guide](invocation.md) covers streaming, cancellation and context
in more detail. [Host support](support.md) explains isolation for expensive work.
`tools/verify-rust-snippets.py` checks this fence against the external crate,
runs its failure tests and lint, and compiles and executes the verbatim program;
the native CI verifier includes that check.
