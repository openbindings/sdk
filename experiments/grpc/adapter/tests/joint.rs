//! Cross-checks for the joint stack: the grant's message bound (`tests/bounds.rs`) on
//! the path an explicit attempt takes (`tests/attempt.rs`), which neither suite runs
//! alone. One synthetic loopback server at 127.0.0.1 serves `local.b1.Stock` and `v1`
//! reflection that answers every request with the provided descriptor set. The grant's
//! bound is that one answer's encoded size, so reflection fits exactly and the bound
//! call can still exceed it. Every application call records its `grpc-timeout`.
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use grpc_kind_trial::{
    Code, Event, Failure, Grant, GrpcBinding, Inputs, Interaction, LocalFailure, MessageBound,
    Outputs, ReflectionFailure, Refusal, ResolveError, SendError,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost::Message as _;
use tokio::{
    net::TcpListener,
    time::{Instant, sleep, timeout},
};
use tokio_stream::{Stream, StreamExt as _, wrappers::TcpListenerStream};
use tonic::{Request, Response, Status, Streaming, metadata::MetadataMap, transport::Server};
use tonic_reflection::pb::v1::{
    FileDescriptorResponse, ServerReflectionRequest, ServerReflectionResponse,
    server_reflection_response::MessageResponse,
    server_reflection_server::{ServerReflection, ServerReflectionServer},
};

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
const LOCATION_ONLY: &str = include_str!("fixtures/stock.reflect.obi.json");
const DEADLINE: Duration = Duration::from_secs(4);
/// Long enough for loopback reflection, short enough to expire a held call.
const SHORT: Duration = Duration::from_millis(300);
const WAIT: Duration = Duration::from_secs(5);
/// Lets any traffic an invocation caused reach the server's counters.
const SETTLE: Duration = Duration::from_millis(200);
/// How tonic words `CANCELLED` for its own client timer. The peer sends it too.
const PEER_MESSAGE: &str = "Timeout expired";
/// Longer than every deadline here. Never waited for: the client gives up first.
const HOLD: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Synthetic server

/// The `grpc-timeout` each RPC carried, in arrival order.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<Option<Duration>>>>);

impl Log {
    fn record(&self, metadata: &MetadataMap) {
        let timeout = metadata
            .get("grpc-timeout")
            .map(|value| grpc_timeout(value.to_str().expect("an ASCII grpc-timeout")));
        self.0.lock().unwrap().push(timeout);
    }
    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn timeout(&self, index: usize) -> Duration {
        self.0.lock().unwrap()[index].expect("grpc-timeout rode with the RPC")
    }
}

/// `TimeoutValue TimeoutUnit`, as the gRPC HTTP/2 protocol writes it.
fn grpc_timeout(text: &str) -> Duration {
    let (value, unit) = text.split_at(text.len() - 1);
    let value: u64 = value.parse().expect("grpc-timeout digits");
    match unit {
        "H" => Duration::from_secs(value * 3600),
        "M" => Duration::from_secs(value * 60),
        "S" => Duration::from_secs(value),
        "m" => Duration::from_millis(value),
        "u" => Duration::from_micros(value),
        "n" => Duration::from_nanos(value),
        other => panic!("grpc-timeout unit {other:?}"),
    }
}

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

struct StockService {
    calls: Log,
    /// The text length `big` is answered with: over the grant's bound once encoded.
    big: usize,
}

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.calls.record(request.metadata());
        match request.into_inner().sku.as_str() {
            "held" => {
                sleep(HOLD).await;
                Ok(Response::new(StockLevel { count: 1 }))
            }
            "cancelled" => Err(Status::cancelled(PEER_MESSAGE)),
            _ => Ok(Response::new(StockLevel { count: 1 })),
        }
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.calls.record(request.metadata());
        Err(Status::unimplemented("not used here"))
    }

    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        self.calls.record(request.metadata());
        let mut notes = request.into_inner();
        let mut count = 0;
        while notes.message().await?.is_some() {
            count += 1;
        }
        Ok(Response::new(StockLevel { count }))
    }

    type ExchangeStream = Replies<Note>;

    /// Echo each note, except `big`, answered over the bound, and `range`, answered
    /// with a genuine `OUT_OF_RANGE`.
    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        self.calls.record(request.metadata());
        let big = self.big;
        let replies = request.into_inner().map(move |note| {
            note.and_then(|Note { text }| match text.as_str() {
                "big" => Ok(Note {
                    text: "x".repeat(big),
                }),
                "range" => Err(Status::out_of_range("synthetic")),
                _ => Ok(Note { text: text.clone() }),
            })
        });
        Ok(Response::new(Box::pin(replies)))
    }
}

/// `v1` reflection answering every request with the same whole set.
struct Provided {
    answer: ServerReflectionResponse,
    streams: Log,
}

