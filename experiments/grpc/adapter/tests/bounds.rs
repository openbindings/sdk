//! The grant's message bound as a local decision. One
//! synthetic loopback server on 127.0.0.1 serves `local.b1.Stock` and a scripted `v1`
//! reflection service. It counts accepted TCP connections, and counts every RPC and
//! reflection stream in an interceptor that runs before any body is read, so traffic
//! is seen even when no handler runs. Each local overflow sits beside a genuine
//! `OUT_OF_RANGE` that the server sends under the same bound.
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use grpc_kind_trial::{
    Code, Event, Failure, Grant, GrpcBinding, Inputs, Interaction, LocalFailure, MessageBound,
    Outputs, ReflectionFailure, ReflectionVersion, Refusal, ResolveError, SendError,
};
use h2::Reason;
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost::Message as _;
use prost_types::FileDescriptorProto;
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::{
    Stream, StreamExt as _,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{Request, Response, Status, Streaming, codegen::InterceptedService, transport::Server};
use tonic_reflection::pb::v1::{
    FileDescriptorResponse, ServerReflectionRequest, ServerReflectionResponse,
    server_reflection_request::MessageRequest,
    server_reflection_response::MessageResponse,
    server_reflection_server::{ServerReflection, ServerReflectionServer},
};

#[path = "input_end/mod.rs"]
mod input_end;
use input_end::{Telling, reset};

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
const LOCATION_ONLY: &str = include_str!("fixtures/stock.reflect.obi.json");
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
/// The grant's bound. An `Item` or `Note` carrying `n < 128` bytes of text encodes to
/// `n + 2` bytes, so `AT` bytes of text is exactly the bound and `OVER` is one more.
const BOUND: usize = 32;
const AT: usize = BOUND - 2;
const OVER: usize = AT + 1;
const OVER_BOUND: MessageBound = MessageBound {
    size: BOUND + 1,
    limit: BOUND,
};
/// The text the server answers `big` with.
const LARGE: usize = 64;

// ---------------------------------------------------------------------------
// Synthetic server and probe

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

struct StockService {
    ends: mpsc::UnboundedSender<&'static str>,
}

/// The sku's length, or a genuine `OUT_OF_RANGE` for `range`.
fn level(item: &Item) -> Result<StockLevel, Status> {
    match item.sku.as_str() {
        "range" => Err(Status::out_of_range("synthetic")),
        sku => Ok(StockLevel {
            count: i32::try_from(sku.len()).expect("a short sku"),
        }),
    }
}

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        level(&request.into_inner()).map(Response::new)
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        let level = level(&request.into_inner());
        Ok(Response::new(Box::pin(tokio_stream::once(level))))
    }

    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        let mut notes = request.into_inner();
        let mut count = 0;
        while notes.message().await?.is_some() {
            count += 1;
        }
        Ok(Response::new(StockLevel { count }))
    }

    type ExchangeStream = Replies<Note>;

    /// Echo each note, except: `edge` is answered exactly at the bound, `big` over it,
    /// and `range` with a genuine `OUT_OF_RANGE` status.
    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        let mut notes = request.into_inner();
        let ends = self.ends.clone();
        let (replies, outgoing) = mpsc::channel(4);
        tokio::spawn(async move {
            let end = loop {
                let reply = match notes.message().await {
                    Ok(Some(Note { text })) => match text.as_str() {
                        "edge" => Ok(Note {
                            text: "x".repeat(AT),
                        }),
                        "big" => Ok(Note {
                            text: "x".repeat(LARGE),
                        }),
                        "range" => Err(Status::out_of_range("synthetic")),
                        _ => Ok(Note { text: text.clone() }),
                    },
                    Ok(None) => break "half-closed",
                    Err(status) if reset(&status) == Some(Reason::CANCEL) => break "cancelled",
                    Err(_) => break "reset",
                };
                let failed = reply.is_err();
                if replies.send(reply).await.is_err() {
                    break "response-closed";
                }
                if failed {
                    break "failed";
                }
            };
            let _ = ends.send(end);
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(outgoing))))
    }
}

