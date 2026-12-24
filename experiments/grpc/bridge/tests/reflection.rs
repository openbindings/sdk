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
    Code, ConnectFailure, EvaluationError, Evaluator, Failure, GrpcBinding, ReflectionFailure,
    ReflectionVersion, Refusal, ResolveError,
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
    PullError, PullFailure, PullOutcome, PullRequest, PullResult, SourcePullerExt as _,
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

/// A host that lets any server on this computer be asked for its schema.
fn agreeing(deadline: Duration) -> Host {
    Host::new(Reach::AnyLoopback, deadline).asking(|_| Box::pin(std::future::ready(true)))
}
fn invoker(deadline: Duration) -> DefaultOperationInvoker<Bridge> {
    under(agreeing(deadline))
}
fn under(host: Host) -> DefaultOperationInvoker<Bridge> {
    DefaultOperationInvoker::new(Bridge::new(host))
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

/// A host that answers questions, and what it was asked.
fn asked(answer: bool, rule: Reflection) -> (Host, Arc<Mutex<Vec<String>>>) {
    let questions = Arc::new(Mutex::new(Vec::new()));
    let log = questions.clone();
    let host = Host::new(Reach::AnyLoopback, DEADLINE)
        .with_reflection(rule)
        .asking(move |server| {
            log.lock().unwrap().push(server.to_owned());
            Box::pin(std::future::ready(answer))
        });
    (host, questions)
}

fn not_agreed(got: &Got) -> bool {
    got.code() == "ERR_REFUSED"
        && matches!(
            got.account,
            Some(AdapterOutcome::Unresolved(
                ResolveError::ReflectionNotAuthorized(_)
            ))
        )
}

/// Where the host says nothing, no server is asked. A caller cannot agree in its place.
#[tokio::test]
async fn a_server_is_not_asked_for_its_schema_unless_the_host_agrees() {
    let peer = Peer::reflecting().await;
    let document = plaintext(LOCATION_ONLY, &peer);
    let silent = Host::new(Reach::AnyLoopback, DEADLINE);
    for context in [None, Some(r#"{"reflection":true}"#)] {
        let ask = request(&document, "lookup", context);
        let got = call(&under(silent.clone()), ask, TEA).await;
        assert!(not_agreed(&got), "{got:?}");
    }
    let (declines, questions) = asked(false, Reflection::Ask);
    let ask = request(&document, "lookup", None);
    let got = call(&under(declines), ask, TEA).await;
    assert!(not_agreed(&got), "{got:?}");
    assert_eq!(
        *questions.lock().unwrap(),
        [format!("grpc://{}", peer.address)]
    );
    // A pull is no different.
    let puller = Puller::new(silent.clone());
    let source = address_only(&format!("grpc://{}", peer.address));
    let pulled = puller.pull_source(PullRequest::new(source, "rpc"), CancellationToken::new());
    assert!(matches!(
        bounded(pulled).await,
        Err(PullError::Provider(PullFailure::Operational(
            PullProblem::Schema(ResolveError::ReflectionNotAuthorized(_))
        )))
    ));
    // The advisory question knows it, and asks nobody.
    let (agrees, questions) = asked(true, Reflection::Ask);
    for (host, fine) in [(silent, false), (agrees, true)] {
        let bridge = Bridge::new(host);
        let ask = BindingRequest::new(document.clone(), "lookup.rpc");
        let preflight = bridge.preflight(ask, CancellationToken::new());
        let predicted = bounded(preflight.expect("admitted")).await;
        assert_eq!(matches!(predicted, Ok(None)), fine, "{predicted:?}");
    }
    assert_eq!(questions.lock().unwrap().len(), 0);
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));
}

