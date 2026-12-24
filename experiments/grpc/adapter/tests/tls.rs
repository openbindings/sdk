//! TLS and names on the wire: what the bound call and Server Reflection send to a
//! listener that has TLS, and that nothing of an RPC is sent when the handshake fails or
//! the transport decision refuses.
//!
//! Every route to one call is driven, supplied descriptors first, then reflection. The
//! listener terminates TLS itself with the public test leaf (`localhost` and 127.0.0.1),
//! so accepts, finished and failed handshakes, and RPCs are counted separately. Every
//! listener is on this computer, and `localhost` is the only name looked up. That says
//! nothing about real networks, public authorities or load balancers.
//!
//! `[record]` rows go to stderr (`-- --nocapture`) and carry each handshake failure as
//! the server saw it. `fixtures/tls/make.sh` makes the certificates again.
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use grpc_kind_trial::{
    ConnectFailure, Event, Failure, Grant, GrantError, GrpcBinding, Interaction, ReflectionFailure,
    Refusal, ResolveError,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost_types::FileDescriptorSet;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        RootCertStore, ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _},
        server::WebPkiClientVerifier,
    },
    server::TlsStream,
};
use tokio_stream::{Stream, wrappers::ReceiverStream};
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
/// The root that signed the listener's leaf.
const CA: &[u8] = include_bytes!("fixtures/tls/ca.pem");
/// An unrelated root.
const OTHER_CA: &[u8] = include_bytes!("fixtures/tls/other-ca.pem");
const CLIENT: &[u8] = include_bytes!("fixtures/tls/client.pem");
const CLIENT_KEY: &[u8] = include_bytes!("fixtures/tls/client-key.pem");
/// The location both fixtures carry, replaced whole by each case's own.
const FIXTURE_LOCATION: &str = "\"grpc://127.0.0.1:PORT\"";
const KEY: &str = "lookup.rpc";
const LOOKUP_PATH: &str = "/local.b1.Stock/Lookup";
const REFLECTION_PATH: &str = "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo";
/// Harmless and synthetic: it only shows which listener received granted metadata.
const MARKER_KEY: &str = "x-trial-marker";
const MARKER: &str = "synthetic-marker-not-a-secret";
const DEADLINE: Duration = Duration::from_secs(10);
/// For a peer that never answers the handshake.
const SHORT_DEADLINE: Duration = Duration::from_millis(500);
const WAIT: Duration = Duration::from_secs(5);
/// Waited before a listener's record is read, so a late dial would still show.
const SETTLE: Duration = Duration::from_millis(200);
/// An empty HTTP/2 SETTINGS frame: what a plaintext gRPC server says first.
const PLAINTEXT_SETTINGS: &[u8] = &[0, 0, 0, 4, 0, 0, 0, 0, 0];
/// TLS record content types.
const ALERT: u8 = 21;
const HANDSHAKE: u8 = 22;

// ---------------------------------------------------------------------------
// Synthetic listener: the stock service and v1 reflection behind TLS, all recorded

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
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    path: String,
    scheme: Option<String>,
    authority: Option<String>,
    marker: Vec<String>,
}

/// Everything one listener saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Wire {
    /// TCP accepts.
    accepted: usize,
    /// Finished handshakes, each with the protocol ALPN selected.
    secured: Vec<Option<String>>,
    /// Failed handshakes, as the server saw them.
    failed: Vec<String>,
    rpcs: Vec<Seen>,
    /// What the client sent on each connection no gRPC server was given, once closed:
    /// decrypted for [`Peer::NoAlpn`], as it arrived for [`Peer::Raw`].
    bytes: Vec<Vec<u8>>,
}

type Record = Arc<Mutex<Wire>>;

/// A routed service that records each request it is handed, then delegates.
#[derive(Clone)]
struct Recorded<S> {
    inner: S,
    record: Record,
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
        let uri = request.uri();
        let marker = request
            .headers()
            .get_all(MARKER_KEY)
            .iter()
            .map(|value| value.to_str().unwrap_or("<opaque>").to_owned())
            .collect();
        self.record.lock().unwrap().rpcs.push(Seen {
            path: uri.path().to_owned(),
            scheme: uri.scheme_str().map(str::to_owned),
            authority: uri
                .authority()
                .map(|authority| authority.as_str().to_owned()),
            marker,
        });
        self.inner.call(request)
    }
}