/// How the scripted reflection service answers. Up to its last request, which is the
/// follow-up for `b.proto` unless said otherwise, it answers in full.
#[derive(Clone, Copy)]
enum Last {
    /// The same status, for the bound service itself.
    RangeAtOnce,
    /// A genuine `OUT_OF_RANGE` stream status.
    Range,
    /// An ordinary answer that only the client's bound refuses.
    Big,
}

struct Scripted {
    last: Last,
}

#[tonic::async_trait]
impl ServerReflection for Scripted {
    type ServerReflectionInfoStream = ReceiverStream<Result<ServerReflectionResponse, Status>>;

    /// The symbol is answered with `a.proto`, which imports `b.proto`; the request for
    /// `b.proto` is answered as `last` says.
    async fn server_reflection_info(
        &self,
        request: Request<Streaming<ServerReflectionRequest>>,
    ) -> Result<Response<Self::ServerReflectionInfoStream>, Status> {
        let last = self.last;
        let mut asks = request.into_inner();
        let (replies, outgoing) = mpsc::channel(4);
        tokio::spawn(async move {
            while let Ok(Some(ask)) = asks.message().await {
                let reply = match (ask.message_request, last) {
                    (Some(MessageRequest::FileContainingSymbol(_)), Last::RangeAtOnce) => {
                        Err(Status::out_of_range("synthetic"))
                    }
                    (Some(MessageRequest::FileContainingSymbol(_)), _) => Ok(answer(importer())),
                    (Some(MessageRequest::FileByFilename(_)), Last::Range) => {
                        Err(Status::out_of_range("synthetic"))
                    }
                    (Some(MessageRequest::FileByFilename(_)), Last::Big) => {
                        Ok(answer(big_import()))
                    }
                    _ => break,
                };
                if replies.send(reply).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(outgoing)))
    }
}

fn importer() -> FileDescriptorProto {
    FileDescriptorProto {
        name: Some("a.proto".into()),
        dependency: vec!["b.proto".into()],
        ..FileDescriptorProto::default()
    }
}

fn big_import() -> FileDescriptorProto {
    FileDescriptorProto {
        name: Some("b.proto".into()),
        package: Some("x".repeat(LARGE)),
        ..FileDescriptorProto::default()
    }
}

fn answer(file: FileDescriptorProto) -> ServerReflectionResponse {
    ServerReflectionResponse {
        valid_host: String::new(),
        original_request: None,
        message_response: Some(MessageResponse::FileDescriptorResponse(
            FileDescriptorResponse {
                file_descriptor_proto: vec![file.encode_to_vec()],
            },
        )),
    }
}

#[derive(Clone, Default)]
struct Probe {
    accepted: Arc<AtomicUsize>,
    streams: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}

impl Probe {
    /// TCP connections accepted, reflection streams seen, application RPCs seen.
    fn traffic(&self) -> (usize, usize, usize) {
        let count = |counter: &AtomicUsize| counter.load(Ordering::SeqCst);
        (
            count(&self.accepted),
            count(&self.streams),
            count(&self.calls),
        )
    }
}

fn counting(
    counter: Arc<AtomicUsize>,
) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone + Send + Sync + 'static {
    move |request: Request<()>| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(request)
    }
}

struct Loopback {
    addr: SocketAddr,
    probe: Probe,
    ends: mpsc::UnboundedReceiver<&'static str>,
}

impl Loopback {
    async fn start(last: Last) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let probe = Probe::default();
        let accepted = probe.accepted.clone();
        let incoming = TcpListenerStream::new(listener).map(move |conn| {
            accepted.fetch_add(1, Ordering::SeqCst);
            conn
        });
        let (ends, ended) = mpsc::unbounded_channel();
        let stock = InterceptedService::new(
            StockServer::new(StockService { ends }),
            counting(probe.calls.clone()),
        );
        let reflection = InterceptedService::new(
            ServerReflectionServer::new(Scripted { last }),
            counting(probe.streams.clone()),
        );
        tokio::spawn(
            Server::builder()
                .add_service(Telling(stock))
                .add_service(reflection)
                .serve_with_incoming(incoming),
        );
        Self {
            addr,
            probe,
            ends: ended,
        }
    }

    fn grant(&self) -> Grant {
        Grant::new(self.addr, DEADLINE).expect("loopback grant")
    }

    fn bounded(&self) -> Grant {
        self.grant().with_max_message_bytes(BOUND)
    }

    async fn end(&mut self) -> &'static str {
        tokio::time::timeout(WAIT, self.ends.recv())
            .await
            .expect("the server observed the end of the exchange")
            .expect("server running")
    }
}

