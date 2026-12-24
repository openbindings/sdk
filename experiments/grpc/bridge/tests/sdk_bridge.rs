//! The same OBI, the same adapter and the same loopback server, reached twice: once
//! directly through `grpc_kind_trial` and once through the SDK's
//! `DefaultOperationInvoker` delegating to [`Bridge`]. Every wait is bounded.
//! A successful send is queue acceptance only; server receipt is observed solely
//! through the server's own records (call counts and how each exchange ended).
use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use grpc_kind_trial::{
    Bidirectional, ClientStreaming, Code, Event, Failure, Grant, GrpcBinding, Interaction,
    LocalFailure, Unary,
};
use grpc_sdk_bridge_trial::{AdapterOutcome, Bridge, Host, Reach};
use h2::Reason;
use openbindings::{ConformantDocument, JsonValue, validate_document};
use openbindings_invocation::{
    CancellationToken, DefaultOperationInvoker, InvocationControl, InvocationError,
    InvocationOutput, OperationAddress, OperationRequest, OutputEvent,
};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::{
    Stream,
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
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Synthetic server: the adapter's loopback server, minus header capture.

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

struct StockService {
    calls: Arc<AtomicUsize>,
    exchange_ends: mpsc::UnboundedSender<&'static str>,
}

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match request.into_inner().sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            _ => Err(Status::not_found("unknown sku")),
        }
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if request.into_inner().sku != "tea" {
            return Err(Status::not_found("unknown sku"));
        }
        let levels = [Ok(StockLevel { count: 7 }), Ok(StockLevel { count: 8 })];
        Ok(Response::new(Box::pin(tokio_stream::iter(levels))))
    }

    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut notes = request.into_inner();
        let mut count = 0;
        while notes.message().await?.is_some() {
            count += 1;
        }
        Ok(Response::new(StockLevel { count }))
    }

    type ExchangeStream = Replies<Note>;

    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut notes = request.into_inner();
        let ends = self.exchange_ends.clone();
        let (replies, outgoing) = mpsc::channel(4);
        tokio::spawn(async move {
            let end = loop {
                match notes.message().await {
                    Ok(Some(note)) if note.text == "fail" => {
                        let _ = replies
                            .send(Err(Status::failed_precondition("fail requested")))
                            .await;
                        break "failed";
                    }
                    Ok(Some(note)) => {
                        if replies.send(Ok(note)).await.is_err() {
                            break "response-closed";
                        }
                    }
                    Ok(None) => break "half-closed",
                    Err(status) if reset(&status) == Some(Reason::CANCEL) => break "cancelled",
                    Err(_) => break "reset",
                }
            };
            let _ = ends.send(end);
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(outgoing))))
    }
}

struct Loopback {
    addr: SocketAddr,
    calls: Arc<AtomicUsize>,
    exchange_ends: mpsc::UnboundedReceiver<&'static str>,
}

