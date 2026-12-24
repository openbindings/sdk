//! A source without a schema, through the SDK's ordinary invocation. The bridge asks
//! its caller for consent, reflects under the attempt's own context and calls. One
//! synthetic peer on 127.0.0.1 serves the stock methods and reflection, and logs the
//! credential of every connection, reflection stream and call it sees.
use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use grpc_kind_trial::{
    Code, ConnectFailure, Failure, GrpcBinding, ReflectionFailure, ReflectionVersion, Refusal,
    ResolveError,
};
use grpc_sdk_bridge_trial::{
    AdapterOutcome, Bridge, Host, PullProblem, Puller, Reach, Reflection, STATUS,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use openbindings_context::Context;
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, CancellationToken, DefaultOperationInvoker, InvocationError,
    InvocationOutput, OperationRequest, OutputEvent,
};
use openbindings_source_pull::{
    PullError, PullOutcome, PullRequest, PullResult, SourcePullerExt as _,
};
use prost_types::FileDescriptorSet;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
    sync::Notify,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        RootCertStore, ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _},
        server::WebPkiClientVerifier,
    },
};
use tokio_stream::{Stream, StreamExt as _, wrappers::TcpListenerStream};
use tonic::{
    Request, Response, Status, Streaming, codegen::InterceptedService, metadata::MetadataMap,
    transport::Server,
};
use tonic_reflection::server::Builder;

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const EMBEDDED: &str = include_str!("../../adapter/tests/fixtures/stock.obi.json");
const LOCATION_ONLY: &str = include_str!("../../adapter/tests/fixtures/stock.reflect.obi.json");
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
const TEA: &[&str] = &[r#"{"sku":"tea"}"#];
const NOTES: &[&str] = &[r#"{"text":"a"}"#, r#"{"text":"b"}"#];

// ---------------------------------------------------------------------------
// The peer

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);
impl Log {
    fn record(&self, metadata: &MetadataMap) {
        let of = |key| {
            let values = metadata.get_all(key).iter();
            let values: Vec<_> = values.map(|v| v.to_str().unwrap()).collect();
            values.join(",")
        };
        let mut entry = of("authorization");
        for value in metadata.get_all_bin("trace-bin") {
            entry += &format!(" {:?}", value.to_bytes().unwrap());
        }
        self.0.lock().unwrap().push(entry);
    }
    fn entries(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
    fn count(&self) -> usize {
        self.entries().len()
    }
}

#[derive(Clone, Default)]
struct Seen {
    connections: Arc<AtomicUsize>,
    v1: Log,
    v1alpha: Log,
    calls: Log,
}
impl Seen {
    /// Connections, `v1` streams, `v1alpha` streams, calls.
    fn counts(&self) -> (usize, usize, usize, usize) {
        let connections = self.connections.load(Ordering::SeqCst);
        (
            connections,
            self.v1.count(),
            self.v1alpha.count(),
            self.calls.count(),
        )
    }
}

struct StockService(Log);

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.0.record(request.metadata());
        match request.into_inner().sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            _ => Err(Status::not_found("unknown sku")),
        }
    }
    type WatchStream = Replies<StockLevel>;
    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.0.record(request.metadata());
        let levels = [7, 8].map(|count| Ok(StockLevel { count }));
        Ok(Response::new(Box::pin(tokio_stream::iter(levels))))
    }
    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        self.0.record(request.metadata());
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
        self.0.record(request.metadata());
        Ok(Response::new(Box::pin(request.into_inner())))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Serve {
    /// The router itself answers `UNIMPLEMENTED`.
    Absent,
    Reject(Code),
    Reflect,
    /// Lists these services, whatever its schema declares.
    List(&'static [&'static str]),
}

fn gate(
    log: Log,
    serve: Serve,
) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone + Send + Sync + 'static {
    move |request: Request<()>| {
        log.record(request.metadata());
        match serve {
            Serve::Reject(code) => Err(Status::new(code, "synthetic refusal")),
            _ => Ok(request),
        }
    }
}

