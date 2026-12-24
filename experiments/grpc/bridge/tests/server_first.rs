//! Server-first bidirectional startup as a real SDK operation consumer sees it:
//! `DefaultOperationInvoker` over [`Bridge`], invoked by operation name, so selection
//! and delegation are the SDK's. Each case that has a direct counterpart runs the
//! adapter directly first and compares.
//!
//! One synthetic loopback peer on 127.0.0.1 scripts `Exchange` per RPC and records
//! connections, RPCs, notes received, the `authorization` value of each RPC, and how
//! each greeting exchange's input ended. What reached the peer is read only from
//! those records. A successful send is SDK queue acceptance only. Every wait is
//! bounded; `quiet` is the one deliberate wait, and its elapsing is the observation.
use std::{
    future::Future,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

use grpc_kind_trial::{
    Code, Event, Failure, Grant, GrpcBinding, Inputs, Interaction, LocalFailure, Outputs, Refusal,
};
use grpc_sdk_bridge_trial::{AdapterOutcome, Bridge, Host, Reach};
use h2::Reason;
use openbindings::{ConformantDocument, JsonValue, validate_document};
use openbindings_context::Context;
use openbindings_invocation::{
    CancellationToken, DefaultOperationInvoker, InvocationControl, InvocationError,
    InvocationOutput, OperationRequest, OutputEvent, OutputFrame, WriteError,
};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::{
    StreamExt as _,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{Request, Response, Status, Streaming, transport::Server};

#[path = "../../adapter/tests/input_end/mod.rs"]
mod input_end;
use input_end::{Telling, reset};

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const FIXTURE: &str = include_str!("../../adapter/tests/fixtures/stock.obi.json");
const KEY: &str = "exchange.rpc";
const GREETING: &str = "hello";
const TOKEN: &str = "Bearer synthetic";
/// Valid JSON, but not a `local.b1.Note`: `text` is a string field.
const MALFORMED: &str = r#"{"text":5}"#;
/// A message bound the greeting and short notes fit under, and `LONG` does not.
const BOUND: usize = 16;
const LONG: usize = 32;
const REFUSED: &str = r#"{"code":"ERR_REFUSED"}"#;
const FAILED: &str = r#"{"code":"ERR_EXECUTION_FAILED"}"#;
const STATUS: &str = r#"{"code":"openbindings.grpc.status"}"#;
const CANCELLED: &str = r#"{"code":"ERR_CANCELLED"}"#;
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------
// The synthetic peer, as in the adapter's `tests/server_first.rs`.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Script {
    /// Greet before reading, then echo; `fail` ends with `FAILED_PRECONDITION`.
    #[default]
    Greet,
    /// Refuse with `PERMISSION_DENIED` before reading or sending anything.
    Deny,
    /// Greet, then end with `ABORTED` without reading.
    GreetThenAbort,
}

/// Given up, and never a half-close.
const GIVEN_UP: End = End::Reset(Some(Reason::CANCEL));

#[derive(Debug, PartialEq, Eq)]
enum End {
    Eof,
    /// With the code of the reset.
    Reset(Option<Reason>),
    Failed,
}

#[derive(Default)]
struct Records {
    connections: AtomicUsize,
    rpcs: AtomicUsize,
    received: Mutex<Vec<String>>,
    authorization: Mutex<Vec<Option<String>>>,
    script: Mutex<Script>,
}

struct Service {
    records: Arc<Records>,
    ends: mpsc::UnboundedSender<End>,
}

impl Service {
    fn opened<T>(&self, request: &Request<T>) {
        self.records.rpcs.fetch_add(1, SeqCst);
        let authorization = request
            .metadata()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        self.records
            .authorization
            .lock()
            .unwrap()
            .push(authorization);
    }
}

#[tonic::async_trait]
impl Stock for Service {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.opened(&request);
        match request.into_inner().sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            _ => Err(Status::not_found("unknown sku")),
        }
    }

    type WatchStream = ReceiverStream<Result<StockLevel, Status>>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.opened(&request);
        Err(Status::unimplemented("not exercised"))
    }

    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        self.opened(&request);
        let mut notes = request.into_inner();
        let mut count = 0;
        while let Some(note) = notes.message().await? {
            self.records.received.lock().unwrap().push(note.text);
            count += 1;
        }
        Ok(Response::new(StockLevel { count }))
    }

    type ExchangeStream = ReceiverStream<Result<Note, Status>>;

    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        self.opened(&request);
        let script = *self.records.script.lock().unwrap();
        if script == Script::Deny {
            return Err(Status::permission_denied("synthetic denial"));
        }
        let mut notes = request.into_inner();
        let (replies, outgoing) = mpsc::channel(4);
        let (records, ends) = (self.records.clone(), self.ends.clone());
        tokio::spawn(async move {
            let _ = replies.send(Ok(note(GREETING))).await;
            if script == Script::GreetThenAbort {
                let _ = replies.send(Err(Status::aborted("synthetic abort"))).await;
                return;
            }
            let end = loop {
                match notes.message().await {
                    Ok(Some(received)) => {
                        records.received.lock().unwrap().push(received.text.clone());
                        if received.text == "fail" {
                            let _ = replies
                                .send(Err(Status::failed_precondition("fail requested")))
                                .await;
                            break End::Failed;
                        }
                        let _ = replies.send(Ok(received)).await;
                    }
                    Ok(None) => break End::Eof,
                    Err(status) => break End::Reset(reset(&status)),
                }
            };
            let _ = ends.send(end);
        });
        Ok(Response::new(ReceiverStream::new(outgoing)))
    }
}