#[derive(Clone, Copy)]
enum Peer {
    /// TLS with `h2`, then the gRPC services.
    Grpc,
    /// As `Grpc`, for clients with a certificate from [`CA`] only.
    Mutual,
    /// TLS that selects no protocol; what follows the handshake is read and kept.
    NoAlpn,
    /// No TLS: read one whole record, answer with these bytes, then read to the end.
    Raw(&'static [u8]),
}

struct Listener {
    addr: SocketAddr,
    record: Record,
}

impl Listener {
    async fn start(peer: Peer) -> Self {
        Self::start_on(Ipv4Addr::LOCALHOST.into(), peer)
            .await
            .expect("loopback listener")
    }

    async fn start_on(ip: IpAddr, peer: Peer) -> io::Result<Self> {
        let listener = TcpListener::bind((ip, 0)).await?;
        let addr = listener.local_addr()?;
        let record = Record::default();
        let (secured, incoming) = mpsc::channel(1);
        let reflection = tonic_reflection::server::Builder::configure()
            .include_reflection_service(false)
            .register_file_descriptor_set(provided_set())
            .build_v1()
            .expect("v1 reflection");
        tokio::spawn(
            Server::builder()
                .add_service(Recorded {
                    inner: StockServer::new(StockService),
                    record: record.clone(),
                })
                .add_service(Recorded {
                    inner: reflection,
                    record: record.clone(),
                })
                .serve_with_incoming(ReceiverStream::new(incoming)),
        );
        tokio::spawn(accept(listener, peer, record.clone(), secured));
        Ok(Self { addr, record })
    }

    fn grpcs(&self) -> String {
        format!("grpcs://{}", self.addr)
    }

    /// The record so far, read after [`SETTLE`].
    async fn settled(&self) -> Wire {
        tokio::time::sleep(SETTLE).await;
        self.record.lock().unwrap().clone()
    }
}

/// Connections the gRPC server is handed: only those whose handshake finished.
type Secured = mpsc::Sender<io::Result<TlsStream<TcpStream>>>;

async fn accept(listener: TcpListener, peer: Peer, record: Record, secured: Secured) {
    let acceptor = acceptor(peer);
    while let Ok((socket, _)) = listener.accept().await {
        record.lock().unwrap().accepted += 1;
        // On its own task, so a stalled connection cannot hide a second dial.
        tokio::spawn(connection(
            socket,
            peer,
            acceptor.clone(),
            record.clone(),
            secured.clone(),
        ));
    }
}

async fn connection(
    mut socket: TcpStream,
    peer: Peer,
    acceptor: TlsAcceptor,
    record: Record,
    secured: Secured,
) {
    if let Peer::Raw(answer) = peer {
        let mut bytes = Vec::new();
        while !holds_a_record(&bytes) && read(&mut socket, &mut bytes).await {}
        let _ = socket.write_all(answer).await;
        while read(&mut socket, &mut bytes).await {}
        record.lock().unwrap().bytes.push(bytes);
        return;
    }
    let mut stream = match acceptor.accept(socket).await {
        Ok(stream) => stream,
        Err(error) => {
            record.lock().unwrap().failed.push(error.to_string());
            return;
        }
    };
    let protocol = (stream.get_ref().1.alpn_protocol())
        .map(|protocol| String::from_utf8_lossy(protocol).into_owned());
    record.lock().unwrap().secured.push(protocol);
    if matches!(peer, Peer::Grpc | Peer::Mutual) {
        let _ = secured.send(Ok(stream)).await;
    } else {
        let mut bytes = Vec::new();
        while read(&mut stream, &mut bytes).await {}
        record.lock().unwrap().bytes.push(bytes);
    }
}

/// Append what arrives next. `false` once the client has closed, cleanly or not.
async fn read(from: &mut (impl tokio::io::AsyncRead + Unpin), bytes: &mut Vec<u8>) -> bool {
    from.read_buf(bytes).await.is_ok_and(|count| count > 0)
}

fn holds_a_record(bytes: &[u8]) -> bool {
    match bytes {
        [_, _, _, high, low, body @ ..] => {
            body.len() >= usize::from(u16::from_be_bytes([*high, *low]))
        }
        _ => false,
    }
}

fn acceptor(peer: Peer) -> TlsAcceptor {
    let builder = ServerConfig::builder();
    let builder = if matches!(peer, Peer::Mutual) {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(CA).expect("the public test authority"))
            .expect("an anchor");
        let verifier = WebPkiClientVerifier::builder(Arc::new(roots)).build();
        builder.with_client_cert_verifier(verifier.expect("a verifier"))
    } else {
        builder.with_no_client_auth()
    };
    let leaf = CertificateDer::from_pem_slice(include_bytes!("fixtures/tls/server.pem"));
    let key = PrivateKeyDer::from_pem_slice(include_bytes!("fixtures/tls/server-key.pem"));
    let mut config = builder
        .with_single_cert(
            vec![leaf.expect("the public test leaf")],
            key.expect("the public test key"),
        )
        .expect("leaf and key belong together");
    if !matches!(peer, Peer::NoAlpn) {
        config.alpn_protocols = vec![b"h2".to_vec()];
    }
    TlsAcceptor::from(Arc::new(config))
}