struct Peer {
    address: SocketAddr,
    seen: Seen,
}
impl Peer {
    async fn start(v1: Serve, v1alpha: Serve) -> Self {
        Self::serve(v1, v1alpha, None).await
    }
    /// A server that has TLS and asks for a client certificate.
    async fn mutual() -> Self {
        Self::serve(Serve::Reflect, Serve::Absent, Some(acceptor())).await
    }
    async fn serve(v1: Serve, v1alpha: Serve, tls: Option<TlsAcceptor>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("address");
        let seen = Seen::default();
        let connections = seen.connections.clone();
        let incoming = TcpListenerStream::new(listener).map(move |stream| {
            connections.fetch_add(1, Ordering::SeqCst);
            stream
        });
        let builder = |serve: Serve| {
            let names = match serve {
                Serve::List(names) => names,
                _ => &[],
            };
            let builder = Builder::configure()
                .include_reflection_service(false)
                .register_file_descriptor_set(schema());
            (names.iter()).fold(builder, |builder, name| builder.with_service_name(*name))
        };
        let first = (v1 != Serve::Absent).then(|| {
            InterceptedService::new(
                builder(v1).build_v1().expect("v1"),
                gate(seen.v1.clone(), v1),
            )
        });
        let second = (v1alpha != Serve::Absent).then(|| {
            let service = builder(v1alpha).build_v1alpha().expect("v1alpha");
            InterceptedService::new(service, gate(seen.v1alpha.clone(), v1alpha))
        });
        let router = Server::builder()
            .add_service(StockServer::new(StockService(seen.calls.clone())))
            .add_optional_service(first)
            .add_optional_service(second);
        match tls {
            None => drop(tokio::spawn(router.serve_with_incoming(incoming))),
            Some(tls) => {
                let secured = incoming.then(move |stream| {
                    let tls = tls.clone();
                    async move { tls.accept(stream?).await }
                });
                // A failed handshake is no connection for the server above it.
                let secured = secured.filter(Result::is_ok);
                tokio::spawn(router.serve_with_incoming(secured));
            }
        }
        Self { address, seen }
    }
    async fn reflecting() -> Self {
        Self::start(Serve::Reflect, Serve::Absent).await
    }
    fn invoker(&self) -> DefaultOperationInvoker<Bridge> {
        invoker(DEADLINE)
    }
}

const CA: &str = include_str!("../../adapter/tests/fixtures/tls/ca.pem");
const OTHER_CA: &str = include_str!("../../adapter/tests/fixtures/tls/other-ca.pem");
const CLIENT: &str = include_str!("../../adapter/tests/fixtures/tls/client.pem");
const CLIENT_KEY: &str = include_str!("../../adapter/tests/fixtures/tls/client-key.pem");
const LEAF: &str = include_str!("../../adapter/tests/fixtures/tls/server.pem");
const LEAF_KEY: &str = include_str!("../../adapter/tests/fixtures/tls/server-key.pem");

/// TLS with the public test leaf, for clients that the public test authority signed.
fn acceptor() -> TlsAcceptor {
    let certificate = |pem: &str| CertificateDer::from_pem_slice(pem.as_bytes()).expect("PEM");
    let mut roots = RootCertStore::empty();
    roots.add(certificate(CA)).expect("an anchor");
    let verifier = WebPkiClientVerifier::builder(Arc::new(roots)).build();
    let key = PrivateKeyDer::from_pem_slice(LEAF_KEY.as_bytes()).expect("PEM");
    let mut config = ServerConfig::builder()
        .with_client_cert_verifier(verifier.expect("a verifier"))
        .with_single_cert(vec![certificate(LEAF)], key)
        .expect("leaf and key belong together");
    config.alpn_protocols = vec![b"h2".to_vec()];
    TlsAcceptor::from(Arc::new(config))
}

/// The schema the embedded fixture carries.
fn schema() -> FileDescriptorSet {
    let document = document(EMBEDDED, "grpc://127.0.0.1:1");
    let binding = document.binding("lookup.rpc").expect("binding");
    let resolved = GrpcBinding::resolve(&binding).expect("resolves");
    let input = resolved.method().input();
    let files = input.parent_pool().files();
    let file = files.map(|f| f.file_descriptor_proto().clone()).collect();
    FileDescriptorSet { file }
}

// ---------------------------------------------------------------------------
// Calls

fn invoker(deadline: Duration) -> DefaultOperationInvoker<Bridge> {
    DefaultOperationInvoker::new(Bridge::new(Host::new(Reach::AnyLoopback, deadline)))
}

async fn bounded<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(WAIT, future)
        .await
        .expect("bounded wait elapsed")
}

fn document(fixture: &str, location: &str) -> ConformantDocument {
    let written = "\"grpc://127.0.0.1:PORT\"";
    assert!(fixture.contains(written), "fixture location is missing");
    let text = fixture.replace(written, &format!("\"{location}\""));
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}
fn plaintext(fixture: &str, peer: &Peer) -> ConformantDocument {
    document(fixture, &format!("grpc://{}", peer.address))
}
fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}
fn request(
    document: &ConformantDocument,
    operation: &str,
    context: Option<&str>,
) -> OperationRequest {
    let request = OperationRequest::operation(document.clone(), operation);
    match context {
        Some(text) => request.with_context(Context::try_from(json(text)).expect("context")),
        None => request,
    }
}

/// What a caller got: its values, its error and the adapter's own account.
#[derive(Debug, PartialEq)]
struct Got {
    values: Vec<String>,
    error: Option<(String, Option<String>)>,
    account: Option<AdapterOutcome>,
}
impl Got {
    fn values(values: &[&str]) -> Self {
        Self {
            values: values.iter().map(|v| (*v).to_owned()).collect(),
            error: None,
            account: None,
        }
    }
    fn code(&self) -> &str {
        self.error.as_ref().map_or("", |(code, _)| code)
    }
    /// The challenge of a call that asked for context and did nothing else.
    fn challenge(&self) -> JsonValue {
        assert_eq!((self.code(), self.values.len()), ("CONTEXT_REQUIRED", 0));
        let (_, data) = self.error.as_ref().unwrap();
        json(data.as_ref().expect("a challenge"))
    }
}

