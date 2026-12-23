//! Only `close` finishes input. A handle that drops while input is still open
//! cancels the call, and no provider may read that as the end of input.
use openbindings::{Document, JsonValue};
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
    DefaultOperationInvoker, Invocation, InvocationError, InvocationInput, InvocationLimits,
    InvocationOutput, OperationRequest, OutputEvent, ProviderIo,
};
use std::{
    cell::Cell,
    error::Error,
    future::{Future, Ready, pending, ready},
    io,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll, Wake, Waker},
};

type Outcome = Result<(), InvocationError>;

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn poll<F: Future>(future: F) -> Poll<F::Output> {
    pin!(future).poll(&mut Context::from_waker(Waker::noop()))
}
/// Every remaining event, as its value, its error code or its name.
async fn read<F: Future<Output = Outcome>>(output: &mut InvocationOutput<F>) -> Vec<String> {
    let mut events = Vec::new();
    while let Some(event) = output.next().await {
        events.push(match event {
            OutputEvent::Output(value) => value.text().into_owned(),
            OutputEvent::InputClosed => "input closed".into(),
            OutputEvent::Complete => "complete".into(),
            OutputEvent::Error(error) => error.code().into(),
            other => panic!("unexpected {other:?}"),
        });
    }
    events
}

/// What one call looked like to a provider that acts once its input is finished.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Record>>);
#[derive(Default)]
struct Record {
    token: Option<CancellationToken>,
    received: Vec<String>,
    /// The provider read the end of input and acted on what it had received.
    acted: bool,
    /// Whether the token had fired when the provider's work was released.
    cancelled_at_release: Option<bool>,
}
impl Seen {
    fn record(&self) -> MutexGuard<'_, Record> {
        self.0.lock().unwrap()
    }
}
struct Release(Seen);
impl Drop for Release {
    fn drop(&mut self) {
        let mut record = self.0.record();
        let cancelled = record.token.as_ref().unwrap().is_cancelled();
        record.cancelled_at_release = Some(cancelled);
    }
}
async fn collect_then_act(seen: Seen, mut io: ProviderIo, token: CancellationToken) -> Outcome {
    seen.record().token = Some(token);
    let _release = Release(seen.clone());
    while let Some(value) = io.next().await {
        seen.record().received.push(value.text().into_owned());
    }
    seen.record().acted = true;
    io.send(json("true")).await
}
const ACTED: [&str; 2] = ["true", "complete"];
const CANCELLED: [&str; 1] = ["ERR_CANCELLED"];

fn collector(
    seen: &Seen,
    input_capacity: usize,
) -> (
    InvocationInput,
    InvocationOutput<impl Future<Output = Outcome> + use<>>,
) {
    let seen = seen.clone();
    let mut limits = InvocationLimits::default();
    limits.input_capacity = input_capacity;
    Invocation::new(limits, CancellationToken::new(), |io, token| {
        collect_then_act(seen, io, token)
    })
    .unwrap()
    .split()
}

/// A sending task as an application writes it. Each `?` can return early.
async fn send_all(
    mut input: InvocationInput,
    source: Vec<io::Result<&'static str>>,
) -> Result<(), Box<dyn Error>> {
    for item in source {
        input.send(JsonValue::parse(item?)?).await?;
        tokio::task::yield_now().await; // Let the provider take the value.
    }
    input.close();
    Ok(())
}

#[tokio::test]
async fn an_early_return_with_one_value_sent_cancels_the_call() {
    for started in [false, true] {
        let seen = Seen::default();
        let (input, mut output) = collector(&seen, 1);
        let control = output.control();
        let broken = vec![Ok("1"), Err(io::ErrorKind::UnexpectedEof.into())];
        let sending = send_all(input, broken);
        let (sent, events) = if started {
            tokio::join!(sending, read(&mut output))
        } else {
            (sending.await, read(&mut output).await)
        };
        assert!(sent.unwrap_err().is::<io::Error>());
        assert_eq!(events, CANCELLED);
        assert_eq!(
            control.undelivered_inputs(),
            Some(usize::from(!started)),
            "a value that was not delivered is released and counted"
        );
        let record = seen.record();
        assert!(!record.acted, "broken-off input must not look finished");
        assert_eq!(record.token.is_some(), started);
        assert_eq!(record.received.len(), usize::from(started));
        assert_eq!(record.cancelled_at_release, started.then_some(true));
    }
    // The same task and provider when the source does not break.
    let seen = Seen::default();
    let (input, mut output) = collector(&seen, 1);
    let (sent, events) = tokio::join!(send_all(input, vec![Ok("1")]), read(&mut output));
    sent.unwrap();
    assert_eq!(events, ACTED);
    assert!(seen.record().acted);
}

