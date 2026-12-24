//! Two adapter behaviors, taken together through the SDK bridge:
//!
//! - **S** (server-first): a bidirectional call is dispatched on output demand with
//!   input still open and nothing sent, so a peer that speaks first is heard.
//! - **T** (transport): a `grpcs://` location under a host plaintext election is
//!   refused before anything is dialed.
//!
//! Public APIs of `grpc_kind_trial`, `grpc_sdk_bridge_trial` and the SDK only. The
//! consumer invokes by operation name through `DefaultOperationInvoker`, so the SDK
//! selects and delegates for real. A send `Ok` is SDK queue acceptance only; what
//! reached the peer is read solely from the peer's own records (accepts, RPCs,
//! received notes, `authorization` per RPC, and how each `exchange` ended). Every wait
//! is bounded by `WAIT`; `settle` is the one deliberate wait, long enough for an
//! accidental dial to show.
//!
//! Which behavior each test needs; a guard holds without either:
//!
//! | Test | Needs |
//! | --- | --- |
//! | `dispatch_waits_for_output_demand_then_greets_before_any_value` | S: the greeting on demand |
//! | `greeting_then_interleaved_input_half_closes_once` | S |
//! | `late_failure_after_greeting_keeps_earlier_output` | S |
//! | `cancellation_before_first_demand_dials_nothing_and_after_greeting_resets` | S in its last part only; the pre-demand parts are guards |
//! | `prequeued_malformed_first_value_never_dials_despite_demand` | guard that S does not dispatch ahead of a waiting first value |
//! | `bad_grants_refuse_on_demand_without_dialing` | T on the `grpcs://` row; the mismatch row is a guard, and the control needs S |
use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

use grpc_kind_trial::{Code, Failure, Grant, GrpcBinding, Refusal};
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
/// The location the fixture carries, replaced whole by each document's form.
const FIXTURE_LOCATION: &str = "\"grpc://127.0.0.1:PORT\"";
const KEY: &str = "exchange.rpc";
const GREETING: &str = "hello";
/// A note the peer answers with `FAILED_PRECONDITION` after its earlier replies.
const FAIL: &str = "fail";
/// The grant's credential. Synthetic.
const CREDENTIAL: (&str, &str) = ("authorization", "Bearer synthetic-gate");
const TEA: &str = r#"{"sku":"tea"}"#;
/// Unmarshals as JSON, not as `local.b1.Note`: `text` is a string field.
const MALFORMED: &str = r#"{"text":5}"#;
const REFUSED: &str = r#"{"code":"ERR_REFUSED"}"#;
const FAILED: &str = r#"{"code":"openbindings.grpc.status"}"#;
const CANCELLED: &str = r#"{"code":"ERR_CANCELLED"}"#;
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_millis(200);

// ---------------------------------------------------------------------------
// Synthetic peer. `exchange` greets before reading anything, then echoes; `fail`
// ends it with a status after the earlier replies.

/// Given up, and never a half-close.
const GIVEN_UP: End = End::Reset(Some(Reason::CANCEL));

/// How the peer's request stream ended, as the peer saw it.
#[derive(Debug, PartialEq, Eq)]
enum End {
    /// A half-close.
    Eof,
    /// A reset or other error: never a clean end of input.
    /// With the code of the reset.
    Reset(Option<Reason>),
    /// The peer ended the call with `FAILED_PRECONDITION`.
    Failed,
}

