//! The transport choice on the wire: for a bare `host:port`, `grpc://` and `grpcs://`,
//! with and without an explicit plaintext election, what the bound call and Server
//! Reflection actually send, and to which listener.
//!
//! The file reads `tests/fixtures/stock.obi.json` and `stock.reflect.obi.json` only.
//!
//! Every route to one call is driven: supplied descriptors through `resolve` and
//! through `attempt`, and a location-only source through `resolve_reflecting` and
//! through `attempt`. Each listener records its TCP accepts and, for every RPC, the
//! request URI's scheme and authority as the HTTP/2 server read them, plus a
//! synthetic, non-secret marker entry. Loopback 127.0.0.1 only: no TLS, no DNS, no
//! external service.
//!
//! Rows marked `[record]` go to stderr (`-- --nocapture`). The assertions pin the
//! accepted rule: a plaintext election never downgrades `grpcs://`. With the election
//! it is refused on every route, at any recipient, before any accept. Without, it is
//! dialed as TLS once, and these listeners, which have no TLS, are sent no RPC. A bare
//! address still needs the election, and `grpc://` still dials, only the authorized
//! recipient. `tls.rs` holds the listeners that do have TLS.
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use grpc_kind_trial::{
    ConnectFailure, Event, Failure, GrpcBinding, Interaction, LocalFailure, LoopbackGrant,
    ReflectionFailure, Refusal, ResolveError,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost_types::FileDescriptorSet;
use tokio::net::TcpListener;
use tokio_stream::{Stream, StreamExt as _, wrappers::TcpListenerStream};
use tonic::{
    Request, Response, Status, Streaming,
    codegen::{Service, http},
    server::NamedService,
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
/// The location both fixtures carry, replaced whole by each case's form.
const FIXTURE_LOCATION: &str = "\"grpc://127.0.0.1:PORT\"";
const KEY: &str = "lookup.rpc";
const LOOKUP_PATH: &str = "/local.b1.Stock/Lookup";
const REFLECTION_PATH: &str = "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo";
const TEA: &str = r#"{"sku":"tea"}"#;
/// Harmless and synthetic: it only shows which listener received granted metadata.
const MARKER_KEY: &str = "x-trial-marker";
const MARKER: &str = "synthetic-marker-not-a-secret";
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
/// Waited before a listener's record is read, so a late dial would still show.
const SETTLE: Duration = Duration::from_millis(200);

// ---------------------------------------------------------------------------
// Synthetic listener: the stock service and v1 reflection, both recorded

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

/// One RPC as the listener's HTTP/2 server read it, before any body.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    scheme: Option<String>,
    authority: Option<String>,
    marker: Vec<String>,
}

#[derive(Clone, Default)]
struct Probe {
    accepted: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Seen>>>,
}

impl Probe {
    fn record<B>(&self, request: &http::Request<B>) {
        let uri = request.uri();
        let marker = request
            .headers()
            .get_all(MARKER_KEY)
            .iter()
            .map(|value| value.to_str().unwrap_or("<opaque>").to_owned())
            .collect();
        self.requests.lock().unwrap().push(Seen {
            path: uri.path().to_owned(),
            scheme: uri.scheme_str().map(str::to_owned),
            authority: uri
                .authority()
                .map(|authority| authority.as_str().to_owned()),
            marker,
        });
    }
}

/// A routed service that records each request it is handed, then delegates.
#[derive(Clone)]
struct Recorded<S> {
    inner: S,
    probe: Probe,
}

impl<S: NamedService> NamedService for Recorded<S> {
    const NAME: &'static str = S::NAME;
}

impl<S, B> Service<http::Request<B>> for Recorded<S>
where
    S: Service<http::Request<B>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<B>) -> S::Future {
        self.probe.record(&request);
        self.inner.call(request)
    }
}

struct Listener {
    addr: SocketAddr,
    probe: Probe,
}