/// A host can let the server that the source names be asked without a question. The schema
/// is asked for where the call goes and with what the call carries, and nowhere else.
#[tokio::test]
async fn a_host_can_allow_the_calls_own_server_to_be_asked() {
    let (peer, other) = (Peer::reflecting().await, Peer::reflecting().await);
    let document = plaintext(LOCATION_ONLY, &peer);
    let alice = format!(
        r#"{{"credentials":{{"grpc://{}":{{"authorization":"alice"}}}}}}"#,
        peer.address
    );
    let (host, questions) = asked(false, Reflection::SameServer);
    let own = under(host.clone());
    let got = call(&own, request(&document, "lookup", Some(&alice)), TEA).await;
    assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
    assert_eq!(peer.seen.v1.entries(), ["alice"]);
    assert_eq!(peer.seen.calls.entries(), ["alice"]);

    // The host's calls go to one server, and the source names another. Neither hears of
    // the credential.
    let elsewhere = Host::new(Reach::Only(other.address), DEADLINE);
    let elsewhere = under(elsewhere.with_reflection(Reflection::SameServer));
    let got = call(&elsewhere, request(&document, "lookup", Some(&alice)), TEA).await;
    assert_eq!(got.code(), "ERR_REFUSED");
    assert_eq!(peer.seen.v1.count(), 1);
    assert_eq!(other.seen.counts(), (0, 0, 0, 0));

    // A pull asks the server that the source's calls go to, by the same rule.
    let request = PullRequest::new(address_only(&format!("grpc://{}", peer.address)), "rpc");
    let pulled = Puller::new(host);
    let pulled = bounded(pulled.pull_source(request, CancellationToken::new())).await;
    assert!(matches!(pulled, Ok(PullOutcome::Pulled(_))));
    assert_eq!((peer.seen.v1.count(), peer.seen.calls.count()), (2, 1));
    assert_eq!(questions.lock().unwrap().len(), 0);
}

/// Context sends the call to another server than the source names. The rule does not cover
/// that one, and each server gets its own credentials or none.
#[tokio::test]
async fn another_server_is_asked_about_and_gets_no_credential_of_the_first() {
    let (peer, other) = (Peer::reflecting().await, Peer::reflecting().await);
    let document = plaintext(LOCATION_ONLY, &peer);
    let target = format!("grpc://{}", other.address);
    let context = |own: &str| {
        format!(
            r#"{{"server":{{"baseUrl":"{target}"}},"credentials":{{"grpc://{}":{{"authorization":"alice"}}{own}}}}}"#,
            peer.address
        )
    };
    let (declines, questions) = asked(false, Reflection::SameServer);
    let ask = request(&document, "lookup", Some(&context("")));
    let got = call(&under(declines), ask, TEA).await;
    assert!(not_agreed(&got), "{got:?}");
    assert_eq!(*questions.lock().unwrap(), [target.as_str()]);
    assert_eq!(other.seen.counts(), (0, 0, 0, 0));

    let (agrees, _) = asked(true, Reflection::SameServer);
    let agrees = under(agrees);
    let bob = format!(r#","{target}":{{"authorization":"bob"}}"#);
    for (own, seen) in [("", ""), (bob.as_str(), "bob")] {
        let ask = request(&document, "lookup", Some(&context(own)));
        let got = call(&agrees, ask, TEA).await;
        assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
        assert_eq!(other.seen.v1.entries().last().unwrap(), seen);
        assert_eq!(other.seen.calls.entries().last().unwrap(), seen);
    }
    // Only one address is allowed, and context names another.
    let only = under(Host::new(Reach::Only(peer.address), DEADLINE));
    let ask = request(&document, "lookup", Some(&context("")));
    let got = call(&only, ask, TEA).await;
    assert!(
        matches!(
            got.account,
            Some(AdapterOutcome::Refused(Refusal::DestinationMismatch { .. }))
        ),
        "{got:?}"
    );
    // A source with a schema needs no question, wherever its call goes.
    let embedded = plaintext(EMBEDDED, &peer);
    let silent = under(Host::new(Reach::AnyLoopback, DEADLINE));
    let ask = request(&embedded, "lookup", Some(&context("")));
    let got = call(&silent, ask, TEA).await;
    assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
    assert_eq!(other.seen.calls.entries(), ["", "bob", ""]);
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));
}