// ---------------------------------------------------------------------------
// Documents and invocations

fn document(fixture: &str, port: u16) -> ConformantDocument {
    let text = fixture.replace("PORT", &port.to_string());
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

fn binding(document: &ConformantDocument, key: &str) -> GrpcBinding {
    GrpcBinding::resolve(&document.binding(key).expect("binding key")).expect("resolves")
}

async fn reflect(server: &Loopback, grant: &Grant) -> Result<GrpcBinding, ResolveError> {
    let document = document(LOCATION_ONLY, server.addr.port());
    GrpcBinding::resolve_reflecting(&document.binding("lookup.rpc").expect("binding key"), grant)
        .await
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

fn note(text: &str) -> JsonValue {
    json(&format!(r#"{{"text":"{text}"}}"#))
}

fn sku(len: usize) -> JsonValue {
    json(&format!(r#"{{"sku":"{}"}}"#, "s".repeat(len)))
}

fn start_single(
    binding: &GrpcBinding,
    grant: &Grant,
    input: &JsonValue,
) -> Result<Outputs, Refusal> {
    match binding.authorize(grant).expect("authorized") {
        Interaction::Unary(call) => call.start(Some(input)),
        Interaction::ServerStreaming(call) => call.start(Some(input)),
        other => panic!("expected a single-input binding, got {other:?}"),
    }
}

fn start_streaming(binding: &GrpcBinding, grant: &Grant) -> (Inputs, Outputs) {
    match binding.authorize(grant).expect("authorized") {
        Interaction::ClientStreaming(call) => call.start(),
        Interaction::Bidirectional(call) => call.start(),
        other => panic!("expected a streaming-input binding, got {other:?}"),
    }
}

async fn next(outputs: &mut Outputs) -> Event {
    tokio::time::timeout(WAIT, outputs.next())
        .await
        .expect("an event within the wait")
}

fn expect_output(event: Event, expected: &JsonValue) {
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

/// Lets any traffic an invocation caused reach the server's counters.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

// ---------------------------------------------------------------------------
// Input: decided before the value is queued

#[tokio::test]
async fn an_over_bound_single_input_is_refused_with_no_traffic() {
    let server = Loopback::start(Last::Range).await;
    let document = document(EMBEDDED, server.addr.port());
    let grant = server.bounded();
    for key in ["lookup.rpc", "watch.rpc"] {
        let refusal = start_single(&binding(&document, key), &grant, &sku(OVER)).err();
        assert_eq!(refusal, Some(Refusal::InputBound(OVER_BOUND)), "{key}");
    }
    settle().await;
    assert_eq!(
        server.probe.traffic(),
        (0, 0, 0),
        "connections, streams and calls after the refusals"
    );
    // Exactly at the bound the same grant dispatches, as tonic's encoder would allow.
    for key in ["lookup.rpc", "watch.rpc"] {
        let mut outputs =
            start_single(&binding(&document, key), &grant, &sku(AT)).expect("dispatched");
        expect_output(
            next(&mut outputs).await,
            &json(&format!(r#"{{"count":{AT}}}"#)),
        );
        let event = next(&mut outputs).await;
        assert!(matches!(event, Event::Completed), "{key}: {event:?}");
    }
    assert_eq!(server.probe.traffic(), (2, 0, 2));
}

#[tokio::test]
async fn an_over_bound_first_streaming_input_is_refused_before_dispatch() {
    let server = Loopback::start(Last::Range).await;
    let document = document(EMBEDDED, server.addr.port());
    let grant = server.bounded();
    for key in ["collect.rpc", "exchange.rpc"] {
        let (mut inputs, mut outputs) = start_streaming(&binding(&document, key), &grant);
        let sent = inputs.send(&note(&"n".repeat(OVER))).await;
        assert_eq!(sent, Err(SendError::RefusedBound(OVER_BOUND)), "{key}");
        let event = next(&mut outputs).await;
        assert!(
            matches!(&event, Event::Failed(Failure::Refused(Refusal::InputBound(bound))) if *bound == OVER_BOUND),
            "{key}: {event:?}"
        );
        assert_eq!(
            inputs.send(&note("a")).await,
            Err(SendError::Closed),
            "{key}"
        );
    }
    settle().await;
    assert_eq!(
        server.probe.traffic(),
        (0, 0, 0),
        "connections, streams and calls after the refusals"
    );
    // Exactly at the bound the first value dispatches.
    let (mut inputs, mut outputs) = start_streaming(&binding(&document, "collect.rpc"), &grant);
    inputs
        .send(&note(&"n".repeat(AT)))
        .await
        .expect("sent at the bound");
    inputs.close().expect("closed");
    expect_output(next(&mut outputs).await, &json(r#"{"count":1}"#));
    let event = next(&mut outputs).await;
    assert!(matches!(event, Event::Completed), "{event:?}");
    assert_eq!(server.probe.traffic(), (1, 0, 1));
}

#[tokio::test]
async fn an_over_bound_later_input_is_not_sent_and_cancels_the_rpc() {
    let mut server = Loopback::start(Last::Range).await;
    let exchange = binding(&document(EMBEDDED, server.addr.port()), "exchange.rpc");
    let (mut inputs, mut outputs) = start_streaming(&exchange, &server.bounded());
    let at = note(&"n".repeat(AT));
    inputs.send(&at).await.expect("sent at the bound");
    expect_output(next(&mut outputs).await, &at);
    let sent = inputs.send(&note(&"n".repeat(OVER))).await;
    assert_eq!(sent, Err(SendError::RejectedBound(OVER_BOUND)));
    let event = next(&mut outputs).await;
    assert!(
        matches!(&event, Event::Failed(Failure::Local(LocalFailure::InputBound(bound))) if *bound == OVER_BOUND),
        "a later value over the bound is local, not a server status: {event:?}"
    );
    // The terminal repeats, the delivered output stands, and input is over.
    let again = next(&mut outputs).await;
    assert!(
        matches!(
            again,
            Event::Failed(Failure::Local(LocalFailure::InputBound(_)))
        ),
        "{again:?}"
    );
    assert_eq!(inputs.send(&note("a")).await, Err(SendError::Closed));
    // The server saw a reset, never a half-close it could take for complete input.
    assert_eq!(server.end().await, "cancelled");
    assert_eq!(
        server.probe.traffic(),
        (1, 0, 1),
        "one connection and one RPC: nothing retried"
    );
}

// ---------------------------------------------------------------------------
// Output: tonic enforces the bound; the watch says whose status it was

#[tokio::test]
async fn an_over_bound_response_is_local_and_a_sent_out_of_range_stays_the_servers() {
    let server = Loopback::start(Last::Range).await;
    let document = document(EMBEDDED, server.addr.port());
    let grant = server.bounded();
    let exchange = binding(&document, "exchange.rpc");
    let at_bound = note(&"x".repeat(AT));

    // Local: a reply exactly at the bound is delivered and stands; the next is over it.
    let (mut inputs, mut outputs) = start_streaming(&exchange, &grant);
    inputs.send(&note("edge")).await.expect("sent");
    expect_output(next(&mut outputs).await, &at_bound);
    inputs.send(&note("big")).await.expect("sent");
    let over = MessageBound {
        size: LARGE + 2,
        limit: BOUND,
    };
    let event = next(&mut outputs).await;
    assert!(
        matches!(&event, Event::Failed(Failure::Local(LocalFailure::ResponseBound(bound))) if *bound == over),
        "the host's own bound ended the RPC: {event:?}"
    );
    drop(inputs);

    // Remote: the same exchange under the same grant, ended by the server's OUT_OF_RANGE.
    let (mut inputs, mut outputs) = start_streaming(&exchange, &grant);
    inputs.send(&note("edge")).await.expect("sent");
    expect_output(next(&mut outputs).await, &at_bound);
    inputs.send(&note("range")).await.expect("sent");
    let event = next(&mut outputs).await;
    assert!(
        matches!(
            event,
            Event::Failed(Failure::Status {
                code: Code::OutOfRange,
                ..
            })
        ),
        "{event:?}"
    );
    drop(inputs);

    // Remote, on the single-response path.
    let lookup = binding(&document, "lookup.rpc");
    let mut outputs =
        start_single(&lookup, &grant, &json(r#"{"sku":"range"}"#)).expect("dispatched");
    let event = next(&mut outputs).await;
    assert!(
        matches!(
            event,
            Event::Failed(Failure::Status {
                code: Code::OutOfRange,
                ..
            })
        ),
        "{event:?}"
    );

    assert_eq!(
        server.probe.traffic(),
        (3, 0, 3),
        "one connection and one RPC per invocation: nothing retried"
    );
}

// ---------------------------------------------------------------------------
// Reflection: the same bound, the same distinction

#[tokio::test]
async fn an_over_bound_reflection_answer_is_local_and_a_sent_out_of_range_stays_the_sources() {
    // Control: the first answer fits under the bound.
    assert!(answer(importer()).encoded_len() <= BOUND);

    let big = Loopback::start(Last::Big).await;
    let error = reflect(&big, &big.bounded().authorize_reflection())
        .await
        .expect_err("an answer over the bound");
    let over = MessageBound {
        size: answer(big_import()).encoded_len(),
        limit: BOUND,
    };
    assert_eq!(
        error,
        ResolveError::Reflection(ReflectionFailure::MessageBound(over))
    );
    assert_eq!(
        big.probe.traffic(),
        (1, 1, 0),
        "one connection, one v1 stream: no v1alpha, no call"
    );

    // For an import the same status only means that the import is not given (GRPC-P-17).
    let range = Loopback::start(Last::RangeAtOnce).await;
    let error = reflect(&range, &range.bounded().authorize_reflection())
        .await
        .expect_err("the source's status");
    let sent = ReflectionFailure::Status {
        version: ReflectionVersion::V1,
        code: Code::OutOfRange,
    };
    assert_eq!(error, ResolveError::Reflection(sent));
    assert_eq!(
        range.probe.traffic(),
        (1, 1, 0),
        "one connection, one v1 stream: no v1alpha, no call"
    );
}

#[tokio::test]
async fn a_reflection_request_over_the_bound_is_never_sent() {
    let server = Loopback::start(Last::Range).await;
    let ask = ServerReflectionRequest {
        host: String::new(),
        message_request: Some(MessageRequest::FileContainingSymbol(
            "local.b1.Stock".into(),
        )),
    }
    .encoded_len();
    let grant = server
        .grant()
        .with_max_message_bytes(ask - 1)
        .authorize_reflection();
    let error = reflect(&server, &grant)
        .await
        .expect_err("a request over the bound");
    let over = MessageBound {
        size: ask,
        limit: ask - 1,
    };
    assert_eq!(
        error,
        ResolveError::Reflection(ReflectionFailure::MessageBound(over))
    );
    settle().await;
    assert_eq!(server.probe.traffic(), (0, 0, 0), "nothing dialed");

    // Exactly at the bound the request is sent; the answer is then over it, locally.
    let grant = server
        .grant()
        .with_max_message_bytes(ask)
        .authorize_reflection();
    let error = reflect(&server, &grant)
        .await
        .expect_err("an answer over the bound");
    let over = MessageBound {
        size: answer(importer()).encoded_len(),
        limit: ask,
    };
    assert_eq!(
        error,
        ResolveError::Reflection(ReflectionFailure::MessageBound(over))
    );
    assert_eq!(server.probe.traffic(), (1, 1, 0));
}
