//! Shared lifecycle witnesses through inherent receive and Stream receive adapters.
use openbindings::{Document, JsonValue};
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, BoundaryFailureKind, CancellationToken,
    Context as InvocationContext, ContextChallenge, Invocation, InvocationError, InvocationLimits,
    InvocationOutput, OutputEvent, ProviderIo, WriteError,
};
use std::{
    cell::{Cell, RefCell},
    future::{Future, pending, poll_fn},
    pin::{Pin, pin},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
};
fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn request() -> BindingRequest {
    let interface = Document::parse(r#"{"openbindings":"0.2.0","operations":{"o":{}},"sources":{"s":{"kind":"fixture"}},"bindings":{"b":{"operation":"o","source":"s"}}}"#).unwrap().validate().unwrap().conformant().unwrap();
    BindingRequest::new(interface, "b")
}
fn challenge() -> ContextChallenge {
    ContextChallenge::try_from(json(
        r#"{"message":"Supply a token","schema":{"type":"object","required":["token"]}}"#,
    ))
    .unwrap()
}
fn cancel() -> CancellationToken {
    CancellationToken::new()
}
struct Guard(Arc<AtomicUsize>);
impl Guard {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter.clone())
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
#[derive(Clone, Copy)]
enum Mode {
    Empty,
    Null,
    Echo,
    Server(usize),
    Count,
    EarlyClose,
    OutputError,
    Challenge,
    OutputChallenge,
    AuthFailure,
    Park,
    GateEcho,
    Duplex,
}
struct Fixture<'a> {
    mode: Mode,
    name: &'a str,
    calls: Arc<AtomicUsize>,
    live: Arc<AtomicUsize>,
    effects: Arc<AtomicUsize>,
    gate: CancellationToken,
}
impl Fixture<'_> {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            name: "borrowed",
            calls: Arc::default(),
            live: Arc::default(),
            effects: Arc::default(),
            gate: CancellationToken::new(),
        }
    }
}
impl BindingInvoker for Fixture<'_> {
    type Invoke<'a>
        = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send + 'a>>
    where
        Self: 'a;
    type Preflight<'a>
        = std::future::Ready<Result<Option<ContextChallenge>, InvocationError>>
    where
        Self: 'a;
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        std::future::ready(Ok(None))
    }
    fn handle_invoke<'a>(
        &'a self,
        _r: BindingRequest,
        io: ProviderIo,
        _c: CancellationToken,
    ) -> Self::Invoke<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let (mut input, mut output) = io.split();
            assert_eq!(self.name, "borrowed");
            let _guard = Guard::new(&self.live);
            match self.mode {
                Mode::Empty => {}
                Mode::Null => output.send(json("null")).await?,
                Mode::Echo | Mode::GateEcho => {
                    if matches!(self.mode, Mode::GateEcho) {
                        self.gate.cancelled().await;
                    }
                    while let Some(v) = super::receive(&mut input).await {
                        self.effects.fetch_add(1, Ordering::SeqCst);
                        output.send(v).await?;
                    }
                }
                Mode::Server(n) => {
                    input.close();
                    for i in 0..n {
                        output.send(json(&i.to_string())).await?;
                    }
                }
                Mode::Count => {
                    let mut n = 0;
                    while super::receive(&mut input).await.is_some() {
                        n += 1;
                        self.effects.fetch_add(1, Ordering::SeqCst);
                    }
                    output.send(json(&n.to_string())).await?;
                }
                Mode::EarlyClose => {
                    input.close();
                    self.gate.cancelled().await;
                    output.send(json("7")).await?;
                }
                Mode::OutputError => {
                    output.send(json("1")).await?;
                    return Err(InvocationError::new("custom.failed", Some(json("null"))).unwrap());
                }
                Mode::Challenge => return Err(InvocationError::challenge(challenge())),
                Mode::OutputChallenge => {
                    output.send(json("1")).await?;
                    return Err(InvocationError::challenge(challenge()));
                }
                Mode::AuthFailure => {
                    self.effects.fetch_add(1, Ordering::SeqCst);
                    return Err(InvocationError::new("custom.auth", None).unwrap());
                }
                Mode::Park => pending::<()>().await,
                Mode::Duplex => {
                    let read = async {
                        let mut n = 0;
                        while super::receive(&mut input).await.is_some() {
                            n += 1;
                        }
                        n
                    };
                    let write = async {
                        for i in 0..37 {
                            output.send(json(&i.to_string())).await?;
                        }
                        Ok::<_, InvocationError>(())
                    };
                    let (n, result) = tokio::join!(read, write);
                    result?;
                    assert_eq!(n, 37);
                }
            }
            Ok(())
        })
    }
}

