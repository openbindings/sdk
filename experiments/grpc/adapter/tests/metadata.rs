//! Grant-time metadata checks, for both paths that carry a grant's metadata: the direct
//! RPC of an embedded binding, and authorized reflection for a location-only one. One
//! loopback server on 127.0.0.1 records the request headers of every reflection stream
//! and every application RPC in interceptors, before any body is read.
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use grpc_kind_trial::{Event, GrantError, GrpcBinding, Interaction, LoopbackGrant, Refusal};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost_types::FileDescriptorSet;
use tokio::net::TcpListener;
use tokio_stream::{Stream, wrappers::TcpListenerStream};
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
/// Headers the client stack writes itself. Anything else must have been granted.
const PROTOCOL: [&str; 6] = [
    "te",
    "content-type",
    "user-agent",
    "grpc-timeout",
    "grpc-accept-encoding",
    "grpc-encoding",
];
/// Keys refused at the grant: those the HTTP/2 stack drops or that name another
/// authority, then the exclusions that were already in place.
const REFUSED: [&str; 11] = [
    "host",
    "keep-alive",
    "proxy-connection",
    "upgrade",
    "te",
    "content-type",
    "user-agent",
    "connection",
    "transfer-encoding",
    "grpc-trial",
    "Host",
];
/// Application keys beside them, in grant order, with one key granted twice.
const NEIGHBOURS: [(&str, &str); 8] = [
    ("x-trial", "1"),
    ("x-host", "elsewhere.example"),
    ("host.x", "elsewhere.example"),
    ("hostname", "elsewhere.example"),
    ("keep-alive-x", "v"),
    ("x-upgrade", "v"),
    ("proxy-connection-x", "v"),
    ("x-trial", "2"),
];

// ---------------------------------------------------------------------------
// Probes

type Pairs = Vec<(String, String)>;

/// One entry per RPC observed: its metadata, binary values elided.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<Pairs>>>);

impl Log {
    fn record(&self, metadata: &MetadataMap) {
        let pairs = metadata
            .iter()
            .map(|entry| match entry {
                KeyAndValueRef::Ascii(key, value) => (
                    key.as_str().to_owned(),
                    value.to_str().unwrap_or("<opaque>").to_owned(),
                ),
                KeyAndValueRef::Binary(key, _) => (key.as_str().to_owned(), "<binary>".to_owned()),
            })
            .collect();
        self.0.lock().unwrap().push(pairs);
    }
    fn entries(&self) -> Vec<Pairs> {
        self.0.lock().unwrap().clone()
    }
}

/// Reflection streams and application RPCs.
#[derive(Clone, Default)]
struct Probe {
    streams: Log,
    calls: Log,
}

impl Probe {
    fn counts(&self) -> (usize, usize) {
        (self.streams.entries().len(), self.calls.entries().len())
    }
}

fn logged(
    log: Log,
) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone + Send + Sync + 'static {
    move |request: Request<()>| {
        log.record(request.metadata());
        Ok(request)
    }
}

fn values<'e>(entry: &'e [(String, String)], key: &str) -> Vec<&'e str> {
    entry
        .iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
        .collect()
}

// ---------------------------------------------------------------------------
// Synthetic server: the stock service, plus v1 reflection on the same address

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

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

    async fn exchange(
        &self,
        _request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        Err(Status::unimplemented("not used here"))
    }
}

struct Loopback {
    addr: SocketAddr,
    probe: Probe,
}