fn note(text: &str) -> Note {
    Note { text: text.into() }
}

struct Peer {
    addr: SocketAddr,
    records: Arc<Records>,
    ends: mpsc::UnboundedReceiver<End>,
}

impl Peer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let records = Arc::new(Records::default());
        let (ends_tx, ends) = mpsc::unbounded_channel();
        let counted = records.clone();
        let incoming = TcpListenerStream::new(listener).map(move |connection| {
            counted.connections.fetch_add(1, SeqCst);
            connection
        });
        let service = StockServer::new(Service {
            records: records.clone(),
            ends: ends_tx,
        });
        tokio::spawn(
            Server::builder()
                .add_service(Telling(service))
                .serve_with_incoming(incoming),
        );
        Self {
            addr,
            records,
            ends,
        }
    }
    fn script(&self, script: Script) {
        *self.records.script.lock().unwrap() = script;
    }
    fn counts(&self) -> (usize, usize) {
        (
            self.records.connections.load(SeqCst),
            self.records.rpcs.load(SeqCst),
        )
    }
    fn take_received(&self) -> Vec<String> {
        std::mem::take(&mut *self.records.received.lock().unwrap())
    }
    fn take_authorization(&self) -> Vec<Option<String>> {
        std::mem::take(&mut *self.records.authorization.lock().unwrap())
    }
    async fn end(&mut self) -> End {
        bounded(self.ends.recv()).await.expect("peer running")
    }
    /// Exactly the listener's loopback address, plaintext from the `grpc://` scheme,
    /// with one granted credential.
    fn grant(&self) -> Grant {
        Grant::new(self.addr, DEADLINE)
            .expect("loopback grant")
            .with_metadata("authorization", TOKEN)
            .expect("metadata")
    }
    /// The same limits for the bridge. The credential is each attempt's context.
    fn host(&self) -> Host {
        Host::new(Reach::Only(self.addr), DEADLINE)
    }
    fn invoker(&self) -> DefaultOperationInvoker<Bridge> {
        DefaultOperationInvoker::new(Bridge::new(self.host()))
    }
}

// ---------------------------------------------------------------------------
// Helpers

async fn bounded<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(WAIT, future)
        .await
        .expect("bounded wait elapsed")
}
/// True when nothing arrives within `QUIET`. The read is dropped, which loses nothing.
async fn quiet<F: Future>(future: F) -> bool {
    tokio::time::timeout(QUIET, future).await.is_err()
}
/// Long enough for an accidental dial or request message to reach the peer.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

