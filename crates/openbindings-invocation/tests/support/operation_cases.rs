//! Current pinned invocation semantics, independent of removed legacy facades.
use openbindings::{ConformantDocument, Document, JsonValue};
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, BoundaryFailureKind, CanActOnKind,
    CancellationToken, CarrierErrorKind, Context, ContextChallenge, DefaultOperationInvoker,
    InvocationError, InvocationLimits, OperationRequest, OutputEvent, ProviderIo,
};

use std::{
    cell::Cell,
    future::{Future, Ready, ready},
    pin::Pin,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll, Waker},
};
fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn document(operation: &str) -> ConformantDocument {
    Document::parse(format!(r#"{{"openbindings":"0.2.0","operations":{{"echo":{operation},"other":{{}}}},"sources":{{"s":{{"kind":"fixture","data":null}}}},"bindings":{{"a":{{"operation":"echo","source":"s","data":1e9999}},"b":{{"operation":"echo","source":"s"}},"other":{{"operation":"other","source":"s"}}}}}}"#))
        .unwrap().validate().unwrap().conformant().unwrap()
}
#[derive(Clone, Copy)]
enum Mode {
    Echo,
    Empty,
    Outputs,
    Challenge,
    Error,
    Park,
}
struct Provider {
    mode: Mode,
    supported: bool,
    calls: AtomicUsize,
    queries: AtomicUsize,
    reads: AtomicUsize,
    eof: AtomicUsize,
    preflights: AtomicUsize,
    seen: Mutex<Option<BindingRequest>>,
}
impl Provider {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            supported: true,
            calls: 0.into(),
            queries: 0.into(),
            reads: 0.into(),
            eof: 0.into(),
            preflights: 0.into(),
            seen: Mutex::new(None),
        }
    }
}
fn challenge() -> ContextChallenge {
    ContextChallenge::try_from(json(
        r#"{"message":"Supply a token","schema":{"type":"object","required":["token"]}}"#,
    ))
    .unwrap()
}
impl CanActOnKind for Provider {
    fn can_act_on(&self, kind: &str) -> bool {
        self.queries.fetch_add(1, Ordering::Relaxed);
        self.supported && kind == "fixture"
    }
}
impl BindingInvoker for Provider {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        *self.seen.lock().unwrap() = Some(request);
        Box::pin(async move {
            let (mut input, mut output) = io.split();
            match self.mode {
                Mode::Empty => (),
                Mode::Park => std::future::pending::<()>().await,
                Mode::Challenge => return Err(InvocationError::challenge(challenge())),
                Mode::Error => {
                    return Err(InvocationError::new("fixture.error", Some(json("null"))).unwrap());
                }
                Mode::Outputs => {
                    output
                        .send(json("1"))
                        .await
                        .map_err(|_| InvocationError::execution_failed())?;
                    output
                        .send(json(r#""bad""#))
                        .await
                        .map_err(|_| InvocationError::execution_failed())?;
                }
                Mode::Echo => {
                    while let Some(value) = super::receive(&mut input).await {
                        self.reads.fetch_add(1, Ordering::Relaxed);
                        output
                            .send(value)
                            .await
                            .map_err(|_| InvocationError::execution_failed())?;
                    }
                    self.eof.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(())
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        request: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        self.preflights.fetch_add(1, Ordering::Relaxed);
        *self.seen.lock().unwrap() = Some(request);
        ready(Ok(if matches!(self.mode, Mode::Challenge) {
            Some(challenge())
        } else {
            None
        }))
    }
}
fn control() -> CancellationToken {
    CancellationToken::new()
}
fn code(event: Option<OutputEvent>) -> String {
    match event.unwrap() {
        OutputEvent::Error(error) => error.code().to_owned(),
        other => panic!("expected terminal, got {other:?}"),
    }
}
#[tokio::test]
async fn binding_is_lazy_owned_exact_and_descriptorless() {
    let provider = Provider::new(Mode::Echo);
    let client = &provider;
    let context = Context::try_from(json(
        r#"{"opaque":{"x":1},"number":1e9999,"text":"\ud800"}"#,
    ))
    .unwrap();
    let request = BindingRequest::new(document("{}"), "a").with_context(context.clone());
    let expected = request.to_json().unwrap();
    let (mut input, mut output) = client.invoke(request, control()).unwrap().split();
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    input.send(json("9007199254740993")).await.unwrap();
    input.close();
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    match output.next().await.unwrap() {
        OutputEvent::Output(value) => assert_eq!(value.text(), "9007199254740993"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    assert!(output.next().await.is_none());
    assert_eq!(
        provider
            .seen
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .to_json()
            .unwrap()
            .text(),
        expected.text()
    );
    assert_eq!(provider.queries.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn missing_binding_is_terminal_but_empty_key_is_local() {
    let provider = Provider::new(Mode::Empty);
    let client = &provider;
    assert!(matches!(
        client
            .invoke(BindingRequest::new(document("{}"), ""), control())
            .unwrap_err()
            .kind(),
        BoundaryFailureKind::Carrier(error) if error.kind() == CarrierErrorKind::EmptyString("binding")
    ));
    let (mut input, mut output) = client
        .invoke(BindingRequest::new(document("{}"), "missing"), control())
        .unwrap()
        .split();
    input.close();
    assert_eq!(code(output.next().await), "ERR_BINDING_NOT_FOUND");
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn explicit_operation_binding_bypasses_selection_support() {
    let mut provider = Provider::new(Mode::Empty);
    provider.supported = false;
    let client = DefaultOperationInvoker::new(&provider);
    let request = OperationRequest::binding(document("{}"), "a");
    let selected = client.select(&request.interface, &request.address).unwrap();
    let (mut input, mut output) = client.invoke(request, control()).unwrap().split();
    input.close();
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    assert_eq!(
        provider.seen.lock().unwrap().as_ref().unwrap().binding,
        selected.key()
    );
    assert_eq!(provider.queries.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn all_selection_keys_are_checked_before_any_support_query() {
    let provider = Provider::new(Mode::Empty);
    let client = DefaultOperationInvoker::new(&provider);
    for bad in ["missing", "other"] {
        let request =
            OperationRequest::selection(document("{}"), "echo", vec!["a".into(), bad.into()]);
        assert_eq!(
            client
                .select(&request.interface, &request.address)
                .unwrap_err()
                .code(),
            "ERR_BINDING_NOT_FOUND"
        );
        let (mut input, mut output) = client.invoke(request, control()).unwrap().split();
        input.close();
        assert_eq!(code(output.next().await), "ERR_BINDING_NOT_FOUND");
    }
    assert_eq!(provider.queries.load(Ordering::Relaxed), 0);
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn aliases_ordered_selection_and_ambiguity_follow_caller_policy() {
    let provider = Provider::new(Mode::Empty);
    let client = DefaultOperationInvoker::new(&provider);
    let doc = document(r#"{"aliases":["alias"]}"#);
    let request = OperationRequest::operation(doc.clone(), "alias");
    assert_eq!(
        client
            .select(&request.interface, &request.address)
            .unwrap_err()
            .code(),
        "ERR_BINDING_SELECTION_REQUIRED"
    );
    let (mut input, mut output) = client.invoke(request, control()).unwrap().split();
    input.close();
    assert_eq!(code(output.next().await), "ERR_BINDING_SELECTION_REQUIRED");
    let request = OperationRequest::selection(doc, "alias", vec!["b".into(), "a".into()]);
    let selected = client.select(&request.interface, &request.address).unwrap();
    assert_eq!(selected.operation().key(), "echo");
    let (mut input, mut output) = client.invoke(request, control()).unwrap().split();
    input.close();
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    assert_eq!(provider.seen.lock().unwrap().as_ref().unwrap().binding, "b");
    assert_eq!(selected.key(), "b");
    let before_calls = provider.calls.load(Ordering::Relaxed);
    let before_queries = provider.queries.load(Ordering::Relaxed);
    let request = OperationRequest::selection(document("{}"), "absent", vec!["missing".into()]);
    assert_eq!(
        client
            .select(&request.interface, &request.address)
            .unwrap_err()
            .code(),
        "ERR_OPERATION_NOT_FOUND"
    );
    let (mut input, mut missing) = client.invoke(request, control()).unwrap().split();
    input.close();
    assert_eq!(code(missing.next().await), "ERR_OPERATION_NOT_FOUND");
    assert_eq!(provider.calls.load(Ordering::Relaxed), before_calls);
    assert_eq!(provider.queries.load(Ordering::Relaxed), before_queries);
    let (mut input, mut duplicate) = client
        .invoke(
            OperationRequest::selection(document("{}"), "echo", vec!["a".into(), "a".into()]),
            control(),
        )
        .unwrap()
        .split();
    input.close();
    assert!(matches!(
        duplicate.next().await,
        Some(OutputEvent::Complete)
    ));
    assert_eq!(provider.seen.lock().unwrap().as_ref().unwrap().binding, "a");
}
#[tokio::test]
async fn input_mismatch_is_delivered_unchanged() {
    let provider = Provider::new(Mode::Echo);
    let client = DefaultOperationInvoker::new(&provider);
    let call = client
        .invoke(
            OperationRequest::binding(document(r#"{"input":{"type":"integer"}}"#), "a"),
            control(),
        )
        .unwrap();
    let evidence = call.control();
    let (mut input, mut output) = call.split();
    input.send(json(r#""bad""#)).await.unwrap();
    input.close();
    assert!(matches!(output.next().await,Some(OutputEvent::Output(x)) if x.text()==r#""bad""#));
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    assert_eq!(evidence.undelivered_inputs(), Some(0));
    assert_eq!(provider.reads.load(Ordering::Relaxed), 1);
    assert_eq!(provider.eof.load(Ordering::Relaxed), 1);
}
#[tokio::test]
async fn an_output_that_fails_its_schema_is_delivered_unchanged_and_the_call_completes() {
    let provider = Provider::new(Mode::Outputs);
    let client = DefaultOperationInvoker::new(&provider);
    let (mut input, mut output) = client
        .invoke(
            OperationRequest::binding(document(r#"{"output":{"type":"integer"}}"#), "a"),
            control(),
        )
        .unwrap()
        .split();
    input.close();
    assert!(matches!(output.next().await, Some(OutputEvent::Output(value)) if value.text() == "1"));
    assert!(matches!(output.next().await,Some(OutputEvent::Output(x)) if x.text()==r#""bad""#));
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
}
#[tokio::test]
async fn neither_false_nor_unresolved_schemas_interrupt_an_exchange() {
    for schema in ["false", r#"{"$ref":"urn:missing"}"#] {
        let provider = Provider::new(Mode::Echo);
        let client = DefaultOperationInvoker::new(&provider);
        let interface = document(&format!(r#"{{"input":{schema},"output":{schema}}}"#));
        let (mut input, mut output) = client
            .invoke(OperationRequest::binding(interface, "a"), control())
            .unwrap()
            .split();
        for text in ["1", r#""bad""#, "null", "9007199254740993"] {
            input.send(json(text)).await.unwrap();
            assert!(matches!(output.next().await,Some(OutputEvent::Output(x)) if x.text()==text));
        }
        input.close();
        assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
        assert!(output.next().await.is_none());
        assert_eq!(provider.reads.load(Ordering::Relaxed), 4);
        assert_eq!(provider.eof.load(Ordering::Relaxed), 1);
    }
}
#[test]
fn selection_requires_only_support_and_does_no_schema_or_dispatch_work() {
    use openbindings_invocation::OperationAddress;

    // This signature protects select's bounds independently of construction.
    fn select<P: CanActOnKind>(
        client: &DefaultOperationInvoker<P>,
        interface: &ConformantDocument,
        address: &OperationAddress,
    ) -> Result<openbindings::Binding, InvocationError> {
        client.select(interface, address)
    }
    let provider = Provider::new(Mode::Empty);
    let client = DefaultOperationInvoker::new(&provider);
    let interface = document(r#"{"input":{"$ref":"urn:missing"},"output":false}"#);
    let binding = select(
        &client,
        &interface,
        &OperationAddress::Operation {
            name: "echo".into(),
            selection: Some(vec!["b".into(), "a".into()]),
        },
    )
    .unwrap();
    assert_eq!(binding.key(), "b");
    assert_eq!(binding.source().key(), "s");
    assert_eq!(binding.operation().key(), "echo");

    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    assert_eq!(provider.preflights.load(Ordering::Relaxed), 0);
}
#[test]
fn selection_refusals_do_not_disclose_addresses_in_diagnostics() {
    use openbindings_invocation::OperationAddress;
    let provider = Provider::new(Mode::Empty);
    let client = DefaultOperationInvoker::new(&provider);
    let interface = document(r#"{"aliases":["SELECTION_PRIVATE_ALIAS"]}"#);
    let mut errors = Vec::new();
    for address in [
        OperationAddress::Operation {
            name: "SELECTION_PRIVATE_MISSING".into(),
            selection: None,
        },
        OperationAddress::Binding("SELECTION_PRIVATE_BINDING".into()),
        OperationAddress::Operation {
            name: "echo".into(),
            selection: Some(vec!["a".into(), "SELECTION_PRIVATE_KEY".into()]),
        },
        OperationAddress::Operation {
            name: "SELECTION_PRIVATE_ALIAS".into(),
            selection: None,
        },
    ] {
        errors.push(client.select(&interface, &address).unwrap_err());
    }
    for error in errors {
        assert_eq!(
            error.data().is_some(),
            error.code() == "ERR_BINDING_SELECTION_REQUIRED"
        );
        for rendered in [
            format!("{error}"),
            format!("{error:#}"),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            assert!(!rendered.contains("SELECTION_PRIVATE"));
        }
    }
}
fn require_send<T: Send>(_: &T) {}
#[tokio::test]
async fn preflight_is_send_and_never_dispatches() {
    let provider = Provider::new(Mode::Challenge);
    let client = DefaultOperationInvoker::new(&provider);
    let future = client
        .preflight(
            OperationRequest::binding(document(r#"{"input":false,"output":false}"#), "a"),
            control(),
        )
        .unwrap();
    require_send(&future);
    assert!(future.await.unwrap().challenge.is_some());
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn absent_contracts_and_error_data_are_not_validated() {
    for mode in [Mode::Echo, Mode::Error, Mode::Challenge] {
        let provider = Provider::new(mode);
        let client = DefaultOperationInvoker::new(&provider);
        let doc = if matches!(mode, Mode::Echo) {
            document("{}")
        } else {
            document(r#"{"output":false}"#)
        };
        let (mut input, mut output) = client
            .invoke(OperationRequest::binding(doc, "a"), control())
            .unwrap()
            .split();
        if matches!(mode, Mode::Echo) {
            input.send(json("null")).await.unwrap();
            input.close();
        }
        let frame = output.next_frame().await.unwrap();
        assert_eq!(frame.binding.as_deref(), Some("a"));
        let event = frame.event;
        match mode {
            Mode::Echo => assert!(matches!(event, OutputEvent::Output(_))),
            Mode::Error => match event {
                OutputEvent::Error(error) => assert_eq!(
                    error.to_json().unwrap().text(),
                    r#"{"code":"fixture.error","data":null}"#
                ),
                other => panic!("{other:?}"),
            },
            Mode::Challenge => {
                let OutputEvent::Error(error) = event else {
                    panic!("challenge")
                };
                assert_eq!(
                    error.to_json().unwrap().text(),
                    InvocationError::challenge(challenge())
                        .to_json()
                        .unwrap()
                        .text()
                );
            }
            _ => unreachable!(),
        }
    }
}
#[test]
fn thread_safe_composition_yields_send_driver_and_provider_handles() {
    let provider = Provider::new(Mode::Park);
    let client = DefaultOperationInvoker::new(provider);
    let call = client
        .invoke(
            OperationRequest::binding(document(r#"{"input":true}"#), "a"),
            control(),
        )
        .unwrap();
    require_send(&call);
    let (input, output) = call.split();
    require_send(&input);
    require_send(&output);
}
#[tokio::test]
async fn cancelled_before_first_poll_never_constructs_provider_work() {
    let provider = Provider::new(Mode::Park);
    let client = &provider;
    let cancel = control();
    let (mut input, mut output) = client
        .invoke(BindingRequest::new(document("{}"), "a"), cancel.clone())
        .unwrap()
        .split();
    input.close();
    cancel.cancel();
    assert_eq!(code(output.next().await), "ERR_CANCELLED");
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
}
#[test]
fn dropping_output_cancels_parked_provider_and_input_cannot_drive() {
    let provider = Provider::new(Mode::Park);
    let client = &provider;
    let call = client
        .invoke(BindingRequest::new(document("{}"), "a"), control())
        .unwrap();
    let evidence = call.control();
    let (mut input, mut output) = call.split();
    let mut next = Box::pin(output.next());
    assert!(
        next.as_mut()
            .poll(&mut TaskContext::from_waker(Waker::noop()))
            .is_pending()
    );
    drop(next);
    drop(output);
    assert_eq!(
        evidence.outcome().unwrap().unwrap_err().code(),
        "ERR_CANCELLED"
    );
    let mut send = Box::pin(input.send(json("1")));
    assert!(matches!(
        send.as_mut()
            .poll(&mut TaskContext::from_waker(Waker::noop())),
        Poll::Ready(Err(_))
    ));
}
#[test]
fn current_wire_addressing_is_closed_and_preserves_exact_values() {
    let doc = document("{}").value().to_owned();
    for address in [
        r#""operation":"echo""#,
        r#""operation":"echo","selection":["b","a"]"#,
        r#""binding":"a""#,
    ] {
        let text = format!(
            r#"{{"interface":{}, {},"context":{{"x":1e9999,"text":"\ud800"}}}}"#,
            doc.text(),
            address
        );
        let request = OperationRequest::from_json(&json(&text)).unwrap();
        let encoded = request.to_json().unwrap();
        assert_eq!(
            encoded.get("context").unwrap().text(),
            r#"{"x":1e9999,"text":"\ud800"}"#
        );
    }
    for address in [
        r#""operation":"echo","binding":"a""#,
        r#""binding":"a","selection":["a"]"#,
        r#""operation":"echo","selection":[]"#,
        r#""operation":"echo","operation":"echo""#,
        r#""operation":"echo","target":"old""#,
    ] {
        let text = format!(r#"{{"interface":{}, {}}}"#, doc.text(), address);
        assert!(
            OperationRequest::from_json(&json(&text)).is_err(),
            "{address}"
        );
    }
}

#[tokio::test]
async fn declared_schemas_allow_empty_exchanges_even_when_unresolvable() {
    let provider = Provider::new(Mode::Empty);
    let client = DefaultOperationInvoker::new(&provider);
    let (mut input, mut output) = client
        .invoke(
            OperationRequest::binding(
                document(r#"{"input":false,"output":{"$ref":"https://absent.test/schema"}}"#),
                "a",
            ),
            control(),
        )
        .unwrap()
        .split();
    input.close();
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
}

#[tokio::test]
async fn absent_schema_operation_forwards_all_exact_values_context_and_original_document() {
    let provider = Provider::new(Mode::Echo);
    let client = DefaultOperationInvoker::new(&provider);
    let context = Context::try_from(json(r#"{"secret":1e9999,"opaque":1}"#)).unwrap();
    let interface = document("{}");
    let original = interface.value().to_owned();
    let call = client
        .invoke(
            OperationRequest::binding(interface, "a").with_context(context.clone()),
            control(),
        )
        .unwrap();
    let evidence = call.control();
    let (mut input, mut output) = call.split();
    for value in ["null", "9007199254740993", "1e9999", r#"{"x":1,"x":2}"#] {
        input.send(json(value)).await.unwrap();
        assert!(
            matches!(output.next().await,Some(OutputEvent::Output(actual)) if actual.text()==value)
        );
    }
    input.close();
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    assert!(output.next().await.is_none());
    let seen = provider.seen.lock().unwrap();
    let seen = seen.as_ref().unwrap();
    assert_eq!(seen.binding, "a");
    assert_eq!(seen.interface.value().text(), original.text());
    assert_eq!(
        seen.context.as_ref().unwrap().value().value().text(),
        context.value().value().text()
    );
    assert_eq!(evidence.undelivered_inputs(), Some(0));
}
#[tokio::test]
async fn concurrent_calls_keep_selection_context_and_cancellation_separate() {
    let provider = Provider::new(Mode::Echo);
    let client = DefaultOperationInvoker::new(&provider);
    let interface = document(r#"{"input":{"type":"integer"},"output":{"type":"integer"}}"#);
    let context_a = Context::try_from(json(r#"{"token":"A","n":1e9999,"same":1}"#)).unwrap();
    let context_b = Context::try_from(json(r#"{"token":"B","n":9007199254740993}"#)).unwrap();
    let parent = control();
    let a = client
        .invoke(
            OperationRequest::selection(interface.clone(), "echo", vec!["b".into(), "a".into()])
                .with_context(context_a.clone()),
            parent.clone(),
        )
        .unwrap();
    let a_control = a.control();
    let (mut ai, mut ao) = a.split();
    let b = client
        .invoke(
            OperationRequest::binding(interface, "a").with_context(context_b.clone()),
            parent.clone(),
        )
        .unwrap();
    let b_control = b.control();
    let (mut bi, mut bo) = b.split();
    assert!(
        Box::pin(ao.next())
            .as_mut()
            .poll(&mut TaskContext::from_waker(Waker::noop()))
            .is_pending()
    );
    {
        let seen = provider.seen.lock().unwrap();
        let seen = seen.as_ref().unwrap();
        assert_eq!(seen.binding, "b");
        assert_eq!(
            seen.context.as_ref().unwrap().value().value().text(),
            context_a.value().value().text()
        );
    }
    assert!(
        Box::pin(bo.next())
            .as_mut()
            .poll(&mut TaskContext::from_waker(Waker::noop()))
            .is_pending()
    );
    {
        let seen = provider.seen.lock().unwrap();
        let seen = seen.as_ref().unwrap();
        assert_eq!(seen.binding, "a");
        assert_eq!(
            seen.context.as_ref().unwrap().value().value().text(),
            context_b.value().value().text()
        );
    }
    a_control.cancel();
    assert_eq!(code(ao.next().await), "ERR_CANCELLED");
    assert!(ai.send(json("1")).await.is_err());
    assert!(!parent.is_cancelled());
    assert!(b_control.outcome().is_none());
    bi.send(json("2")).await.unwrap();
    bi.close();
    assert!(matches!(bo.next().await,Some(OutputEvent::Output(value)) if value.text()=="2"));
    assert!(matches!(bo.next().await, Some(OutputEvent::Complete)));
    assert_eq!(a_control.undelivered_inputs(), Some(0));
    assert_eq!(b_control.undelivered_inputs(), Some(0));
}

#[tokio::test]
async fn empty_operation_addresses_resolve_as_absent_names() {
    let provider = Provider::new(Mode::Empty);
    let client = DefaultOperationInvoker::new(&provider);
    for (field, code) in [
        ("operation", "ERR_OPERATION_NOT_FOUND"),
        ("binding", "ERR_BINDING_NOT_FOUND"),
    ] {
        let wire = json(&format!(
            r#"{{"interface":{},"{field}":""}}"#,
            document("{}").value().text()
        ));
        let request = OperationRequest::from_json(&wire).unwrap();
        assert_eq!(
            client
                .select(&request.interface, &request.address)
                .unwrap_err()
                .code(),
            code
        );
        assert_eq!(
            request
                .to_json()
                .unwrap()
                .get(field)
                .unwrap()
                .as_str()
                .as_deref(),
            Some("")
        );
        let (mut input, mut output) = client.invoke(request.clone(), control()).unwrap().split();
        input.close();
        let Some(OutputEvent::Error(error)) = output.next().await else {
            panic!("terminal")
        };
        assert_eq!(error.code(), code);
        assert_eq!(
            client
                .preflight(request, control())
                .unwrap()
                .await
                .unwrap_err()
                .code(),
            code
        );
    }
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
}

/// Counts the emissions its provider io acknowledged.
struct EmitsFour(Cell<usize>);
impl CanActOnKind for EmitsFour {
    fn can_act_on(&self, _: &str) -> bool {
        true
    }
}
impl BindingInvoker for EmitsFour {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        mut io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(async move {
            for value in ["1", "2", "3", "4"] {
                io.send(json(value)).await?;
                self.0.set(self.0.get() + 1);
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

#[tokio::test]
async fn output_respects_committed_queue_capacity() {
    let document = Document::parse(
        r#"{"openbindings":"0.2.0","operations":{"op":{"output":{"type":"integer"}}},"sources":{"s":{"kind":"example"}},"bindings":{"b":{"operation":"op","source":"s"}}}"#,
    )
    .unwrap()
    .validate()
    .unwrap()
    .conformant()
    .unwrap();
    let provider = EmitsFour(Cell::new(0));
    let invoker = DefaultOperationInvoker::new(&provider)
        .with_limits({
            let mut limits = InvocationLimits::default();
            limits.output_capacity = 1;
            limits
        })
        .unwrap();
    let (_input, mut output) = invoker
        .invoke(
            OperationRequest::binding(document, "b"),
            CancellationToken::new(),
        )
        .unwrap()
        .split();
    for (delivered, expected) in ["1", "2", "3", "4"].into_iter().enumerate() {
        let Some(OutputEvent::Output(value)) = output.next().await else {
            panic!("expected an output");
        };
        assert_eq!(value.bytes(), expected.as_bytes());
        assert!(
            provider.0.get() <= delivered + 2,
            "at most one acknowledged emission may still be awaiting delivery"
        );
    }
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
}

#[path = "native.rs"]
mod native;

#[tokio::test]
async fn resolution_preflight_respects_cancellation_and_the_full_error_budget() {
    let provider = Provider::new(Mode::Empty);
    let left = "a".repeat(93);
    let right = "b".repeat(93);
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"o":{{}}}},"sources":{{"s":{{"kind":"fixture"}}}},"bindings":{{"{left}":{{"operation":"o","source":"s"}},"{right}":{{"operation":"o","source":"s"}}}}}}"#
    );
    let doc = Document::parse(text)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
    for (cap, abort, expected) in [
        (257, false, "ERR_BINDING_SELECTION_REQUIRED"),
        (256, false, "ERR_EXECUTION_FAILED"),
        (256, true, "ERR_CANCELLED"),
        (257, true, "ERR_CANCELLED"),
    ] {
        let mut limits = InvocationLimits::default();
        limits.max_error_bytes = cap;
        let client = DefaultOperationInvoker::new(&provider)
            .with_limits(limits)
            .unwrap();
        let token = control();
        if abort {
            token.cancel();
        }
        let result = client
            .preflight(OperationRequest::operation(doc.clone(), "o"), token)
            .unwrap()
            .await
            .unwrap_err();
        assert_eq!(result.code(), expected);
        if expected == "ERR_BINDING_SELECTION_REQUIRED" {
            assert_eq!(result.to_json().unwrap().text().len(), 257);
            assert_eq!(
                result.data().unwrap().text(),
                format!(r#"{{"candidates":["{left}","{right}"]}}"#)
            );
        } else {
            assert!(result.data().is_none());
        }
    }
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    assert_eq!(provider.preflights.load(Ordering::Relaxed), 0);
}