/// A host can say where destinations are reached. It is then the list of those allowed, for
/// a source and for a server that context puts in its place, and what belongs to each stays
/// with its name.
#[tokio::test]
async fn a_host_can_say_where_destinations_are_reached() {
    let (peer, other) = (Peer::reflecting().await, Peer::reflecting().await);
    let here = [
        ("api.example.com:50051", peer.address),
        ("192.0.2.1:50051", other.address),
    ];
    let (agrees, questions) = asked(true, Reflection::SameServer);
    let host = under(agrees.with_addresses(move |to| {
        let to = to.to_string();
        here.into_iter()
            .find(|(name, _)| *name == to)
            .map(|(_, at)| at)
    }));
    let credentials = r#""credentials":{
        "grpc://api.example.com:50051":{"authorization":"alice"},
        "grpc://192.0.2.1:50051":{"authorization":"bob"}}"#;
    let own = format!("{{{credentials}}}");
    let replaced = |to: &str| format!(r#"{{"server":{{"baseUrl":"grpc://{to}"}},{credentials}}}"#);
    for fixture in [EMBEDDED, LOCATION_ONLY] {
        let named = document(fixture, "grpc://api.example.com:50051");
        let ask = request(&named, "lookup", Some(&own));
        let got = call(&host, ask, TEA).await;
        assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
        let ask = request(&named, "lookup", Some(&replaced("192.0.2.1:50051")));
        let got = call(&host, ask, TEA).await;
        assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
    }
    assert_eq!(peer.seen.calls.entries(), ["alice", "alice"]);
    assert_eq!(other.seen.calls.entries(), ["bob", "bob"]);
    // The host is asked by the destination's own name, and not for the source's server.
    assert_eq!(*questions.lock().unwrap(), ["grpc://192.0.2.1:50051"]);

    // Not on the list: another name, another port, and a server that listens right here.
    let before = (peer.seen.counts(), other.seen.counts());
    let listening = peer.address.to_string();
    for unknown in ["other.example.com:50051", "api.example.com:443", &listening] {
        for fixture in [EMBEDDED, LOCATION_ONLY] {
            let source = document(fixture, &format!("grpc://{unknown}"));
            let known = document(fixture, "grpc://api.example.com:50051");
            for ask in [
                request(&source, "lookup", Some(&own)),
                request(&known, "lookup", Some(&replaced(unknown))),
            ] {
                let got = call(&host, ask, TEA).await;
                assert_eq!(got.code(), "ERR_REFUSED", "{unknown}: {got:?}");
                assert!(
                    matches!(
                        got.account,
                        Some(AdapterOutcome::Refused(Refusal::DestinationNotAuthorized(
                            _
                        )))
                    ),
                    "{unknown}: {got:?}"
                );
            }
        }
    }
    assert_eq!((peer.seen.counts(), other.seen.counts()), before);
    assert_eq!(questions.lock().unwrap().len(), 1);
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
        let got = call(
            &peer.invoker(),
            request(&reflected, operation, None),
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
async fn a_bare_address_is_the_one_question_for_the_caller() {
    let peer = Peer::reflecting().await;
    let document = document(LOCATION_ONLY, &peer.address.to_string());
    let (host, questions) = asked(true, Reflection::Ask);
    let invoker = under(host.clone());
    let got = call(&invoker, request(&document, "lookup", None), TEA).await;
    let challenge = got.challenge();
    assert_eq!(got.account, None);
    assert!(at(&challenge, "/message").contains("TLS"));
    // The advisory question gets the same answer, and costs nothing either.
    let bridge = Bridge::new(host);
    let ask = BindingRequest::new(document.clone(), "lookup.rpc");
    let preflight = bridge
        .preflight(ask, CancellationToken::new())
        .expect("admitted");
    let predicted = bounded(preflight).await.expect("answers").expect("a need");
    assert_eq!(predicted.value().value().text(), challenge.text());
    // The host is not bothered about a call that cannot be made yet.
    assert_eq!(questions.lock().unwrap().len(), 0);
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));

    // This server has no TLS. Electing it never becomes plaintext.
    let tls = request(&document, "lookup", Some(r#"{"transport":{"tls":true}}"#));
    let got = call(&invoker, tls, TEA).await;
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

    // Every choice the question offers, but TLS, leads to an answer here.
    let address = format!(r#"{{"server":{{"baseUrl":"grpc://{}"}}}}"#, peer.address);
    for context in [r#"{"transport":{"tls":false}}"#, &address] {
        let got = call(&invoker, request(&document, "lookup", Some(context)), TEA).await;
        assert_eq!(got, Got::values(&[r#"{"count":7}"#]), "{context}");
    }
}

/// An input that cannot be sent is refused, whatever the call lacks as well. Asking for
/// context first would only lead to the refusal (GRPC-P-53).
#[tokio::test]
async fn an_input_that_cannot_be_sent_outranks_the_question() {
    let peer = Peer::reflecting().await;
    let address = peer.address.to_string();
    let embedded = document(EMBEDDED, &address);
    for operation in ["lookup", "watch", "collect", "exchange"] {
        let ask = || request(&embedded, operation, None);
        let got = call(&peer.invoker(), ask(), &[r#"{"no such":1}"#]).await;
        assert_eq!(got.code(), "ERR_REFUSED", "{operation}: {got:?}");
        assert!(
            matches!(
                got.account,
                Some(AdapterOutcome::Refused(Refusal::Input(_)))
            ),
            "{operation}: {got:?}"
        );
        // Nothing is wrong with these, so the question stands.
        for inputs in [&[][..], &["{}"][..]] {
            call(&peer.invoker(), ask(), inputs).await.challenge();
        }
    }
    // Nobody can tell yet without a schema.
    let reflected = document(LOCATION_ONLY, &address);
    let ask = request(&reflected, "lookup", None);
    call(&peer.invoker(), ask, &[r#"{"no such":1}"#])
        .await
        .challenge();
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));
}

/// Whom to trust and the client's key are the host's. Context only asks for the
/// certificate, and the host presents it to the one server it holds it for.
#[tokio::test]
async fn tls_material_of_the_host_is_used_for_reflection_and_the_call() {
    let peer = Peer::mutual().await;
    let name = format!("localhost:{}", peer.address.port());
    let document = document(LOCATION_ONLY, &name);
    let trusting = |ca: &str| agreeing(DEADLINE).with_trust(ca.as_bytes()).expect("a CA");
    let holding = |host: Host, server: &str| {
        let held = host.with_client_certificate(server, CLIENT.as_bytes(), CLIENT_KEY.as_bytes());
        held.expect("an identity")
    };
    let lookup = async |host: Host, transport: &str| {
        let context = format!(r#"{{"transport":{transport}}}"#);
        let ask = request(&document, "lookup", Some(&context));
        call(&under(host), ask, TEA).await
    };
    let both = r#"{"tls":true,"clientCertificate":true}"#;
    let got = lookup(holding(trusting(CA), &name), both).await;
    assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
    // Asking for the certificate asks for TLS (GRPC-P-49).
    let alone = r#"{"clientCertificate":true}"#;
    let got = lookup(holding(trusting(CA), &name), alone).await;
    assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
    let (_, v1, _, calls) = peer.seen.counts();
    assert_eq!((v1, calls), (2, 2));

    // Not asked for, held for another server, or not held: none is presented. This server
    // takes nobody without one.
    let got = lookup(holding(trusting(CA), &name), r#"{"tls":true}"#).await;
    assert_eq!(got.code(), "ERR_REFUSED", "{got:?}");
    for host in [holding(trusting(CA), "localhost:1"), trusting(CA)] {
        let got = lookup(host, both).await;
        let Some(AdapterOutcome::Context(why)) = got.account else {
            panic!("{got:?}");
        };
        assert!(why.contains(&name), "{why}");
    }
    // Another authority, and another name than the certificate has.
    for (ca, transport, why) in [
        (OTHER_CA, both, ConnectFailure::Certificate),
        (
            CA,
            r#"{"serverName":"other.example","clientCertificate":true}"#,
            ConnectFailure::CertificateName,
        ),
    ] {
        let got = lookup(holding(trusting(ca), &name), transport).await;
        assert_eq!(got.code(), "ERR_REFUSED");
        let failure = ReflectionFailure::NotConnected(why);
        let expected = AdapterOutcome::Unresolved(ResolveError::Reflection(failure));
        assert_eq!(got.account, Some(expected));
    }
    let (_, v1, _, calls) = peer.seen.counts();
    assert_eq!((v1, calls), (2, 2));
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

/// Stands in for JSONata: this shows only that the host's evaluator is the one that is used.
struct Fixed;
impl Evaluator for Fixed {
    fn check(&self, expression: &str) -> Result<(), EvaluationError> {
        match expression {
            "tea" | "count" => Ok(()),
            _ => Err(EvaluationError::Syntax),
        }
    }
    fn evaluate(
        &self,
        expression: &str,
        value: Option<&JsonValue>,
        _: Option<&JsonValue>,
    ) -> Result<Option<JsonValue>, EvaluationError> {
        Ok(match expression {
            "tea" => Some(json(TEA[0])),
            _ => value.and_then(|value| Some(value.get("count")?.to_owned())),
        })
    }
}

#[tokio::test]
async fn a_bindings_expressions_are_evaluated_by_the_host_or_not_at_all() {
    let peer = Peer::reflecting().await;
    let selector = r#""selector": "local.b1.Stock/Lookup""#;
    let expressed = |fixture: &str, more: &str| {
        assert!(fixture.contains(selector));
        plaintext(
            &fixture.replacen(selector, &format!("{selector}, {more}"), 1),
            &peer,
        )
    };
    let evaluating = under(agreeing(DEADLINE).with_evaluator(Arc::new(Fixed)));
    let both = r#""input": "tea", "output": "count""#;
    for fixture in [EMBEDDED, LOCATION_ONLY] {
        let document = expressed(fixture, both);
        let ask = request(&document, "lookup", None);
        let got = call(&evaluating, ask, &[r#"{"any":"thing"}"#]).await;
        assert_eq!(got, Got::values(&["7"]));
        // A member map needs no evaluator.
        let mapped = expressed(fixture, r#""input": {"sku": "name"}"#);
        let ask = request(&mapped, "lookup", None);
        let got = call(&peer.invoker(), ask, &[r#"{"name":"tea"}"#]).await;
        assert_eq!(got, Got::values(&[r#"{"count":7}"#]));
    }
    let before = peer.seen.counts();
    for (invoker, more) in [
        (&peer.invoker(), both),
        (&evaluating, r#""output": "not one""#),
        (&evaluating, r#""input": {"no_such_field": "name"}"#),
    ] {
        let ask = request(&expressed(EMBEDDED, more), "lookup", None);
        let got = call(invoker, ask, TEA).await;
        assert_eq!(got.code(), "ERR_REFUSED", "{more}");
    }
    assert_eq!(peer.seen.counts(), before);
}

// ---------------------------------------------------------------------------
// Fallback

#[tokio::test]
async fn v1alpha_is_asked_only_after_unimplemented() {
    let consent = Some(r#"{"metadata":{"authorization":"alice"}}"#);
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

/// Registrations name the same server and share one bridge. No credential and no schema
/// crosses over.
#[tokio::test]
async fn the_context_of_one_registration_never_reaches_another() {
    let peer = Peer::reflecting().await;
    let invoker = peer.invoker();
    let document = plaintext(LOCATION_ONLY, &peer);
    // Bob's context is one that is refused, while Alice's call runs.
    let alice = r#"{"metadata":{"authorization":"alice"}}"#;
    let bob = r#"{"metadata":{"authorization":"bob","x-tag":5}}"#;
    let (first, second) = tokio::join!(
        call(&invoker, request(&document, "lookup", Some(alice)), TEA),
        call(&invoker, request(&document, "lookup", Some(bob)), TEA),
    );
    assert_eq!(first, Got::values(&[r#"{"count":7}"#]));
    assert_eq!(second.code(), "ERR_REFUSED");
    assert!(!format!("{second:?}").contains("alice"));
    assert_eq!(peer.seen.v1.entries(), ["alice"]);
    assert_eq!(peer.seen.calls.entries(), ["alice"]);

    let bob = r#"{"metadata":{"authorization":"bob"}}"#;
    let anybody = "{}";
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
    let context = r#"{"metadata":{"authorization":["one","two"],"trace-bin":"AAH/"}}"#;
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
        (r#"{"metadata":{"Authorization":"x"}}"#, "grammar"),
        (r#"{"metadata":{"grpc-timeout":"1S"}}"#, "grpc-"),
        (r#"{"metadata":{"trace-bin":"not base64"}}"#, "base64"),
        (r#"{"metadata":{"n":1}}"#, "strings"),
        (r#"{"timeout":"0s"}"#, "above zero"),
        (r#"{"transport":"plaintext"}"#, "tls"),
        (r#"{"server":{"baseUrl":"127.0.0.1:1"}}"#, "grpcs://"),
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
        let consent = request(&document, "lookup", None);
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
    let context = Some(r#"{"timeout":"1.2s"}"#);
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
        .invoke(request(&document, "lookup", None), CancellationToken::new())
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
    pull_by(&Puller::new(agreeing(DEADLINE)), document, context).await
}

async fn pull_by(
    puller: &Puller,
    document: &ConformantDocument,
    context: Option<&str>,
) -> Result<PullOutcome<(PullResult, ConformantDocument)>, PullError<PullProblem>> {
    let mut request = PullRequest::new(document.clone(), "rpc");
    if let Some(text) = context {
        request = request.with_context(Context::try_from(json(text)).expect("context"));
    }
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
        panic!("a server was asked before anybody said how");
    };
    let asked = asked.challenge().value().value().to_owned();
    assert!(at(&asked, "/message").contains("TLS"), "{asked:?}");
    assert_eq!(peer.seen.counts(), (0, 0, 0, 0));

    let context = r#"{"transport":{"tls":false},"metadata":{"authorization":"a"}}"#;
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

    let puller = Puller::new(agreeing(DEADLINE)).comparing();
    let Ok(PullOutcome::Pulled((result, after))) = pull_by(&puller, &document, None).await else {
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
    let context = None;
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