impl Listener {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let probe = Probe::default();
        let accepted = probe.accepted.clone();
        let incoming = TcpListenerStream::new(listener).map(move |connection| {
            accepted.fetch_add(1, Ordering::SeqCst);
            connection
        });
        let reflection = tonic_reflection::server::Builder::configure()
            .include_reflection_service(false)
            .register_file_descriptor_set(provided_set())
            .build_v1()
            .expect("v1 reflection");
        tokio::spawn(
            Server::builder()
                .add_service(Recorded {
                    inner: StockServer::new(StockService),
                    probe: probe.clone(),
                })
                .add_service(Recorded {
                    inner: reflection,
                    probe: probe.clone(),
                })
                .serve_with_incoming(incoming),
        );
        Self { addr, probe }
    }

    /// TCP accepts and RPCs so far, read after [`SETTLE`].
    async fn settled(&self) -> (usize, Vec<Seen>) {
        tokio::time::sleep(SETTLE).await;
        (
            self.probe.accepted.load(Ordering::SeqCst),
            self.probe.requests.lock().unwrap().clone(),
        )
    }
}

// ---------------------------------------------------------------------------
// Documents, grants and the four routes to one call

#[derive(Clone, Copy, Debug)]
enum Form {
    Bare,
    Grpc,
    Grpcs,
}

impl Form {
    const ALL: [Self; 3] = [Self::Bare, Self::Grpc, Self::Grpcs];

    fn location(self, addr: SocketAddr) -> String {
        let scheme = match self {
            Self::Bare => "",
            Self::Grpc => "grpc://",
            Self::Grpcs => "grpcs://",
        };
        format!("{scheme}{addr}")
    }
}

#[derive(Clone, Copy, Debug)]
enum Route {
    /// `stock.obi.json`: supplied descriptors, `resolve`, `authorize`, one call.
    Embedded,
    /// `stock.reflect.obi.json`: location-only, `resolve_reflecting`, `authorize`, one call.
    Reflected,
    /// `stock.obi.json`: supplied descriptors through `attempt`, one call.
    EmbeddedAttempt,
    /// `stock.reflect.obi.json`: location-only through `attempt`, one call.
    ReflectedAttempt,
}

impl Route {
    const ALL: [Self; 4] = [
        Self::Embedded,
        Self::Reflected,
        Self::EmbeddedAttempt,
        Self::ReflectedAttempt,
    ];

    fn fixture(self) -> &'static str {
        match self {
            Self::Embedded | Self::EmbeddedAttempt => EMBEDDED,
            Self::Reflected | Self::ReflectedAttempt => LOCATION_ONLY,
        }
    }

    /// The RPCs a dispatched run shows its listener, in order. Reflection and the call
    /// each build their own lazy channel, so each RPC is also one TCP accept.
    fn paths(self) -> &'static [&'static str] {
        match self {
            Self::Embedded | Self::EmbeddedAttempt => &[LOOKUP_PATH],
            Self::Reflected | Self::ReflectedAttempt => &[REFLECTION_PATH, LOOKUP_PATH],
        }
    }
}