fn document(port: u16) -> ConformantDocument {
    validate_document(FIXTURE.replace("PORT", &port.to_string()).as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}
fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}
fn note_value(text: &str) -> JsonValue {
    json(&format!(r#"{{"text":"{text}"}}"#))
}
fn is_note(value: &JsonValue, text: &str) -> bool {
    value.semantic_eq(&note_value(text)) == Some(true)
}
fn by_name(document: &ConformantDocument, operation: &str) -> OperationRequest {
    OperationRequest::operation(document.clone(), operation).with_context(context())
}
/// The synthetic credential, as this attempt's context.
fn context() -> Context {
    let text = format!(r#"{{"metadata":{{"authorization":"{}"}}}}"#, TOKEN);
    Context::try_from(json(&text)).expect("context")
}

// Direct adapter side.

fn exchange(document: &ConformantDocument, grant: &Grant) -> (Inputs, Outputs) {
    let binding =
        GrpcBinding::resolve(&document.binding(KEY).expect("binding key")).expect("resolves");
    match binding.authorize(grant).expect("authorized") {
        Interaction::Bidirectional(call) => call.start(),
        other => panic!("expected bidirectional, got {other:?}"),
    }
}
fn direct_text(event: Event) -> String {
    match event {
        Event::Output(value) => value.text().into_owned(),
        other => panic!("expected direct output, got {other:?}"),
    }
}
fn direct_failure(event: Event) -> Failure {
    match event {
        Event::Failed(failure) => failure,
        other => panic!("expected direct failure, got {other:?}"),
    }
}

// SDK side.

/// The next event, skipping `InputClosed` (emitted only for zero-or-one-input shapes).
async fn next<F>(output: &mut InvocationOutput<F>) -> Option<OutputEvent>
where
    F: Future<Output = Result<(), InvocationError>>,
{
    loop {
        match bounded(output.next()).await {
            Some(OutputEvent::InputClosed) => continue,
            other => return other,
        }
    }
}
/// The first frame, which must name the selected binding.
async fn first<F>(output: &mut InvocationOutput<F>) -> OutputEvent
where
    F: Future<Output = Result<(), InvocationError>>,
{
    let OutputFrame { binding, event } = bounded(output.next_frame()).await.expect("a first frame");
    assert_eq!(binding.as_deref(), Some(KEY), "binding identity");
    event
}
fn output_text(event: Option<OutputEvent>) -> String {
    match event {
        Some(OutputEvent::Output(value)) => value.text().into_owned(),
        other => panic!("expected SDK output, got {other:?}"),
    }
}
fn expect_greeting(event: Option<OutputEvent>) -> String {
    let text = output_text(event);
    assert!(
        is_note(&json(&text), GREETING),
        "{text} is not the greeting"
    );
    text
}
fn sdk_error(event: Option<OutputEvent>) -> String {
    match event {
        Some(OutputEvent::Error(error)) => error.to_json().expect("encodes").text().into_owned(),
        other => panic!("expected SDK error, got {other:?}"),
    }
}
fn complete(event: Option<OutputEvent>) {
    assert!(
        matches!(event, Some(OutputEvent::Complete)),
        "expected completion, got {event:?}"
    );
}
fn diagnostic(control: &InvocationControl) -> AdapterOutcome {
    control
        .diagnostic()
        .expect("a reported diagnostic")
        .downcast_ref::<AdapterOutcome>()
        .expect("the adapter's own outcome")
        .clone()
}

// ---------------------------------------------------------------------------
// Demand through the SDK

#[tokio::test]
async fn sdk_demand_hears_the_greeting_with_input_open_and_matches_direct() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());

    // Direct: demand first, then one value, then a half-close.
    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    let mut direct = vec![direct_text(bounded(outputs.next()).await)];
    bounded(inputs.send(&note_value("ack")))
        .await
        .expect("queued");
    direct.push(direct_text(bounded(outputs.next()).await));
    inputs.close().expect("half-close");
    assert!(matches!(bounded(outputs.next()).await, Event::Completed));
    assert_eq!(peer.end().await, End::Eof);
    assert_eq!(peer.take_received(), ["ack"]);

    // SDK: constructed, not yet polled, so nothing has run.
    let invoker = peer.invoker();
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    settle().await;
    assert_eq!(peer.counts(), (1, 1), "the SDK attempt is lazy");
    // The consumer asks for a response before supplying input or closing.
    let mut bridged = vec![expect_greeting(Some(first(&mut output).await))];
    assert_eq!(peer.counts(), (2, 2));
    assert!(
        peer.take_received().is_empty(),
        "nothing sent for the greeting"
    );
    bounded(input.send(note_value("ack")))
        .await
        .expect("accepted");
    bridged.push(output_text(next(&mut output).await));
    assert!(!input.is_closed());
    input.close();
    complete(next(&mut output).await);

    assert_eq!(bridged, direct);
    assert_eq!(peer.end().await, End::Eof);
    assert_eq!(peer.take_received(), ["ack"]);
    assert_eq!(peer.take_authorization(), vec![Some(TOKEN.to_owned()); 2]);
    assert_eq!(peer.counts(), (2, 2));
    assert_eq!(control.undelivered_inputs(), Some(0));
    assert!(control.diagnostic().is_none());
}

#[tokio::test]
async fn sdk_attempt_stays_lazy_and_authorizes_before_reading_input() {
    let peer = Peer::start().await;
    let document = document(peer.addr.port());
    let invoker = peer.invoker();

    // Accepted input, never polled: the provider never runs.
    let (mut input, output) = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted")
        .split();
    bounded(input.send(note_value("a")))
        .await
        .expect("accepted");
    drop((input, output));

    // Cancelled before any poll.
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (_input, mut output) = call.split();
    control.cancel();
    assert_eq!(sdk_error(Some(first(&mut output).await)), CANCELLED);

    // A grant for another port: refused when output is polled, before the held
    // value is read and before anything is dialed.
    let other = SocketAddr::from(([127, 0, 0, 1], peer.addr.port().wrapping_add(1)));
    let elsewhere = Host::new(Reach::Only(other), DEADLINE);
    let invoker = DefaultOperationInvoker::new(Bridge::new(elsewhere));
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    bounded(input.send(note_value("a")))
        .await
        .expect("accepted");
    assert_eq!(sdk_error(Some(first(&mut output).await)), REFUSED);
    let outcome = diagnostic(&control);
    assert!(
        matches!(
            outcome,
            AdapterOutcome::Refused(Refusal::DestinationMismatch { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(
        control.undelivered_inputs(),
        Some(1),
        "the held value was not read"
    );

    settle().await;
    assert_eq!(peer.counts(), (0, 0));
    assert!(peer.take_authorization().is_empty());
}

// ---------------------------------------------------------------------------
// Input the SDK already holds when the provider first runs

#[tokio::test]
async fn sdk_held_first_value_is_decided_before_dispatch() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());
    let invoker = peer.invoker();

    // Malformed, with input still open, and again with input closed behind it.
    for close in [false, true] {
        let call = invoker
            .invoke(by_name(&document, "exchange"), CancellationToken::new())
            .expect("admitted");
        let control = call.control();
        let (mut input, mut output) = call.split();
        bounded(input.send(json(MALFORMED)))
            .await
            .expect("accepted");
        if close {
            input.close();
        }
        assert_eq!(
            sdk_error(Some(first(&mut output).await)),
            REFUSED,
            "close {close}"
        );
        let outcome = diagnostic(&control);
        assert!(
            matches!(
                outcome,
                AdapterOutcome::Failed(Failure::Refused(Refusal::Input(_)))
            ),
            "close {close}: {outcome:?}"
        );
        assert_eq!(control.undelivered_inputs(), Some(0));
        assert!(bounded(output.next()).await.is_none());
    }

    // Over the grant's message bound.
    let bounded_invoker =
        DefaultOperationInvoker::new(Bridge::new(peer.host().with_max_message_bytes(BOUND)));
    let call = bounded_invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    bounded(input.send(note_value(&"n".repeat(LONG))))
        .await
        .expect("accepted");
    assert_eq!(sdk_error(Some(first(&mut output).await)), REFUSED);
    let outcome = diagnostic(&control);
    assert!(
        matches!(
            outcome,
            AdapterOutcome::Failed(Failure::Refused(Refusal::InputBound(_)))
        ),
        "{outcome:?}"
    );

    settle().await;
    assert_eq!(peer.counts(), (0, 0), "no connection, no RPC");
    assert!(
        peer.take_authorization().is_empty(),
        "the credential never left"
    );

    // A valid held value dispatches with it; the greeting precedes its echo.
    let (mut input, mut output) = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted")
        .split();
    bounded(input.send(note_value("a")))
        .await
        .expect("accepted");
    expect_greeting(Some(first(&mut output).await));
    assert!(is_note(&json(&output_text(next(&mut output).await)), "a"));
    input.close();
    complete(next(&mut output).await);
    assert_eq!(peer.end().await, End::Eof);
    assert_eq!(peer.take_received(), ["a"]);

    // A held close with no value dispatches zero messages.
    let (mut input, mut output) = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted")
        .split();
    input.close();
    expect_greeting(Some(first(&mut output).await));
    complete(next(&mut output).await);
    assert_eq!(peer.end().await, End::Eof);
    assert!(peer.take_received().is_empty(), "no message was made up");
    assert_eq!(peer.counts(), (2, 2));
}

// ---------------------------------------------------------------------------
// After demand: later-value rule, half-close and cancellation

#[tokio::test]
async fn sdk_bad_value_after_demand_cancels_once_without_replay() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());

    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    direct_text(bounded(outputs.next()).await);
    assert!(bounded(inputs.send(&json(MALFORMED))).await.is_err());
    let direct = direct_failure(bounded(outputs.next()).await);
    assert!(
        matches!(direct, Failure::Local(LocalFailure::InputRejected(_))),
        "{direct:?}"
    );
    assert_eq!(peer.end().await, GIVEN_UP);

    let invoker = peer.invoker();
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    expect_greeting(Some(first(&mut output).await));
    bounded(input.send(json(MALFORMED)))
        .await
        .expect("accepted");
    assert_eq!(sdk_error(next(&mut output).await), FAILED);
    assert_eq!(diagnostic(&control), AdapterOutcome::Failed(direct));
    assert_eq!(peer.end().await, GIVEN_UP, "never a half-close");
    assert_eq!(
        bounded(input.send(note_value("late"))).await,
        Err(WriteError::Closed)
    );
    assert!(bounded(output.next()).await.is_none());

    settle().await;
    assert!(peer.take_received().is_empty());
    assert_eq!(peer.counts(), (2, 2), "one RPC per attempt, none replayed");
    assert_eq!(control.undelivered_inputs(), Some(0));
}

#[tokio::test]
async fn sdk_half_close_cancel_and_drops_after_demand() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());
    let invoker = peer.invoker();

    // Close after the greeting: a clean EOF and success.
    let (mut input, mut output) = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted")
        .split();
    expect_greeting(Some(first(&mut output).await));
    input.close();
    complete(next(&mut output).await);
    assert_eq!(peer.end().await, End::Eof);

    // Explicit cancellation after the greeting: a reset.
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (input, mut output) = call.split();
    expect_greeting(Some(first(&mut output).await));
    control.cancel();
    assert_eq!(sdk_error(next(&mut output).await), CANCELLED);
    assert_eq!(peer.end().await, GIVEN_UP);
    drop(input);

    // Dropping the SDK output after the greeting: a reset.
    let (input, mut output) = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted")
        .split();
    expect_greeting(Some(first(&mut output).await));
    drop(output);
    assert_eq!(peer.end().await, GIVEN_UP);
    drop(input);

    // Dropping the open SDK input after the greeting is no end of input: a reset.
    let (input, mut output) = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted")
        .split();
    expect_greeting(Some(first(&mut output).await));
    drop(input);
    assert_eq!(sdk_error(next(&mut output).await), CANCELLED);
    assert_eq!(peer.end().await, GIVEN_UP);

    settle().await;
    assert!(peer.take_received().is_empty());
    assert_eq!(peer.counts(), (4, 4));
    assert_eq!(peer.take_authorization(), vec![Some(TOKEN.to_owned()); 4]);
}