#[tonic::async_trait]
impl ServerReflection for Provided {
    type ServerReflectionInfoStream = Replies<ServerReflectionResponse>;

    async fn server_reflection_info(
        &self,
        request: Request<Streaming<ServerReflectionRequest>>,
    ) -> Result<Response<Self::ServerReflectionInfoStream>, Status> {
        self.streams.record(request.metadata());
        let answer = self.answer.clone();
        let answers = request
            .into_inner()
            .map(move |asked| asked.map(|_| answer.clone()));
        Ok(Response::new(Box::pin(answers)))
    }
}

/// The descriptor set the embedded fixture carries, read back through the adapter, as
/// one `v1` answer.
fn whole_set() -> ServerReflectionResponse {
    let fixture = document(EMBEDDED, 1);
    let binding = GrpcBinding::resolve(&fixture.binding("lookup.rpc").expect("binding key"))
        .expect("resolves");
    let files = (binding.method().input().parent_pool().files())
        .map(|file| file.file_descriptor_proto().encode_to_vec())
        .collect();
    ServerReflectionResponse {
        valid_host: String::new(),
        original_request: None,
        message_response: Some(MessageResponse::FileDescriptorResponse(
            FileDescriptorResponse {
                file_descriptor_proto: files,
            },
        )),
    }
}

struct Loopback {
    addr: SocketAddr,
    calls: Log,
    streams: Log,
    /// The reflection answer's encoded size, used as the grant's bound.
    bound: usize,
}