async fn call(
    invoker: &DefaultOperationInvoker<Bridge>,
    request: OperationRequest,
    inputs: &[&str],
) -> Got {
    let call = invoker
        .invoke(request, CancellationToken::new())
        .expect("admitted");
    let control = call.control();
    let (mut input, mut output) = call.split();
    let send = async {
        for text in inputs {
            if input.send(json(text)).await.is_err() {
                return;
            }
        }
        input.close();
    };
    let read = async {
        let mut values = Vec::new();
        loop {
            match output.next().await.expect("one terminal") {
                OutputEvent::Output(value) => values.push(value.text().into_owned()),
                OutputEvent::Complete => return (values, None),
                OutputEvent::Error(error) => {
                    let data = error.data().map(|data| data.text().into_owned());
                    return (values, Some((error.code().to_owned(), data)));
                }
                _ => {}
            }
        }
    };
    let ((), (values, error)) = bounded(async { tokio::join!(send, read) }).await;
    let account = control
        .diagnostic()
        .and_then(|d| d.downcast_ref::<AdapterOutcome>().cloned());
    Got {
        values,
        error,
        account,
    }
}

fn at(value: &JsonValue, pointer: &str) -> String {
    let found = value.at(pointer);
    found
        .unwrap_or_else(|| panic!("nothing at {pointer}"))
        .text()
        .into_owned()
}

// ---------------------------------------------------------------------------
// Consent