#[derive(Default)]
struct Records {
    connections: AtomicUsize,
    rpcs: AtomicUsize,
    received: Mutex<Vec<String>>,
    authorization: Mutex<Vec<Option<String>>>,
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
            .get(CREDENTIAL.0)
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
        Err(Status::unimplemented("not part of this gate"))
    }

    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        self.opened(&request);
        Err(Status::unimplemented("not part of this gate"))
    }

    type ExchangeStream = ReceiverStream<Result<Note, Status>>;

    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        self.opened(&request);
        let mut notes = request.into_inner();
        let (replies, outgoing) = mpsc::channel(4);
        let (records, ends) = (self.records.clone(), self.ends.clone());
        tokio::spawn(async move {
            // The greeting goes out before anything is read.
            let _ = replies.send(Ok(note(GREETING))).await;
            let end = loop {
                match notes.message().await {
                    Ok(Some(received)) => {
                        records.received.lock().unwrap().push(received.text.clone());
                        if received.text == FAIL {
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
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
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
    /// Accepted connections and opened RPCs, cumulative.
    fn counts(&self) -> (usize, usize) {
        (
            self.records.connections.load(SeqCst),
            self.records.rpcs.load(SeqCst),
        )
    }
    /// Notes received since the last call.
    fn take_received(&self) -> Vec<String> {
        std::mem::take(&mut *self.records.received.lock().unwrap())
    }
    /// The `authorization` value of each RPC opened since the last call.
    fn take_authorization(&self) -> Vec<Option<String>> {
        std::mem::take(&mut *self.records.authorization.lock().unwrap())
    }
    /// How the next `exchange` ended, by the peer's own record.
    async fn end(&mut self) -> End {
        bounded(self.ends.recv()).await.expect("peer running")
    }
    /// No further `exchange` has ended. Read after [`settle`].
    fn no_further_end(&mut self) -> bool {
        self.ends.try_recv().is_err()
    }
    /// Nothing at all reached this peer: no accept, no RPC, no credential, no note.
    fn assert_untouched(&mut self, what: &str) {
        assert_eq!(self.counts(), (0, 0), "{what}: dialed");
        assert!(
            self.take_authorization().is_empty(),
            "{what}: the credential left"
        );
        assert!(self.take_received().is_empty(), "{what}: a note arrived");
        assert!(self.no_further_end(), "{what}: an exchange ran");
    }
}

// ---------------------------------------------------------------------------
// Helpers

async fn bounded<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(WAIT, future)
        .await
        .expect("bounded wait elapsed")
}
async fn settle() {
    tokio::time::sleep(SETTLE).await;
}

fn document(location: &str) -> ConformantDocument {
    assert!(
        FIXTURE.contains(FIXTURE_LOCATION),
        "fixture location is missing"
    );
    let text = FIXTURE.replacen(FIXTURE_LOCATION, &format!("\"{location}\""), 1);
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}
fn plaintext(addr: SocketAddr) -> ConformantDocument {
    document(&format!("grpc://{addr}"))
}
/// Exactly `destination`, with the synthetic credential.
fn grant(destination: SocketAddr) -> Grant {
    Grant::new(destination, DEADLINE)
        .expect("loopback grant")
        .with_metadata(CREDENTIAL.0, CREDENTIAL.1)
        .expect("credential metadata")
}
/// Calls through the SDK go to exactly `destination`.
fn invoker(destination: SocketAddr) -> DefaultOperationInvoker<Bridge> {
    let host = Host::new(Reach::Only(destination), DEADLINE);
    DefaultOperationInvoker::new(Bridge::new(host))
}
fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}
fn note_text(text: &str) -> String {
    format!(r#"{{"text":"{text}"}}"#)
}
fn note_value(text: &str) -> JsonValue {
    json(&note_text(text))
}
fn by_name(document: &ConformantDocument, operation: &str) -> OperationRequest {
    OperationRequest::operation(document.clone(), operation).with_context(context(""))
}
/// The synthetic credential as this attempt's context, with `more` members after it.
fn context(more: &str) -> Context {
    let (key, value) = CREDENTIAL;
    let text = format!(r#"{{"metadata":{{"{key}":"{value}"}}{more}}}"#);
    Context::try_from(json(&text)).expect("context")
}
const PLAINTEXT: &str = r#","transport":{"tls":false}"#;
fn token() -> Vec<Option<String>> {
    vec![Some(CREDENTIAL.1.to_owned())]
}

/// The direct adapter's refusal for `key` under `grant`. The handle it would
/// otherwise return is dropped undriven, so this dials nothing either way.
fn direct_refusal(document: &ConformantDocument, key: &str, grant: &Grant) -> Refusal {
    let binding =
        GrpcBinding::resolve(&document.binding(key).expect("binding key")).expect("resolves");
    match binding.authorize(grant) {
        Err(refusal) => refusal,
        Ok(interaction) => panic!("{key}: authorized as {interaction:?}; expected a refusal"),
    }
}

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
/// The binding the first frame names, and the first event other than `InputClosed`.
async fn first<F>(output: &mut InvocationOutput<F>) -> (Option<String>, Option<OutputEvent>)
where
    F: Future<Output = Result<(), InvocationError>>,
{
    let frame = bounded(output.next_frame()).await.expect("a first frame");
    match frame.event {
        OutputEvent::InputClosed => (frame.binding, next(output).await),
        event => (frame.binding, Some(event)),
    }
}
/// The first frame, demanded with input open and nothing sent. Without S this wait
/// elapses: the RPC would open only at a first value or at close.
async fn greeting_on_demand<F>(output: &mut InvocationOutput<F>) -> OutputFrame
where
    F: Future<Output = Result<(), InvocationError>>,
{
    let frame = tokio::time::timeout(WAIT, output.next_frame())
        .await
        .expect("no frame on output demand with input open: server-first not dispatched")
        .expect("a first frame");
    assert_eq!(frame.binding.as_deref(), Some(KEY));
    frame
}
fn output_text(event: Option<OutputEvent>) -> String {
    match event {
        Some(OutputEvent::Output(value)) => value.text().into_owned(),
        other => panic!("expected SDK output, got {other:?}"),
    }
}
fn sdk_error(event: Option<OutputEvent>) -> InvocationError {
    match event {
        Some(OutputEvent::Error(error)) => error,
        other => panic!("expected SDK error, got {other:?}"),
    }
}
fn complete(event: Option<OutputEvent>) {
    assert!(
        matches!(event, Some(OutputEvent::Complete)),
        "expected completion, got {event:?}"
    );
}
fn encoded(error: &InvocationError) -> String {
    error.to_json().expect("encodes").text().into_owned()
}
fn outcome(control: &InvocationControl) -> AdapterOutcome {
    control
        .diagnostic()
        .expect("a reported diagnostic")
        .downcast_ref::<AdapterOutcome>()
        .expect("the adapter's own outcome")
        .clone()
}

// ---------------------------------------------------------------------------
// S: dispatch on demand, and only on demand

#[tokio::test]
async fn dispatch_waits_for_output_demand_then_greets_before_any_value() {
    let mut peer = Peer::start().await;
    let document = plaintext(peer.addr);
    let invoker = invoker(peer.addr);

    // Admitted, output never polled: the provider has not run, so nothing is dialed.
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    settle().await;
    assert_eq!(peer.counts(), (0, 0), "dialed before output demand");

    // Demand alone opens the RPC; no request message is made up for it.
    let frame = greeting_on_demand(&mut output).await;
    assert_eq!(output_text(Some(frame.event)), note_text(GREETING));
    assert_eq!(peer.counts(), (1, 1));
    assert!(peer.take_received().is_empty(), "a note before any input");
    assert!(!input.is_closed(), "input closed by the dispatch");
    input.close();
    complete(next(&mut output).await);
    assert_eq!(peer.end().await, End::Eof);
    assert_eq!(control.undelivered_inputs(), Some(0));
    assert!(control.diagnostic().is_none());

    // Guard: a value accepted before demand is not sent before demand; on demand the
    // greeting still precedes its echo.
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    bounded(input.send(note_value("early")))
        .await
        .expect("accepted");
    settle().await;
    assert_eq!(peer.counts(), (1, 1), "dialed before output demand");
    assert!(peer.take_received().is_empty());
    assert_eq!(output_text(next(&mut output).await), note_text(GREETING));
    assert_eq!(output_text(next(&mut output).await), note_text("early"));
    input.close();
    complete(next(&mut output).await);
    assert_eq!(peer.end().await, End::Eof);
    assert_eq!(peer.take_received(), ["early"]);
    assert_eq!(control.undelivered_inputs(), Some(0));

    settle().await;
    // One RPC per attempt, each carrying the credential once.
    assert_eq!(peer.counts(), (2, 2));
    assert_eq!(peer.take_authorization(), [token(), token()].concat());
    assert!(peer.no_further_end());
}

#[tokio::test]
async fn greeting_then_interleaved_input_half_closes_once() {
    let mut peer = Peer::start().await;
    let document = plaintext(peer.addr);
    let invoker = invoker(peer.addr);
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();

    let frame = greeting_on_demand(&mut output).await;
    assert_eq!(output_text(Some(frame.event)), note_text(GREETING));
    for text in ["a", "b"] {
        bounded(input.send(note_value(text)))
            .await
            .expect("accepted");
        assert_eq!(output_text(next(&mut output).await), note_text(text));
        // The peer had this value, and only it, before the next one was supplied.
        assert_eq!(peer.take_received(), [text]);
    }
    assert!(!input.is_closed());
    input.close();
    complete(next(&mut output).await);
    assert!(bounded(output.next()).await.is_none());
    assert_eq!(peer.end().await, End::Eof);

    settle().await;
    assert_eq!(peer.counts(), (1, 1));
    assert_eq!(peer.take_authorization(), token());
    assert!(peer.take_received().is_empty());
    assert!(peer.no_further_end());
    assert_eq!(control.undelivered_inputs(), Some(0));
    assert!(control.diagnostic().is_none());
}

#[tokio::test]
async fn late_failure_after_greeting_keeps_earlier_output() {
    let mut peer = Peer::start().await;
    let document = plaintext(peer.addr);
    let invoker = invoker(peer.addr);
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();

    let frame = greeting_on_demand(&mut output).await;
    let mut delivered = vec![output_text(Some(frame.event))];
    bounded(input.send(note_value("a")))
        .await
        .expect("accepted");
    delivered.push(output_text(next(&mut output).await));
    bounded(input.send(note_value(FAIL)))
        .await
        .expect("accepted");
    let error = sdk_error(next(&mut output).await);

    // Both earlier values stand; the failure follows them and claims no cause.
    assert_eq!(delivered, [note_text(GREETING), note_text("a")]);
    assert_eq!(encoded(&error), FAILED);
    assert!(matches!(
        outcome(&control),
        AdapterOutcome::Failed(Failure::Status {
            code: Code::FailedPrecondition,
            ..
        })
    ));
    assert!(bounded(output.next()).await.is_none());
    assert_eq!(peer.end().await, End::Failed);
    // Input after the terminal is refused to its supplier, not sent.
    assert_eq!(
        bounded(input.send(note_value("late"))).await,
        Err(WriteError::Closed)
    );

    settle().await;
    assert_eq!(peer.take_received(), ["a", FAIL]);
    assert_eq!(peer.counts(), (1, 1), "one RPC, none replayed");
    assert_eq!(peer.take_authorization(), token());
    assert!(peer.no_further_end());
    assert_eq!(control.undelivered_inputs(), Some(0));
}

#[tokio::test]
async fn cancellation_before_first_demand_dials_nothing_and_after_greeting_resets() {
    let mut peer = Peer::start().await;
    let document = plaintext(peer.addr);
    let invoker = invoker(peer.addr);

    // Guard: cancelled before output is first polled, with nothing queued.
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    control.cancel();
    let (binding, event) = first(&mut output).await;
    assert_eq!(binding.as_deref(), Some(KEY));
    assert_eq!(encoded(&sdk_error(event)), CANCELLED);
    input.close();
    assert!(bounded(output.next()).await.is_none());
    assert_eq!(control.undelivered_inputs(), Some(0));
    assert!(control.diagnostic().is_none());

    // Guard: cancelled before demand with a value already queued; it is released
    // unread and never sent.
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    bounded(input.send(note_value("queued")))
        .await
        .expect("accepted");
    control.cancel();
    let (binding, event) = first(&mut output).await;
    assert_eq!(binding.as_deref(), Some(KEY));
    assert_eq!(encoded(&sdk_error(event)), CANCELLED);
    input.close();
    assert_eq!(control.undelivered_inputs(), Some(1));

    settle().await;
    peer.assert_untouched("cancelled before demand");

    // Needs S: cancelled after the greeting, input still open. A reset, never
    // a half-close, even with an explicit close after the cancel.
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    let frame = greeting_on_demand(&mut output).await;
    assert_eq!(output_text(Some(frame.event)), note_text(GREETING));
    control.cancel();
    assert_eq!(encoded(&sdk_error(next(&mut output).await)), CANCELLED);
    input.close();
    assert_eq!(peer.end().await, GIVEN_UP);
    assert!(bounded(output.next()).await.is_none());
    assert_eq!(control.undelivered_inputs(), Some(0));

    settle().await;
    assert_eq!(peer.counts(), (1, 1), "one RPC, none replayed");
    assert_eq!(peer.take_authorization(), token());
    assert!(peer.take_received().is_empty());
    assert!(peer.no_further_end());
}

// ---------------------------------------------------------------------------
// S must not dispatch ahead of a first value that is already waiting

#[tokio::test]
async fn prequeued_malformed_first_value_never_dials_despite_demand() {
    let mut peer = Peer::start().await;
    let document = plaintext(peer.addr);
    let invoker = invoker(peer.addr);

    // Input still open, and then input closed behind the value: both before demand.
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
        let (binding, event) = first(&mut output).await;
        assert_eq!(binding.as_deref(), Some(KEY), "close={close}");
        assert_eq!(encoded(&sdk_error(event)), REFUSED, "close={close}");
        // The adapter's first-input refusal: nothing was dispatched. Either wrapper
        // keeps that guarantee, so both are accepted.
        let outcome = outcome(&control);
        assert!(
            matches!(
                outcome,
                AdapterOutcome::Failed(Failure::Refused(Refusal::Input(_)))
                    | AdapterOutcome::Refused(Refusal::Input(_))
            ),
            "close={close}: {outcome:?}"
        );
        assert_eq!(control.undelivered_inputs(), Some(0), "close={close}");
        assert!(bounded(output.next()).await.is_none(), "close={close}");
    }

    settle().await;
    peer.assert_untouched("malformed first value");
}

// ---------------------------------------------------------------------------
// T, and grant refusals under demand

#[tokio::test]
async fn bad_grants_refuse_on_demand_without_dialing() {
    let mut named = Peer::start().await;
    let mut elsewhere = Peer::start().await;
    let rows = [
        // Needs T: were the election to replace `grpcs://`, the call would be dialed as
        // plaintext h2c.
        (
            "grpcs:// under a plaintext election",
            document(&format!("grpcs://{}", named.addr)),
            grant(named.addr).elect_plaintext(),
            named.addr,
            PLAINTEXT,
        ),
        // Guard: the location names a live peer the grant does not authorize; the
        // granted address is another live peer.
        (
            "authority mismatch",
            plaintext(named.addr),
            grant(elsewhere.addr),
            elsewhere.addr,
            "",
        ),
    ];
    for (row, document, grant, destination, more) in rows {
        let invoker = invoker(destination);
        // Bidirectional on demand, with nothing, a valid value or a malformed value
        // queued; then unary with a value and close.
        let cases: [(&str, &[&str], bool); 4] = [
            ("exchange", &[], false),
            ("exchange", &[r#"{"text":"queued"}"#], false),
            ("exchange", &[MALFORMED], false),
            ("lookup", &[TEA], true),
        ];
        for (operation, inputs, close) in cases {
            let key = format!("{operation}.rpc");
            let what = format!("{row}: {operation} with {inputs:?}, close={close}");
            let direct = direct_refusal(&document, &key, &grant);
            let call = invoker
                .invoke(
                    by_name(&document, operation).with_context(context(more)),
                    CancellationToken::new(),
                )
                .expect("admitted");
            let control = call.control();
            let (mut input, mut output) = call.split();
            for text in inputs {
                bounded(input.send(json(text))).await.expect("accepted");
            }
            if close {
                input.close();
            }
            let (binding, event) = first(&mut output).await;
            assert_eq!(binding.as_deref(), Some(key.as_str()), "{what}");
            assert_eq!(encoded(&sdk_error(event)), REFUSED, "{what}");
            // The grant refusal precedes input: equal to direct, and no queued value
            // was read, so none can have been sent.
            assert_eq!(outcome(&control), AdapterOutcome::Refused(direct), "{what}");
            assert_eq!(control.undelivered_inputs(), Some(inputs.len()), "{what}");
            assert!(bounded(output.next()).await.is_none(), "{what}");
        }
    }
    settle().await;
    named.assert_untouched("named peer under refused grants");
    elsewhere.assert_untouched("granted peer under refused grants");

    // Control: the same elected grant and credential over `grpc://` reaches the named
    // peer, once, on demand. This also guards against T refusing every election.
    let invoker = invoker(named.addr);
    let call = invoker
        .invoke(
            by_name(&plaintext(named.addr), "exchange").with_context(context(PLAINTEXT)),
            CancellationToken::new(),
        )
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    let frame = greeting_on_demand(&mut output).await;
    assert_eq!(output_text(Some(frame.event)), note_text(GREETING));
    input.close();
    complete(next(&mut output).await);
    assert_eq!(named.end().await, End::Eof);
    assert_eq!(control.undelivered_inputs(), Some(0));

    settle().await;
    assert_eq!(named.counts(), (1, 1));
    assert_eq!(named.take_authorization(), token());
    assert!(named.take_received().is_empty());
    assert!(named.no_further_end());
    elsewhere.assert_untouched("granted peer after the control");
}