#[tokio::test]
async fn a_drop_with_no_value_sent_is_not_an_empty_input() {
    for started in [false, true] {
        for close in [false, true] {
            let seen = Seen::default();
            let (mut input, mut output) = collector(&seen, 1);
            if started {
                assert!(poll(output.next()).is_pending());
            }
            if close {
                input.close();
            }
            drop(input);
            assert_eq!(
                read(&mut output).await,
                if close { &ACTED[..] } else { &CANCELLED[..] }
            );
            assert_eq!(seen.record().acted, close);
            assert_eq!(seen.record().token.is_some(), started || close);
        }
    }
}

#[tokio::test]
async fn a_drop_releases_the_accepted_values_that_the_provider_has_not_received() {
    let seen = Seen::default();
    let (mut input, mut output) = collector(&seen, 3);
    let control = output.control();
    input.send(json("1")).await.unwrap();
    assert!(poll(output.next()).is_pending());
    input.send(json("2")).await.unwrap();
    input.send(json("3")).await.unwrap();
    drop(input);
    assert_eq!(control.undelivered_inputs(), Some(2));
    assert_eq!(read(&mut output).await, CANCELLED);
    assert_eq!(seen.record().received, ["1"]);
    assert!(!seen.record().acted);
}

#[derive(Default)]
struct Count(AtomicUsize);
impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
#[test]
fn a_provider_waiting_for_input_never_reads_an_end_and_its_token_fires() {
    // The provider hands its I/O to other work, as a transport task does.
    let handed = Cell::new(None);
    let call = Invocation::new(
        InvocationLimits::default(),
        CancellationToken::new(),
        |io, token| {
            handed.set(Some((io.split(), token)));
            pending::<Outcome>()
        },
    )
    .unwrap();
    let (input, mut output) = call.split();
    assert!(poll(output.next()).is_pending());
    let ((mut reader, mut writer), token) = handed.take().unwrap();
    let woken = Arc::new(Count::default());
    let waker = Waker::from(woken.clone());
    let mut fired = pin!(token.cancelled());
    assert!(
        fired
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending()
    );
    {
        let mut waiting = pin!(reader.next());
        assert!(poll(waiting.as_mut()).is_pending());
        drop(input);
        assert_eq!(woken.0.load(Ordering::SeqCst), 1);
        assert!(poll(fired.as_mut()).is_ready());
        assert!(poll(waiting.as_mut()).is_pending());
    }
    assert!(poll(reader.next()).is_pending());
    assert!(matches!(
        poll(writer.send(json("1"))),
        Poll::Ready(Err(error)) if error.code() == "ERR_CANCELLED"
    ));
    assert!(matches!(
        poll(output.next()),
        Poll::Ready(Some(OutputEvent::Error(error))) if error.code() == "ERR_CANCELLED"
    ));
}

#[tokio::test]
async fn a_drop_after_close_changes_nothing() {
    for started in [false, true] {
        let seen = Seen::default();
        let (mut input, mut output) = collector(&seen, 1);
        let control = output.control();
        if started {
            assert!(poll(output.next()).is_pending());
        }
        input.send(json("1")).await.unwrap();
        input.close();
        drop(input);
        assert!(control.outcome().is_none());
        assert_eq!(read(&mut output).await, ACTED);
        assert_eq!(seen.record().received, ["1"]);
        assert_eq!(control.undelivered_inputs(), Some(0));
    }
}

#[tokio::test]
async fn a_drop_after_the_provider_stopped_taking_input_changes_nothing() {
    for provider_drops_its_handle in [false, true] {
        let gate = CancellationToken::new();
        let opened = gate.clone();
        let (mut input, mut output) = Invocation::new(
            InvocationLimits::default(),
            CancellationToken::new(),
            |io, token| async move {
                let (mut reader, mut writer) = io.split();
                let kept = if provider_drops_its_handle {
                    drop(reader);
                    None
                } else {
                    reader.close();
                    Some(reader)
                };
                opened.cancelled().await;
                assert!(!token.is_cancelled());
                drop(kept);
                writer.send(json("1")).await
            },
        )
        .unwrap()
        .split();
        let control = output.control();
        input.send(json("0")).await.unwrap();
        assert!(matches!(
            output.next().await,
            Some(OutputEvent::InputClosed)
        ));
        drop(input);
        assert!(control.outcome().is_none());
        assert!(poll(output.next()).is_pending());
        gate.cancel();
        assert_eq!(read(&mut output).await, ["1", "complete"]);
        assert_eq!(control.undelivered_inputs(), Some(1));
    }
}