// ---------------------------------------------------------------------------
// Early and late failure while SDK input is open

#[tokio::test]
async fn sdk_early_and_late_failure_after_demand() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());
    let invoker = peer.invoker();

    peer.script(Script::Deny);
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    assert_eq!(sdk_error(Some(first(&mut output).await)), STATUS);
    assert!(matches!(
        diagnostic(&control),
        AdapterOutcome::Failed(Failure::Status {
            code: Code::PermissionDenied,
            ..
        })
    ));
    assert_eq!(
        bounded(input.send(note_value("late"))).await,
        Err(WriteError::Closed)
    );

    peer.script(Script::GreetThenAbort);
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (_input, mut output) = call.split();
    expect_greeting(Some(first(&mut output).await));
    assert_eq!(sdk_error(next(&mut output).await), STATUS);
    assert!(matches!(
        diagnostic(&control),
        AdapterOutcome::Failed(Failure::Status {
            code: Code::Aborted,
            ..
        })
    ));

    peer.script(Script::Greet);
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    expect_greeting(Some(first(&mut output).await));
    bounded(input.send(note_value("a")))
        .await
        .expect("accepted");
    assert!(is_note(&json(&output_text(next(&mut output).await)), "a"));
    bounded(input.send(note_value("fail")))
        .await
        .expect("accepted");
    assert_eq!(sdk_error(next(&mut output).await), STATUS);
    assert!(matches!(
        diagnostic(&control),
        AdapterOutcome::Failed(Failure::Status {
            code: Code::FailedPrecondition,
            ..
        })
    ));
    assert_eq!(peer.end().await, End::Failed);

    settle().await;
    assert_eq!(peer.take_received(), ["a", "fail"]);
    assert_eq!(peer.counts(), (3, 3));
}

