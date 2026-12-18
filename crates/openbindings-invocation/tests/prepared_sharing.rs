//! Prepared schemas outlive their compiler and enter caller-owned spawned tasks.
use openbindings::{Document, ExternalSchemas, JsonValue, ValueOutcome};
use openbindings_invocation::ContextChallenge;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, DefaultOperationInvoker,
    InvocationError, OperationRequest, OutputEvent, ProviderIo,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use std::{
    future::{Future, Ready, ready},
    pin::Pin,
    sync::Arc,
};
struct Echo;
impl CanActOnKind for Echo {
    fn can_act_on(&self, kind: &str) -> bool {
        kind == "example.echo"
    }
}
impl BindingInvoker for Echo {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send + 'a>>;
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
fn shareable<T: Send + Sync + 'static>(_: &T) {}
#[tokio::test]
async fn independent_assessments_can_be_shared_across_spawned_calls() {
    let document=Document::parse(r#"{"openbindings":"0.2.0","operations":{"echo":{"input":{"type":"integer"},"output":{"type":"integer"}}},"sources":{"s":{"kind":"example.echo"}},"bindings":{"b":{"operation":"echo","source":"s"}}}"#).unwrap().validate().unwrap().conformant().unwrap();
    let operation = document.operation_identified_by("echo").unwrap();
    let prepare = |schema: openbindings::Schema| {
        Arc::new(
            schema
                .prepare(&DefaultEvaluator::default(), &ExternalSchemas::default())
                .unwrap(),
        )
    };
    let request_schema = prepare(operation.input().unwrap());
    let reply_schema = prepare(operation.output().unwrap());
    shareable(&request_schema);
    let mut tasks = Vec::new();
    for text in ["1", "9007199254740993", "false"] {
        let request_schema = request_schema.clone();
        let reply_schema = reply_schema.clone();
        let request = OperationRequest::operation(document.clone(), "echo");
        tasks.push(tokio::spawn(async move {
            let value = JsonValue::parse(text).unwrap();
            let check = |outcome: ValueOutcome| match outcome {
                ValueOutcome::Satisfies => assert_ne!(text, "false"),
                ValueOutcome::Fails { .. } => assert_eq!(text, "false"),
                other => panic!("expected definitive assessment: {other:?}"),
            };
            check(request_schema.explain(&value));
            // This consumer deliberately forwards the mismatch as well.
            let client = DefaultOperationInvoker::new(Echo);
            let (mut input, mut output) = client
                .invoke(request, CancellationToken::new())
                .unwrap()
                .split();
            input.send(value).await.unwrap();
            input.close();
            let Some(OutputEvent::Output(value)) = output.next().await else {
                panic!("echo required")
            };
            assert_eq!(value.text(), text);
            check(reply_schema.explain(&value));
            assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
            assert!(output.next().await.is_none());
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
}

#[tokio::test]
async fn caller_can_omit_correct_and_forward_mismatches_within_one_exchange() {
    let document = Document::parse(
        r#"{
        "openbindings":"0.2.0",
        "operations":{"echo":{"input":{"type":"integer"},"output":{"type":"integer","minimum":2}}},
        "sources":{"s":{"kind":"example.echo"}},
        "bindings":{"b":{"operation":"echo","source":"s"}}
    }"#,
    )
    .unwrap()
    .validate()
    .unwrap()
    .conformant()
    .unwrap();
    let operation = document.operation_identified_by("echo").unwrap();
    let evaluator = DefaultEvaluator::new();
    let resources = ExternalSchemas::default();
    let request = operation
        .input()
        .unwrap()
        .prepare(&evaluator, &resources)
        .unwrap();
    let reply = operation
        .output()
        .unwrap()
        .prepare(&evaluator, &resources)
        .unwrap();
    let client = DefaultOperationInvoker::new(Echo);
    let call = client
        .invoke(
            OperationRequest::operation(document, "echo"),
            CancellationToken::new(),
        )
        .unwrap();
    let receipt = call.control();
    let (mut input, mut output) = call.split();
    let send = async move {
        for text in ["1", "null", r#""2""#, r#""legacy""#, "3"] {
            let value = JsonValue::parse(text).unwrap();
            let selected = match request.evaluate(&value) {
                ValueOutcome::Satisfies => value,
                ValueOutcome::Fails { .. } => match text {
                    "null" => continue,
                    r#""2""# => {
                        let corrected = JsonValue::integer(2);
                        assert!(matches!(
                            request.evaluate(&corrected),
                            ValueOutcome::Satisfies
                        ));
                        corrected
                    }
                    r#""legacy""# => value, // An explicit exception in this caller.
                    _ => panic!("unexpected mismatch"),
                },
                other => panic!("expected a definitive verdict, got {other:?}"),
            };
            input.send(selected).await.unwrap();
        }
        input.close();
    };
    let read = async move {
        let mut events = Vec::new();
        while let Some(event) = output.next().await {
            match event {
                OutputEvent::Output(value) => {
                    let accepted = match reply.evaluate(&value) {
                        ValueOutcome::Satisfies => true,
                        ValueOutcome::Fails { .. } => false,
                        other => panic!("expected a definitive verdict, got {other:?}"),
                    };
                    events.push((value.text().into_owned(), accepted));
                }
                OutputEvent::Complete => return events,
                other => panic!("unexpected event {other:?}"),
            }
        }
        panic!("missing terminal")
    };
    let (_, events) = tokio::join!(send, read);
    assert_eq!(
        events,
        [
            ("1".to_owned(), false),
            ("2".to_owned(), true),
            (r#""legacy""#.to_owned(), false),
            ("3".to_owned(), true),
        ]
    );
    assert_eq!(receipt.undelivered_inputs(), Some(0));
}