#[derive(Default)]
struct Counter(AtomicUsize);
impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}
fn code(event: Option<OutputEvent>) -> String {
    match event.unwrap() {
        OutputEvent::Error(error) => error.code().into(),
        other => panic!("{other:?}"),
    }
}
async fn collect<F: Future<Output = Result<(), InvocationError>>>(
    output: &mut InvocationOutput<F>,
) -> Result<Vec<String>, InvocationError> {
    let mut values = Vec::new();
    while let Some(event) = output.next().await {
        match event {
            OutputEvent::Output(value) => values.push(value.text().into_owned()),
            OutputEvent::InputClosed => (),
            OutputEvent::Complete => return Ok(values),
            OutputEvent::Error(error) => return Err(error),
            _ => panic!("unknown current event"),
        }
    }
    panic!("terminal event was required")
}
#[tokio::test]
async fn lazy_admission_and_advisory_no_prediction_do_no_provider_work() {
    let provider = Fixture::new(Mode::Empty);
    let client = &provider;
    assert!(
        client
            .preflight(request(), cancel())
            .unwrap()
            .await
            .unwrap()
            .is_none()
    );
    drop(client.invoke(request(), cancel()).unwrap());
    let mut bad = request();
    bad.binding.clear();
    assert!(client.invoke(bad, cancel()).is_err());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn zero_null_and_output_then_failure_require_terminal_observation() {
    for mode in [Mode::Empty, Mode::Null, Mode::OutputError] {
        let provider = Fixture::new(mode);
        let client = &provider;
        let call = client.invoke(request(), cancel()).unwrap();
        let control = call.control();
        let (mut input, mut output) = call.split();
        input.close();
        match mode {
            Mode::Empty => assert!(matches!(output.next().await, Some(OutputEvent::Complete))),
            Mode::Null => {
                assert!(
                    matches!(output.next().await, Some(OutputEvent::Output(v)) if v.text()=="null")
                );
                assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
            }
            _ => {
                assert!(
                    matches!(output.next().await, Some(OutputEvent::Output(v)) if v.text()=="1")
                );
                let Some(OutputEvent::Error(error)) = output.next().await else {
                    panic!("failure")
                };
                assert_eq!(error.code(), "custom.failed");
                assert_eq!(error.data().unwrap().text(), "null");
            }
        }
        assert!(output.next().await.is_none());
        assert_eq!(provider.live.load(Ordering::SeqCst), 0);
        let before = control
            .outcome()
            .unwrap()
            .err()
            .map(|e| e.code().to_owned());
        control.cancel();
        assert_eq!(
            control
                .outcome()
                .unwrap()
                .err()
                .map(|e| e.code().to_owned()),
            before
        );
    }
}
#[tokio::test]
async fn all_cardinalities_share_output_driving_and_bounded_bidi_handoffs() {
    for mode in [Mode::Echo, Mode::Count, Mode::Duplex] {
        let provider = Fixture::new(mode);
        let client = &provider;
        let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
        let writing = async {
            for i in 0..37 {
                input.send(json(&i.to_string())).await.unwrap();
            }
            input.close();
        };
        let (_, values) = tokio::join!(writing, collect(&mut output));
        let values = values.unwrap();
        if matches!(mode, Mode::Count) {
            assert_eq!(values, ["37"]);
        } else {
            assert_eq!(values, (0..37).map(|i| i.to_string()).collect::<Vec<_>>());
        }
    }
    let provider = Fixture::new(Mode::Server(23));
    let client = &provider;
    let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
    input.close();
    assert_eq!(
        collect(&mut output).await.unwrap(),
        (0..23).map(|i| i.to_string()).collect::<Vec<_>>()
    );
}
#[tokio::test]
async fn accepted_input_drains_on_half_close_and_early_close_keeps_output_open() {
    let provider = Fixture::new(Mode::GateEcho);
    let client = &provider;
    let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
    input.send(json("9007199254740993")).await.unwrap();
    input.close();
    assert_eq!(input.send(json("2")).await, Err(WriteError::Closed));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    provider.gate.cancel();
    assert_eq!(collect(&mut output).await.unwrap(), ["9007199254740993"]);
    let provider = Fixture::new(Mode::EarlyClose);
    let client = &provider;
    let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
    assert!(matches!(
        output.next().await,
        Some(OutputEvent::InputClosed)
    ));
    input.closed().await;
    assert!(input.is_closed());
    assert!(output.control().outcome().is_none());
    assert_eq!(input.send(json("1")).await, Err(WriteError::Closed));
    provider.gate.cancel();
    assert_eq!(collect(&mut output).await.unwrap(), ["7"]);
}
#[tokio::test]
async fn pending_write_drop_and_pending_read_drop_do_not_consume_or_duplicate() {
    let provider = Fixture::new(Mode::GateEcho);
    let client = &provider;
    let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
    input.send(json("1")).await.unwrap();
    {
        let mut write = pin!(input.send(json("2")));
        assert!(poll(write.as_mut()).is_pending());
    }
    {
        let mut read = pin!(output.next());
        assert!(poll(read.as_mut()).is_pending());
    }
    input.close();
    provider.gate.cancel();
    assert_eq!(collect(&mut output).await.unwrap(), ["1"]);
}
#[tokio::test]
async fn cancellation_full_queues_preserves_committed_output_order_and_releases_job() {
    let provider = Fixture::new(Mode::Server(23));
    let client = &provider;
    let call = client.invoke(request(), cancel()).unwrap();
    let control = call.control();
    let (mut input, mut output) = call.split();
    input.close();
    // The server declines input before committing its first output.
    assert!(matches!(
        output.next().await,
        Some(OutputEvent::InputClosed)
    ));
    assert!(matches!(output.next().await, Some(OutputEvent::Output(v)) if v.text()=="0"));
    control.cancel();
    assert_eq!(
        control.outcome().unwrap().unwrap_err().code(),
        "ERR_CANCELLED"
    );
    for i in 1..4 {
        assert!(
            matches!(output.next().await, Some(OutputEvent::Output(v)) if v.text()==i.to_string())
        );
    }
    assert_eq!(code(output.next().await), "ERR_CANCELLED");
    assert!(output.next().await.is_none());
    assert_eq!(provider.live.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn cancellation_at_the_notice_drains_the_full_queue_before_the_error() {
    let provider = Fixture::new(Mode::Server(23));
    let call = provider.invoke(request(), cancel()).unwrap();
    let control = call.control();
    let (mut input, mut output) = call.split();
    input.close();
    assert!(matches!(
        output.next().await,
        Some(OutputEvent::InputClosed)
    ));
    assert!(control.outcome().is_none());
    control.cancel();
    for i in 0..4 {
        assert!(
            matches!(output.next().await, Some(OutputEvent::Output(v)) if v.text()==i.to_string())
        );
    }
    assert_eq!(code(output.next().await), "ERR_CANCELLED");
    assert!(output.next().await.is_none());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.live.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn pre_cancel_external_control_and_output_abandonment_do_not_cancel_siblings() {
    let provider = Fixture::new(Mode::Park);
    let client = &provider;
    let cancelled = cancel();
    cancelled.cancel();
    let (mut input, mut output) = client.invoke(request(), cancelled).unwrap().split();
    input.close();
    assert_eq!(code(output.next().await), "ERR_CANCELLED");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let parent = cancel();
    let first = client.invoke(request(), parent.clone()).unwrap();
    let sibling = client.invoke(request(), parent.clone()).unwrap();
    let sibling_control = sibling.control();
    let (mut first_input, mut first_output) = first.split();
    first_input.close();
    assert!(poll(pin!(first_output.next())).is_pending());
    drop(first_output);
    assert!(!parent.is_cancelled());
    assert!(sibling_control.outcome().is_none());
    let (mut sibling_input, mut sibling_output) = sibling.split();
    sibling_input.close();
    assert!(poll(pin!(sibling_output.next())).is_pending());
    parent.cancel();
    assert_eq!(code(sibling_output.next().await), "ERR_CANCELLED");
}
#[tokio::test]
async fn challenge_boundary_is_checked_without_inventing_retry_or_effect_guarantees() {
    for mode in [Mode::Challenge, Mode::OutputChallenge, Mode::AuthFailure] {
        let provider = Fixture::new(mode);
        let client = &provider;
        let call = client.invoke(request(), cancel()).unwrap();
        let control = call.control();
        let (mut input, mut output) = call.split();
        input.close();
        if matches!(mode, Mode::OutputChallenge) {
            assert!(matches!(output.next().await, Some(OutputEvent::Output(_))));
        }
        let Some(OutputEvent::Error(error)) = output.next().await else {
            panic!("error")
        };
        match mode {
            Mode::Challenge => {
                assert_eq!(
                    error
                        .context_required()
                        .unwrap()
                        .message()
                        .as_str()
                        .as_deref(),
                    Some("Supply a token")
                );
                assert_eq!(provider.effects.load(Ordering::SeqCst), 0);
            }
            Mode::OutputChallenge => {
                assert_eq!(error.code(), "ERR_EXECUTION_FAILED");
                assert!(error.context_required().is_none());
                let finding = control.boundary_failure().unwrap();
                assert_eq!(finding.kind(), BoundaryFailureKind::ChallengeAfterOutput);
                assert_eq!(finding.path(), "/error");
            }
            Mode::AuthFailure => {
                assert_eq!(error.code(), "custom.auth");
                assert!(error.context_required().is_none());
                assert_eq!(provider.effects.load(Ordering::SeqCst), 1);
            }
            _ => unreachable!(),
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }
}
#[tokio::test]
async fn native_borrowed_nonclone_provider_is_send_and_retained_output_survives() {
    fn send<T: Send>(_: &T) {}
    let retained;
    {
        let name = String::from("borrowed");
        let mut provider = Fixture::new(Mode::Null);
        provider.name = &name;
        let client = Arc::new(provider);
        let call = client.invoke(request(), cancel()).unwrap();
        send(&call);
        let (mut input, mut output) = call.split();
        input.close();
        let Some(OutputEvent::Output(value)) = output.next().await else {
            panic!("value")
        };
        retained = value;
        assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    }
    assert_eq!(retained.text(), "null");
}
#[tokio::test]
async fn default_delivery_has_no_additional_value_byte_cap() {
    let provider = Fixture::new(Mode::Echo);
    let client = &provider;
    let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
    let value = JsonValue::string(&"x".repeat(1024 * 1024)).unwrap();
    input.send(value.clone()).await.unwrap();
    input.close();
    let Some(OutputEvent::Output(delivered)) = output.next().await else {
        panic!("the default policy must deliver the parsed value")
    };
    assert_eq!(delivered.bytes(), value.bytes());
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
}

#[tokio::test]
async fn an_explicit_zero_value_allowance_refuses_all_values() {
    let provider = Fixture::new(Mode::Echo);
    let client = &provider;
    let mut client_limits = InvocationLimits::default();
    client_limits.max_value_bytes = Some(0);
    let (mut input, _output) = client
        .invoke_with_limits(request(), cancel(), client_limits)
        .unwrap()
        .split();
    assert_eq!(input.send(json("0")).await, Err(WriteError::ValueTooLarge));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn delivery_limits_are_local_on_input_and_terminal_on_bad_provider_output() {
    let provider = Fixture::new(Mode::Echo);
    let client = &provider;
    let mut client_limits = InvocationLimits::default();
    client_limits.max_value_bytes = Some(1);
    let (mut input, mut output) = client
        .invoke_with_limits(request(), cancel(), client_limits)
        .unwrap()
        .split();
    assert_eq!(
        input.send(json("123")).await,
        Err(WriteError::ValueTooLarge)
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    input.send(json("7")).await.unwrap();
    input.close();
    assert_eq!(collect(&mut output).await.unwrap(), ["7"]);
    let provider = Fixture::new(Mode::Null);
    let client = &provider;
    let mut client_limits = InvocationLimits::default();
    client_limits.max_value_bytes = Some(1);
    let call = client
        .invoke_with_limits(request(), cancel(), client_limits)
        .unwrap();
    let control = call.control();
    let (mut input, mut output) = call.split();
    input.close();
    assert_eq!(code(output.next().await), "ERR_EXECUTION_FAILED");
    let finding = control.boundary_failure().unwrap();
    assert_eq!(finding.kind(), BoundaryFailureKind::OutputResourceLimit);
    assert_eq!(finding.path(), "/output");
    assert!(
        provider
            .invoke_with_limits(request(), cancel(), {
                let mut limits = InvocationLimits::default();
                limits.input_capacity = 0;
                limits
            })
            .is_err()
    );
}
#[test]
fn no_busy_self_wake_when_provider_is_pending() {
    let provider = Fixture::new(Mode::Park);
    let client = &provider;
    let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
    input.close();
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    let mut read = pin!(output.next());
    for _ in 0..128 {
        assert!(
            read.as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
    }
    assert_eq!(counter.0.load(Ordering::SeqCst), 0);
}
#[test]
fn dropped_pending_read_does_not_keep_its_waker_alive() {
    let provider = Fixture::new(Mode::Echo);
    let client = &provider;
    let (_input, mut output) = client.invoke(request(), cancel()).unwrap().split();
    let owner = Arc::new(Counter::default());
    let weak = Arc::downgrade(&owner);
    let waker = Waker::from(owner);
    {
        let mut read = pin!(output.next());
        assert!(
            read.as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
    }
    drop(waker);
    assert!(weak.upgrade().is_none());
}
#[test]
fn independently_committed_output_wakes_a_waiting_reader() {
    let writer = RefCell::new(None);
    let invocation = Invocation::new(InvocationLimits::default(), cancel(), |io, _| {
        let (unused, output) = io.split();
        writer.replace(Some(output));
        async move {
            let _hold = unused;
            pending().await
        }
    })
    .unwrap();
    let (_input, mut output) = invocation.split();
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    let mut cx = Context::from_waker(&waker);
    let mut reader = pin!(output.next());
    assert!(reader.as_mut().poll(&mut cx).is_pending());

    let woken = counter.0.load(Ordering::SeqCst);
    let mut writer = writer.borrow_mut().take().unwrap();
    assert!(matches!(
        poll(pin!(writer.send(json("42")))),
        Poll::Ready(Ok(()))
    ));
    assert!(counter.0.load(Ordering::SeqCst) > woken);
    let Poll::Ready(Some(OutputEvent::Output(value))) = reader.as_mut().poll(&mut cx) else {
        panic!("a successful emission must be available to the reader");
    };
    assert_eq!(&*value.bytes(), b"42");
}
#[test]
fn waking_the_provider_future_resumes_the_waiting_invocation() {
    for by_ref in [false, true] {
        let waiting = RefCell::new(None::<Waker>);
        let finished = Cell::new(false);
        let invocation = Invocation::new(InvocationLimits::default(), cancel(), |io, _| {
            let (finished, waiting) = (&finished, &waiting);
            poll_fn(move |cx| {
                let _hold = &io;
                if finished.get() {
                    Poll::Ready(Ok(()))
                } else {
                    waiting.replace(Some(cx.waker().clone()));
                    Poll::Pending
                }
            })
        })
        .unwrap();
        let (_input, mut output) = invocation.split();
        let counter = Arc::new(Counter::default());
        let waker = Waker::from(counter.clone());
        let mut cx = Context::from_waker(&waker);
        let mut reader = pin!(output.next());
        assert!(reader.as_mut().poll(&mut cx).is_pending());

        let woken = counter.0.load(Ordering::SeqCst);
        finished.set(true);
        let provider_waker = waiting.borrow_mut().take().unwrap();
        if by_ref {
            provider_waker.wake_by_ref();
        } else {
            provider_waker.wake();
        }
        assert!(counter.0.load(Ordering::SeqCst) > woken);
        assert!(matches!(
            reader.as_mut().poll(&mut cx),
            Poll::Ready(Some(OutputEvent::Complete))
        ));
    }
}
#[tokio::test]
async fn supplied_unusable_context_can_receive_a_safe_renewed_challenge() {
    let provider = Fixture::new(Mode::Challenge);
    let client = &provider;
    let request = request()
        .with_context(InvocationContext::try_from(json(r#"{"token":"expired"}"#)).unwrap());
    let (mut input, mut output) = client.invoke(request, cancel()).unwrap().split();
    input.close();
    assert_eq!(code(output.next().await), "CONTEXT_REQUIRED");
    assert_eq!(provider.effects.load(Ordering::SeqCst), 0);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(output.next().await.is_none());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn per_handle_cancel_before_first_poll_does_no_provider_work() {
    let provider = Fixture::new(Mode::Empty);
    let client = &provider;
    let call = client.invoke(request(), cancel()).unwrap();
    call.control().cancel();
    let (mut input, mut output) = call.split();
    input.close();
    assert_eq!(code(output.next().await), "ERR_CANCELLED");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}
struct Prediction {
    answer: Result<Option<ContextChallenge>, InvocationError>,
    terminal: Result<(), InvocationError>,
    calls: AtomicUsize,
}
impl BindingInvoker for Prediction {
    type Invoke<'a> = std::future::Ready<Result<(), InvocationError>>;
    type Preflight<'a> = std::future::Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        _: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::future::ready(self.terminal.clone())
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        std::future::ready(self.answer.clone())
    }
}
#[tokio::test]
async fn advisory_preflight_can_challenge_or_fail_without_becoming_an_invocation_gate() {
    for answer in [
        Ok(None),
        Ok(Some(challenge())),
        Err(InvocationError::refused()),
        Err(InvocationError::execution_failed()),
    ] {
        let provider = Prediction {
            answer: answer.clone(),
            terminal: Ok(()),
            calls: AtomicUsize::new(0),
        };
        let client = &provider;
        let result = client.preflight(request(), cancel()).unwrap().await;
        match (&answer, result) {
            (Ok(None), Ok(None)) => (),
            (Ok(Some(want)), Ok(Some(got))) => {
                assert_eq!(got.value().value().text(), want.value().value().text());
            }
            (Err(want), Err(got)) => assert_eq!(want.code(), got.code()),
            other => panic!("{other:?}"),
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
        input.close();
        assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    }
}
#[tokio::test]
async fn no_preflight_prediction_does_not_suppress_a_live_context_challenge() {
    let challenge = challenge();
    let provider = Prediction {
        answer: Ok(None),
        terminal: Err(InvocationError::challenge(challenge.clone())),
        calls: AtomicUsize::new(0),
    };
    let client = &provider;
    assert!(matches!(
        client.preflight(request(), cancel()).unwrap().await,
        Ok(None)
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let (mut input, mut output) = client.invoke(request(), cancel()).unwrap().split();
    input.close();
    let Some(OutputEvent::Error(error)) = output.next().await else {
        panic!("live context challenge must remain an unsuccessful terminal");
    };
    assert_eq!(
        error.context_required().unwrap().value().value().text(),
        challenge.value().value().text()
    );
    assert!(output.next().await.is_none());
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "no automatic retry"
    );
}
#[tokio::test]
async fn error_data_keeps_its_depth_budget_without_an_extra_byte() {
    let limits = openbindings::JsonLimits::default();
    let n = limits.max_depth;
    let data = format!("{}0{}", "[".repeat(n), "]".repeat(n));
    let error = InvocationError::new("X", Some(json(&data))).unwrap();
    // Explicit serialization limits still apply to the entire supplied document.
    assert!(error.to_json_with_limits(limits).is_err());
    let provider = Prediction {
        answer: Err(error.clone()),
        terminal: Err(error),
        calls: AtomicUsize::new(0),
    };
    let size = format!(r#"{{"code":"X","data":{data}}}"#).len();
    for budget in [size, size - 1] {
        let mut handoff = InvocationLimits::default();
        handoff.max_error_bytes = budget;
        let advice = provider
            .preflight_with_limits(request(), cancel(), handoff)
            .unwrap()
            .await
            .unwrap_err();
        let call = provider
            .invoke_with_limits(request(), cancel(), handoff)
            .unwrap();
        let (mut input, mut output) = call.split();
        input.close();
        let Some(OutputEvent::Error(terminal)) = output.next().await else {
            panic!("expected one terminal error")
        };
        for actual in [advice, terminal] {
            if budget == size {
                assert_eq!(actual.code(), "X");
                assert_eq!(actual.data().unwrap().text(), data);
            } else {
                assert_eq!(actual.code(), "ERR_EXECUTION_FAILED");
                assert!(actual.data().is_none());
            }
        }
        assert!(output.next().await.is_none());
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn error_data_keeps_its_explicit_node_budget_without_an_extra_byte() {
    let limits = openbindings::JsonLimits::default();
    let n = limits.max_nodes;
    let data = format!("[{}0]", "0,".repeat(n - 1));
    let mut raised = limits;
    raised.max_nodes = n + 1;
    assert!(JsonValue::parse(&data).is_err());
    let parsed = JsonValue::parse_with_limits(&data, raised).unwrap();
    let error = InvocationError::new("X", Some(parsed)).unwrap();
    assert!(error.to_json_with_limits(raised).is_err());
    raised.max_nodes += 4;
    assert!(error.to_json_with_limits(raised).is_ok());
    // Explicit serialization limits still apply to the entire supplied document.
    assert!(error.to_json_with_limits(limits).is_err());
    let provider = Prediction {
        answer: Err(error.clone()),
        terminal: Err(error),
        calls: AtomicUsize::new(0),
    };
    let size = format!(r#"{{"code":"X","data":{data}}}"#).len();
    for budget in [size, size - 1] {
        let mut handoff = InvocationLimits::default();
        handoff.max_error_bytes = budget;
        let advice = provider
            .preflight_with_limits(request(), cancel(), handoff)
            .unwrap()
            .await
            .unwrap_err();
        let call = provider
            .invoke_with_limits(request(), cancel(), handoff)
            .unwrap();
        let (mut input, mut output) = call.split();
        input.close();
        let Some(OutputEvent::Error(terminal)) = output.next().await else {
            panic!("expected one terminal error")
        };
        for actual in [advice, terminal] {
            if budget == size {
                assert_eq!(actual.code(), "X");
                assert_eq!(actual.data().unwrap().text(), data);
            } else {
                assert_eq!(actual.code(), "ERR_EXECUTION_FAILED");
                assert!(actual.data().is_none());
            }
        }
        assert!(output.next().await.is_none());
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_admitted_challenge_obeys_the_handoff_byte_limit() {
    let mut raised = openbindings::JsonLimits::default();
    let data = format!(
        r#"{{"message":"prompt","schema":{{"enum":[{}0]}}}}"#,
        "0,".repeat(raised.max_nodes)
    );
    assert!(JsonValue::parse(&data).is_err());
    raised.max_nodes += 16;
    let parsed = JsonValue::parse_with_limits(&data, raised).unwrap();
    let challenge = ContextChallenge::try_from(parsed).unwrap();
    let provider = Prediction {
        answer: Ok(Some(challenge)),
        terminal: Ok(()),
        calls: AtomicUsize::new(0),
    };
    for budget in [data.len(), data.len() - 1] {
        let mut limits = InvocationLimits::default();
        limits.max_error_bytes = budget;
        let result = provider
            .preflight_with_limits(request(), cancel(), limits)
            .unwrap()
            .await;
        if budget == data.len() {
            assert_eq!(result.unwrap().unwrap().value().value().text(), data);
        } else {
            assert_eq!(result.unwrap_err().code(), "ERR_EXECUTION_FAILED");
        }
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

// Exercise the same value as an admitted local payload and as a new wire
// document. A receiver chooses its own bounds for the latter.
async fn check_explicit_depth(advisory_challenge: bool) {
    let mut limits = openbindings::JsonLimits::default();
    let depth = limits.max_depth + 1;
    let levels = if advisory_challenge { depth - 2 } else { depth };
    let array = format!("{}0{}", "[".repeat(levels), "]".repeat(levels));
    let (code, data) = if advisory_challenge {
        (
            "CONTEXT_REQUIRED",
            format!(r#"{{"message":"request","schema":{{"default":{array}}}}}"#),
        )
    } else {
        ("app", array)
    };
    assert_eq!(JsonValue::parse(&data).unwrap_err().code(), "depth-limit");
    limits.max_depth = depth;
    let payload = JsonValue::parse_with_limits(&data, limits).unwrap();
    let terminal = InvocationError::new(code, Some(payload)).unwrap();
    let envelope = format!(r#"{{"code":"{code}","data":{data}}}"#);
    assert!(envelope.len() < InvocationLimits::default().max_error_bytes);

    // Admission of the payload neither changes public defaults nor pays for
    // the enclosing object when encoding the whole error.
    assert_eq!(
        terminal.to_json().unwrap_err().kind(),
        BoundaryFailureKind::EncodingLimit
    );
    assert!(serde_json::to_vec(&terminal).is_err());
    assert_eq!(
        terminal.to_json_with_limits(limits).unwrap_err().kind(),
        BoundaryFailureKind::EncodingLimit
    );
    limits.max_depth += 1;
    limits.max_bytes = envelope.len();
    let encoded = terminal.to_json_with_limits(limits).unwrap();
    assert!(encoded.text() == envelope);
    assert_eq!(
        JsonValue::parse(&envelope).unwrap_err().code(),
        "depth-limit"
    );
    let received = JsonValue::parse_with_limits(&envelope, limits).unwrap();
    let restored = InvocationError::from_json(&received).unwrap();
    assert_eq!(restored.code(), code);
    assert!(restored.data().unwrap().text() == data);
    limits.max_bytes -= 1;
    assert_eq!(
        terminal.to_json_with_limits(limits).unwrap_err().kind(),
        BoundaryFailureKind::EncodingLimit
    );
    assert!(JsonValue::parse_with_limits(&envelope, limits).is_err());

    let advice_bytes = if advisory_challenge {
        data.len()
    } else {
        envelope.len()
    };
    let provider = Prediction {
        answer: if advisory_challenge {
            Ok(Some(terminal.context_required().unwrap()))
        } else {
            Err(terminal.clone())
        },
        terminal: Err(terminal),
        calls: AtomicUsize::new(0),
    };
    let mut budgets = vec![
        InvocationLimits::default().max_error_bytes,
        envelope.len(),
        envelope.len() - 1,
    ];
    if advisory_challenge {
        budgets.extend([advice_bytes, advice_bytes - 1]);
    }
    for (index, budget) in budgets.into_iter().enumerate() {
        let mut handoff = InvocationLimits::default();
        handoff.max_error_bytes = budget;
        let advice = provider
            .preflight_with_limits(request(), cancel(), handoff)
            .unwrap()
            .await;
        assert_eq!(provider.calls.load(Ordering::SeqCst), index);
        if budget < advice_bytes {
            let failure = advice.unwrap_err();
            assert_eq!(failure.code(), "ERR_EXECUTION_FAILED");
            assert!(failure.data().is_none());
        } else if advisory_challenge {
            assert!(advice.unwrap().unwrap().value().value().text() == data);
        } else {
            let application = advice.unwrap_err();
            assert_eq!(application.code(), code);
            assert!(application.data().unwrap().text() == data);
        }
        let call = provider
            .invoke_with_limits(request(), cancel(), handoff)
            .unwrap();
        let control = call.control();
        let (mut input, mut output) = call.split();
        input.close();
        let Some(OutputEvent::Error(actual)) = output.next().await else {
            panic!("expected a terminal error")
        };
        assert!(output.next().await.is_none());
        assert_eq!(provider.calls.load(Ordering::SeqCst), index + 1);
        if budget < envelope.len() {
            assert_eq!(actual.code(), "ERR_EXECUTION_FAILED");
            assert!(actual.data().is_none());
            let finding = control.boundary_failure().unwrap();
            assert_eq!(finding.kind(), BoundaryFailureKind::TerminalResourceLimit);
            assert_eq!(finding.path(), "/error");
        } else {
            assert_eq!(actual.code(), code);
            assert!(actual.data().unwrap().text() == data);
            assert_eq!(actual.context_required().is_some(), advisory_challenge);
            assert!(control.boundary_failure().is_none());
        }
    }
}

#[tokio::test]
async fn an_explicitly_deeper_application_error_keeps_local_and_receiver_limits_separate() {
    check_explicit_depth(false).await;
}

#[tokio::test]
async fn an_explicitly_deeper_challenge_counts_its_terminal_envelope_separately() {
    check_explicit_depth(true).await;
}

#[tokio::test]
async fn oversized_terminal_and_preflight_answers_fall_back_without_data_or_retry_claim() {
    let huge = JsonValue::string(&"x".repeat(600)).unwrap();
    let error = InvocationError::new("example.application", Some(huge.clone())).unwrap();
    let big_challenge = ContextChallenge::try_from(json(&format!(
        r#"{{"message":{},"schema":{{}}}}"#,
        huge.text()
    )))
    .unwrap();
    for answer in [Err(error.clone()), Ok(Some(big_challenge))] {
        let provider = Prediction {
            answer,
            terminal: Err(error.clone()),
            calls: AtomicUsize::new(0),
        };
        let client = &provider;
        let mut client_limits = InvocationLimits::default();
        client_limits.max_error_bytes = 256;
        let failure = client
            .preflight_with_limits(request(), cancel(), client_limits)
            .unwrap()
            .await
            .unwrap_err();
        assert_eq!(failure.code(), "ERR_EXECUTION_FAILED");
        assert!(failure.data().is_none());
        let call = client
            .invoke_with_limits(request(), cancel(), client_limits)
            .unwrap();
        let control = call.control();
        let (mut input, mut output) = call.split();
        input.close();
        let Some(OutputEvent::Error(failure)) = output.next().await else {
            panic!("error")
        };
        assert_eq!(failure.code(), "ERR_EXECUTION_FAILED");
        assert!(failure.data().is_none());
        assert_eq!(
            control.boundary_failure().unwrap().kind(),
            BoundaryFailureKind::TerminalResourceLimit
        );
    }
}

#[tokio::test]
async fn cancelled_full_input_wakes_pending_submission_before_output_is_repolled() {
    let provider = Fixture::new(Mode::GateEcho);
    let client = &provider;
    let call = client.invoke(request(), cancel()).unwrap();
    let control = call.control();
    let (mut input, mut output) = call.split();
    input.send(json("1")).await.unwrap();
    assert!(poll(pin!(output.next())).is_pending());
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    {
        let mut send = pin!(input.send(json("2")));
        assert!(
            send.as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        control.cancel();
        assert!(counter.0.load(Ordering::SeqCst) > 0);
        assert!(matches!(
            poll(send.as_mut()),
            Poll::Ready(Err(WriteError::Closed))
        ));
    }
    assert_eq!(provider.effects.load(Ordering::SeqCst), 0);
    assert_eq!(code(output.next().await), "ERR_CANCELLED");
    assert_eq!(provider.live.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn dropped_and_cancelled_attempts_preserve_live_siblings_and_other_parents() {
    let external = cancel();
    let unrelated = cancel();
    let provider = Fixture::new(Mode::GateEcho);
    let client = &provider;
    let (mut ai, mut a) = client.invoke(request(), external.clone()).unwrap().split();
    let (mut bi, mut b) = client.invoke(request(), external.clone()).unwrap().split();
    let (mut ci, mut c) = client.invoke(request(), unrelated.clone()).unwrap().split();
    ai.close();
    bi.close();
    ci.close();
    for output in [&mut a, &mut b, &mut c] {
        assert!(poll(pin!(output.next())).is_pending());
    }
    drop(a);
    assert!(!external.is_cancelled() && !unrelated.is_cancelled());
    provider.gate.cancel();
    assert!(matches!(b.next().await, Some(OutputEvent::Complete)));
    assert!(matches!(c.next().await, Some(OutputEvent::Complete)));
    assert_eq!(provider.live.load(Ordering::SeqCst), 0);
    let provider = Fixture::new(Mode::Park);
    let client = &provider;
    let (mut ai, mut a) = client.invoke(request(), external.clone()).unwrap().split();
    ai.close();
    let (mut bi, mut b) = client.invoke(request(), external.clone()).unwrap().split();
    bi.close();
    let (mut ci, mut c) = client.invoke(request(), unrelated.clone()).unwrap().split();
    ci.close();
    for output in [&mut a, &mut b, &mut c] {
        assert!(poll(pin!(output.next())).is_pending());
    }
    a.control().cancel();
    assert_eq!(code(a.next().await), "ERR_CANCELLED");
    assert!(!external.is_cancelled() && !unrelated.is_cancelled());
    assert!(poll(pin!(b.next())).is_pending());
    external.cancel();
    assert_eq!(code(b.next().await), "ERR_CANCELLED");
    assert!(poll(pin!(c.next())).is_pending());
    assert!(!unrelated.is_cancelled());
    drop(c);
    assert_eq!(provider.live.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_external_stop_wakes_a_blocked_binding_sender_without_starting_work() {
    let provider = Fixture::new(Mode::Park);
    let parent = cancel();
    let abandoned = provider.invoke(request(), parent.clone()).unwrap();
    let sibling = provider.invoke(request(), parent.clone()).unwrap();
    drop(abandoned);
    let control = sibling.control();
    assert!(control.outcome().is_none());
    assert!(!parent.is_cancelled());
    let (mut input, mut output) = sibling.split();
    input.send(json("1")).await.unwrap();
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    {
        let mut blocked = pin!(input.send(json("2")));
        assert!(
            blocked
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        let before = counter.0.load(Ordering::SeqCst);
        parent.cancel();
        assert!(counter.0.load(Ordering::SeqCst) > before);
        assert_eq!(poll(blocked.as_mut()), Poll::Ready(Err(WriteError::Closed)));
    }
    assert_eq!(control.undelivered_inputs(), Some(1));
    assert_eq!(code(output.next().await), "ERR_CANCELLED");
    assert!(output.next().await.is_none());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_smaller_value_cannot_reopen_closed_input() {
    for caller_closes in [true, false] {
        let provider = Fixture::new(if caller_closes {
            Mode::Echo
        } else {
            Mode::EarlyClose
        });
        let client = &provider;
        let mut limits = InvocationLimits::default();
        limits.max_value_bytes = Some(1);
        let (mut input, mut output) = client
            .invoke_with_limits(request(), cancel(), limits)
            .unwrap()
            .split();
        assert_eq!(input.send(json("10")).await, Err(WriteError::ValueTooLarge));
        assert!(!input.is_closed());
        if caller_closes {
            input.send(json("7")).await.unwrap();
            input.close();
        } else {
            assert!(matches!(
                output.next().await,
                Some(OutputEvent::InputClosed)
            ));
        }
        assert!(input.is_closed());
        assert_eq!(input.send(json("10")).await, Err(WriteError::Closed));
        assert_eq!(input.send(json("0")).await, Err(WriteError::Closed));
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            usize::from(!caller_closes)
        );
        provider.gate.cancel();
        assert_eq!(collect(&mut output).await.unwrap(), ["7"]);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            provider.effects.load(Ordering::SeqCst),
            usize::from(caller_closes)
        );
    }
}
