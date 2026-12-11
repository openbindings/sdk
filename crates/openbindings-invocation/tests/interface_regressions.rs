//! Current-interface regressions preserve behavior while replacing obsolete APIs.
use openbindings::{ConformantDocument, Document, ExternalSchemas, JsonValue};
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, CanActOnKind, CancellationToken,
    ContextChallenge, DefaultOperationInvoker, Invocation, InvocationError, OperationRequest,
    OutputEvent, OutputFrame, ProviderIo, ProviderOutput,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use std::{
    future::{Future, Ready, ready},
    rc::Rc,
    sync::{Arc, Mutex},
};
fn doc(operation: &str) -> ConformantDocument {
    Document::parse(format!(r#"{{"openbindings":"0.2.0","operations":{{"o":{operation}}},"sources":{{"s":{{"kind":"fixture"}}}},"bindings":{{"b":{{"operation":"o","source":"s"}}}}}}"#))
        .unwrap().validate().unwrap().conformant().unwrap()
}
fn request() -> BindingRequest {
    BindingRequest::new(doc("{}"), "b")
}
fn cancel() -> CancellationToken {
    CancellationToken::new()
}
fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn terminal(event: Option<OutputEvent>) -> InvocationError {
    match event.unwrap() {
        OutputEvent::Error(error) => error,
        other => panic!("{other:?}"),
    }
}
struct Provider<'a> {
    code: Option<&'a str>,
    data: Option<JsonValue>,
    diagnostic: Option<Arc<Refusal>>,
    output: Arc<Mutex<Option<ProviderOutput>>>,
    hooks: Arc<std::sync::atomic::AtomicUsize>,
}
impl<'a> Provider<'a> {
    fn new(code: Option<&'a str>) -> Self {
        Self {
            code,
            data: None,
            diagnostic: None,
            output: Arc::default(),
            hooks: Arc::default(),
        }
    }
}
impl BindingInvoker for Provider<'_> {
    type Invoke<'a>
        = Ready<Result<(), InvocationError>>
    where
        Self: 'a;
    type Preflight<'a>
        = Ready<Result<Option<ContextChallenge>, InvocationError>>
    where
        Self: 'a;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        self.hooks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(diagnostic) = &self.diagnostic {
            io.report_diagnostic(diagnostic.clone());
        }
        let (_, output) = io.split();
        *self.output.lock().unwrap() = Some(output);
        ready(self.code.map_or(Ok(()), |code| {
            Err(InvocationError::new(code, self.data.clone()).unwrap())
        }))
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        self.hooks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ready(
            self.code.map_or(
                Ok(Some(
                    ContextChallenge::try_from(json(r#"{"message":"Context needed","schema":{}}"#))
                        .unwrap(),
                )),
                |code| Err(InvocationError::new(code, self.data.clone()).unwrap()),
            ),
        )
    }
}
impl CanActOnKind for Provider<'_> {
    fn can_act_on(&self, _: &str) -> bool {
        false
    }
}
fn send_preflight<'a, P: BindingInvoker + Sync>(
    client: &'a P,
    request: BindingRequest,
) -> impl Future<Output = Result<Option<ContextChallenge>, InvocationError>> + Send + 'a
where
    P::Preflight<'a>: Send,
{
    client.preflight(request, cancel()).unwrap()
}
fn send_invocation<'a, P: BindingInvoker + Sync>(
    client: &'a P,
    request: BindingRequest,
) -> openbindings_invocation::Invocation<
    impl Future<Output = Result<(), InvocationError>> + Send + 'a,