// ---------------------------------------------------------------------------
// Documents, grants and the four routes to one call

#[derive(Clone, Copy, Debug)]
enum Route {
    /// `stock.obi.json`: supplied descriptors, `resolve`, `authorize`, one call.
    Embedded,
    /// `stock.obi.json`: supplied descriptors through `attempt`, one call.
    EmbeddedAttempt,
    /// `stock.reflect.obi.json`: location-only, `resolve_reflecting`, `authorize`, one call.
    Reflected,
    /// `stock.reflect.obi.json`: location-only through `attempt`, one call.
    ReflectedAttempt,
}

impl Route {
    const ALL: [Self; 4] = [
        Self::Embedded,
        Self::EmbeddedAttempt,
        Self::Reflected,
        Self::ReflectedAttempt,
    ];

    fn fixture(self) -> &'static str {
        match self {
            Self::Embedded | Self::EmbeddedAttempt => EMBEDDED,
            Self::Reflected | Self::ReflectedAttempt => LOCATION_ONLY,
        }
    }

    /// The RPCs a dispatched run shows its listener, in order. Reflection and the call
    /// each make their own connection, so each RPC is also one accept and handshake.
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

/// `grant` with the marker and reflection consent covering it, and no TLS material.
fn marked(grant: Grant) -> Grant {
    grant
        .with_metadata(MARKER_KEY, MARKER)
        .expect("marker metadata")
        .authorize_reflection()
}

fn grant(destination: SocketAddr, deadline: Duration) -> Grant {
    marked(Grant::new(destination, deadline).expect("an address"))
}

fn named(host: &str, port: u16) -> Grant {
    marked(Grant::named(host, port, DEADLINE).expect("a name"))
}

fn trust(grant: Grant, ca: &[u8]) -> Grant {
    grant.with_tls_ca(ca).expect("a public test authority")
}

fn trusting(destination: SocketAddr, ca: &[u8]) -> Grant {
    trust(grant(destination, DEADLINE), ca)
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The transport or destination decision refused; nothing was dialed.
    Refused(Refusal),
    /// Dialed, and no connection was made.
    Unconnected(ConnectFailure),
    /// The grant's deadline passed before the call was opened.
    DeadlineElapsed,
    /// Dispatched: `{"count":7}`, then `Completed`.
    Completed,
    /// Anything else the caller observed.
    Other(Vec<String>),
}

async fn run(route: Route, location: &str, grant: &Grant) -> Outcome {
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
        Err(ResolveError::Reflection(ReflectionFailure::NotConnected(why))) => {
            Outcome::Unconnected(why)
        }
        Err(ResolveError::Reflection(ReflectionFailure::DeadlineElapsed)) => {
            Outcome::DeadlineElapsed
        }
        Err(other) => Outcome::Other(vec![format!("{other:?}")]),
    }
}

