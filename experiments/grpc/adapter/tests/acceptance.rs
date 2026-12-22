//! Regressions for grant metadata keys and the grant's message bound, against the
//! generated `local.b1` test server. Loopback only. Each `gap_` test carries its own
//! control, and its panic message reports what was observed.
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use grpc_kind_trial::{
    Event, Failure, GrantError, GrpcBinding, Interaction, LoopbackGrant, Outputs,
    ReflectionFailure, ResolveError,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost_types::FileDescriptorSet;
use tokio::net::TcpListener;
use tokio_stream::{Stream, StreamExt as _, wrappers::TcpListenerStream};
use tonic::{
    Request, Response, Status, Streaming,
    codegen::InterceptedService,
    metadata::{KeyAndValueRef, MetadataMap},
    transport::Server,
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
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
/// The grant's message bound in the size cases: every control message fits under it,
/// and a message carrying `LARGE` bytes of text does not.
const BOUND: usize = 32;
const LARGE: usize = 64;

// ---------------------------------------------------------------------------
// Synthetic server and probes

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;
type Headers = Vec<(String, String)>;

struct StockService;

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        match request.into_inner().sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            _ => Err(Status::not_found("unknown sku")),
        }
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, _request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        Err(Status::unimplemented("not used here"))
    }

    async fn collect(
        &self,
        _request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        Err(Status::unimplemented("not used here"))
    }

    type ExchangeStream = Replies<Note>;

    /// Echo each note, except that `big` is answered with `LARGE` bytes of text: an
    /// ordinary reply that only the client's own bound refuses.
    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        let replies = request.into_inner().map(|note| {
            note.map(|Note { text }| Note {
                text: if text == "big" {
                    "x".repeat(LARGE)
                } else {
                    text
                },
            })
        });
        Ok(Response::new(Box::pin(replies)))
    }
}

/// What reached the listener: TCP connections, and the request headers of every RPC
/// the server saw (recorded by an interceptor, before any request body is read).
#[derive(Clone, Default)]
struct Probe {
    accepted: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Headers>>>,
}

impl Probe {
    fn record(&self, metadata: &MetadataMap) {
        let pairs = metadata
            .iter()
            .filter_map(|entry| match entry {
                KeyAndValueRef::Ascii(key, value) => Some((
                    key.as_str().to_owned(),
                    value.to_str().unwrap_or("<opaque>").to_owned(),
                )),
                KeyAndValueRef::Binary(..) => None,
            })
            .collect();
        self.requests.lock().unwrap().push(pairs);
    }
    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
    fn requests(&self) -> Vec<Headers> {
        self.requests.lock().unwrap().clone()
    }
}

struct Loopback {
    addr: SocketAddr,
    probe: Probe,
}

