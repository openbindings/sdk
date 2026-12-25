//! Server-first bidirectional startup against a synthetic loopback peer on 127.0.0.1.
//! The adapter is reached only through the conformant OBI fixture and the grant.
//!
//! The peer scripts `Exchange` per RPC (greet before reading, hold the greeting at a
//! barrier, read first, deny at once, greet then abort) and records connections, RPCs,
//! notes received, the `authorization` value of each RPC, and how the input of each
//! exchange it reads ended.
//! What reached the peer is read only from those records. A successful `send` is
//! queue acceptance only. Every wait is bounded; `quiet` is the one deliberate wait,
//! and its elapsing is the observation.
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
    SendError,
};
use h2::Reason;
use openbindings::{ConformantDocument, JsonValue, validate_document};
use tokio::{
    net::TcpListener,
    sync::{Notify, mpsc, oneshot},
};
use tokio_stream::{
    StreamExt as _,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{Request, Response, Status, Streaming, transport::Server};

#[path = "input_end/mod.rs"]
mod input_end;
use input_end::{Telling, reset};

use grpc_stock_server_trial::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const FIXTURE: &str = include_str!("fixtures/stock.obi.json");
const KEY: &str = "exchange.rpc";
const GREETING: &str = "hello";
const TOKEN: &str = "Bearer synthetic";
/// Valid JSON, but not a `local.b1.Note`: `text` is a string field.
const MALFORMED: &str = r#"{"text":5}"#;
/// A message bound the greeting and short notes fit under (a note of n ASCII
/// characters encodes in n + 2 bytes), and `LONG` does not.
const BOUND: usize = 16;
const LONG: usize = 32;
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------
// The synthetic peer

/// What the peer's `Exchange` does with the next RPC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Script {
    /// Send the greeting before reading anything, then echo each note; the note
    /// `fail` ends the RPC with `FAILED_PRECONDITION`.
    #[default]
    Greet,
    /// As `Greet`, but report the RPC as held and greet only once released. Input is
    /// watched meanwhile, so its end is recorded with the greeting still held.
    HoldGreeting,
    /// As `HoldGreeting`, with the response headers withheld until the release too.
    HoldHeaders,
    /// Read first and echo; never speaks unprompted.
    ReadFirst,
    /// Refuse the RPC with `PERMISSION_DENIED` before reading or sending anything.
    Deny,
    /// Send the greeting, then end with `ABORTED` without reading.
    GreetThenAbort,
}

/// Given up, and never a half-close.
const GIVEN_UP: End = End::Reset(Some(Reason::CANCEL));

/// How the peer saw the request stream end, under any script that reads it.
#[derive(Debug, PartialEq, Eq)]
enum End {
    /// A half-close.
    Eof,
    /// A reset or other error: never a clean end of input. With the code of the reset.
    Reset(Option<Reason>),
    /// The peer ended the RPC on `fail`.
    Failed,
}