async fn lookup(interaction: Interaction) -> Outcome {
    let Interaction::Unary(call) = interaction else {
        panic!("Lookup is unary");
    };
    let mut outputs = match call.start(Some(&json(r#"{"sku":"tea"}"#))) {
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
        [Event::Failed(Failure::Refused(Refusal::NotConnected(why)))] => Outcome::Unconnected(*why),
        [Event::Failed(Failure::Refused(Refusal::DeadlineElapsed))] => Outcome::DeadlineElapsed,
        _ => Outcome::Other(seen.iter().map(|event| format!("{event:?}")).collect()),
    }
}

/// What a completed run of `route` leaves on its listener: per RPC one accept, one
/// finished `h2` handshake, the `https` scheme, the location's host and port as the
/// authority, and the marker once.
fn completed(route: Route, authority: &str) -> Wire {
    let rpcs: Vec<Seen> = (route.paths().iter())
        .map(|path| Seen {
            path: (*path).to_owned(),
            scheme: Some("https".to_owned()),
            authority: Some(authority.to_owned()),
            marker: vec![MARKER.to_owned()],
        })
        .collect();
    Wire {
        accepted: rpcs.len(),
        secured: vec![Some("h2".to_owned()); rpcs.len()],
        rpcs,
        ..Wire::default()
    }
}

/// The content type of each TLS record in `bytes`.
fn record_types(mut bytes: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    while let [kind, _, _, high, low, body @ ..] = bytes {
        types.push(*kind);
        let length = usize::from(u16::from_be_bytes([*high, *low]));
        bytes = body.get(length..).unwrap_or_default();
    }
    types
}

/// One connection carried a ClientHello and at most a closing alert: no HTTP/2 preface,
/// request or metadata, encrypted or not, and no second dial.
fn assert_only_a_client_hello(wire: &Wire, context: &str) {
    assert_eq!(wire.accepted, 1, "{context}: {wire:?}");
    let [bytes] = wire.bytes.as_slice() else {
        panic!("{context}: one closed connection expected: {wire:?}");
    };
    assert!(
        matches!(
            record_types(bytes).as_slice(),
            [HANDSHAKE] | [HANDSHAKE, ALERT]
        ),
        "{context}: {bytes:?}"
    );
    assert_eq!(bytes.get(5), Some(&1), "{context}: not a ClientHello");
    for text in ["PRI * HTTP/2.0", MARKER_KEY, MARKER, LOOKUP_PATH] {
        assert!(
            !bytes
                .windows(text.len())
                .any(|window| window == text.as_bytes()),
            "{context}: {text:?} was sent in the clear"
        );
    }
}

// ---------------------------------------------------------------------------
// The matching certificate

#[tokio::test]
async fn a_matching_ca_completes_over_tls_on_every_route() {
    for route in Route::ALL {
        let server = Listener::start(Peer::Grpc).await;
        let got = run(route, &server.grpcs(), &trusting(server.addr, CA)).await;
        let wire = server.settled().await;
        eprintln!("[record] matching CA {route:?}: {got:?}; {wire:?}");
        assert_eq!(got, Outcome::Completed, "{route:?}: {wire:?}");
        assert_eq!(
            wire,
            completed(route, &server.addr.to_string()),
            "{route:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Dialed, and ended before any RPC

#[tokio::test]
async fn an_unrelated_ca_ends_in_the_handshake_with_no_rpc_retry_or_downgrade() {
    for route in Route::ALL {
        let server = Listener::start(Peer::Grpc).await;
        let got = run(route, &server.grpcs(), &trusting(server.addr, OTHER_CA)).await;
        let wire = server.settled().await;
        eprintln!("[record] unrelated CA {route:?}: {got:?}; {wire:?}");
        assert_eq!(
            got,
            Outcome::Unconnected(ConnectFailure::Certificate),
            "{route:?}: {wire:?}"
        );
        // One dial: neither `v1alpha`, the bound call nor plaintext follows it.
        assert_eq!((wire.accepted, wire.failed.len()), (1, 1), "{route:?}");
        assert!(wire.secured.is_empty() && wire.rpcs.is_empty(), "{wire:?}");

        // Control: the same listener serves the matching CA.
        let got = run(route, &server.grpcs(), &trusting(server.addr, CA)).await;
        assert_eq!(got, Outcome::Completed, "control {route:?}");
    }
}

/// The leaf names `localhost` and 127.0.0.1; its signer is trusted.
#[tokio::test]
async fn a_certificate_for_another_name_ends_in_the_handshake() {
    for route in Route::ALL {
        let server = Listener::start(Peer::Grpc).await;
        let elsewhere = trusting(server.addr, CA)
            .with_server_name("other.example")
            .expect("name");
        let got = run(route, &server.grpcs(), &elsewhere).await;
        let wire = server.settled().await;
        eprintln!("[record] another name {route:?}: {got:?}; {wire:?}");
        assert_eq!(
            got,
            Outcome::Unconnected(ConnectFailure::CertificateName),
            "{route:?}: {wire:?}"
        );
        assert_eq!((wire.accepted, wire.failed.len()), (1, 1), "{route:?}");
        assert!(wire.secured.is_empty() && wire.rpcs.is_empty(), "{wire:?}");
    }
}

/// Without a CA in the grant the operating system decides, and it does not know this one.
/// That it accepts a public authority is not shown: that needs a server elsewhere.
#[tokio::test]
async fn without_a_ca_the_hosts_own_trust_decides() {
    for route in Route::ALL {
        let server = Listener::start(Peer::Grpc).await;
        let got = run(route, &server.grpcs(), &grant(server.addr, DEADLINE)).await;
        let wire = server.settled().await;
        assert_eq!(
            got,
            Outcome::Unconnected(ConnectFailure::Certificate),
            "{route:?}: {wire:?}"
        );
        assert_eq!(wire.accepted, 1, "{route:?}: {wire:?}");
        assert!(wire.rpcs.is_empty(), "{wire:?}");
    }
}

#[tokio::test]
async fn a_client_identity_reaches_the_server_that_asks_for_one() {
    for route in Route::ALL {
        let server = Listener::start(Peer::Mutual).await;
        let known = trusting(server.addr, CA)
            .with_client_identity(CLIENT, CLIENT_KEY)
            .expect("the public test identity");
        let got = run(route, &server.grpcs(), &known).await;
        assert_eq!(got, Outcome::Completed, "{route:?}");

        // Without one, no RPC reaches the services, whatever the client sees of it.
        let server = Listener::start(Peer::Mutual).await;
        let got = run(route, &server.grpcs(), &trusting(server.addr, CA)).await;
        let wire = server.settled().await;
        assert_ne!(got, Outcome::Completed, "{route:?}");
        assert!(wire.rpcs.is_empty(), "{route:?}: {wire:?}");
    }
    let mixed = grant(([127, 0, 0, 1], 1).into(), DEADLINE).with_client_identity(CA, CLIENT_KEY);
    assert!(matches!(mixed, Err(GrantError::Tls(_))), "{mixed:?}");
}

// ---------------------------------------------------------------------------
// Names

/// The listener has 127.0.0.1 only. Where `localhost` is ::1 as well, the call also has
/// to go on to the address that accepts.
#[tokio::test]
async fn a_name_is_looked_up_verified_and_sent_as_the_authority() {
    for host in ["localhost", "LocalHost"] {
        for route in Route::ALL {
            let server = Listener::start(Peer::Grpc).await;
            let authority = format!("{host}:{}", server.addr.port());
            let trusted = trust(named("localhost", server.addr.port()), CA);
            let got = run(route, &format!("grpcs://{authority}"), &trusted).await;
            let wire = server.settled().await;
            assert_eq!(got, Outcome::Completed, "{host} {route:?}: {wire:?}");
            assert_eq!(wire, completed(route, &authority), "{host} {route:?}");
        }
    }
}

/// The host says where a name or an address is reached. Only the socket changes: `localhost`
/// and `127.0.0.1` at port 443, where nothing of this test listens, are verified and sent as
/// the authority.
#[tokio::test]
async fn a_host_can_say_where_a_destination_is_reached() {
    for to in ["localhost:443", "127.0.0.1:443"] {
        for route in Route::ALL {
            let server = Listener::start(Peer::Grpc).await;
            let at = server.addr;
            let location = format!("grpcs://{to}");
            let grant = Grant::replacing(&location, DEADLINE).expect("an address");
            let trusted = trust(marked(grant), CA)
                .with_addresses(move |asked| (asked.to_string() == to).then_some(at));
            let got = run(route, &location, &trusted).await;
            let wire = server.settled().await;
            assert_eq!(got, Outcome::Completed, "{to} {route:?}: {wire:?}");
            assert_eq!(wire, completed(route, to), "{to} {route:?}");
        }
    }
}

/// The server listens at the very address or name, so a lookup or a direct connection would
/// reach it.
#[tokio::test]
async fn a_destination_the_host_has_no_address_for_is_not_looked_up() {
    for host in ["localhost", "127.0.0.1"] {
        for route in Route::ALL {
            let server = Listener::start(Peer::Grpc).await;
            let location = format!("grpcs://{host}:{}", server.addr.port());
            let grant = Grant::replacing(&location, DEADLINE).expect("an address");
            let trusted = trust(marked(grant), CA).with_addresses(|_| None);
            let got = run(route, &location, &trusted).await;
            assert_eq!(
                got,
                Outcome::Unconnected(ConnectFailure::NameLookup),
                "{host} {route:?}"
            );
            assert_eq!(server.settled().await, Wire::default(), "{host} {route:?}");
        }
    }
}

/// The host's answer moves the socket and nothing else: a certificate for another name is
/// refused, though the address is the server's.
#[tokio::test]
async fn an_address_from_the_host_is_no_reason_to_trust_it() {
    for route in Route::ALL {
        let server = Listener::start(Peer::Grpc).await;
        let at = server.addr;
        let trusted = trust(named("other.example", 443), CA).with_addresses(move |_| Some(at));
        let got = run(route, "grpcs://other.example:443", &trusted).await;
        assert_eq!(
            got,
            Outcome::Unconnected(ConnectFailure::CertificateName),
            "{route:?}"
        );
        assert!(server.settled().await.rpcs.is_empty(), "{route:?}");
    }
}

/// An address on this computer that is not a loopback one, so the packets stay here. The
/// leaf does not name it.
#[tokio::test]
async fn an_address_that_is_not_loopback_is_verified_by_its_own_or_the_granted_name() {
    // Connecting a UDP socket sends nothing; it only picks this computer's own address.
    let own = UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| socket.connect("192.0.2.1:9").map(|()| socket))
        .and_then(|socket| socket.local_addr());
    let Some(own) = own.ok().filter(|own| !own.ip().is_loopback()) else {
        eprintln!("[record] SKIPPED: this computer has no address but loopback");
        return;
    };
    for route in Route::ALL {
        let server = Listener::start_on(own.ip(), Peer::Grpc)
            .await
            .expect("a listener on this computer's own address");
        let trusted = trusting(server.addr, CA);
        let got = run(route, &server.grpcs(), &trusted).await;
        assert_eq!(
            got,
            Outcome::Unconnected(ConnectFailure::CertificateName),
            "{route:?}"
        );
        assert!(server.settled().await.rpcs.is_empty(), "{route:?}");
        // The granted name replaces only what is verified, never the authority.
        let verified = trusted.with_server_name("localhost").expect("name");
        let got = run(route, &server.grpcs(), &verified).await;
        let wire = server.settled().await;
        assert_eq!(got, Outcome::Completed, "{route:?}: {wire:?}");
        let authority = server.addr.to_string();
        assert_eq!(wire.rpcs, completed(route, &authority).rpcs, "{route:?}");
    }
}

#[tokio::test]
async fn an_address_nobody_listens_on_is_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    drop(listener);
    for route in Route::ALL {
        for scheme in ["grpc", "grpcs"] {
            let got = run(route, &format!("{scheme}://{addr}"), &grant(addr, DEADLINE)).await;
            assert_eq!(
                got,
                Outcome::Unconnected(ConnectFailure::Unreachable),
                "{scheme} {route:?}"
            );
        }
    }
}

/// `.invalid` is reserved and exists nowhere, but the question would still leave this
/// computer.
#[tokio::test]
#[ignore = "asks for a name: run it where no lookup leaves the computer"]
async fn a_name_without_an_address_is_reported_as_such() {
    for route in Route::ALL {
        let got = run(
            route,
            "grpcs://name.invalid:443",
            &named("name.invalid", 443),
        )
        .await;
        assert_eq!(
            got,
            Outcome::Unconnected(ConnectFailure::NameLookup),
            "{route:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Handshakes that cannot finish

#[tokio::test]
async fn a_verified_peer_that_does_not_select_h2_is_sent_nothing() {
    for route in Route::ALL {
        let server = Listener::start(Peer::NoAlpn).await;
        let got = run(route, &server.grpcs(), &trusting(server.addr, CA)).await;
        let wire = server.settled().await;
        eprintln!("[record] no ALPN {route:?}: {got:?}; {wire:?}");
        assert_eq!(
            got,
            Outcome::Unconnected(ConnectFailure::Http2NotSelected),
            "{route:?}: {wire:?}"
        );
        // The handshake finished, and no application byte followed it.
        let want = Wire {
            accepted: 1,
            secured: vec![None],
            bytes: vec![Vec::new()],
            ..Wire::default()
        };
        assert_eq!(wire, want, "{route:?}");
    }
}

#[tokio::test]
async fn a_plaintext_peer_is_never_answered_in_plaintext() {
    for route in Route::ALL {
        let server = Listener::start(Peer::Raw(PLAINTEXT_SETTINGS)).await;
        let got = run(route, &server.grpcs(), &trusting(server.addr, CA)).await;
        let wire = server.settled().await;
        assert_eq!(
            got,
            Outcome::Unconnected(ConnectFailure::Tls),
            "{route:?}: {wire:?}"
        );
        assert_only_a_client_hello(&wire, &format!("plaintext peer {route:?}"));
    }
}

#[tokio::test]
async fn a_stalled_handshake_ends_at_the_local_deadline() {
    for route in Route::ALL {
        let server = Listener::start(Peer::Raw(&[])).await;
        let grant = grant(server.addr, SHORT_DEADLINE)
            .with_tls_ca(CA)
            .expect("a public test root");
        let got = run(route, &server.grpcs(), &grant).await;
        let wire = server.settled().await;
        assert_eq!(got, Outcome::DeadlineElapsed, "{route:?}: {wire:?}");
        assert_only_a_client_hello(&wire, &format!("stalled peer {route:?}"));
    }
}

// ---------------------------------------------------------------------------
// Refused before any dial

/// Elections of TLS and of plaintext contradict each other wherever they meet.
#[tokio::test]
async fn a_plaintext_election_beside_tls_is_refused_before_any_dial() {
    let server = Listener::start(Peer::Grpc).await;
    let addr = server.addr;
    let elected = trusting(addr, CA).elect_tls().elect_plaintext();
    let cases = [
        (server.grpcs(), grant(addr, DEADLINE).elect_plaintext()),
        (server.grpcs(), elected.clone()),
        (format!("grpc://{addr}"), elected.clone()),
        (addr.to_string(), elected),
    ];
    for (location, grant) in &cases {
        for route in Route::ALL {
            let got = run(route, location, grant).await;
            let want = Outcome::Refused(Refusal::TransportConflict);
            assert_eq!(got, want, "{location} {route:?}");
        }
    }
    assert_eq!(server.settled().await, Wire::default());
}

/// The grant's target replaces the source's location for the call and for reflection, and
/// the source's `grpcs://` still requires TLS of it (G-102, G-333, G-334).
#[tokio::test]
async fn a_replaced_target_is_reached_over_the_tls_its_source_requires() {
    for route in Route::ALL {
        let source = Listener::start(Peer::Grpc).await;
        // Its own case is kept in the authority, and the scheme's does not matter (G-029).
        for scheme in ["grpcs://", "GRPCS://", "grpc://"] {
            let server = Listener::start(Peer::Grpc).await;
            let authority = format!("LocalHost:{}", server.addr.port());
            let target = format!("{scheme}{authority}");
            let mut grant = Grant::replacing(&target, DEADLINE).expect("a target");
            if scheme == "grpc://" {
                grant = grant.elect_tls();
            }
            let got = run(route, &source.grpcs(), &trust(marked(grant), CA)).await;
            let wire = server.settled().await;
            assert_eq!(got, Outcome::Completed, "{target} {route:?}: {wire:?}");
            assert_eq!(wire, completed(route, &authority), "{target} {route:?}");
        }
        // One that says plaintext reaches nobody.
        let server = Listener::start(Peer::Grpc).await;
        let plaintext = format!("grpc://{}", server.addr);
        let plaintext = Grant::replacing(&plaintext, DEADLINE).expect("a target");
        assert_eq!(
            run(route, &source.grpcs(), &marked(plaintext)).await,
            Outcome::Refused(Refusal::TransportConflict),
            "{route:?}"
        );
        assert_eq!(server.settled().await, Wire::default(), "{route:?}");
        assert_eq!(source.settled().await, Wire::default(), "{route:?}");
    }
}

/// An election of TLS makes `grpc://` and a bare address TLS, on every route. Nothing is
/// sent in the clear first.
#[tokio::test]
async fn an_election_of_tls_replaces_plaintext() {
    for route in Route::ALL {
        for bare in [false, true] {
            let server = Listener::start(Peer::Grpc).await;
            let authority = server.addr.to_string();
            let location = if bare {
                authority.clone()
            } else {
                format!("grpc://{authority}")
            };
            let grant = trusting(server.addr, CA).elect_tls();
            let got = run(route, &location, &grant).await;
            let wire = server.settled().await;
            assert_eq!(got, Outcome::Completed, "{location} {route:?}: {wire:?}");
            assert_eq!(wire, completed(route, &authority), "{location} {route:?}");
        }
    }
}

#[tokio::test]
async fn a_ca_widens_neither_the_recipient_nor_reflection_consent() {
    // The location names one live listener; the grant authorizes the other. Both hold
    // the same trusted leaf, so only the recipient decision stands between them.
    let (named, granted) = (
        Listener::start(Peer::Grpc).await,
        Listener::start(Peer::Grpc).await,
    );
    let trusted = trusting(granted.addr, CA);
    for route in Route::ALL {
        let got = run(route, &named.grpcs(), &trusted).await;
        let want = Outcome::Refused(Refusal::DestinationMismatch {
            location: named.grpcs(),
            authorized: granted.addr.into(),
        });
        assert_eq!(got, want, "{route:?}");

        // The leaf also names `localhost`; the name is still not the address granted.
        let localhost = format!("grpcs://localhost:{}", granted.addr.port());
        let got = run(route, &localhost, &trusted).await;
        assert!(
            matches!(got, Outcome::Refused(Refusal::DestinationMismatch { .. })),
            "{route:?}: {got:?}"
        );
    }

    // A CA is not consent to reflect, and does not stretch consent over later metadata.
    let unconsented = Grant::new(granted.addr, DEADLINE)
        .and_then(|grant| grant.with_tls_ca(CA))
        .expect("trusting grant");
    let outgrown = trusted
        .with_metadata("x-trial-later", "synthetic")
        .expect("metadata");
    let location_only = document(LOCATION_ONLY, &granted.grpcs());
    let binding = location_only.binding(KEY).expect("binding key");
    for grant in [&unconsented, &outgrown] {
        let got = GrpcBinding::resolve_reflecting(&binding, grant)
            .await
            .map(|_| ());
        assert!(
            matches!(got, Err(ResolveError::ReflectionNotAuthorized(_))),
            "{got:?}"
        );
    }

    assert_eq!(named.settled().await, Wire::default());
    assert_eq!(granted.settled().await, Wire::default());
}