impl Loopback {
    /// The stock service behind the probe, plus upstream `v1` reflection for `set`.
    async fn start(set: Option<FileDescriptorSet>) -> Self {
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
        let headers = probe.clone();
        let stock = InterceptedService::new(
            StockServer::new(StockService),
            move |request: Request<()>| -> Result<Request<()>, Status> {
                headers.record(request.metadata());
                Ok(request)
            },
        );
        let reflection = set.map(|set| {
            tonic_reflection::server::Builder::configure()
                .include_reflection_service(false)
                .register_file_descriptor_set(set)
                .build_v1()
                .expect("v1 reflection")
        });
        tokio::spawn(
            Server::builder()
                .add_service(stock)
                .add_optional_service(reflection)
                .serve_with_incoming(incoming),
        );
        Self { addr, probe }
    }
    fn grant(&self) -> LoopbackGrant {
        LoopbackGrant::new(self.addr, DEADLINE).expect("loopback grant")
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

/// The descriptor set the embedded fixture carries, read back through the adapter.
fn provided_set() -> FileDescriptorSet {
    let lookup = binding(&document(EMBEDDED, 1), "lookup.rpc");
    let file = lookup
        .method()
        .input()
        .parent_pool()
        .files()
        .map(|file| file.file_descriptor_proto().clone())
        .collect();
    FileDescriptorSet { file }
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

fn describe(event: &Event) -> String {
    match event {
        Event::Output(value) => value.text().into_owned(),
        other => format!("{other:?}"),
    }
}

async fn next(outputs: &mut Outputs) -> Event {
    tokio::time::timeout(WAIT, outputs.next())
        .await
        .expect("an event within the wait")
}

/// One unary invocation as the caller observes it: a refusal, or each event in turn.
async fn unary(binding: &GrpcBinding, grant: &LoopbackGrant, input: &str) -> Vec<String> {
    let Interaction::Unary(call) = binding.authorize(grant).expect("authorized") else {
        panic!("expected a unary binding");
    };
    let mut outputs = match call.start(Some(&json(input))) {
        Ok(outputs) => outputs,
        Err(refusal) => return vec![format!("Refused({refusal:?})")],
    };
    let mut seen = Vec::new();
    loop {
        let event = next(&mut outputs).await;
        seen.push(describe(&event));
        if !matches!(event, Event::Output(_)) {
            return seen;
        }
    }
}

fn values(headers: &[(String, String)], key: &str) -> Vec<String> {
    headers
        .iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .collect()
}

// ---------------------------------------------------------------------------
// Keys the HTTP/2 stack drops, or that name another authority

#[tokio::test]
async fn gap_grant_refuses_keys_the_http2_stack_drops_or_routes_on() {
    let server = Loopback::start(None).await;
    let lookup = binding(&document(EMBEDDED, server.addr.port()), "lookup.rpc");
    let mut admitted = Vec::new();
    // `x-trial` is the control: granted, and seen by the peer exactly as granted.
    for key in [
        "x-trial",
        "keep-alive",
        "proxy-connection",
        "upgrade",
        "host",
    ] {
        let grant = match server.grant().with_metadata(key, "elsewhere.example") {
            Err(GrantError::Metadata(_)) => continue,
            Err(other) => panic!("{key}: {other}"),
            Ok(grant) => grant,
        };
        let before = server.probe.requests().len();
        let outcome = unary(&lookup, &grant, r#"{"sku":"tea"}"#).await;
        let seen = server
            .probe
            .requests()
            .get(before)
            .map(|headers| values(headers, key))
            .unwrap_or_default();
        admitted.push(format!("{key}: peer saw {seen:?}; outcome {outcome:?}"));
    }
    assert!(
        admitted
            .first()
            .is_some_and(|row| row.starts_with(r#"x-trial: peer saw ["elsewhere.example"]"#)),
        "control: {admitted:#?}"
    );
    assert_eq!(
        admitted.len(),
        1,
        "granted, then dropped by the stack or sent naming another authority: {admitted:#?}"
    );
}

// ---------------------------------------------------------------------------
// The host's message bound is a local prerequisite and a local failure

#[tokio::test]
async fn gap_oversized_input_is_refused_before_any_traffic() {
    let server = Loopback::start(None).await;
    let lookup = binding(&document(EMBEDDED, server.addr.port()), "lookup.rpc");
    let grant = server
        .grant()
        .with_metadata("x-trial", "credential")
        .expect("metadata")
        .with_max_message_bytes(BOUND);
    let oversized = format!(r#"{{"sku":"{}"}}"#, "s".repeat(LARGE));
    let outcome = unary(&lookup, &grant, &oversized).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (accepted, requests) = (server.probe.accepted(), server.probe.requests());
    // Control: the same grant carries an ordinary request, so the size alone decided.
    let control = unary(&lookup, &grant, r#"{"sku":"tea"}"#).await;
    assert_eq!(
        control.last().map(String::as_str),
        Some("Completed"),
        "control: {control:?}"
    );
    let local = outcome.len() == 1
        && (outcome[0].starts_with("Refused(") || outcome[0].starts_with("Failed(Local("));
    assert!(
        local && accepted == 0 && requests.is_empty(),
        "outcome {outcome:?}; TCP connections {accepted}; request headers at the peer {requests:?}"
    );
}

#[tokio::test]
async fn gap_oversized_response_is_a_local_failure_not_a_server_status() {
    let server = Loopback::start(None).await;
    let exchange = binding(&document(EMBEDDED, server.addr.port()), "exchange.rpc");
    let grant = server.grant().with_max_message_bytes(BOUND);
    let Interaction::Bidirectional(call) = exchange.authorize(&grant).expect("authorized") else {
        panic!("expected a bidirectional binding");
    };
    let (mut inputs, mut outputs) = call.start();
    // Control: a reply inside the bound is delivered, and stands.
    inputs.send(&json(r#"{"text":"a"}"#)).await.expect("sent");
    let first = next(&mut outputs).await;
    assert!(
        matches!(&first, Event::Output(value) if value.semantic_eq(&json(r#"{"text":"a"}"#)) == Some(true)),
        "control: {first:?}"
    );
    inputs.send(&json(r#"{"text":"big"}"#)).await.expect("sent");
    let event = next(&mut outputs).await;
    assert!(
        matches!(event, Event::Failed(Failure::Local(_))),
        "the host's own bound ended the RPC, but the caller sees {event:?}"
    );
    drop(inputs);
}

#[tokio::test]
async fn gap_oversized_reflection_answer_is_local_not_the_sources_status() {
    let server = Loopback::start(Some(provided_set())).await;
    let without = document(LOCATION_ONLY, server.addr.port());
    let reflect = |grant: &LoopbackGrant| {
        GrpcBinding::resolve_reflecting(&without.binding("lookup.rpc").expect("binding key"), grant)
    };
    // Control: under the default bound the same server's answer resolves.
    reflect(&server.grant().authorize_reflection())
        .await
        .expect("resolves under the default bound");
    let bounded = server
        .grant()
        .with_max_message_bytes(BOUND)
        .authorize_reflection();
    let error = reflect(&bounded)
        .await
        .expect_err("the answer exceeds the bound");
    assert!(
        !matches!(
            error,
            ResolveError::Reflection(ReflectionFailure::Status { .. })
        ),
        "the host's own bound is reported as the source's status: {error:?}"
    );
}