// ---------------------------------------------------------------------------
// Other shapes through the SDK

#[tokio::test]
async fn sdk_other_shapes_keep_their_dispatch() {
    let peer = Peer::start().await;
    let document = document(peer.addr.port());
    let invoker = peer.invoker();

    let (mut input, mut output) = invoker
        .invoke(by_name(&document, "lookup"), CancellationToken::new())
        .expect("admitted")
        .split();
    bounded(input.send(json(r#"{"sku":"tea"}"#)))
        .await
        .expect("accepted");
    input.close();
    let text = output_text(next(&mut output).await);
    assert_eq!(json(&text).semantic_eq(&json(r#"{"count":7}"#)), Some(true));
    complete(next(&mut output).await);
    assert_eq!(peer.counts(), (1, 1));

    // Client streaming polled first: no dispatch, then a malformed first value is
    // refused with nothing dialed.
    let call = invoker
        .invoke(by_name(&document, "collect"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    assert!(quiet(output.next()).await, "no output, no dispatch");
    assert_eq!(peer.counts(), (1, 1));
    bounded(input.send(json(MALFORMED)))
        .await
        .expect("accepted");
    assert_eq!(sdk_error(next(&mut output).await), REFUSED);
    let outcome = diagnostic(&control);
    assert!(
        matches!(
            outcome,
            AdapterOutcome::Failed(Failure::Refused(Refusal::Input(_)))
        ),
        "{outcome:?}"
    );

    settle().await;
    assert_eq!(peer.counts(), (1, 1));
    assert!(peer.take_received().is_empty());
}