>
where
    P::Invoke<'a>: Send,
{
    client.invoke(request, cancel()).unwrap()
}
#[tokio::test]
async fn borrowed_generic_provider_futures_are_send_without_static_configuration() {
    let configured_code = String::from("example.borrowed");
    let client = Provider::new(Some(&configured_code));
    assert_eq!(
        send_preflight(&client, request()).await.unwrap_err().code(),
        configured_code
    );
    let (_, mut output) = send_invocation(&client, request()).split();
    assert_eq!(terminal(output.next().await).code(), configured_code);
}
async fn check_forwarding<P: BindingInvoker + CanActOnKind>(
    provider: P,
    hooks: Arc<std::sync::atomic::AtomicUsize>,
) {
    let expected = r#"{"message":"Context needed","schema":{}}"#;
    let binding = &provider;
    let Some(challenge) = binding
        .preflight(request(), cancel())
        .unwrap()
        .await
        .unwrap()
    else {
        panic!("prediction")
    };
    assert_eq!(challenge.value().value().text(), expected);
    let (_, mut output) = binding.invoke(request(), cancel()).unwrap().split();
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    drop(output);
    let operation = DefaultOperationInvoker::new(
        provider,
        DefaultEvaluator::default(),
        ExternalSchemas::default(),
    );
    let prediction = operation
        .preflight(OperationRequest::binding(doc("{}"), "b"), cancel())
        .unwrap()
        .await
        .unwrap();
    assert_eq!(prediction.binding, "b");
    assert_eq!(
        prediction.challenge.unwrap().value().value().text(),
        expected
    );
    let (_, mut output) = operation
        .invoke(OperationRequest::binding(doc("{}"), "b"), cancel())
        .unwrap()
        .split();
    let frame = output.next_frame().await.unwrap();
    assert_eq!(frame.binding.as_deref(), Some("b"));
    assert!(matches!(frame.event, OutputEvent::Complete));
    assert_eq!(hooks.load(std::sync::atomic::Ordering::SeqCst), 4);
}
#[tokio::test]
async fn pointer_forwarding_preserves_separate_preflight_hooks() {
    let provider = Provider::new(None);
    let hooks = provider.hooks.clone();
    check_forwarding(Rc::new(provider), hooks).await;
    let provider = Provider::new(None);
    let hooks = provider.hooks.clone();
    check_forwarding(Arc::new(provider), hooks).await;
    let provider = Provider::new(None);
    let hooks = provider.hooks.clone();
    check_forwarding(Box::new(provider), hooks).await;
    let provider = Provider::new(None);
    let hooks = provider.hooks.clone();
    check_forwarding(&provider, hooks).await;
}
#[tokio::test]
async fn unsupported_ordered_selection_is_not_found_but_explicit_binding_is_attempted() {
    let provider = Provider::new(None);
    let client = DefaultOperationInvoker::new(
        &provider,
        DefaultEvaluator::default(),
        ExternalSchemas::default(),
    );
    let (_, mut output) = client
        .invoke(
            OperationRequest::selection(doc("{}"), "o", vec!["b".into()]),
            cancel(),
        )
        .unwrap()
        .split();
    assert_eq!(
        terminal(output.next().await).code(),
        "ERR_BINDING_NOT_FOUND"
    );
    let (_, mut output) = client
        .invoke(OperationRequest::binding(doc("{}"), "b"), cancel())
        .unwrap()
        .split();
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
}
#[tokio::test]
async fn independent_provider_output_after_settlement_reports_the_terminal() {
    let provider = Provider::new(Some("ERR_REFUSED"));
    let client = &provider;
    let (_, mut output) = client.invoke(request(), cancel()).unwrap().split();
    assert_eq!(terminal(output.next().await).code(), "ERR_REFUSED");
    let mut sender = provider.output.lock().unwrap().take().unwrap();
    assert_eq!(
        sender.send(json("1")).await.unwrap_err().code(),
        "ERR_REFUSED"
    );
}