impl Loopback {
    async fn start() -> Self {
        let answer = whole_set();
        let bound = answer.encoded_len();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let (calls, streams) = (Log::default(), Log::default());
        tokio::spawn(
            Server::builder()
                .add_service(StockServer::new(StockService {
                    calls: calls.clone(),
                    big: bound,
                }))
                .add_service(ServerReflectionServer::new(Provided {
                    answer,
                    streams: streams.clone(),
                }))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        Self {
            addr,
            calls,
            streams,
            bound,
        }
    }

    /// Reflection consent with `deadline`, bounded at exactly the reflection answer.
    fn grant(&self, deadline: Duration) -> Grant {
        Grant::new(self.addr, deadline)
            .expect("loopback grant")
            .with_max_message_bytes(self.bound)
            .authorize_reflection()
    }

    fn location_only(&self) -> ConformantDocument {
        document(LOCATION_ONLY, self.addr.port())
    }

    /// Reflection streams opened, application calls received.
    fn traffic(&self) -> (usize, usize) {
        (self.streams.count(), self.calls.count())
    }
}

// ---------------------------------------------------------------------------
// Documents and invocations

fn document(fixture: &str, port: u16) -> ConformantDocument {
    validate_document(fixture.replace("PORT", &port.to_string()).as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

async fn attempt(
    document: &ConformantDocument,
    key: &str,
    grant: &Grant,
) -> Result<(GrpcBinding, Interaction), ResolveError> {
    let pending = GrpcBinding::attempt(&document.binding(key).expect("binding key"), grant);
    pending.await
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

fn note(text: &str) -> JsonValue {
    json(&format!(r#"{{"text":"{text}"}}"#))
}

fn streaming(interaction: Interaction) -> (Inputs, Outputs) {
    match interaction {
        Interaction::ClientStreaming(call) => call.start(),
        Interaction::Bidirectional(call) => call.start(),
        other => panic!("expected a streaming-input binding, got {other:?}"),
    }
}

async fn lookup_sku(interaction: Interaction, sku: &str) -> Event {
    let Interaction::Unary(call) = interaction else {
        panic!("Lookup is unary");
    };
    terminal(
        call.start(Some(&json(&format!(r#"{{"sku":"{sku}"}}"#))))
            .expect("dispatched"),
    )
    .await
}

async fn terminal(mut outputs: Outputs) -> Event {
    loop {
        let event = timeout(WAIT, outputs.next())
            .await
            .expect("an event within the wait");
        if !matches!(event, Event::Output(_)) {
            return event;
        }
    }
}

fn deadline_elapsed(event: &Event) -> bool {
    matches!(
        event,
        Event::Failed(Failure::Local(LocalFailure::DeadlineElapsed))
    )
}

// ---------------------------------------------------------------------------
// Cross-checks

#[tokio::test]
async fn an_attempts_call_keeps_its_bound_its_timer_and_the_peer_apart() {
    let server = Loopback::start().await;
    let (document, grant) = (server.location_only(), server.grant(DEADLINE));

    // The host's bound: an over-bound reply ends the attempt's call locally.
    let (_, call) = attempt(&document, "exchange.rpc", &grant)
        .await
        .expect("attempted");
    let (mut inputs, outputs) = streaming(call);
    inputs.send(&note("big")).await.expect("queued");
    let over = MessageBound {
        size: Note {
            text: "x".repeat(server.bound),
        }
        .encoded_len(),
        limit: server.bound,
    };
    let event = terminal(outputs).await;
    assert!(
        matches!(&event, Event::Failed(Failure::Local(LocalFailure::ResponseBound(bound))) if *bound == over),
        "{event:?}"
    );
    drop(inputs);

    // The peer's OUT_OF_RANGE under the same bound stays the peer's.
    let (_, call) = attempt(&document, "exchange.rpc", &grant)
        .await
        .expect("attempted");
    let (mut inputs, outputs) = streaming(call);
    inputs.send(&note("range")).await.expect("queued");
    let event = terminal(outputs).await;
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

    // The peer's CANCELLED, worded as tonic words its timer, stays the peer's.
    let (_, call) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    let event = lookup_sku(call, "cancelled").await;
    assert!(
        matches!(
            event,
            Event::Failed(Failure::Status {
                code: Code::Cancelled,
                ..
            })
        ),
        "{event:?}"
    );

    // tonic's timer, raised through the bound's watch, is the attempt's own deadline.
    let started = Instant::now();
    let (_, call) = attempt(&document, "lookup.rpc", &server.grant(SHORT))
        .await
        .expect("attempted");
    let event = lookup_sku(call, "held").await;
    assert!(deadline_elapsed(&event), "{event:?}");
    assert!(started.elapsed() >= SHORT, "{:?}", started.elapsed());

    // Each call drew on its attempt's instant: never a whole deadline.
    for (index, whole) in [DEADLINE, DEADLINE, DEADLINE, SHORT]
        .into_iter()
        .enumerate()
    {
        let left = server.calls.timeout(index);
        assert!(left < whole, "call {index}: {left:?}");
    }
    assert_eq!(
        server.traffic(),
        (4, 4),
        "one stream and one call per attempt: nothing retried"
    );
}

#[tokio::test]
async fn a_spent_attempt_still_refuses_an_over_bound_input_by_its_size() {
    let server = Loopback::start().await;
    let (document, grant) = (server.location_only(), server.grant(SHORT));
    let (_, over_lookup) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    let (_, over_collect) = attempt(&document, "collect.rpc", &grant)
        .await
        .expect("attempted");
    let (_, within) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    // This ends no earlier than every attempt's instant.
    sleep(SHORT).await;

    // Single input: the size refusal comes from `start`, before the budget is read.
    let Interaction::Unary(call) = over_lookup else {
        panic!("Lookup is unary");
    };
    let text = "s".repeat(server.bound);
    let over = MessageBound {
        size: Item { sku: text.clone() }.encoded_len(),
        limit: server.bound,
    };
    let refusal = call
        .start(Some(&json(&format!(r#"{{"sku":"{text}"}}"#))))
        .err();
    assert_eq!(refusal, Some(Refusal::InputBound(over)));

    // First streaming input: refused at `send`, so nothing launches to read the budget.
    let (mut inputs, outputs) = streaming(over_collect);
    let text = "n".repeat(server.bound);
    let over = MessageBound {
        size: Note { text: text.clone() }.encoded_len(),
        limit: server.bound,
    };
    assert_eq!(
        inputs.send(&note(&text)).await,
        Err(SendError::RefusedBound(over))
    );
    let event = terminal(outputs).await;
    assert!(
        matches!(&event, Event::Failed(Failure::Refused(Refusal::InputBound(bound))) if *bound == over),
        "{event:?}"
    );

    // Control: within the bound, the spent instant is what stops the call.
    let event = lookup_sku(within, "tea").await;
    assert!(
        matches!(
            event,
            Event::Failed(Failure::Refused(Refusal::DeadlineElapsed))
        ),
        "{event:?}"
    );
    sleep(SETTLE).await;
    assert_eq!(
        server.traffic(),
        (3, 0),
        "three reflection streams and no call dispatched"
    );
}

#[tokio::test]
async fn an_attempts_reflection_answer_over_the_bound_is_local_and_dispatches_nothing() {
    let server = Loopback::start().await;
    let document = server.location_only();
    let under = Grant::new(server.addr, DEADLINE)
        .expect("loopback grant")
        .with_max_message_bytes(server.bound - 1)
        .authorize_reflection();
    let error = attempt(&document, "lookup.rpc", &under)
        .await
        .expect_err("an answer over the bound");
    let over = MessageBound {
        size: server.bound,
        limit: server.bound - 1,
    };
    assert_eq!(
        error,
        ResolveError::Reflection(ReflectionFailure::MessageBound(over))
    );

    // Control: exactly at the bound the same attempt resolves and its call completes.
    let (_, call) = attempt(&document, "lookup.rpc", &server.grant(DEADLINE))
        .await
        .expect("attempted");
    let event = lookup_sku(call, "tea").await;
    assert!(matches!(event, Event::Completed), "{event:?}");
    assert_eq!(
        server.traffic(),
        (2, 1),
        "one stream per attempt, and one call only after the fit"
    );
}