#[derive(Default)]
struct Records {
    connections: AtomicUsize,
    rpcs: AtomicUsize,
    received: Mutex<Vec<String>>,
    authorization: Mutex<Vec<Option<String>>>,
    script: Mutex<Script>,
    /// The barrier of the holding scripts: the peer signals `held` with the RPC open
    /// and recorded, and greets after `release`. Both keep a signal sent early.
    held: Notify,
    release: Notify,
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
        let (headers_tx, headers) = oneshot::channel::<()>();
        let holding = matches!(script, Script::HoldGreeting | Script::HoldHeaders);
        // Present while the greeting is held; dropping it lets withheld headers go.
        let mut held = holding.then_some(headers_tx);
        tokio::spawn(async move {
            if matches!(script, Script::Greet | Script::GreetThenAbort) {
                let _ = replies.send(Ok(note(GREETING))).await;
            }
            if script == Script::GreetThenAbort {
                let _ = replies.send(Err(Status::aborted("synthetic abort"))).await;
                return;
            }
            let end = loop {
                let next = tokio::select! {
                    biased;
                    () = records.release.notified(), if held.is_some() => {
                        held = None;
                        let _ = replies.send(Ok(note(GREETING))).await;
                        continue;
                    }
                    next = notes.message() => next,
                };
                match next {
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
        if holding {
            self.records.held.notify_one();
        }
        if script == Script::HoldHeaders {
            let _ = headers.await;
        }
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
    /// The script for RPCs opened from now on.
    fn script(&self, script: Script) {
        *self.records.script.lock().unwrap() = script;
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
    /// How the next exchange the peer reads ended, by the peer's own record.
    async fn end(&mut self) -> End {
        bounded(self.ends.recv()).await.expect("peer running")
    }
    /// Demands output until the peer holds the RPC open with its greeting unsent.
    /// The headers of [`Script::HoldGreeting`] have arrived then, so the peer is silent.
    async fn demand_until_held(&self, outputs: &mut Outputs) {
        let held = async {
            bounded(self.records.held.notified()).await;
            settle().await;
        };
        tokio::select! {
            event = outputs.next() => panic!("nothing is sent while held, got {event:?}"),
            () = held => {}
        }
    }
    /// Lets the held exchange greet.
    fn release(&self) {
        self.records.release.notify_one();
    }
    fn grant(&self) -> Grant {
        grant(self.addr, DEADLINE)
    }
}

fn grant(destination: SocketAddr, deadline: Duration) -> Grant {
    Grant::new(destination, deadline)
        .expect("loopback grant")
        .with_metadata("authorization", TOKEN)
        .expect("metadata")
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

fn interaction(document: &ConformantDocument, key: &str, grant: &Grant) -> Interaction {
    GrpcBinding::resolve(&document.binding(key).expect("binding key"))
        .expect("resolves")
        .authorize(grant)
        .expect("authorized")
}
fn exchange(document: &ConformantDocument, grant: &Grant) -> (Inputs, Outputs) {
    match interaction(document, KEY, grant) {
        Interaction::Bidirectional(call) => call.start(),
        other => panic!("expected bidirectional, got {other:?}"),
    }
}

fn expect_value(event: Event, expected: &JsonValue) {
    match event {
        Event::Output(value) => assert_eq!(
            value.semantic_eq(expected),
            Some(true),
            "output {} is not {}",
            value.text(),
            expected.text()
        ),
        other => panic!("expected output {}, got {other:?}", expected.text()),
    }
}
fn expect_note(event: Event, text: &str) {
    expect_value(event, &note_value(text));
}
fn expect_completed(event: Event) {
    assert!(
        matches!(event, Event::Completed),
        "expected completion, got {event:?}"
    );
}
fn failure(event: Event) -> Failure {
    match event {
        Event::Failed(failure) => failure,
        other => panic!("expected a failure, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Demand opens the RPC; authorization and start open nothing.

#[tokio::test]
async fn authorized_start_opens_nothing_until_output_demand() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());
    let grant = peer.grant();

    let (mut inputs, mut outputs) = exchange(&document, &grant);
    settle().await;
    assert_eq!(peer.counts(), (0, 0), "authorize and start are lazy");

    // Demand alone dispatches, with input open and nothing sent.
    expect_note(bounded(outputs.next()).await, GREETING);
    assert_eq!(peer.counts(), (1, 1));
    assert!(
        peer.take_received().is_empty(),
        "nothing sent for the greeting"
    );
    bounded(inputs.send(&note_value("a")))
        .await
        .expect("queued");
    expect_note(bounded(outputs.next()).await, "a");
    inputs.close().expect("half-close");
    expect_completed(bounded(outputs.next()).await);
    // The repeated terminal opens nothing more.
    expect_completed(bounded(outputs.next()).await);
    assert_eq!(peer.end().await, End::Eof);
    assert_eq!(peer.take_received(), ["a"]);
    assert_eq!(peer.take_authorization(), [Some(TOKEN.to_owned())]);

    // The explicit attempt path authorizes first and defers dispatch the same way.
    let (resolved, attempted) = bounded(GrpcBinding::attempt(
        &document.binding(KEY).expect("key"),
        &grant,
    ))
    .await
    .expect("attempted");
    assert_eq!(resolved.key(), KEY);
    let (inputs, mut outputs) = match attempted {
        Interaction::Bidirectional(call) => call.start(),
        other => panic!("expected bidirectional, got {other:?}"),
    };
    settle().await;
    assert_eq!(peer.counts(), (1, 1));
    expect_note(bounded(outputs.next()).await, GREETING);
    assert_eq!(peer.counts(), (2, 2));
    // Abandoning unclosed input after demand still resets, never half-closes.
    drop(inputs);
    assert_eq!(
        failure(bounded(outputs.next()).await),
        Failure::Local(LocalFailure::InputAbandoned)
    );
    assert_eq!(peer.end().await, GIVEN_UP);
    assert!(peer.take_received().is_empty());
    assert_eq!(peer.take_authorization(), [Some(TOKEN.to_owned())]);
}

#[tokio::test]
async fn demand_invents_no_message_for_a_peer_that_reads_first() {
    let mut peer = Peer::start().await;
    peer.script(Script::ReadFirst);
    let document = document(peer.addr.port());

    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    assert!(
        quiet(outputs.next()).await,
        "the peer is silent until it reads"
    );
    assert_eq!(peer.counts(), (1, 1), "demand opened the RPC");
    assert!(peer.take_received().is_empty(), "and sent no message");
    // The dropped read lost nothing: the echo of the first value is the next output.
    bounded(inputs.send(&note_value("a")))
        .await
        .expect("queued");
    expect_note(bounded(outputs.next()).await, "a");
    inputs.close().expect("half-close");
    expect_completed(bounded(outputs.next()).await);
    assert_eq!(peer.end().await, End::Eof);
    assert_eq!(peer.take_received(), ["a"]);
    assert_eq!(peer.counts(), (1, 1));
}

// ---------------------------------------------------------------------------
// A first value held before demand is decided before dispatch (GRPC-P-03).

#[tokio::test]
async fn a_first_value_held_before_demand_is_decided_before_dispatch() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());

    // Malformed: refused, nothing opened, and the refusal is final.
    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    let sent = bounded(inputs.send(&json(MALFORMED))).await;
    assert!(matches!(sent, Err(SendError::Refused(_))), "{sent:?}");
    for _ in 0..2 {
        let refused = failure(bounded(outputs.next()).await);
        assert!(
            matches!(refused, Failure::Refused(Refusal::Input(_))),
            "{refused:?}"
        );
    }
    assert_eq!(
        bounded(inputs.send(&note_value("a"))).await,
        Err(SendError::Closed)
    );
    assert_eq!(inputs.close(), Err(SendError::Closed));

    // Over the grant's message bound: refused the same way.
    let bounded_grant = peer.grant().with_max_message_bytes(BOUND);
    let (mut inputs, mut outputs) = exchange(&document, &bounded_grant);
    let sent = bounded(inputs.send(&note_value(&"n".repeat(LONG)))).await;
    assert!(matches!(sent, Err(SendError::RefusedBound(_))), "{sent:?}");
    let refused = failure(bounded(outputs.next()).await);
    assert!(
        matches!(refused, Failure::Refused(Refusal::InputBound(_))),
        "{refused:?}"
    );

    settle().await;
    assert_eq!(peer.counts(), (0, 0), "no connection, no RPC");
    assert!(
        peer.take_authorization().is_empty(),
        "the credential never left"
    );

    // A valid held value dispatches with it; the greeting still precedes its echo.
    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    bounded(inputs.send(&note_value("a")))
        .await
        .expect("queued");
    expect_note(bounded(outputs.next()).await, GREETING);
    expect_note(bounded(outputs.next()).await, "a");
    inputs.close().expect("half-close");
    expect_completed(bounded(outputs.next()).await);
    assert_eq!(peer.end().await, End::Eof);
    assert_eq!(peer.take_received(), ["a"]);

    // A close held before demand dispatches zero messages.
    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    inputs.close().expect("closed");
    expect_note(bounded(outputs.next()).await, GREETING);
    expect_completed(bounded(outputs.next()).await);
    assert_eq!(peer.end().await, End::Eof);
    assert!(peer.take_received().is_empty(), "no message was made up");
    assert_eq!(peer.counts(), (2, 2));
}

// ---------------------------------------------------------------------------
// After demand, a bad value is a later value: one cancellation, a reset, no replay.

#[tokio::test]
async fn after_demand_a_bad_value_cancels_once_and_resets() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());

    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    expect_note(bounded(outputs.next()).await, GREETING);
    let sent = bounded(inputs.send(&json(MALFORMED))).await;
    assert!(matches!(sent, Err(SendError::Rejected(_))), "{sent:?}");
    let rejected = failure(bounded(outputs.next()).await);
    assert!(
        matches!(rejected, Failure::Local(LocalFailure::InputRejected(_))),
        "{rejected:?}"
    );
    assert_eq!(peer.end().await, GIVEN_UP, "never a half-close");
    assert_eq!(
        bounded(inputs.send(&note_value("late"))).await,
        Err(SendError::Closed)
    );

    let bounded_grant = peer.grant().with_max_message_bytes(BOUND);
    let (mut inputs, mut outputs) = exchange(&document, &bounded_grant);
    expect_note(bounded(outputs.next()).await, GREETING);
    let sent = bounded(inputs.send(&note_value(&"n".repeat(LONG)))).await;
    assert!(matches!(sent, Err(SendError::RejectedBound(_))), "{sent:?}");
    let rejected = failure(bounded(outputs.next()).await);
    assert!(
        matches!(rejected, Failure::Local(LocalFailure::InputBound(_))),
        "{rejected:?}"
    );
    assert_eq!(peer.end().await, GIVEN_UP);

    settle().await;
    assert!(peer.take_received().is_empty(), "nothing rejected was sent");
    assert_eq!(
        peer.counts(),
        (2, 2),
        "one RPC per invocation, none replayed"
    );
    assert_eq!(peer.take_authorization(), vec![Some(TOKEN.to_owned()); 2]);
}

// ---------------------------------------------------------------------------
// Between the two: dispatched on demand, the greeting not yet sent. The value is the
// first the caller offers, but dispatch has happened, so it is `Rejected` and cancels
// as after the greeting, never `Refused` as before demand. The peer's barrier, not
// timing, places the value in this window.

/// Offers `bad` as the first value while the peer holds the RPC under `script`, with an
/// output read pending. Checks everything but the error's kind and returns the send's
/// error and the terminal. The greeting is never released.
async fn first_value_while_held(
    script: Script,
    limit: Option<usize>,
    bad: &JsonValue,
) -> (SendError, Failure) {
    let mut peer = Peer::start().await;
    peer.script(script);
    let document = document(peer.addr.port());
    let grant = match limit {
        Some(limit) => peer.grant().with_max_message_bytes(limit),
        None => peer.grant(),
    };

    let (mut inputs, mut outputs) = exchange(&document, &grant);
    peer.demand_until_held(&mut outputs).await;
    // Dispatch is confirmed by the peer, credential included, before the value exists.
    assert_eq!(peer.counts(), (1, 1), "{script:?}");
    assert_eq!(peer.take_authorization(), [Some(TOKEN.to_owned())]);

    // The first event the caller ever sees is the terminal, and it wakes the read.
    let both = async { tokio::join!(outputs.next(), inputs.send(bad)) };
    let (event, sent) = bounded(both).await;
    let terminal = failure(event);
    let error = sent.expect_err("not queued");
    assert_eq!(failure(bounded(outputs.next()).await), terminal, "final");
    assert_eq!(
        peer.end().await,
        GIVEN_UP,
        "{script:?}: reset while held, never a half-close"
    );
    assert_eq!(
        bounded(inputs.send(&note_value("late"))).await,
        Err(SendError::Closed)
    );
    assert_eq!(inputs.close(), Err(SendError::Closed));

    settle().await;
    assert!(peer.take_received().is_empty(), "no request message");
    assert_eq!(peer.counts(), (1, 1), "{script:?}: none replayed");
    assert!(
        peer.take_authorization().is_empty(),
        "the credential was used once"
    );
    (error, terminal)
}

async fn a_bad_first_value_while_held_cancels(script: Script) {
    let (error, terminal) = first_value_while_held(script, None, &json(MALFORMED)).await;
    assert!(matches!(error, SendError::Rejected(_)), "{error:?}");
    assert!(
        matches!(terminal, Failure::Local(LocalFailure::InputRejected(_))),
        "{terminal:?}"
    );

    let long = note_value(&"n".repeat(LONG));
    let (error, terminal) = first_value_while_held(script, Some(BOUND), &long).await;
    assert!(matches!(error, SendError::RejectedBound(_)), "{error:?}");
    assert!(
        matches!(terminal, Failure::Local(LocalFailure::InputBound(_))),
        "{terminal:?}"
    );
}

#[tokio::test]
async fn a_bad_first_value_before_the_greeting_cancels_once_and_resets() {
    a_bad_first_value_while_held_cancels(Script::HoldGreeting).await;
}

/// The same with the call still waiting for response headers.
#[tokio::test]
async fn a_bad_first_value_before_response_headers_cancels_once_and_resets() {
    a_bad_first_value_while_held_cancels(Script::HoldHeaders).await;
}

/// The control: with no bad value, each held exchange greets on release and completes.
#[tokio::test]
async fn a_held_exchange_greets_once_released() {
    for script in [Script::HoldGreeting, Script::HoldHeaders] {
        let mut peer = Peer::start().await;
        peer.script(script);
        let document = document(peer.addr.port());

        let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
        peer.demand_until_held(&mut outputs).await;
        peer.release();
        expect_note(bounded(outputs.next()).await, GREETING);
        bounded(inputs.send(&note_value("a")))
            .await
            .expect("queued");
        expect_note(bounded(outputs.next()).await, "a");
        inputs.close().expect("half-close");
        expect_completed(bounded(outputs.next()).await);
        assert_eq!(peer.end().await, End::Eof, "{script:?}");
        assert_eq!(peer.take_received(), ["a"]);
        assert_eq!(peer.counts(), (1, 1));
        assert_eq!(peer.take_authorization(), [Some(TOKEN.to_owned())]);
    }
}

// ---------------------------------------------------------------------------
// Ordinary half-close and explicit cancellation.

#[tokio::test]
async fn half_close_and_cancellation_around_demand() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());

    // Half-close after demand with no value: a clean EOF.
    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    expect_note(bounded(outputs.next()).await, GREETING);
    inputs.close().expect("half-close");
    expect_completed(bounded(outputs.next()).await);
    assert_eq!(peer.end().await, End::Eof);

    // Cancel after demand: a reset.
    let (inputs, mut outputs) = exchange(&document, &peer.grant());
    expect_note(bounded(outputs.next()).await, GREETING);
    outputs.cancel();
    assert_eq!(
        failure(bounded(outputs.next()).await),
        Failure::Local(LocalFailure::Cancelled)
    );
    assert_eq!(peer.end().await, GIVEN_UP);
    drop(inputs);

    // Cancel before demand: nothing is ever opened, by either handle.
    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    outputs.cancel();
    assert_eq!(
        failure(bounded(outputs.next()).await),
        Failure::Local(LocalFailure::Cancelled)
    );
    assert_eq!(
        bounded(inputs.send(&note_value("a"))).await,
        Err(SendError::Ended)
    );
    assert_eq!(inputs.close(), Err(SendError::Closed));

    // Dropping the outputs before demand cancels the same way.
    let (mut inputs, outputs) = exchange(&document, &peer.grant());
    drop(outputs);
    assert_eq!(inputs.close(), Err(SendError::Ended));

    settle().await;
    assert!(peer.take_received().is_empty());
    assert_eq!(peer.counts(), (2, 2));
}

// ---------------------------------------------------------------------------
// Early and late failure while input is open.

#[tokio::test]
async fn early_and_late_failure_with_input_open() {
    let mut peer = Peer::start().await;
    let document = document(peer.addr.port());

    // Refused by the peer before it reads or sends: its status, code only.
    peer.script(Script::Deny);
    let (inputs, mut outputs) = exchange(&document, &peer.grant());
    for _ in 0..2 {
        assert!(matches!(
            failure(bounded(outputs.next()).await),
            Failure::Status {
                code: Code::PermissionDenied,
                ..
            }
        ));
    }
    drop(inputs);

    // Ended by the peer after the greeting, without reading: the greeting stands.
    peer.script(Script::GreetThenAbort);
    let (inputs, mut outputs) = exchange(&document, &peer.grant());
    expect_note(bounded(outputs.next()).await, GREETING);
    assert!(matches!(
        failure(bounded(outputs.next()).await),
        Failure::Status {
            code: Code::Aborted,
            ..
        }
    ));
    drop(inputs);

    // Late failure after the greeting and an echo: both outputs stand.
    peer.script(Script::Greet);
    let (mut inputs, mut outputs) = exchange(&document, &peer.grant());
    expect_note(bounded(outputs.next()).await, GREETING);
    bounded(inputs.send(&note_value("a")))
        .await
        .expect("queued");
    expect_note(bounded(outputs.next()).await, "a");
    bounded(inputs.send(&note_value("fail")))
        .await
        .expect("queued");
    assert!(matches!(
        failure(bounded(outputs.next()).await),
        Failure::Status {
            code: Code::FailedPrecondition,
            ..
        }
    ));
    assert_eq!(peer.end().await, End::Failed);

    settle().await;
    assert_eq!(peer.take_received(), ["a", "fail"]);
    assert_eq!(peer.counts(), (3, 3));
    assert_eq!(peer.take_authorization(), vec![Some(TOKEN.to_owned()); 3]);
}

// ---------------------------------------------------------------------------
// The deadline runs from dispatch, which demand causes.

#[tokio::test]
async fn the_deadline_runs_from_demand_not_from_start() {
    let peer = Peer::start().await;
    let document = document(peer.addr.port());
    let short = grant(peer.addr, Duration::from_millis(300));

    let (_inputs, mut outputs) = exchange(&document, &short);
    // Longer than the deadline, before any demand: nothing is running yet.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(peer.counts(), (0, 0));
    expect_note(bounded(outputs.next()).await, GREETING);
    // Idle after the greeting: the deadline, counted from demand, ends it.
    let event = bounded(outputs.next()).await;
    assert!(
        matches!(
            &event,
            Event::Failed(Failure::Local(LocalFailure::DeadlineElapsed))
                | Event::Failed(Failure::Status {
                    code: Code::DeadlineExceeded | Code::Cancelled,
                    ..
                })
        ),
        "expected the deadline to end the exchange, got {event:?}"
    );
    assert_eq!(peer.counts(), (1, 1));
}

// ---------------------------------------------------------------------------
// The other shapes keep their dispatch.

#[tokio::test]
async fn client_streaming_and_unary_keep_their_dispatch() {
    let peer = Peer::start().await;
    let document = document(peer.addr.port());

    // Client streaming: output demand alone opens nothing.
    let Interaction::ClientStreaming(call) = interaction(&document, "collect.rpc", &peer.grant())
    else {
        panic!("expected client-streaming");
    };
    let (mut inputs, mut outputs) = call.start();
    assert!(quiet(outputs.next()).await, "no dispatch on demand");
    settle().await;
    assert_eq!(peer.counts(), (0, 0));
    let sent = bounded(inputs.send(&json(MALFORMED))).await;
    assert!(matches!(sent, Err(SendError::Refused(_))), "{sent:?}");
    let refused = failure(bounded(outputs.next()).await);
    assert!(
        matches!(refused, Failure::Refused(Refusal::Input(_))),
        "{refused:?}"
    );
    settle().await;
    assert_eq!(peer.counts(), (0, 0));

    let Interaction::ClientStreaming(call) = interaction(&document, "collect.rpc", &peer.grant())
    else {
        panic!("expected client-streaming");
    };
    let (mut inputs, mut outputs) = call.start();
    bounded(inputs.send(&note_value("a")))
        .await
        .expect("queued");
    inputs.close().expect("half-close");
    expect_value(bounded(outputs.next()).await, &json(r#"{"count":1}"#));
    expect_completed(bounded(outputs.next()).await);

    // Unary: dispatched by `start`.
    let Interaction::Unary(call) = interaction(&document, "lookup.rpc", &peer.grant()) else {
        panic!("expected unary");
    };
    let mut outputs = call
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    expect_value(bounded(outputs.next()).await, &json(r#"{"count":7}"#));
    expect_completed(bounded(outputs.next()).await);

    assert_eq!(peer.take_received(), ["a"]);
    assert_eq!(peer.counts(), (2, 2));
}