impl Loopback {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let probe = Probe::default();
        let reflection = tonic_reflection::server::Builder::configure()
            .include_reflection_service(false)
            .register_file_descriptor_set(provided_set())
            .build_v1()
            .expect("v1 reflection");
        tokio::spawn(
            Server::builder()
                .add_service(InterceptedService::new(
                    StockServer::new(StockService),
                    logged(probe.calls.clone()),
                ))
                .add_service(InterceptedService::new(
                    reflection,
                    logged(probe.streams.clone()),
                ))
                .serve_with_incoming(TcpListenerStream::new(listener)),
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

fn binding(document: &ConformantDocument) -> GrpcBinding {
    GrpcBinding::resolve(&document.binding("lookup.rpc").expect("binding key")).expect("resolves")
}

async fn reflect(document: &ConformantDocument, grant: &LoopbackGrant) -> GrpcBinding {
    let pending = GrpcBinding::resolve_reflecting(
        &document.binding("lookup.rpc").expect("binding key"),
        grant,
    );
    pending.await.expect("reflected resolves")
}

/// The descriptor set the embedded fixture carries, read back through the adapter.
fn provided_set() -> FileDescriptorSet {
    let lookup = binding(&document(EMBEDDED, 1));
    let file = (lookup.method().input().parent_pool().files())
        .map(|file| file.file_descriptor_proto().clone())
        .collect();
    FileDescriptorSet { file }
}

fn describe(event: &Event) -> String {
    match event {
        Event::Output(value) => value.text().into_owned(),
        other => format!("{other:?}"),
    }
}

/// One `Lookup` of `tea` as the caller observes it: each event in turn.
async fn lookup(binding: &GrpcBinding, grant: &LoopbackGrant) -> Vec<String> {
    let Interaction::Unary(call) = binding.authorize(grant).expect("authorized") else {
        panic!("expected a unary binding");
    };
    let input = JsonValue::parse(r#"{"sku":"tea"}"#).expect("test JSON");
    let mut outputs = call.start(Some(&input)).expect("dispatched");
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(WAIT, outputs.next())
            .await
            .expect("an event within the wait");
        seen.push(describe(&event));
        if !matches!(event, Event::Output(_)) {
            return seen;
        }
    }
}

fn neighbours(grant: LoopbackGrant) -> LoopbackGrant {
    NEIGHBOURS
        .iter()
        .fold(grant, |grant, &(key, value)| {
            grant.with_metadata(key, value).expect(key)
        })
        .with_binary_metadata("host-bin", b"\x00")
        .expect("host-bin")
}

// ---------------------------------------------------------------------------
// Tests

#[tokio::test]
async fn transport_owned_keys_are_refused_at_the_grant_before_any_traffic() {
    let server = Loopback::start().await;
    for key in REFUSED {
        // Before consent, for the direct RPC, and after it, for reflection.
        for grant in [server.grant(), server.grant().authorize_reflection()] {
            let refused = grant.with_metadata(key, "elsewhere.example");
            assert!(
                matches!(refused, Err(GrantError::Metadata(_))),
                "{key:?}: {refused:?}"
            );
        }
    }
    assert_eq!(
        server.probe.counts(),
        (0, 0),
        "refusal had no network effect"
    );
}

#[tokio::test]
async fn neighbouring_keys_ride_reflection_and_the_call_as_granted() {
    let server = Loopback::start().await;
    let port = server.addr.port();
    let grant = neighbours(server.grant()).authorize_reflection();
    let reflected = reflect(&document(LOCATION_ONLY, port), &grant).await;
    let embedded = binding(&document(EMBEDDED, port));
    for bound in [&reflected, &embedded] {
        assert_eq!(lookup(bound, &grant).await, [r#"{"count":7}"#, "Completed"]);
    }
    // The reflected binding is still tied to the grant that fetched it.
    let lookalike = neighbours(server.grant()).authorize_reflection();
    let refused = reflected.authorize(&lookalike);
    assert!(
        matches!(refused, Err(Refusal::ReflectedUnderAnotherGrant)),
        "{refused:?}"
    );

    let (streams, calls) = (server.probe.streams.entries(), server.probe.calls.entries());
    assert_eq!((streams.len(), calls.len()), (1, 2));
    let mut granted: Vec<&str> = NEIGHBOURS.iter().map(|&(key, _)| key).collect();
    granted.push("host-bin");
    for entry in streams.iter().chain(&calls) {
        // Each value once, a repeated key's values in grant order, and nothing else.
        assert_eq!(values(entry, "x-trial"), ["1", "2"], "{entry:?}");
        for &(key, value) in &NEIGHBOURS[1..NEIGHBOURS.len() - 1] {
            assert_eq!(values(entry, key), [value], "{key}: {entry:?}");
        }
        assert_eq!(values(entry, "host-bin"), ["<binary>"], "{entry:?}");
        for (key, _) in entry {
            assert!(
                PROTOCOL.contains(&key.as_str()) || granted.contains(&key.as_str()),
                "ungranted {key:?} in {entry:?}"
            );
        }
    }
}