fn document(fixture: &str, location: &str) -> ConformantDocument {
    assert!(
        fixture.contains(FIXTURE_LOCATION),
        "fixture location is missing"
    );
    let text = fixture.replacen(FIXTURE_LOCATION, &format!("\"{location}\""), 1);
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

/// The descriptor set the embedded fixture carries, read back through the adapter.
fn provided_set() -> FileDescriptorSet {
    let fixture = document(EMBEDDED, "grpc://127.0.0.1:1");
    let binding = GrpcBinding::resolve(&fixture.binding(KEY).expect("binding key"))
        .expect("embedded resolves");
    let file = (binding.method().input().parent_pool().files())
        .map(|file| file.file_descriptor_proto().clone())
        .collect();
    FileDescriptorSet { file }
}

/// One binding context for every route: the marker, the election if any, and
/// reflection consent covering the marker. Consent is not read with supplied
/// descriptors.
fn grant(destination: SocketAddr, elect: bool) -> LoopbackGrant {
    let grant = LoopbackGrant::new(destination, DEADLINE)
        .expect("loopback grant")
        .with_metadata(MARKER_KEY, MARKER)
        .expect("marker metadata");
    let grant = if elect {
        grant.elect_plaintext()
    } else {
        grant
    };
    grant.authorize_reflection()
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The transport or destination decision refused; nothing was dialed.
    Refused(Refusal),
    /// Reflection's own consent refused. No case here expects it: consent always
    /// covers the grant, so seeing it means the transport decision was bypassed.
    ReflectionNotAuthorized,
    /// Dialed, and TLS failed: a local failure, and nothing after it.
    NoTls,
    /// Dispatched: `{"count":7}`, then `Completed`.
    Completed,
    /// Anything else the caller observed.
    Other(Vec<String>),
}

async fn run(route: Route, location: &str, grant: &LoopbackGrant) -> Outcome {
    let document = document(route.fixture(), location);
    let binding = document.binding(KEY).expect("binding key");
    let interaction = match route {
        Route::Embedded => GrpcBinding::resolve(&binding)
            .expect("embedded resolves")
            .authorize(grant)
            .map_err(ResolveError::Refused),
        Route::Reflected => match GrpcBinding::resolve_reflecting(&binding, grant).await {
            Ok(resolved) => resolved.authorize(grant).map_err(ResolveError::Refused),
            Err(error) => Err(error),
        },
        Route::EmbeddedAttempt | Route::ReflectedAttempt => GrpcBinding::attempt(&binding, grant)
            .await
            .map(|(_, interaction)| interaction),
    };
    match interaction {
        Ok(interaction) => lookup(interaction).await,
        Err(ResolveError::Refused(refusal)) => Outcome::Refused(refusal),
        Err(ResolveError::ReflectionNotAuthorized(_)) => Outcome::ReflectionNotAuthorized,
        Err(ResolveError::Reflection(ReflectionFailure::NotConnected(ConnectFailure::Tls))) => {
            Outcome::NoTls
        }
        Err(other) => Outcome::Other(vec![format!("{other:?}")]),
    }
}

async fn lookup(interaction: Interaction) -> Outcome {
    let Interaction::Unary(call) = interaction else {
        panic!("Lookup is unary");
    };
    let mut outputs = match call.start(Some(&json(TEA))) {
        Ok(outputs) => outputs,
        Err(refusal) => return Outcome::Refused(refusal),
    };
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(WAIT, outputs.next())
            .await
            .expect("an event within the wait");
        let terminal = !matches!(event, Event::Output(_));
        seen.push(event);
        if terminal {
            break;
        }
    }
    match seen.as_slice() {
        [Event::Output(value), Event::Completed]
            if value.semantic_eq(&json(r#"{"count":7}"#)) == Some(true) =>
        {
            Outcome::Completed
        }
        [Event::Failed(Failure::Local(LocalFailure::NotConnected(ConnectFailure::Tls)))] => {
            Outcome::NoTls
        }
        _ => Outcome::Other(seen.iter().map(|event| format!("{event:?}")).collect()),
    }
}

/// Plaintext h2c to exactly `addr`: the route's RPCs, one accept each, every one
/// carrying the marker once.
fn dispatched_to(addr: SocketAddr, route: Route, accepted: usize, seen: &[Seen]) -> bool {
    let authority = addr.to_string();
    let paths: Vec<&str> = seen.iter().map(|rpc| rpc.path.as_str()).collect();
    accepted == route.paths().len()
        && paths == route.paths()
        && seen.iter().all(|rpc| {
            rpc.scheme.as_deref() == Some("http")
                && rpc.authority.as_deref() == Some(authority.as_str())
                && rpc.marker == [MARKER]
        })
}

// ---------------------------------------------------------------------------
// The comparison

/// The transport decision alone, the same on every route. `None` means it passes.
fn transport(form: Form, elect: bool) -> Option<Refusal> {
    match (form, elect) {
        (Form::Bare, false) => Some(Refusal::TransportElectionRequired),
        // The election never downgrades TLS.
        (Form::Grpcs, true) => Some(Refusal::TransportConflict),
        (Form::Bare, true) | (Form::Grpc, _) | (Form::Grpcs, false) => None,
    }
}

/// What every route does with the location's listener granted.
fn matched(form: Form, elect: bool) -> Outcome {
    let dialed = match form {
        Form::Grpcs => Outcome::NoTls,
        Form::Bare | Form::Grpc => Outcome::Completed,
    };
    transport(form, elect).map_or(dialed, Outcome::Refused)
}

#[tokio::test]
async fn transport_choice_on_the_wire_for_the_call_and_for_reflection() {
    let mut incorrect = Vec::new();
    for form in Form::ALL {
        for elect in [false, true] {
            let want = matched(form, elect);
            for route in Route::ALL {
                // A fresh listener per run, so every accept and RPC is this run's.
                let server = Listener::start().await;
                let location = form.location(server.addr);
                let got = run(route, &location, &grant(server.addr, elect)).await;
                let (accepted, seen) = server.settled().await;
                eprintln!(
                    "[record] {location} elect={elect} {route:?}: {got:?}; accepts {accepted}; {seen:?}"
                );
                let wire = match got {
                    Outcome::Completed => dispatched_to(server.addr, route, accepted, &seen),
                    Outcome::NoTls => accepted == 1 && seen.is_empty(),
                    _ => accepted == 0 && seen.is_empty(),
                };
                if got != want || !wire {
                    incorrect.push(format!(
                        "{location} elect={elect} {route:?}: expected {want:?}, got {got:?}; accepts {accepted}; {seen:?}"
                    ));
                }
            }
        }
    }
    assert!(
        incorrect.is_empty(),
        "transport choice:\n{}",
        incorrect.join("\n")
    );
}

#[tokio::test]
async fn grpcs_never_becomes_plaintext_with_or_without_the_election() {
    // Both grants on one listener that has no TLS: neither brings it an RPC or a retry.
    let server = Listener::start().await;
    let location = Form::Grpcs.location(server.addr);
    for route in Route::ALL {
        let plain = run(route, &location, &grant(server.addr, false)).await;
        let elected = run(route, &location, &grant(server.addr, true)).await;
        assert_eq!(
            (&plain, &elected),
            (
                &Outcome::NoTls,
                &Outcome::Refused(Refusal::TransportConflict)
            ),
            "{route:?}"
        );
    }
    let (accepted, seen) = server.settled().await;
    assert_eq!((accepted, seen.len()), (Route::ALL.len(), 0), "{seen:?}");
}

#[tokio::test]
async fn mismatched_local_authority_reaches_neither_paired_listener() {
    // The location names one live listener; the grant authorizes the other.
    let (named, granted) = (Listener::start().await, Listener::start().await);
    let mut incorrect = Vec::new();
    for form in Form::ALL {
        for elect in [false, true] {
            let location = form.location(named.addr);
            // The transport decision precedes the destination decision.
            let want = transport(form, elect).map_or_else(
                || {
                    Outcome::Refused(Refusal::DestinationMismatch {
                        location: location.clone(),
                        authorized: granted.addr.into(),
                    })
                },
                Outcome::Refused,
            );
            for route in Route::ALL {
                let got = run(route, &location, &grant(granted.addr, elect)).await;
                let (on_named, on_granted) = (named.settled().await, granted.settled().await);
                eprintln!(
                    "[record] {location} under {} elect={elect} {route:?}: {got:?}; named {:?}; granted {:?}",
                    granted.addr, on_named.0, on_granted.0
                );
                let silent =
                    |(accepted, seen): &(usize, Vec<Seen>)| *accepted == 0 && seen.is_empty();
                if got != want || !silent(&on_named) || !silent(&on_granted) {
                    incorrect.push(format!(
                        "{location} elect={elect} {route:?}: expected {want:?}, got {got:?}; named {on_named:?}; granted {on_granted:?}"
                    ));
                }
            }
        }
    }
    assert!(
        incorrect.is_empty(),
        "mismatched authority:\n{}",
        incorrect.join("\n")
    );

    // Control: the same marker under a grant for the named listener reaches it, and
    // only it, on every route.
    let location = Form::Grpc.location(named.addr);
    for route in Route::ALL {
        let got = run(route, &location, &grant(named.addr, false)).await;
        assert_eq!(got, Outcome::Completed, "control {route:?}");
    }
    let (accepted, seen) = named.settled().await;
    let paths: Vec<&str> = seen.iter().map(|rpc| rpc.path.as_str()).collect();
    let want: Vec<&str> = Route::ALL
        .iter()
        .flat_map(|route| route.paths().iter().copied())
        .collect();
    assert_eq!(
        want,
        [
            LOOKUP_PATH,
            REFLECTION_PATH,
            LOOKUP_PATH,
            LOOKUP_PATH,
            REFLECTION_PATH,
            LOOKUP_PATH
        ]
    );
    assert_eq!((accepted, paths), (want.len(), want), "{seen:?}");
    assert!(seen.iter().all(|rpc| rpc.marker == [MARKER]), "{seen:?}");
    let (accepted, seen) = granted.settled().await;
    assert_eq!((accepted, seen.len()), (0, 0), "{seen:?}");
}