#[tokio::test]
async fn a_drop_after_the_call_ended_keeps_its_outcome() {
    for (end, last) in [
        (Ok(()), "complete"),
        (
            Err(InvocationError::new("example.failed", None).unwrap()),
            "example.failed",
        ),
    ] {
        // The call ends in the poll that commits its output, before the caller
        // has read the final event.
        let (input, mut output) = Invocation::new(
            InvocationLimits::default(),
            CancellationToken::new(),
            |mut io, _| async move {
                io.send(json("1")).await?;
                end
            },
        )
        .unwrap()
        .split();
        let control = output.control();
        assert!(matches!(output.next().await, Some(OutputEvent::Output(_))));
        let settled = control.outcome().unwrap();
        drop(input);
        assert_eq!(read(&mut output).await, [last]);
        assert_eq!(
            control
                .outcome()
                .unwrap()
                .err()
                .map(|e| e.code().to_owned()),
            settled.err().map(|e| e.code().to_owned())
        );
    }
}

#[tokio::test]
async fn a_drop_on_another_thread_wakes_the_caller_waiting_for_output() {
    let (started, provider_started) = mpsc::channel();
    let seen = Seen::default();
    let provider = seen.clone();
    let (input, mut output) = Invocation::new(
        InvocationLimits::default(),
        CancellationToken::new(),
        |io, token| async move {
            started.send(()).unwrap();
            collect_then_act(provider, io, token).await
        },
    )
    .unwrap()
    .split();
    let thread = std::thread::spawn(move || {
        provider_started.recv().unwrap();
        drop(input);
    });
    assert_eq!(read(&mut output).await, CANCELLED);
    thread.join().unwrap();
    assert!(!seen.record().acted);
}

#[test]
fn a_drop_racing_the_provider_never_looks_like_the_end_of_input() {
    let (hand_over, inputs) = mpsc::channel::<InvocationInput>();
    let dropper = std::thread::spawn(move || inputs.into_iter().for_each(drop));
    for _ in 0..2_000 {
        let seen = Seen::default();
        let (input, mut output) = collector(&seen, 1);
        hand_over.send(input).unwrap();
        let event = loop {
            if let Poll::Ready(event) = poll(output.next()) {
                break event;
            }
            std::hint::spin_loop();
        };
        assert!(
            matches!(&event, Some(OutputEvent::Error(error)) if error.code() == "ERR_CANCELLED"),
            "{event:?}"
        );
        assert!(!seen.record().acted);
    }
    drop(hand_over);
    dropper.join().unwrap();
}

#[tokio::test]
async fn a_drop_during_a_panic_cancels_the_call() {
    let seen = Seen::default();
    let (mut input, mut output) = collector(&seen, 1);
    input.send(json("1")).await.unwrap();
    assert!(poll(output.next()).is_pending());
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _input = input;
        panic!("the source of the input panicked");
    }));
    assert!(panicked.is_err());
    assert_eq!(read(&mut output).await, CANCELLED);
    assert_eq!(seen.record().received, ["1"]);
    assert!(!seen.record().acted);
}

struct Collector(Seen);
impl CanActOnKind for Collector {
    fn can_act_on(&self, _: &str) -> bool {
        true
    }
}
impl BindingInvoker for Collector {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        io: ProviderIo,
        token: CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(collect_then_act(self.0.clone(), io, token))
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
async fn a_drop_cancels_a_call_through_the_operation_invoker() {
    let interface = Document::parse(
        r#"{
        "openbindings":"0.2.0","operations":{"store":{}},
        "sources":{"s":{"kind":"example.store"}},
        "bindings":{"b":{"operation":"store","source":"s"}}
    }"#,
    )
    .unwrap()
    .validate()
    .unwrap()
    .conformant()
    .unwrap();
    for started in [false, true] {
        let seen = Seen::default();
        let invoker = DefaultOperationInvoker::new(Collector(seen.clone()));
        let external = CancellationToken::new();
        let (mut input, mut output) = invoker
            .invoke(
                OperationRequest::operation(interface.clone(), "store"),
                external.clone(),
            )
            .unwrap()
            .split();
        input.send(json("1")).await.unwrap();
        if started {
            assert!(poll(output.next()).is_pending());
        }
        drop(input);
        let frame = output.next_frame().await.unwrap();
        assert_eq!(frame.binding.as_deref(), Some("b"));
        assert!(
            matches!(&frame.event, OutputEvent::Error(error) if error.code() == "ERR_CANCELLED"),
            "{frame:?}"
        );
        assert!(output.next_frame().await.is_none());
        assert_eq!(seen.record().token.is_some(), started);
        assert!(!seen.record().acted);
        assert!(!external.is_cancelled(), "only this call is cancelled");
    }
}