impl Loopback {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let (ends, exchange_ends) = mpsc::unbounded_channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let service = StockService {
            calls: calls.clone(),
            exchange_ends: ends,
        };
        tokio::spawn(
            Server::builder()
                .add_service(Telling(StockServer::new(service)))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        Self {
            addr,
            calls,
            exchange_ends,
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    /// Exactly the listener's loopback address, plaintext from the `grpc://` scheme.
    fn grant(&self) -> Grant {
        Grant::new(self.addr, DEADLINE).expect("loopback grant")
    }
    /// The same limits for the bridge.
    fn host(&self) -> Host {
        Host::new(Reach::Only(self.addr), DEADLINE)
    }
    /// How the server saw the next exchange end: its own record, not the client's.
    async fn exchange_end(&mut self) -> &'static str {
        bounded(self.exchange_ends.recv())
            .await
            .expect("server running")
    }
}

// ---------------------------------------------------------------------------
// Helpers

async fn bounded<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(WAIT, future)
        .await
        .expect("bounded wait elapsed")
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

fn by_name(document: &ConformantDocument, operation: &str) -> OperationRequest {
    OperationRequest::operation(document.clone(), operation)
}

// Direct adapter side.

fn interaction(document: &ConformantDocument, key: &str, grant: &Grant) -> Interaction {
    GrpcBinding::resolve(&document.binding(key).expect("binding key"))
        .expect("resolves")
        .authorize(grant)
        .expect("authorized")
}
fn unary(document: &ConformantDocument, grant: &Grant) -> Unary {
    match interaction(document, "lookup.rpc", grant) {
        Interaction::Unary(call) => call,
        other => panic!("expected unary, got {other:?}"),
    }
}
fn client_streaming(document: &ConformantDocument, grant: &Grant) -> ClientStreaming {
    match interaction(document, "collect.rpc", grant) {
        Interaction::ClientStreaming(call) => call,
        other => panic!("expected client-streaming, got {other:?}"),
    }
}
fn bidirectional(document: &ConformantDocument, grant: &Grant) -> Bidirectional {
    match interaction(document, "exchange.rpc", grant) {
        Interaction::Bidirectional(call) => call,
        other => panic!("expected bidirectional, got {other:?}"),
    }
}
fn direct_output(event: Event) -> String {
    match event {
        Event::Output(value) => value.text().to_string(),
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

/// The next event, skipping `InputClosed`: the bridge emits it only for the
/// zero-or-one-input shapes, after taking their input.
async fn next_event<F>(output: &mut InvocationOutput<F>) -> Option<OutputEvent>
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
/// The binding the operation invoker selected (first frame) and the first other event.
async fn first_event<F>(output: &mut InvocationOutput<F>) -> (Option<String>, Option<OutputEvent>)
where
    F: Future<Output = Result<(), InvocationError>>,
{
    let frame = bounded(output.next_frame()).await.expect("a first frame");
    match frame.event {
        OutputEvent::InputClosed => (frame.binding, next_event(output).await),
        event => (frame.binding, Some(event)),
    }
}
fn sdk_output(event: Option<OutputEvent>) -> String {
    match event {
        Some(OutputEvent::Output(value)) => value.text().to_string(),
        other => panic!("expected SDK output, got {other:?}"),
    }
}
fn sdk_error(event: Option<OutputEvent>) -> InvocationError {
    match event {
        Some(OutputEvent::Error(error)) => error,
        other => panic!("expected SDK error, got {other:?}"),
    }
}
fn sdk_complete(event: Option<OutputEvent>) {
    assert!(
        matches!(event, Some(OutputEvent::Complete)),
        "expected completion, got {event:?}"
    );
}
fn encoded(error: &InvocationError) -> String {
    error.to_json().expect("encodes").text().into_owned()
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
// Selection, delegation and identity

#[tokio::test]
async fn operation_selection_delegates_unary_and_matches_direct() {
    let server = Loopback::start().await;
    let document = document(server.addr.port());

    let mut direct = unary(&document, &server.grant())
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    let expected = direct_output(bounded(direct.next()).await);
    assert!(matches!(bounded(direct.next()).await, Event::Completed));

    let invoker = DefaultOperationInvoker::new(Bridge::new(server.host()));
    // The SDK selects through CanActOnKind alone; the operation has one binding.
    let selected = invoker
        .select(
            &document,
            &OperationAddress::Operation {
                name: "lookup".into(),
                selection: None,
            },
        )
        .expect("selected");
    assert_eq!(selected.key(), "lookup.rpc");

    let call = invoker
        .invoke(by_name(&document, "lookup"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    bounded(input.send(json(r#"{"sku":"tea"}"#)))
        .await
        .expect("accepted");
    input.close();
    let (binding, event) = first_event(&mut output).await;
    assert_eq!(binding.as_deref(), Some("lookup.rpc"));
    // The same exact value text as the direct call.
    assert_eq!(sdk_output(event), expected);
    sdk_complete(next_event(&mut output).await);
    assert_eq!(control.undelivered_inputs(), Some(0));
    assert_eq!(server.calls(), 2);

    // Graceful end of input with no value is the adapter's absent input (empty
    // message); the server's NOT_FOUND stays a local diagnostic.
    let mut absent = unary(&document, &server.grant())
        .start(None)
        .expect("dispatched");
    let direct = direct_failure(bounded(absent.next()).await);
    assert!(matches!(
        direct,
        Failure::Status {
            code: Code::NotFound,
            ..
        }
    ));
    let call = invoker
        .invoke(by_name(&document, "lookup"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    input.close();
    let error = sdk_error(next_event(&mut output).await);
    assert_eq!(encoded(&error), r#"{"code":"openbindings.grpc.status"}"#);
    assert_eq!(diagnostic(&control), AdapterOutcome::Failed(direct));
    assert!(bounded(output.next()).await.is_none());
    assert_eq!(server.calls(), 4);
}

#[tokio::test]
async fn explicit_authority_mismatch_is_refused_before_dispatch() {
    let server = Loopback::start().await;
    let document = document(server.addr.port());
    let other = SocketAddr::from(([127, 0, 0, 1], server.addr.port().wrapping_add(1)));
    let grant = Grant::new(other, DEADLINE).expect("grant");

    let direct = GrpcBinding::resolve(&document.binding("lookup.rpc").expect("key"))
        .expect("resolves")
        .authorize(&grant)
        .expect_err("refused");

    let invoker =
        DefaultOperationInvoker::new(Bridge::new(Host::new(Reach::Only(other), DEADLINE)));
    let call = invoker
        .invoke(by_name(&document, "lookup"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    // No input is sent: the refusal precedes input consumption.
    let (_input, mut output) = call.split();
    let (binding, event) = first_event(&mut output).await;
    assert_eq!(binding.as_deref(), Some("lookup.rpc"));
    assert_eq!(encoded(&sdk_error(event)), r#"{"code":"ERR_REFUSED"}"#);
    assert_eq!(diagnostic(&control), AdapterOutcome::Refused(direct));
    assert_eq!(server.calls(), 0);
}

// ---------------------------------------------------------------------------
// Bidirectional interleaving and lifecycle

#[tokio::test]
async fn bidirectional_reply_arrives_before_the_next_input() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port());

    let (mut inputs, mut outputs) = bidirectional(&document, &server.grant()).start();
    let mut expected = Vec::new();
    for text in ["a", "b"] {
        bounded(inputs.send(&json(&format!(r#"{{"text":"{text}"}}"#))))
            .await
            .expect("queued");
        expected.push(direct_output(bounded(outputs.next()).await));
    }
    inputs.close().expect("closed");
    assert!(matches!(bounded(outputs.next()).await, Event::Completed));
    assert_eq!(server.exchange_end().await, "half-closed");

    let invoker = DefaultOperationInvoker::new(Bridge::new(server.host()));
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    let mut bridged = Vec::new();
    for text in ["a", "b"] {
        // Each reply is read while SDK input is still open, before the next send.
        bounded(input.send(json(&format!(r#"{{"text":"{text}"}}"#))))
            .await
            .expect("accepted");
        bridged.push(sdk_output(next_event(&mut output).await));
    }
    assert!(!input.is_closed());
    input.close();
    sdk_complete(next_event(&mut output).await);
    assert_eq!(bridged, expected);
    assert_eq!(control.undelivered_inputs(), Some(0));
    assert_eq!(server.exchange_end().await, "half-closed");
}

#[tokio::test]
async fn empty_half_close_matches_direct() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port());
    let invoker = DefaultOperationInvoker::new(Bridge::new(server.host()));

    // Client-streaming: zero request messages, one response.
    let (mut inputs, mut outputs) = client_streaming(&document, &server.grant()).start();
    inputs.close().expect("closed");
    let expected = direct_output(bounded(outputs.next()).await);
    assert!(matches!(bounded(outputs.next()).await, Event::Completed));
    let (mut input, mut output) = invoker
        .invoke(by_name(&document, "collect"), CancellationToken::new())
        .expect("admitted")
        .split();
    input.close();
    assert_eq!(sdk_output(next_event(&mut output).await), expected);
    sdk_complete(next_event(&mut output).await);

    // Bidirectional: the server sees a half-close either way.
    let (mut inputs, mut outputs) = bidirectional(&document, &server.grant()).start();
    inputs.close().expect("closed");
    assert!(matches!(bounded(outputs.next()).await, Event::Completed));
    assert_eq!(server.exchange_end().await, "half-closed");
    let (mut input, mut output) = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted")
        .split();
    input.close();
    sdk_complete(next_event(&mut output).await);
    assert_eq!(server.exchange_end().await, "half-closed");
}

#[tokio::test]
async fn late_failure_keeps_earlier_output() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port());

    let (mut inputs, mut outputs) = bidirectional(&document, &server.grant()).start();
    bounded(inputs.send(&json(r#"{"text":"a"}"#)))
        .await
        .expect("queued");
    let expected = direct_output(bounded(outputs.next()).await);
    bounded(inputs.send(&json(r#"{"text":"fail"}"#)))
        .await
        .expect("queued");
    let direct = direct_failure(bounded(outputs.next()).await);
    assert!(matches!(
        direct,
        Failure::Status {
            code: Code::FailedPrecondition,
            ..
        }
    ));
    assert_eq!(server.exchange_end().await, "failed");

    let invoker = DefaultOperationInvoker::new(Bridge::new(server.host()));
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    bounded(input.send(json(r#"{"text":"a"}"#)))
        .await
        .expect("accepted");
    assert_eq!(sdk_output(next_event(&mut output).await), expected);
    bounded(input.send(json(r#"{"text":"fail"}"#)))
        .await
        .expect("accepted");
    let error = sdk_error(next_event(&mut output).await);
    assert_eq!(encoded(&error), r#"{"code":"openbindings.grpc.status"}"#);
    assert_eq!(diagnostic(&control), AdapterOutcome::Failed(direct));
    // The SDK ends the frame sequence; the adapter instead repeats its terminal.
    assert!(bounded(output.next()).await.is_none());
    assert_eq!(server.exchange_end().await, "failed");
}

#[tokio::test]
async fn cancel_and_output_drop_reset_rather_than_half_close() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port());

    let (mut inputs, mut outputs) = bidirectional(&document, &server.grant()).start();
    bounded(inputs.send(&json(r#"{"text":"a"}"#)))
        .await
        .expect("queued");
    let expected = direct_output(bounded(outputs.next()).await);
    outputs.cancel();
    assert_eq!(
        direct_failure(bounded(outputs.next()).await),
        Failure::Local(LocalFailure::Cancelled)
    );
    assert_eq!(server.exchange_end().await, "cancelled");
    drop(inputs);

    let invoker = DefaultOperationInvoker::new(Bridge::new(server.host()));

    // SDK cancellation: the provider future, holding the adapter handles, is dropped
    // at the next output poll, and the adapter cancels its RPC.
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    bounded(input.send(json(r#"{"text":"a"}"#)))
        .await
        .expect("accepted");
    assert_eq!(sdk_output(next_event(&mut output).await), expected);
    control.cancel();
    assert_eq!(
        encoded(&sdk_error(next_event(&mut output).await)),
        r#"{"code":"ERR_CANCELLED"}"#
    );
    assert_eq!(server.exchange_end().await, "cancelled");
    drop(input);

    // Dropping the SDK output handle cancels the same way.
    let (mut input, mut output) = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted")
        .split();
    bounded(input.send(json(r#"{"text":"a"}"#)))
        .await
        .expect("accepted");
    assert_eq!(sdk_output(next_event(&mut output).await), expected);
    drop(output);
    assert_eq!(server.exchange_end().await, "cancelled");
    drop(input);
}

/// Only `close` finishes input, on both sides. Dropping open adapter `Inputs` resets
/// the RPC (`InputAbandoned`). Dropping an open SDK input cancels the attempt, which
/// drops the adapter's handles, so the server sees a reset there too.
#[tokio::test]
async fn dropping_unclosed_input_resets_the_call_directly_and_through_the_sdk() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port());

    let (mut inputs, mut outputs) = bidirectional(&document, &server.grant()).start();
    bounded(inputs.send(&json(r#"{"text":"a"}"#)))
        .await
        .expect("queued");
    let expected = direct_output(bounded(outputs.next()).await);
    drop(inputs);
    assert_eq!(
        direct_failure(bounded(outputs.next()).await),
        Failure::Local(LocalFailure::InputAbandoned)
    );
    assert_eq!(server.exchange_end().await, "cancelled");

    let invoker = DefaultOperationInvoker::new(Bridge::new(server.host()));
    let call = invoker
        .invoke(by_name(&document, "exchange"), CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    bounded(input.send(json(r#"{"text":"a"}"#)))
        .await
        .expect("accepted");
    assert_eq!(sdk_output(next_event(&mut output).await), expected);
    drop(input);
    assert_eq!(
        encoded(&sdk_error(next_event(&mut output).await)),
        r#"{"code":"ERR_CANCELLED"}"#
    );
    assert_eq!(server.exchange_end().await, "cancelled");
    // The SDK settled the attempt, not the adapter, so there is no adapter outcome.
    assert!(control.diagnostic().is_none());
}