#[derive(Debug)]
struct Refusal {
    cause: std::io::Error,
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The connection was refused.")
    }
}
impl std::error::Error for Refusal {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[tokio::test]
async fn refusal_diagnostic_is_local_to_the_binding_or_operation_attempt() {
    async fn check<F: Future<Output = Result<(), InvocationError>>>(
        call: Invocation<F>,
        selected: Option<&str>,
        reported: bool,
    ) {
        let control = call.control();
        let (_, mut output) = call.split();
        let OutputFrame { binding, event } = output.next_frame().await.unwrap();
        assert_eq!(binding.as_deref(), selected);
        let OutputEvent::Error(error) = event else {
            panic!("expected refusal");
        };
        assert_eq!(
            error.to_json().unwrap().bytes(),
            br#"{"code":"ERR_REFUSED"}"#
        );
        assert!(output.next_frame().await.is_none());
        drop(output);

        let diagnostic = control.diagnostic();
        if reported {
            let diagnostic = diagnostic.unwrap();
            let refusal = diagnostic.downcast_ref::<Refusal>().unwrap();
            assert_eq!(refusal.cause.kind(), std::io::ErrorKind::ConnectionRefused);
            assert_eq!(diagnostic.to_string(), "The connection was refused.");
            assert!(diagnostic.source().unwrap().is::<std::io::Error>());
        } else {
            assert!(diagnostic.is_none());
        }
    }

    for reported in [false, true] {
        let mut provider = Provider::new(Some("ERR_REFUSED"));
        provider.diagnostic = reported.then(|| {
            Arc::new(Refusal {
                cause: std::io::ErrorKind::ConnectionRefused.into(),
            })
        });
        check(
            provider.invoke(request(), cancel()).unwrap(),
            None,
            reported,
        )
        .await;
        let operation = DefaultOperationInvoker::new(
            provider,
            DefaultEvaluator::default(),
            ExternalSchemas::default(),
        );
        check(
            operation
                .invoke(OperationRequest::binding(doc("{}"), "b"), cancel())
                .unwrap(),
            Some("b"),
            reported,
        )
        .await;
    }
}

#[test]
fn split_provider_handles_replace_the_diagnostic_until_cancellation() {
    use std::{
        cell::Cell,
        future::pending,
        pin::pin,
        task::{Context, Waker},
    };

    let halves = Cell::new(None);
    let call = Invocation::new(Default::default(), cancel(), |io, _| {
        halves.set(Some(io.split()));
        pending()
    })
    .unwrap();
    let (_, mut output) = call.split();
    let control = output.control();
    assert!(
        pin!(output.next())
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let (reader, writer) = halves.take().unwrap();
    reader.report_diagnostic(Arc::new(std::io::Error::other("first")));
    assert_eq!(control.diagnostic().unwrap().to_string(), "first");
    writer.report_diagnostic(Arc::new(std::io::Error::other("second")));
    assert_eq!(control.diagnostic().unwrap().to_string(), "second");
    control.cancel();
    reader.report_diagnostic(Arc::new(std::io::Error::other("late")));
    assert_eq!(control.diagnostic().unwrap().to_string(), "second");
}
#[tokio::test]
async fn an_operation_invoker_relays_an_output_it_did_not_validate() {
    use openbindings::ValueOutcome;
    use openbindings_invocation::{Direction, ValidationEvidence, ValidationFailure};

    let failure = Arc::new(ValidationFailure::new(
        Direction::Output,
        ValidationEvidence::Evaluation(ValueOutcome::Fails {
            message: "the value fails".into(),
            problems: vec![],
            problems_complete: false,
        }),
    ));
    let relayed = failure.clone();
    let call = Invocation::new(Default::default(), cancel(), |mut io, _| async move {
        io.send(json("1")).await?;
        io.send_unvalidated(json("2"), relayed).await?;
        io.send(json("3")).await
    })
    .unwrap();
    let (_, mut output) = call.split();
    let mut seen = Vec::new();
    while let Some(event) = output.next().await {
        seen.push(match event {
            OutputEvent::Output(value) => value.text().to_owned(),
            OutputEvent::Unvalidated { value, failure: f } => {
                assert!(Arc::ptr_eq(&f, &failure));
                format!("{} {}", value.text(), f.code())
            }
            OutputEvent::Complete => "complete".into(),
            other => panic!("unexpected {other:?}"),
        });
    }
    assert_eq!(
        seen,
        ["1", "2 ERR_OPERATION_VALIDATION_FAILED", "3", "complete"]
    );
}
#[tokio::test]
async fn refused_reason_data_is_preserved_through_checked_invoke_and_preflight() {
    for data in [
        Some(json(
            r#"{"reason":"quota","remaining":9007199254740993,"detail":"\ud800"}"#,
        )),
        Some(json("null")),
        None,
    ] {
        let mut provider = Provider::new(Some("ERR_REFUSED"));
        provider.data = data.clone();
        let operation = DefaultOperationInvoker::new(
            &provider,
            DefaultEvaluator::default(),
            ExternalSchemas::default(),
        );
        let (_, mut binding_output) = provider.invoke(request(), cancel()).unwrap().split();
        let (_, mut operation_output) = operation
            .invoke(OperationRequest::binding(doc("{}"), "b"), cancel())
            .unwrap()
            .split();
        for error in [
            terminal(binding_output.next().await),
            provider
                .preflight(request(), cancel())
                .unwrap()
                .await
                .unwrap_err(),
            terminal(operation_output.next().await),
            operation
                .preflight(OperationRequest::binding(doc("{}"), "b"), cancel())
                .unwrap()
                .await
                .unwrap_err(),
        ] {
            assert_eq!(error.code(), "ERR_REFUSED");
            assert_eq!(
                error.data().map(JsonValue::text),
                data.as_ref().map(JsonValue::text)
            );
            assert_eq!(
                error
                    .to_json()
                    .unwrap()
                    .get("data")
                    .map(|value| value.text().to_owned()),
                data.as_ref().map(|value| value.text().to_owned())
            );
        }
        assert!(binding_output.next().await.is_none());
        assert!(operation_output.next().await.is_none());
    }
}

#[tokio::test]
async fn only_current_operation_owned_codes_are_reserved_at_provider_boundary() {
    for code in [
        "ERR_OPERATION_NOT_FOUND",
        "ERR_BINDING_SELECTION_REQUIRED",
        "ERR_OPERATION_VALIDATION_FAILED",
        "ERR_SCHEMA_UNRESOLVED",
    ] {
        let provider = Provider::new(Some(code));
        let binding = &provider;
        let operation = DefaultOperationInvoker::new(
            &provider,
            DefaultEvaluator::default(),
            ExternalSchemas::default(),
        );
        let call = binding.invoke(request(), cancel()).unwrap();
        let evidence = call.control();
        let (_, mut output) = call.split();
        assert_eq!(terminal(output.next().await).code(), "ERR_EXECUTION_FAILED");
        assert_eq!(
            evidence.boundary_failure().unwrap().kind(),
            openbindings_invocation::BoundaryFailureKind::ReservedProviderCode
        );
        let (_, mut output) = operation
            .invoke(OperationRequest::binding(doc("{}"), "b"), cancel())
            .unwrap()
            .split();
        assert_eq!(terminal(output.next().await).code(), "ERR_EXECUTION_FAILED");
        assert_eq!(
            binding
                .preflight(request(), cancel())
                .unwrap()
                .await
                .unwrap_err()
                .code(),
            "ERR_EXECUTION_FAILED"
        );
        assert_eq!(
            operation
                .preflight(OperationRequest::binding(doc("{}"), "b"), cancel())
                .unwrap()
                .await
                .unwrap_err()
                .code(),
            "ERR_EXECUTION_FAILED"
        );
    }
    for code in [
        "ERR_BINDING_NOT_FOUND",
        "ERR_UNKNOWN_SOURCE",
        "example.application",
    ] {
        let client = Provider::new(Some(code));
        let (_, mut output) = client.invoke(request(), cancel()).unwrap().split();
        assert_eq!(terminal(output.next().await).code(), code);
        assert_eq!(
            client
                .preflight(request(), cancel())
                .unwrap()
                .await
                .unwrap_err()
                .code(),
            code
        );
    }
}
#[test]
fn diagnostic_formatting_shows_only_governed_codes() {
    let governed = InvocationError::new(
        "ERR_OPERATION_VALIDATION_FAILED",
        Some(JsonValue::parse(r#""secret-data""#).unwrap()),
    )
    .unwrap();
    for text in [governed.to_string(), format!("{governed:?}")] {
        assert!(text.contains("ERR_OPERATION_VALIDATION_FAILED"));
        assert!(!text.contains("secret-data"));
    }
    let application = InvocationError::new("ACME_QUOTA", None).unwrap();
    assert!(!application.to_string().contains("ACME_QUOTA"));
    assert_eq!(application.code(), "ACME_QUOTA");
    assert_eq!(
        format!("{application:?}"),
        r#"InvocationError { code: "<redacted>", data_present: false }"#
    );
}
#[test]
fn invocation_writer_preserves_exact_values_and_byte_limits() {
    let error = InvocationError::new(
        "example.application",
        Some(JsonValue::parse("9007199254740993").unwrap()),
    )
    .unwrap();
    let wire = error.to_json().unwrap();
    assert_eq!(
        wire.get("data").unwrap().number_text(),
        Some("9007199254740993")
    );
    assert!(
        error
            .to_json_with_limits({
                let mut limits = openbindings::JsonLimits::default();
                limits.max_bytes = wire.bytes().len();
                limits
            })
            .is_ok()
    );
    assert!(
        error
            .to_json_with_limits({
                let mut limits = openbindings::JsonLimits::default();
                limits.max_bytes = wire.bytes().len() - 1;
                limits
            })
            .is_err()
    );
}

#[tokio::test]
async fn explain_detail_covers_both_directions_and_names_value_members() {
    use openbindings::{Detail, ValueOutcome};
    use openbindings_invocation::{Direction, ValidationEvidence};
    struct EmitMember;
    impl CanActOnKind for EmitMember {
        fn can_act_on(&self, _: &str) -> bool {
            true
        }
    }
    impl BindingInvoker for EmitMember {
        type Invoke<'a> = std::pin::Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
        type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
        fn handle_invoke<'a>(
            &'a self,
            _: BindingRequest,
            mut io: ProviderIo,
            _: CancellationToken,
        ) -> Self::Invoke<'a> {
            Box::pin(async move {
                while io.next().await.is_some() {}
                io.send(json(r#"{"provider-member":7}"#)).await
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
    let strings = r#"{"type":"object","additionalProperties":{"type":"string"}}"#;
    for (detail, explained) in [(Detail::Outcome, false), (Detail::Explain, true)] {
        for (direction, operation, member) in [
            (
                Direction::Input,
                format!(r#"{{"input":{strings}}}"#),
                "/caller-member",
            ),
            (
                Direction::Output,
                format!(r#"{{"output":{strings}}}"#),
                "/provider-member",
            ),
        ] {
            let client = DefaultOperationInvoker::new(
                EmitMember,
                DefaultEvaluator::default(),
                ExternalSchemas::default(),
            )
            .with_validation_detail(detail);
            let call = client
                .invoke(OperationRequest::binding(doc(&operation), "b"), cancel())
                .unwrap();
            let control = call.control();
            let (mut input, mut output) = call.split();
            input.send(json(r#"{"caller-member":7}"#)).await.unwrap();
            input.close();
            let failure = match output.next().await.unwrap() {
                OutputEvent::Unvalidated { value, failure } => {
                    assert_eq!(value.text(), r#"{"provider-member":7}"#);
                    failure
                }
                OutputEvent::Error(_) => control.validation_failure().unwrap(),
                other => panic!("{other:?}"),
            };
            assert_eq!(failure.code(), "ERR_OPERATION_VALIDATION_FAILED");
            assert_eq!(failure.direction(), direction);
            let ValidationEvidence::Evaluation(ValueOutcome::Fails { problems, .. }) =
                failure.evidence()
            else {
                panic!("established failure")
            };
            let instances: Vec<_> = problems
                .iter()
                .map(|problem| problem.instance.to_string())
                .collect();
            if explained {
                assert_eq!(instances, [member]);
            } else {
                assert!(instances.is_empty());
            }
        }
    }
}

struct HoldOutput(Arc<Mutex<Option<ProviderOutput>>>);
impl CanActOnKind for HoldOutput {
    fn can_act_on(&self, _: &str) -> bool {
        true
    }
}
impl BindingInvoker for HoldOutput {
    type Invoke<'a> = std::pin::Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        let (input, output) = io.split();
        *self.0.lock().unwrap() = Some(output);
        Box::pin(async move {
            let _held = input;
            std::future::pending().await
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
fn post_terminal_precedence<F: Future<Output = Result<(), InvocationError>>>(
    call: openbindings_invocation::Invocation<F>,
    published: &Mutex<Option<ProviderOutput>>,
    first: JsonValue,
    want: &str,
) {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let mut cx = Context::from_waker(Waker::noop());
    let control = call.control();
    let (_, mut output) = call.split();
    assert!(pin!(output.next()).as_mut().poll(&mut cx).is_pending());
    let mut sender = published.lock().unwrap().take().unwrap();
    {
        let mut send = pin!(sender.send(first));
        assert!(send.as_mut().poll(&mut cx).is_pending());
        let Poll::Ready(event) = pin!(output.next()).as_mut().poll(&mut cx) else {
            panic!("terminal")
        };
        assert_eq!(terminal(event).code(), want);
        assert!(
            matches!(send.as_mut().poll(&mut cx),Poll::Ready(Err(error)) if error.code()==want)
        );
    }
    for late in [json("1"), json(r#""oversized after terminal""#)] {
        assert!(
            matches!(pin!(sender.send(late)).as_mut().poll(&mut cx),Poll::Ready(Err(error)) if error.code()==want)
        );
    }
    control.cancel();
    assert_eq!(control.outcome().unwrap().unwrap_err().code(), want);
}
#[test]
fn established_size_failure_wins_over_later_oversized_output() {
    let published = Arc::new(Mutex::new(None));
    let client = HoldOutput(published.clone());
    let mut client_limits = openbindings_invocation::InvocationLimits::default();
    client_limits.max_value_bytes = Some(1);
    post_terminal_precedence(
        client
            .invoke_with_limits(request(), cancel(), client_limits)
            .unwrap(),
        &published,
        json("null"),
        "ERR_EXECUTION_FAILED",
    );
}