#[tokio::test]
async fn a_missing_schema_is_a_need_the_call_reports_before_it_dials() {
    let peer = Peer::reflecting().await;
    let document = plaintext(LOCATION_ONLY, &peer);
    let got = call(&peer.invoker(), request(&document, "lookup", None), TEA).await;
    let challenge = got.challenge();
    assert_eq!(at(&challenge, "/schema/required"), r#"["reflection"]"#);
    assert_eq!(
        at(&challenge, "/schema/properties/reflection/type"),
        r#""boolean""#
    );
    assert!(at(&challenge, "/message").contains("Server Reflection"));
    assert_eq!(got.account, None);

    // The advisory question gets the same answer, and costs nothing either.
    let bridge = Bridge::new(Host::new(Reach::AnyLoopback, DEADLINE));
    let ask = BindingRequest::new(document.clone(), "lookup.rpc");
    let preflight = bridge
        .preflight(ask, CancellationToken::new())
        .expect("admitted");
    let predicted = bounded(preflight).await.expect("answers").expect("a need");
    assert_eq!(predicted.value().value().text(), challenge.text());

    // "No" is an answer. It is a refusal, not another question.
    let declined = request(&document, "lookup", Some(r#"{"reflection":false}"#));
    let got = call(&peer.invoker(), declined, TEA).await;
    assert_eq!(got.code(), "ERR_REFUSED");
    assert!(matches!(
        got.account,
        Some(AdapterOutcome::Unresolved(
            ResolveError::ReflectionNotAuthorized(_)
        ))
    ));
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));
}

/// A host can let the call's own server be asked without a question. The schema is asked
/// for where the call goes and with what the call carries, and nowhere else.
#[tokio::test]
async fn a_host_can_allow_the_calls_own_server_to_be_asked() {
    let (peer, other) = (Peer::reflecting().await, Peer::reflecting().await);
    let allowing =
        |reach| DefaultOperationInvoker::new(Bridge::new(allow(Host::new(reach, DEADLINE))));
    let document = plaintext(LOCATION_ONLY, &peer);
    let alice = Some(r#"{"metadata":{"authorization":"alice"}}"#);
    let invoker = allowing(Reach::AnyLoopback);
    let got = call(&invoker, request(&document, "lookup", alice), TEA).await;
    assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
    assert_eq!(peer.seen.v1.entries(), ["alice"]);
    assert_eq!(peer.seen.calls.entries(), ["alice"]);

    // The host's calls go to one server, and the source names another. Neither hears of
    // the credential.
    let elsewhere = allowing(Reach::Only(other.address));
    let got = call(&elsewhere, request(&document, "lookup", alice), TEA).await;
    assert_eq!(got.code(), "ERR_REFUSED");
    assert_eq!(peer.seen.v1.count(), 1);
    assert_eq!(other.seen.counts(), (0, 0, 0, 0));

    // "No" still counts, and a bare address is still a question.
    let declined = request(&document, "lookup", Some(r#"{"reflection":false}"#));
    assert_eq!(call(&invoker, declined, TEA).await.code(), "ERR_REFUSED");
    let bare = self::document(LOCATION_ONLY, &peer.address.to_string());
    let got = call(&invoker, request(&bare, "lookup", None), TEA).await;
    let needs = at(&got.challenge(), "/schema/required");
    assert_eq!(needs, r#"["transport"]"#);

    // A pull asks the server that the source's calls go to, by the same rule.
    let request = PullRequest::new(address_only(&format!("grpc://{}", peer.address)), "rpc");
    let puller = Puller::new(allow(Host::new(Reach::AnyLoopback, DEADLINE)));
    let pulled = bounded(puller.pull_source(request, CancellationToken::new())).await;
    assert!(matches!(pulled, Ok(PullOutcome::Pulled(_))));
    assert_eq!((peer.seen.v1.count(), peer.seen.calls.count()), (2, 1));
}

fn allow(host: Host) -> Host {
    host.with_reflection(Reflection::SameServer)
}

#[tokio::test]
async fn consent_reaches_the_same_results_as_an_embedded_schema_in_all_four_shapes() {
    let peer = Peer::reflecting().await;
    let (reflected, embedded) = (plaintext(LOCATION_ONLY, &peer), plaintext(EMBEDDED, &peer));
    let rows: [(&str, &[&str], &[&str]); 4] = [
        ("lookup", TEA, &[r#"{"count":7}"#]),
        ("watch", TEA, &[r#"{"count":7}"#, r#"{"count":8}"#]),
        ("collect", NOTES, &[r#"{"count":2}"#]),
        ("exchange", NOTES, NOTES),
    ];
    for (at, (operation, inputs, expected)) in rows.into_iter().enumerate() {
        let consent = Some(r#"{"reflection":true}"#);
        let got = call(
            &peer.invoker(),
            request(&reflected, operation, consent),
            inputs,
        )
        .await;
        assert_eq!(got, Got::values(expected), "{operation}");
        let got = call(&peer.invoker(), request(&embedded, operation, None), inputs).await;
        assert_eq!(got, Got::values(expected), "{operation}, embedded");
        // One stream for the reflected call, none for the embedded one.
        let (_, v1, v1alpha, calls) = peer.seen.counts();
        assert_eq!((v1, v1alpha, calls), (at + 1, 0, 2 * at + 2), "{operation}");
    }
}

#[tokio::test]
async fn a_bare_address_and_a_missing_schema_are_one_question() {
    let peer = Peer::reflecting().await;
    let document = document(LOCATION_ONLY, &peer.address.to_string());
    let got = call(&peer.invoker(), request(&document, "lookup", None), TEA).await;
    let challenge = got.challenge();
    assert_eq!(
        at(&challenge, "/schema/required"),
        r#"["transport","reflection"]"#
    );
    // Each part is asked for alone when only it is missing.
    let half = request(&document, "lookup", Some(r#"{"reflection":true}"#));
    let challenge = call(&peer.invoker(), half, TEA).await.challenge();
    assert_eq!(at(&challenge, "/schema/required"), r#"["transport"]"#);
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));

    // This server has no TLS. Electing it never becomes plaintext.
    let tls = request(
        &document,
        "lookup",
        Some(r#"{"transport":"tls","reflection":true}"#),
    );
    let got = call(&peer.invoker(), tls, TEA).await;
    assert_eq!(got.code(), "ERR_REFUSED");
    let not_connected = ReflectionFailure::NotConnected(ConnectFailure::Tls);
    assert_eq!(
        got.account,
        Some(AdapterOutcome::Unresolved(ResolveError::Reflection(
            not_connected
        )))
    );
    let (_, v1, v1alpha, calls) = peer.seen.counts();
    assert_eq!((v1, v1alpha, calls), (0, 0, 0));

    let both = request(
        &document,
        "lookup",
        Some(r#"{"transport":"plaintext","reflection":true}"#),
    );
    let got = call(&peer.invoker(), both, TEA).await;
    assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
}

/// What TLS needs comes with the attempt, as a credential does.
#[tokio::test]
async fn tls_material_in_the_context_is_used_for_reflection_and_the_call() {
    let peer = Peer::mutual().await;
    let document = document(LOCATION_ONLY, &format!("localhost:{}", peer.address.port()));
    let context = |ca: &str, identity: bool| {
        let text = |pem: &str| JsonValue::string(pem).unwrap().text().into_owned();
        let identity = identity.then(|| {
            let (chain, key) = (text(CLIENT), text(CLIENT_KEY));
            format!(r#","clientCertificate":{chain},"clientKey":{key}"#)
        });
        let identity = identity.unwrap_or_default();
        let ca = text(ca);
        format!(r#"{{"transport":"tls","reflection":true,"tls":{{"ca":{ca}{identity}}}}}"#)
    };
    let lookup = async |context: &str| {
        let ask = request(&document, "lookup", Some(context));
        call(&peer.invoker(), ask, TEA).await
    };
    let got = lookup(&context(CA, true)).await;
    assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
    let (_, v1, _, calls) = peer.seen.counts();
    assert_eq!((v1, calls), (1, 1));

    // Another authority, or no client certificate: nothing of the call is sent.
    for (context, why) in [
        (context(OTHER_CA, true), Some(ConnectFailure::Certificate)),
        (context(CA, false), None),
    ] {
        let got = lookup(&context).await;
        assert_eq!(got.code(), "ERR_REFUSED", "{:?}", got.account);
        if let Some(why) = why {
            let failure = ReflectionFailure::NotConnected(why);
            let expected = AdapterOutcome::Unresolved(ResolveError::Reflection(failure));
            assert_eq!(got.account, Some(expected));
        }
    }
    // A server name elects TLS too, so the bare address is no question. The name is what
    // the certificate is checked against.
    let (ca, other) = (context(CA, true), "other.example");
    let named = ca.replacen(
        r#""tls":{"#,
        &format!(r#""tls":{{"serverName":"{other}","#),
        1,
    );
    let bare = self::document(LOCATION_ONLY, &peer.address.to_string());
    let got = call(&peer.invoker(), request(&bare, "lookup", Some(&named)), TEA).await;
    let mismatch = ReflectionFailure::NotConnected(ConnectFailure::CertificateName);
    let expected = AdapterOutcome::Unresolved(ResolveError::Reflection(mismatch));
    assert_eq!(got.account, Some(expected));
    let alone = r#"{"reflection":true,"tls":{"serverName":"localhost"}}"#;
    let got = call(&peer.invoker(), request(&bare, "lookup", Some(alone)), TEA).await;
    assert_eq!(got.code(), "ERR_REFUSED", "never a question about TLS");
    // Half an identity is a mistake to name, never a call without one.
    let got = lookup(r#"{"reflection":true,"tls":{"clientKey":"x"}}"#).await;
    assert!(matches!(got.account, Some(AdapterOutcome::Context(_))));
    let (_, v1, _, calls) = peer.seen.counts();
    assert_eq!((v1, calls), (1, 1));
}

/// "The server said no", "it was never asked" and "nobody knows" are three answers.
#[tokio::test]
async fn a_refusal_no_connection_and_no_answer_are_told_apart() {
    let peer = Peer::reflecting().await;
    let missing: &[&str] = &[r#"{"sku":"none"}"#];
    let document = plaintext(EMBEDDED, &peer);
    let got = call(&peer.invoker(), request(&document, "lookup", None), missing).await;
    assert_eq!(got.code(), STATUS);
    let Some(AdapterOutcome::Failed(Failure::Status { code, .. })) = got.account else {
        panic!("{:?}", got.account);
    };
    assert_eq!(code, Code::NotFound);

    // A port that nobody listens on.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let address = listener.local_addr().expect("address");
    drop(listener);
    let nobody = self::document(EMBEDDED, &format!("grpc://{address}"));
    let got = call(&peer.invoker(), request(&nobody, "lookup", None), TEA).await;
    assert_eq!(got.code(), "ERR_REFUSED");
    let unreachable = Refusal::NotConnected(ConnectFailure::Unreachable);
    let expected = AdapterOutcome::Failed(Failure::Refused(unreachable));
    assert_eq!(got.account, Some(expected));

    // A server that takes the call and goes away.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("a connection");
        // An empty SETTINGS frame, and then the call is read until its message is there.
        let settings = [0, 0, 0, 4, 0, 0, 0, 0, 0];
        stream.write_all(&settings).await.expect("written");
        let mut seen = Vec::new();
        while !seen.windows(3).any(|bytes| bytes == b"tea") {
            assert_ne!(stream.read_buf(&mut seen).await.expect("readable"), 0);
        }
    });
    let gone = self::document(EMBEDDED, &format!("grpc://{address}"));
    let got = call(&peer.invoker(), request(&gone, "lookup", None), TEA).await;
    assert_eq!(got.code(), "ERR_EXECUTION_FAILED");
    let failed = matches!(
        got.account,
        Some(AdapterOutcome::Failed(Failure::NoStatus(_)))
    );
    assert!(failed, "{:?}", got.account);
}

// ---------------------------------------------------------------------------
// Fallback

#[tokio::test]
async fn v1alpha_is_asked_only_after_unimplemented() {
    let consent = Some(r#"{"reflection":true,"metadata":{"authorization":"alice"}}"#);
    for v1 in [Serve::Absent, Serve::Reject(Code::Unimplemented)] {
        let peer = Peer::start(v1, Serve::Reflect).await;
        let document = plaintext(LOCATION_ONLY, &peer);
        let got = call(&peer.invoker(), request(&document, "watch", consent), TEA).await;
        assert_eq!(got, Got::values(&[r#"{"count":7}"#, r#"{"count":8}"#]));
        assert_eq!(peer.seen.v1alpha.entries(), ["alice"]);
        assert_eq!(peer.seen.calls.entries(), ["alice"]);
    }
    // Any other end of `v1` is the server's answer. The call is not made.
    let peer = Peer::start(Serve::Reject(Code::PermissionDenied), Serve::Reflect).await;
    let document = plaintext(LOCATION_ONLY, &peer);
    let got = call(&peer.invoker(), request(&document, "watch", consent), TEA).await;
    assert_eq!((got.code(), got.values.len()), ("ERR_REFUSED", 0));
    let status = ReflectionFailure::Status {
        version: ReflectionVersion::V1,
        code: Code::PermissionDenied,
    };
    let expected = AdapterOutcome::Unresolved(ResolveError::Reflection(status));
    assert_eq!(got.account, Some(expected));
    let (_, v1, v1alpha, calls) = peer.seen.counts();
    assert_eq!((v1, v1alpha, calls), (1, 0, 0));

    let peer = Peer::start(Serve::Absent, Serve::Absent).await;
    let document = plaintext(LOCATION_ONLY, &peer);
    let got = call(&peer.invoker(), request(&document, "watch", consent), TEA).await;
    let none = AdapterOutcome::Unresolved(ResolveError::Reflection(ReflectionFailure::Unavailable));
    assert_eq!(got.account, Some(none));
}

// ---------------------------------------------------------------------------
// Isolation

/// Two registrations name the same server and share one bridge. Alice consented and
/// Bob did not; later both do. No credential, consent or schema crosses over.
#[tokio::test]
async fn the_context_of_one_registration_never_reaches_another() {
    let peer = Peer::reflecting().await;
    let invoker = peer.invoker();
    let document = plaintext(LOCATION_ONLY, &peer);
    let alice = r#"{"reflection":true,"metadata":{"authorization":"alice"}}"#;
    let bob = r#"{"metadata":{"authorization":"bob"}}"#;
    let (first, second) = tokio::join!(
        call(&invoker, request(&document, "lookup", Some(alice)), TEA),
        call(&invoker, request(&document, "lookup", Some(bob)), TEA),
    );
    assert_eq!(first, Got::values(&[r#"{"count":7}"#]));
    let question = second.challenge();
    assert!(!question.text().contains("alice") && !question.text().contains("bob"));
    assert_eq!(peer.seen.v1.entries(), ["alice"]);
    assert_eq!(peer.seen.calls.entries(), ["alice"]);
    // Alice's own next attempt starts from nothing as well.
    call(&invoker, request(&document, "lookup", None), TEA)
        .await
        .challenge();

    let bob = r#"{"reflection":true,"metadata":{"authorization":"bob"}}"#;
    let anybody = r#"{"reflection":true}"#;
    let calls = (0..24).map(|n| {
        let context = [alice, bob, anybody][n % 3];
        call(&invoker, request(&document, "watch", Some(context)), TEA)
    });
    let mut pending: Vec<_> = calls.map(Box::pin).collect();
    std::future::poll_fn(|cx| {
        pending.retain_mut(|call| call.as_mut().poll(cx).is_pending());
        match pending.is_empty() {
            true => std::task::Poll::Ready(()),
            false => std::task::Poll::Pending,
        }
    })
    .await;
    for log in [&peer.seen.v1, &peer.seen.calls] {
        let mut names = log.entries().split_off(1);
        names.sort();
        let expected = [[""; 8], ["alice"; 8], ["bob"; 8]].concat();
        assert_eq!(names, expected);
    }
}

#[tokio::test]
async fn metadata_goes_out_as_supplied_or_not_at_all() {
    let peer = Peer::reflecting().await;
    let document = plaintext(LOCATION_ONLY, &peer);
    let context =
        r#"{"reflection":true,"metadata":{"authorization":["one","two"],"trace-bin":"AAH/"}}"#;
    call(
        &peer.invoker(),
        request(&document, "lookup", Some(context)),
        TEA,
    )
    .await;
    let sent = "one,two b\"\\0\\x01\\xff\"";
    assert_eq!(peer.seen.v1.entries(), [sent]);
    assert_eq!(peer.seen.calls.entries(), [sent]);

    let before = peer.seen.counts();
    for (context, word) in [
        (
            r#"{"metadata":{"Authorization":"x"},"reflection":true}"#,
            "grammar",
        ),
        (
            r#"{"metadata":{"grpc-timeout":"1S"},"reflection":true}"#,
            "grpc-",
        ),
        (
            r#"{"metadata":{"trace-bin":"not base64"},"reflection":true}"#,
            "base64",
        ),
        (r#"{"metadata":{"n":1},"reflection":true}"#, "strings"),
        (r#"{"timeoutMillis":0,"reflection":true}"#, "above 0"),
        (
            r#"{"transport":"PLAINTEXT","reflection":true}"#,
            "plaintext",
        ),
        (r#"{"apiKey":"x","reflection":true}"#, "apiKey"),
    ] {
        let got = call(
            &peer.invoker(),
            request(&document, "lookup", Some(context)),
            TEA,
        )
        .await;
        assert_eq!(got.code(), "ERR_REFUSED", "{context}");
        let Some(AdapterOutcome::Context(why)) = got.account else {
            panic!("{context}: {:?}", got.account);
        };
        assert!(why.contains(word), "{context}: {why}");
    }
    assert_eq!(peer.seen.counts(), before);
}

// ---------------------------------------------------------------------------
// Time and cancellation

/// The next event that is a value or the end. That input is finished comes between them.
async fn value_or_end<F: Future<Output = Result<(), InvocationError>>>(
    output: &mut InvocationOutput<F>,
) -> Option<OutputEvent> {
    loop {
        match output.next().await {
            Some(OutputEvent::InputClosed) => {}
            event => return event,
        }
    }
}

/// The caller's input may come late, from a person or an earlier step. Reflection and
/// the call each have the host's deadline, so the wait is charged to neither.
#[tokio::test]
async fn waiting_for_input_does_not_spend_the_calls_deadline() {
    let peer = Peer::reflecting().await;
    let deadline = Duration::from_millis(600);
    for fixture in [EMBEDDED, LOCATION_ONLY] {
        let document = plaintext(fixture, &peer);
        let consent = request(&document, "lookup", Some(r#"{"reflection":true}"#));
        let invoker = invoker(deadline);
        let (mut input, mut output) = invoker
            .invoke(consent, CancellationToken::new())
            .expect("admitted")
            .split();
        let send = async {
            tokio::time::sleep(deadline + deadline / 2).await;
            input.send(json(TEA[0])).await.expect("accepted");
            input.close();
        };
        let ((), event) = bounded(async { tokio::join!(send, value_or_end(&mut output)) }).await;
        assert!(matches!(event, Some(OutputEvent::Output(_))), "{event:?}");
    }
}

/// The time that a caller gives is for all of the invocation (GRPC-P-58).
#[tokio::test]
async fn the_callers_time_covers_reflection_input_and_the_call() {
    let peer = Peer::reflecting().await;
    let time = Duration::from_millis(1200);
    let context = Some(r#"{"reflection":true,"timeoutMillis":1200}"#);
    // Input that never comes: the call is refused in time and never opened.
    for operation in ["lookup", "collect"] {
        let document = plaintext(LOCATION_ONLY, &peer);
        let begun = Instant::now();
        let invoker = peer.invoker();
        let invoked = invoker.invoke(
            request(&document, operation, context),
            CancellationToken::new(),
        );
        let call = invoked.expect("admitted");
        let control = call.control();
        let (_input, mut output) = call.split();
        let end = bounded(value_or_end(&mut output)).await;
        let Some(OutputEvent::Error(error)) = end else {
            panic!("{operation}: {end:?}");
        };
        assert_eq!(error.code(), "ERR_REFUSED", "{operation}");
        let account = control.diagnostic().expect("an account");
        assert_eq!(
            account.downcast_ref::<AdapterOutcome>(),
            Some(&AdapterOutcome::Refused(Refusal::DeadlineElapsed))
        );
        assert!(begun.elapsed() >= time, "{operation}");
    }
    assert_eq!(peer.seen.calls.count(), 0);

    // Input that comes late leaves the call what remains, and not the full time again.
    let document = plaintext(LOCATION_ONLY, &peer);
    let begun = Instant::now();
    let invoker = peer.invoker();
    let call = invoker.invoke(
        request(&document, "collect", context),
        CancellationToken::new(),
    );
    let (mut input, mut output) = call.expect("admitted").split();
    let send = async {
        tokio::time::sleep(time * 3 / 4).await;
        input.send(json(NOTES[0])).await.expect("accepted");
        // Not closed, so the server waits for more.
    };
    let ((), end) = bounded(async { tokio::join!(send, value_or_end(&mut output)) }).await;
    assert!(matches!(end, Some(OutputEvent::Error(_))), "{end:?}");
    assert_eq!(peer.seen.calls.count(), 1);
    let took = begun.elapsed();
    assert!(took >= time * 9 / 10 && took < time * 3 / 2, "{took:?}");
}

/// Cancelling while the server still owes its schema ends the question and makes no call.
#[tokio::test]
async fn cancelling_during_reflection_makes_no_call() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let address = listener.local_addr().expect("address");
    let (accepted, closed) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (said, ended) = (accepted.clone(), closed.clone());
    // A server that accepts and then says nothing.
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("a connection");
        said.notify_one();
        let mut buffer = [0; 1024];
        loop {
            stream.readable().await.expect("readable");
            match stream.try_read(&mut buffer) {
                Ok(0) => break,
                Err(error) if error.kind() != std::io::ErrorKind::WouldBlock => break,
                _ => {}
            }
        }
        ended.notify_one();
    });
    let document = document(LOCATION_ONLY, &format!("grpc://{address}"));
    let invoker = invoker(DEADLINE);
    let call = invoker
        .invoke(
            request(&document, "lookup", Some(r#"{"reflection":true}"#)),
            CancellationToken::new(),
        )
        .expect("admitted");
    let control = call.control();
    let (_input, mut output) = call.split();
    let cancel = async {
        accepted.notified().await;
        control.cancel();
    };
    let ((), event) = bounded(async { tokio::join!(cancel, output.next()) }).await;
    let Some(OutputEvent::Error(error)) = event else {
        panic!("{event:?}");
    };
    assert_eq!(error.code(), "ERR_CANCELLED");
    bounded(closed.notified()).await;
}

// ---------------------------------------------------------------------------
// Source pull

async fn pull(
    document: &ConformantDocument,
    context: Option<&str>,
) -> Result<PullOutcome<(PullResult, ConformantDocument)>, PullError<PullProblem>> {
    let mut request = PullRequest::new(document.clone(), "rpc");
    if let Some(text) = context {
        request = request.with_context(Context::try_from(json(text)).expect("context"));
    }
    let puller = Puller::new(Host::new(Reach::AnyLoopback, DEADLINE));
    bounded(puller.pull_source(request, CancellationToken::new())).await
}

/// The fixture's source alone, as an author who knows only an address has it.
fn address_only(location: &str) -> ConformantDocument {
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{"rpc":{{"kind":"local.grpc.ac13","data":{{"location":"{location}"}}}}}}}}"#
    );
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

#[tokio::test]
async fn an_address_is_enough_to_pull_from_and_call() {
    let peer = Peer::reflecting().await;
    let document = address_only(&peer.address.to_string());
    let Ok(PullOutcome::Challenge(asked)) = pull(&document, None).await else {
        panic!("a schema was read without consent");
    };
    let asked = asked.challenge().value().value().to_owned();
    assert_eq!(
        at(&asked, "/schema/required"),
        r#"["transport","reflection"]"#
    );
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));

    let context = r#"{"transport":"plaintext","reflection":true,"metadata":{"authorization":"a"}}"#;
    let pulled = pull(&document, Some(context)).await;
    let Ok(PullOutcome::Pulled((result, after))) = pulled else {
        panic!("no report");
    };
    let report = result.report();
    assert_eq!((report.added().len(), report.is_complete()), (4, true));
    // The question carried this pull's metadata, and no method was called.
    let (_, v1, v1alpha, calls) = peer.seen.counts();
    assert_eq!((v1, v1alpha, calls), (1, 0, 0));
    assert_eq!(peer.seen.v1.entries(), ["a"]);

    let ask = request(&after, "local.b1.Stock.Lookup", Some(context));
    let got = call(&peer.invoker(), ask, TEA).await;
    assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
}

#[tokio::test]
async fn a_recorded_schema_is_read_without_asking_the_server() {
    let peer = Peer::reflecting().await;
    let document = plaintext(EMBEDDED, &peer);
    assert!(matches!(
        pull(&document, None).await,
        Ok(PullOutcome::Pulled(_))
    ));
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));
}

/// The recorded schema has `StockLevel.count` at number 2 and the server at 1. The two
/// give the same operation schemas, so only the descriptors show it.
#[tokio::test]
async fn drift_that_no_schema_shows_is_a_notice() {
    let peer = Peer::reflecting().await;
    let level = EMBEDDED.split_once("\"count\"").expect("the count field");
    let (before, after) = (
        level.0,
        level.1.replacen("\"number\": 1", "\"number\": 2", 1),
    );
    let moved = format!("{before}\"count\"{after}");
    assert_ne!(moved, EMBEDDED);
    let document = plaintext(&moved, &peer);

    // What the caller gets from such a server: a value with the count missing.
    let got = call(&peer.invoker(), request(&document, "lookup", None), TEA).await;
    assert_eq!(got, Got::values(&["{}"]));

    let Ok(PullOutcome::Pulled((result, after))) =
        pull(&document, Some(r#"{"reflection":true}"#)).await
    else {
        panic!("no report");
    };
    let row = |name: &str| {
        let report = result.value().value().at("/report/existing").unwrap();
        let mut rows = report.elements().unwrap();
        let row = rows.find(|row| {
            let binding = row.get("binding");
            binding.is_some_and(|b| b.as_str().as_deref() == Some(name))
        });
        row.expect("the binding's row").to_owned()
    };
    let lookup = row("lookup.rpc");
    assert_eq!(at(&lookup, "/notices/0/code"), r#""grpc.wire-drift""#);
    assert!(at(&lookup, "/notices/0/message").contains("count was number 2 and is 1"));
    // Notes did not change, so nothing is said about them.
    assert!(row("exchange.rpc").at("/notices").is_none());
    // The recorded schema still says what the binding means.
    let source = |document: &ConformantDocument| at(&document.value().to_owned(), "/sources/rpc");
    assert_eq!(source(&after), source(&document));
}

/// A server can list a service without having its schema, and have the schema of one that
/// it does not list. The first is a gap that the report names, the second no offer.
#[tokio::test]
async fn only_what_the_server_lists_is_offered_and_a_gap_is_named() {
    let context = Some(r#"{"reflection":true}"#);
    let peer = Peer::start(Serve::List(&["t.Ghost", "local.b1.Stock"]), Serve::Absent).await;
    let ghost = LOCATION_ONLY.replacen("local.b1.Stock/Lookup", "t.Ghost/Do", 1);
    let document = plaintext(&ghost, &peer);
    let Ok(PullOutcome::Pulled((result, _))) = pull(&document, context).await else {
        panic!("no report");
    };
    let report = result.value().value().at("/report").unwrap().to_owned();
    assert_eq!(at(&report, "/exhaustive"), "false");
    assert_eq!(
        at(&report, "/limitation/details/services"),
        r#"["t.Ghost"]"#
    );
    assert_eq!(
        at(&report, "/omitted/0/reasonCode"),
        r#""service-not-described""#
    );
    // The method may well be there, so its binding is not said to be gone.
    let existing = at(&report, "/existing");
    assert!(existing.contains("service-not-described"), "{existing}");
    assert!(!existing.contains("no-such-method"), "{existing}");

    let peer = Peer::start(Serve::List(&["t.Ghost"]), Serve::Absent).await;
    let document = address_only(&format!("grpc://{}", peer.address));
    let Ok(PullOutcome::Pulled((result, _))) = pull(&document, context).await else {
        panic!("no report");
    };
    assert_eq!(result.report().added().len(), 0);
}
