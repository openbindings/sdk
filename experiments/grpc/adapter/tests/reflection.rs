//! Opt-in Server Reflection through the adapter's own OBI and RPC path. One synthetic
//! loopback server on 127.0.0.1 serves the `local.b1.Stock` methods and reflection for
//! exactly the descriptor set the embedded fixture carries, so each location-only
//! binding is compared end to end with its embedded twin. Every reflection stream and
//! every application RPC is logged with its metadata. Nothing else is dialed.
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use grpc_kind_trial::{
    Class, Code, Event, Grant, GrpcBinding, Interaction, ReflectionFailure, ReflectionVersion,
    Refusal, ResolveError, Shape,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost::Message;
use prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::{
    Stream,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{
    Request, Response, Status, Streaming,
    codegen::InterceptedService,
    metadata::{KeyAndValueRef, MetadataMap},
    transport::Server,
};
use tonic_reflection::{
    pb::v1::{
        ErrorResponse, FileDescriptorResponse, ServerReflectionRequest, ServerReflectionResponse,
        server_reflection_request::MessageRequest,
        server_reflection_response::MessageResponse,
        server_reflection_server::{ServerReflection, ServerReflectionServer},
    },
    server::Builder,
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
/// What `protoc` wrote for `fixtures/public_enum`, where an enum is two public imports away.
const PUBLIC_ENUM: &str = include_str!("fixtures/public_enum/compiled.hex");
const DEADLINE: Duration = Duration::from_secs(10);
const KEYS: [&str; 4] = ["lookup.rpc", "watch.rpc", "collect.rpc", "exchange.rpc"];
/// Fixture edit targets: the lookup selector and the location's scheme and host.
const LOOKUP: &str = r#""local.b1.Stock/Lookup""#;
const LOCATION: &str = "\"grpc://127.0.0.1:";
const TEA: &[&str] = &[r#"{"sku":"tea"}"#];
const NOTES: &[&str] = &[r#"{"text":"a"}"#, r#"{"text":"b"}"#];
/// Headers the client stack writes itself. Anything else must have been granted.
const PROTOCOL: [&str; 6] = [
    "te",
    "content-type",
    "user-agent",
    "grpc-timeout",
    "grpc-accept-encoding",
    "grpc-encoding",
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
    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn entries(&self) -> Vec<Pairs> {
        self.0.lock().unwrap().clone()
    }
}

/// Reflection streams per version, and application RPCs.
#[derive(Clone, Default)]
struct Probe {
    v1: Log,
    v1alpha: Log,
    calls: Log,
}

impl Probe {
    fn streams(&self) -> (usize, usize) {
        (self.v1.count(), self.v1alpha.count())
    }
    fn calls(&self) -> usize {
        self.calls.count()
    }
}

fn values<'e>(entry: &'e [(String, String)], key: &str) -> Vec<&'e str> {
    entry
        .iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
        .collect()
}

/// Every key is the stack's own or one of `granted`.
fn assert_only(entry: &[(String, String)], granted: &[&str]) {
    for (key, _) in entry {
        assert!(
            PROTOCOL.contains(&key.as_str()) || granted.contains(&key.as_str()),
            "ungranted {key:?} in {entry:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Synthetic server: the stock service, plus reflection on the same address

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

struct StockService {
    calls: Log,
}

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.calls.record(request.metadata());
        match request.into_inner().sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            _ => Err(Status::not_found("unknown sku")),
        }
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.calls.record(request.metadata());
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
        self.calls.record(request.metadata());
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
        self.calls.record(request.metadata());
        // Echo each note; the stream ends with OK when the client half-closes.
        Ok(Response::new(Box::pin(request.into_inner())))
    }
}

/// How the upstream reflection server exposes one protocol version.
#[derive(Clone, Copy)]
enum Serve {
    /// Not registered: the router itself answers `UNIMPLEMENTED`, unlogged.
    Absent,
    /// Logged, then refused with this status before the service runs.
    Reject(Code),
    /// Logged, then `PERMISSION_DENIED` unless this ASCII entry rides with the stream.
    Gated(&'static str, &'static str),
    /// Logged, then served by `tonic-reflection`.
    Reflect,
}

fn gate(
    log: Log,
    serve: Serve,
) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone + Send + Sync + 'static {
    move |request: Request<()>| {
        log.record(request.metadata());
        match serve {
            Serve::Reject(code) => Err(Status::new(code, "synthetic refusal")),
            Serve::Gated(key, value)
                if request
                    .metadata()
                    .get(key)
                    .and_then(|found| found.to_str().ok())
                    != Some(value) =>
            {
                Err(Status::permission_denied("synthetic gate"))
            }
            Serve::Absent | Serve::Gated(..) | Serve::Reflect => Ok(request),
        }
    }
}

/// A scripted `v1` reply, for answers the upstream server never gives.
enum Reply {
    Files(Vec<FileDescriptorProto>),
    /// An error response with this code. The stream goes on.
    Error(Code),
    /// The stream ends with this status instead of an answer.
    End(Code),
    /// Report `held`, then hold the RPC until the client abandons it.
    Hang,
}

type Script = Arc<dyn Fn(&MessageRequest) -> Reply + Send + Sync>;

struct Scripted {
    script: Script,
    log: Log,
    ends: mpsc::UnboundedSender<&'static str>,
}

#[tonic::async_trait]
impl ServerReflection for Scripted {
    type ServerReflectionInfoStream = ReceiverStream<Result<ServerReflectionResponse, Status>>;

    async fn server_reflection_info(
        &self,
        request: Request<Streaming<ServerReflectionRequest>>,
    ) -> Result<Response<Self::ServerReflectionInfoStream>, Status> {
        self.log.record(request.metadata());
        let (script, ends) = (self.script.clone(), self.ends.clone());
        let mut asks = request.into_inner();
        let (replies, outgoing) = mpsc::channel(4);
        tokio::spawn(async move {
            while let Ok(Some(ask)) = asks.message().await {
                let Some(asked) = ask.message_request else {
                    break;
                };
                match script(&asked) {
                    Reply::Files(files) => {
                        let response = FileDescriptorResponse {
                            file_descriptor_proto: files
                                .iter()
                                .map(Message::encode_to_vec)
                                .collect(),
                        };
                        let answer = ServerReflectionResponse {
                            valid_host: String::new(),
                            original_request: None,
                            message_response: Some(MessageResponse::FileDescriptorResponse(
                                response,
                            )),
                        };
                        if replies.send(Ok(answer)).await.is_err() {
                            break;
                        }
                    }
                    Reply::Error(code) => {
                        let error = ErrorResponse {
                            error_code: code as i32,
                            error_message: "synthetic".into(),
                        };
                        let answer = ServerReflectionResponse {
                            valid_host: String::new(),
                            original_request: None,
                            message_response: Some(MessageResponse::ErrorResponse(error)),
                        };
                        if replies.send(Ok(answer)).await.is_err() {
                            break;
                        }
                    }
                    Reply::End(code) => {
                        if code != Code::Ok {
                            let _ = replies.send(Err(Status::new(code, "synthetic"))).await;
                        }
                        return;
                    }
                    Reply::Hang => {
                        let _ = ends.send("held");
                        // Resolves once the transport drops the response side.
                        replies.closed().await;
                        let _ = ends.send("cancelled");
                        return;
                    }
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(outgoing)))
    }
}

struct Loopback {
    addr: SocketAddr,
    probe: Probe,
    ended: mpsc::UnboundedReceiver<&'static str>,
}

impl Loopback {
    /// Upstream `tonic-reflection` for the provided descriptor set, per version.
    async fn upstream(v1: Serve, v1alpha: Serve) -> Self {
        let (listener, addr) = listener().await;
        let probe = Probe::default();
        let set = provided_set();
        let builder = || {
            Builder::configure()
                .include_reflection_service(false)
                .register_file_descriptor_set(set.clone())
        };
        let v1_service = (!matches!(v1, Serve::Absent)).then(|| {
            InterceptedService::new(
                builder().build_v1().expect("v1"),
                gate(probe.v1.clone(), v1),
            )
        });
        let v1alpha_service = (!matches!(v1alpha, Serve::Absent)).then(|| {
            let service = builder().build_v1alpha().expect("v1alpha");
            InterceptedService::new(service, gate(probe.v1alpha.clone(), v1alpha))
        });
        tokio::spawn(
            Server::builder()
                .add_service(StockServer::new(StockService {
                    calls: probe.calls.clone(),
                }))
                .add_optional_service(v1_service)
                .add_optional_service(v1alpha_service)
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        let (_, ended) = mpsc::unbounded_channel();
        Self { addr, probe, ended }
    }

    /// A scripted `v1` reflection service; `v1alpha` is absent.
    async fn scripted(script: impl Fn(&MessageRequest) -> Reply + Send + Sync + 'static) -> Self {
        let (listener, addr) = listener().await;
        let probe = Probe::default();
        let (ends, ended) = mpsc::unbounded_channel();
        let reflection = ServerReflectionServer::new(Scripted {
            script: Arc::new(script),
            log: probe.v1.clone(),
            ends,
        });
        tokio::spawn(
            Server::builder()
                .add_service(StockServer::new(StockService {
                    calls: probe.calls.clone(),
                }))
                .add_service(reflection)
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        Self { addr, probe, ended }
    }

    async fn end(&mut self) -> &'static str {
        tokio::time::timeout(Duration::from_secs(5), self.ended.recv())
            .await
            .expect("the server observed the stream's end")
            .expect("server running")
    }
}

async fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener");
    let addr = listener.local_addr().expect("listener address");
    (listener, addr)
}

/// The descriptor set the embedded fixture carries, read back through the adapter.
fn provided_set() -> FileDescriptorSet {
    let binding = resolve(&embedded(1), "lookup.rpc").expect("embedded resolves");
    let file = (binding.method().input().parent_pool().files())
        .map(|file| file.file_descriptor_proto().clone())
        .collect();
    FileDescriptorSet { file }
}

// ---------------------------------------------------------------------------
// Documents, grants and invocations

fn conformant(text: &str) -> ConformantDocument {
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

/// `fixture` with its location pointed at `port`, after exact textual edits.
fn document(fixture: &str, port: u16, edits: &[(&str, &str)]) -> ConformantDocument {
    let mut text = fixture.replace("PORT", &port.to_string());
    for (from, to) in edits {
        assert!(
            text.contains(from),
            "fixture edit target {from:?} is missing"
        );
        text = text.replacen(from, to, 1);
    }
    conformant(&text)
}

fn embedded(port: u16) -> ConformantDocument {
    document(EMBEDDED, port, &[])
}

fn location_only(port: u16, edits: &[(&str, &str)]) -> ConformantDocument {
    document(LOCATION_ONLY, port, edits)
}

/// One operation `op` bound as `b` to `source`, selecting `Lookup`.
fn single(source: &str) -> ConformantDocument {
    conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{"op":{{}}}},"sources":{{"rpc":{source}}},"bindings":{{"b":{{"operation":"op","source":"rpc","data":{{"selector":"local.b1.Stock/Lookup"}}}}}}}}"#
    ))
}

fn resolve(document: &ConformantDocument, key: &str) -> Result<GrpcBinding, ResolveError> {
    GrpcBinding::resolve(&document.binding(key).expect("binding key"))
}

async fn reflect(
    document: &ConformantDocument,
    key: &str,
    grant: &Grant,
) -> Result<GrpcBinding, ResolveError> {
    let pending =
        GrpcBinding::resolve_reflecting(&document.binding(key).expect("binding key"), grant);
    pending.await
}

fn grant(addr: SocketAddr) -> Grant {
    Grant::new(addr, DEADLINE).expect("loopback grant")
}

/// A grant that also authorizes reflection, with no metadata.
fn reflecting(addr: SocketAddr) -> Grant {
    grant(addr).authorize_reflection()
}

/// A grant carrying `x-trial: value` that also authorizes reflection.
fn granted(addr: SocketAddr, value: &str) -> Grant {
    grant(addr)
        .with_metadata("x-trial", value)
        .expect("metadata")
        .authorize_reflection()
}

fn status(version: ReflectionVersion, code: Code) -> ResolveError {
    ResolveError::Reflection(ReflectionFailure::Status { version, code })
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

/// Drive one invocation through whichever handle the binding's shape selects and
/// record what the caller observes: each output's text, then the terminal event.
async fn transcript(binding: &GrpcBinding, grant: &Grant, inputs: &[&str]) -> Vec<String> {
    let mut seen = Vec::new();
    let single = inputs.first().copied().map(json);
    let mut outputs = match binding.authorize(grant).expect("authorized") {
        Interaction::Unary(call) => call.start(single.as_ref()).expect("dispatched"),
        Interaction::ServerStreaming(call) => call.start(single.as_ref()).expect("dispatched"),
        Interaction::ClientStreaming(call) => {
            let (mut sending, outputs) = call.start();
            for input in inputs {
                sending.send(&json(input)).await.expect("sent");
            }
            sending.close().expect("closed");
            outputs
        }
        Interaction::Bidirectional(call) => {
            let (mut sending, mut outputs) = call.start();
            // Each reply is awaited while input stays open.
            for input in inputs {
                sending.send(&json(input)).await.expect("sent");
                seen.push(describe(&outputs.next().await));
            }
            sending.close().expect("closed");
            outputs
        }
    };
    loop {
        let event = outputs.next().await;
        seen.push(describe(&event));
        if !matches!(event, Event::Output(_)) {
            return seen;
        }
    }
}

fn describe(event: &Event) -> String {
    match event {
        Event::Output(value) => value.text().into_owned(),
        other => format!("{other:?}"),
    }
}

fn completed(seen: &[String]) -> bool {
    seen.last().map(String::as_str) == Some("Completed")
}

// ---------------------------------------------------------------------------
// End to end against the provided descriptor

#[tokio::test]
async fn location_only_bindings_resolve_and_run_as_the_provided_descriptor_does() {
    let server = Loopback::upstream(Serve::Reflect, Serve::Reflect).await;
    let port = server.addr.port();
    let (with_content, without) = (embedded(port), location_only(port, &[]));
    let consent = reflecting(server.addr);
    // (binding, inputs, output values expected)
    let runs: [(&str, &[&str], usize); 4] = [
        ("lookup.rpc", TEA, 1),
        ("watch.rpc", TEA, 2),
        ("collect.rpc", NOTES, 1),
        ("exchange.rpc", NOTES, 2),
    ];
    for (key, inputs, outputs) in runs {
        let provided = resolve(&with_content, key).expect("embedded resolves");
        let reflected = reflect(&without, key, &consent)
            .await
            .expect("reflected resolves");
        assert_eq!(
            (reflected.shape(), reflected.path()),
            (provided.shape(), provided.path()),
            "{key}"
        );
        let (ours, theirs) = (reflected.method(), provided.method());
        assert_eq!(ours.full_name(), theirs.full_name(), "{key}");
        assert_eq!(
            ours.input().full_name(),
            theirs.input().full_name(),
            "{key}"
        );
        assert_eq!(
            ours.output().full_name(),
            theirs.output().full_name(),
            "{key}"
        );
        assert_eq!(reflected.location(), provided.location(), "{key}");
        let expected = transcript(&provided, &consent, inputs).await;
        assert_eq!(expected.len(), outputs + 1, "{key}: {expected:?}");
        assert!(completed(&expected), "{key}: {expected:?}");
        assert_eq!(
            transcript(&reflected, &consent, inputs).await,
            expected,
            "{key}"
        );
    }
    assert_eq!(
        server.probe.streams(),
        (4, 0),
        "one v1 stream per reflected resolution"
    );
    assert_eq!(server.probe.calls(), 8);
    // The synchronous path never dials for a location-only source.
    let error = resolve(&without, "lookup.rpc").expect_err("not covered");
    assert!(matches!(error, ResolveError::NotCovered(_)), "{error}");
    assert_eq!(server.probe.streams(), (4, 0));
}

/// A reflected file keeps the imports `protoc` gave it, so public links are followed here too.
#[tokio::test]
async fn a_reflected_type_two_public_imports_away_is_bound() {
    let set: Vec<u8> = (PUBLIC_ENUM.split_whitespace())
        .map(|byte| u8::from_str_radix(byte, 16).expect("a hex byte"))
        .collect();
    let files = FileDescriptorSet::decode(set.as_slice())
        .expect("a descriptor set")
        .file;
    let server = Loopback::scripted(move |asked| {
        let wanted = match asked {
            MessageRequest::FileContainingSymbol(symbol) => {
                assert_eq!(symbol, "demo.cart.Shop");
                "case.proto"
            }
            MessageRequest::FileByFilename(name) => name.as_str(),
            other => panic!("unexpected {other:?}"),
        };
        let mut held = files.iter();
        let file = held.find(|file| file.name() == wanted).expect(wanted);
        Reply::Files(vec![file.clone()])
    })
    .await;
    let document = location_only(server.addr.port(), &[(LOOKUP, r#""demo.cart.Shop/Pick""#)]);
    let binding = reflect(&document, "lookup.rpc", &reflecting(server.addr))
        .await
        .expect("the reflected set builds");
    let tone = binding.method().input().get_field_by_name("tone");
    let kind = tone.expect("Ask.tone").kind();
    let shade = kind.as_enum().expect("an enum").full_name().to_owned();
    assert_eq!(shade, "demo.cart.Shade");
}

/// A service whose schema is a thousand files, from a server that sends one at a time, as
/// tonic's own does.
#[tokio::test]
async fn a_large_schema_resolves_one_file_at_a_time() {
    const FILES: usize = 1000;
    let mut stock = provided_set().file.remove(0);
    (stock.dependency).extend((1..FILES).map(|index| format!("large/{index}.proto")));
    let server = Loopback::scripted(move |request| {
        Reply::Files(vec![match request {
            MessageRequest::FileByFilename(name) => FileDescriptorProto {
                name: Some(name.clone()),
                syntax: Some("proto3".into()),
                ..FileDescriptorProto::default()
            },
            _ => stock.clone(),
        }])
    })
    .await;
    let binding = reflect(
        &location_only(server.addr.port(), &[]),
        "lookup.rpc",
        &reflecting(server.addr),
    )
    .await
    .expect("resolves");
    // The bundled files are in every pool.
    let pool = binding.method().parent_pool();
    let reflected = pool
        .files()
        .filter(|file| !file.name().starts_with("google/protobuf/"));
    assert_eq!(reflected.count(), FILES);
    assert_eq!(server.probe.streams(), (1, 0), "one stream");
}

#[tokio::test]
async fn supplied_content_bypasses_reflection_and_its_authorization() {
    let server = Loopback::upstream(Serve::Reflect, Serve::Reflect).await;
    let port = server.addr.port();
    let with_content = embedded(port);
    // No reflection consent at all: with content present the grant is not read.
    let plain = grant(server.addr);
    for key in KEYS {
        let via_reflecting = reflect(&with_content, key, &plain)
            .await
            .expect("resolves from content");
        let synchronous = resolve(&with_content, key).expect("resolves");
        assert_eq!(
            (via_reflecting.shape(), via_reflecting.path()),
            (synchronous.shape(), synchronous.path()),
            "{key}"
        );
    }
    // A selector the content lacks is unresolvable; reflection is no fallback for it.
    let missing = document(EMBEDDED, port, &[(LOOKUP, r#""local.b1.Stock/Missing""#)]);
    let error = reflect(&missing, "lookup.rpc", &reflecting(server.addr))
        .await
        .expect_err("refused");
    assert_eq!(
        error,
        ResolveError::UnknownSelector("local.b1.Stock/Missing".into())
    );
    // `content: null` is present, not absent: refused, never a reason to reflect.
    let null = single(&format!(
        r#"{{"kind":"local.grpc.ac13","data":{{"location":"grpc://{}","content":null}}}}"#,
        server.addr
    ));
    let error = reflect(&null, "b", &reflecting(server.addr))
        .await
        .expect_err("refused");
    assert!(matches!(error, ResolveError::SourceData(_)), "{error}");
    assert_eq!(server.probe.streams(), (0, 0));
    // The result is the embedded binding, so any grant authorizes it.
    let lookup = reflect(&with_content, "lookup.rpc", &plain)
        .await
        .expect("resolves");
    assert!(completed(
        &transcript(&lookup, &grant(server.addr), TEA).await
    ));
    assert_eq!(server.probe.calls(), 1);
}

#[tokio::test]
async fn selectors_fail_as_they_do_against_the_provided_descriptor() {
    let server = Loopback::upstream(Serve::Reflect, Serve::Reflect).await;
    let port = server.addr.port();
    let consent = reflecting(server.addr);
    // tonic ends the stream with NOT_FOUND where the protocol has an error response for it,
    // and also for what it does not support. That is no answer (GRPC-P-17, G-430), and no
    // reason to fall back.
    let unanswered = status(ReflectionVersion::V1, Code::NotFound);
    // (selector, v1 streams it opens)
    for (selector, streams) in [
        // The service's file is reflected; the method is not in it.
        ("local.b1.Stock/Missing", 1),
        ("local.b1.Absent/Lookup", 1),
        // Byte-exact: no case folding.
        ("local.b1.stock/Lookup", 1),
        // Grammar, checked before dialing.
        (".local.b1.Stock/Lookup", 0),
        ("local.b1.Stock.Lookup", 0),
        ("local.b1.Stock/Lookup/x", 0),
    ] {
        let quoted = format!("{selector:?}");
        let edit = [(LOOKUP, quoted.as_str())];
        let before = server.probe.streams().0;
        let provided =
            resolve(&document(EMBEDDED, port, &edit), "lookup.rpc").expect_err("refused");
        let reflected = reflect(&location_only(port, &edit), "lookup.rpc", &consent)
            .await
            .expect_err("refused");
        let absent = ["local.b1.Absent/Lookup", "local.b1.stock/Lookup"].contains(&selector);
        let want = if absent { &unanswered } else { &provided };
        assert_eq!(reflected, *want, "{selector}");
        assert_eq!(server.probe.streams(), (before + streams, 0), "{selector}");
    }
    assert_eq!(server.probe.calls(), 0);
}

// ---------------------------------------------------------------------------
// Authority: separate consent, the call's recipient, the grant's metadata

#[tokio::test]
async fn reflection_without_usable_authority_is_refused_before_dialing() {
    let server = Loopback::upstream(Serve::Reflect, Serve::Reflect).await;
    let port = server.addr.port();
    let without = location_only(port, &[]);
    let not_authorized =
        |error: &ResolveError| matches!(error, ResolveError::ReflectionNotAuthorized(_));
    // A grant for the call alone never reflects.
    let error = reflect(&without, "lookup.rpc", &grant(server.addr))
        .await
        .expect_err("refused");
    assert!(not_authorized(&error), "{error}");
    // Metadata added after consent is not covered: neither dropped nor sent.
    let extended = reflecting(server.addr)
        .with_metadata("x-trial", "later")
        .expect("metadata");
    let error = reflect(&without, "lookup.rpc", &extended)
        .await
        .expect_err("refused");
    assert!(not_authorized(&error), "{error}");
    // The call's destination decision: another port is not this location.
    let other = SocketAddr::from(([127, 0, 0, 1], port.wrapping_add(1)));
    let elsewhere = reflecting(other);
    let error = reflect(&without, "lookup.rpc", &elsewhere)
        .await
        .expect_err("refused");
    assert!(
        matches!(
            error,
            ResolveError::Refused(Refusal::DestinationMismatch { .. })
        ),
        "{error}"
    );
    // The call's transport decision, the same one: a bare address needs an election, and
    // a plaintext election never downgrades grpcs://.
    let bare = location_only(port, &[(LOCATION, "\"127.0.0.1:")]);
    let error = reflect(&bare, "lookup.rpc", &reflecting(server.addr))
        .await
        .expect_err("refused");
    assert_eq!(
        error,
        ResolveError::Refused(Refusal::TransportElectionRequired)
    );
    let tls = location_only(port, &[(LOCATION, "\"grpcs://127.0.0.1:")]);
    let downgrade = grant(server.addr).elect_plaintext().authorize_reflection();
    let error = reflect(&tls, "lookup.rpc", &downgrade)
        .await
        .expect_err("refused");
    assert_eq!(error, ResolveError::Refused(Refusal::TransportConflict));
    // Transport precedes the recipient: elected, at another port, still TLS.
    let error = reflect(
        &tls,
        "lookup.rpc",
        &grant(other).elect_plaintext().authorize_reflection(),
    )
    .await
    .expect_err("refused");
    assert_eq!(error, ResolveError::Refused(Refusal::TransportConflict));
    // The embedded twin's call refuses alike under the same elected grant.
    let supplied = document(EMBEDDED, port, &[(LOCATION, "\"grpcs://127.0.0.1:")]);
    let twin = resolve(&supplied, "lookup.rpc").expect("resolves");
    assert_eq!(
        twin.authorize(&downgrade).err(),
        Some(Refusal::TransportConflict)
    );
    assert_eq!(
        (server.probe.streams(), server.probe.calls()),
        ((0, 0), 0),
        "nothing was dialed"
    );
    // An election completes a bare location here as it does for the call.
    let elected = grant(server.addr).elect_plaintext().authorize_reflection();
    let binding = reflect(&bare, "lookup.rpc", &elected)
        .await
        .expect("resolved");
    assert!(completed(&transcript(&binding, &elected, TEA).await));
    assert_eq!((server.probe.streams(), server.probe.calls()), ((1, 0), 1));
}

#[tokio::test]
async fn gated_reflection_rides_with_the_grants_metadata_and_never_anonymously() {
    let server = Loopback::upstream(Serve::Gated("x-trial", "granted"), Serve::Reflect).await;
    let without = location_only(server.addr.port(), &[]);
    // Consent with nothing to carry: the gate's status is the source's failure, not a
    // version signal and not a reason to try again some other way.
    let error = reflect(&without, "lookup.rpc", &reflecting(server.addr))
        .await
        .expect_err("refused");
    assert_eq!(error, status(ReflectionVersion::V1, Code::PermissionDenied));
    assert_eq!(server.probe.streams(), (1, 0));
    // Metadata granted before consent: reflection and the call carry it, and only it.
    let gated = granted(server.addr, "granted");
    let binding = reflect(&without, "lookup.rpc", &gated)
        .await
        .expect("resolved");
    assert!(completed(&transcript(&binding, &gated, TEA).await));
    let (streams, calls) = (server.probe.v1.entries(), server.probe.calls.entries());
    assert_eq!((streams.len(), calls.len()), (2, 1));
    assert!(
        values(&streams[0], "x-trial").is_empty(),
        "{:?}",
        streams[0]
    );
    for entry in [&streams[1], &calls[0]] {
        assert_eq!(values(entry, "x-trial"), ["granted"], "{entry:?}");
        assert_only(entry, &["x-trial"]);
    }
}

#[tokio::test]
async fn a_reflected_schema_serves_only_the_grant_that_fetched_it() {
    let server = Loopback::upstream(Serve::Reflect, Serve::Reflect).await;
    let without = location_only(server.addr.port(), &[]);
    let (first, second, lookalike) = (
        granted(server.addr, "a"),
        granted(server.addr, "b"),
        granted(server.addr, "a"),
    );
    let reflected = reflect(&without, "lookup.rpc", &first)
        .await
        .expect("resolved");
    // Another grant, even one with equal contents, is another caller's context.
    for other in [&second, &lookalike] {
        let refused = reflected.authorize(other);
        assert!(
            matches!(refused, Err(Refusal::ReflectedUnderAnotherGrant)),
            "{refused:?}"
        );
    }
    assert_eq!(server.probe.calls(), 0);
    // The fetching grant, or a clone of it, carries its own metadata only.
    assert!(completed(
        &transcript(&reflected, &first.clone(), TEA).await
    ));
    let for_second = reflect(&without, "lookup.rpc", &second)
        .await
        .expect("resolved");
    assert!(completed(&transcript(&for_second, &second, TEA).await));
    let (streams, calls) = (server.probe.v1.entries(), server.probe.calls.entries());
    assert_eq!((streams.len(), calls.len()), (2, 2));
    for (entry, value) in [
        (&streams[0], "a"),
        (&calls[0], "a"),
        (&streams[1], "b"),
        (&calls[1], "b"),
    ] {
        assert_eq!(values(entry, "x-trial"), [value], "{entry:?}");
        assert_only(entry, &["x-trial"]);
    }
}

// ---------------------------------------------------------------------------
// Version fallback, cancellation and failed resolution

#[tokio::test]
async fn v1alpha_is_tried_only_after_v1_unimplemented() {
    use ReflectionVersion::{V1, V1Alpha};
    type Case = (Serve, Serve, Result<(), ResolveError>, (usize, usize));
    let unimplemented = Serve::Reject(Code::Unimplemented);
    let cases: [Case; 8] = [
        (unimplemented, Serve::Reflect, Ok(()), (1, 1)),
        (Serve::Absent, Serve::Reflect, Ok(()), (0, 1)),
        (
            Serve::Reject(Code::PermissionDenied),
            Serve::Reflect,
            Err(status(V1, Code::PermissionDenied)),
            (1, 0),
        ),
        (
            Serve::Reject(Code::Unauthenticated),
            Serve::Reflect,
            Err(status(V1, Code::Unauthenticated)),
            (1, 0),
        ),
        (
            Serve::Reject(Code::Unavailable),
            Serve::Reflect,
            Err(status(V1, Code::Unavailable)),
            (1, 0),
        ),
        (
            Serve::Reject(Code::Internal),
            Serve::Reflect,
            Err(status(V1, Code::Internal)),
            (1, 0),
        ),
        (
            unimplemented,
            Serve::Reject(Code::PermissionDenied),
            Err(status(V1Alpha, Code::PermissionDenied)),
            (1, 1),
        ),
        (
            unimplemented,
            unimplemented,
            Err(ResolveError::Reflection(ReflectionFailure::Unavailable)),
            (1, 1),
        ),
    ];
    for (v1, v1alpha, expected, streams) in cases {
        let server = Loopback::upstream(v1, v1alpha).await;
        let consent = granted(server.addr, "granted");
        let outcome = reflect(
            &location_only(server.addr.port(), &[]),
            "watch.rpc",
            &consent,
        )
        .await;
        let observed = outcome
            .as_ref()
            .map(GrpcBinding::shape)
            .map_err(ResolveError::clone);
        assert_eq!(observed, expected.map(|()| Shape::ServerStreaming));
        assert_eq!(server.probe.streams(), streams, "{observed:?}");
        if let Ok(binding) = &outcome {
            assert!(completed(&transcript(binding, &consent, TEA).await));
        }
        assert_eq!(
            server.probe.calls(),
            usize::from(outcome.is_ok()),
            "{observed:?}"
        );
        // Every stream, on either version, and the call carried the grant's metadata alone.
        let mut entries = server.probe.v1.entries();
        entries.extend(server.probe.v1alpha.entries());
        entries.extend(server.probe.calls.entries());
        for entry in &entries {
            assert_eq!(values(entry, "x-trial"), ["granted"], "{entry:?}");
            assert_only(entry, &["x-trial"]);
        }
    }
}

#[tokio::test]
async fn cancelled_or_failed_reflection_never_dispatches_the_call() {
    // Dropping the resolution, here by aborting its task, cancels the held stream.
    let mut server = Loopback::scripted(|_| Reply::Hang).await;
    let without = location_only(server.addr.port(), &[]);
    let pending = GrpcBinding::resolve_reflecting(
        &without.binding("lookup.rpc").expect("binding key"),
        &reflecting(server.addr),
    );
    let task = tokio::spawn(pending);
    assert_eq!(server.end().await, "held");
    task.abort();
    assert_eq!(server.end().await, "cancelled");
    assert_eq!((server.probe.streams(), server.probe.calls()), ((1, 0), 0));

    // The grant's deadline bounds reflection, rides as grpc-timeout and expires locally.
    let mut server = Loopback::scripted(|_| Reply::Hang).await;
    let short = Grant::new(server.addr, Duration::from_millis(500))
        .expect("grant")
        .authorize_reflection();
    let error = reflect(
        &location_only(server.addr.port(), &[]),
        "lookup.rpc",
        &short,
    )
    .await
    .expect_err("refused");
    assert_eq!(
        error,
        ResolveError::Reflection(ReflectionFailure::DeadlineElapsed)
    );
    let streams = server.probe.v1.entries();
    assert!(
        streams[0].iter().any(|(key, _)| key == "grpc-timeout"),
        "{streams:?}"
    );
    assert_eq!(server.end().await, "held");
    assert_eq!(server.end().await, "cancelled");
    assert_eq!((server.probe.streams(), server.probe.calls()), ((1, 0), 0));
}

/// An import the server does not give, for whatever reason, is no fault by itself: only a
/// method that needs a type from it is refused (GRPC-P-15, GRPC-P-17). A stream that ends over
/// one import is no reason to give up on the next.
#[tokio::test]
async fn an_import_the_server_does_not_give_counts_only_where_it_is_needed() {
    let refusals: [fn() -> Reply; 5] = [
        || Reply::Error(Code::NotFound),
        || Reply::Error(Code::Internal),
        || Reply::End(Code::NotFound),
        || Reply::End(Code::Ok),
        // An answer, but not the file asked for.
        || Reply::Files(Vec::new()),
    ];
    for (case, refuse) in refusals.into_iter().enumerate() {
        // Asked for in this order.
        let (absent, present) = ("local/b1/absent.proto", "local/b1/present.proto");
        let mut stock = provided_set().file.remove(0);
        stock.dependency.extend([absent.into(), present.into()]);
        // `Lookup` needs neither. `Watch` returns a type of the file that is there, `Collect`
        // one of the file that is not.
        for method in &mut stock.service[0].method {
            match method.name() {
                "Watch" => method.output_type = Some(".local.b1.Present".into()),
                "Collect" => method.output_type = Some(".local.b1.Absent".into()),
                _ => {}
            }
        }
        let other = FileDescriptorProto {
            name: Some(present.into()),
            package: Some("local.b1".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Present".into()),
                ..DescriptorProto::default()
            }],
            ..FileDescriptorProto::default()
        };
        let server = Loopback::scripted(move |request| match request {
            MessageRequest::FileByFilename(name) if name == absent => refuse(),
            MessageRequest::FileByFilename(name) if name == present => {
                Reply::Files(vec![other.clone()])
            }
            _ => Reply::Files(vec![stock.clone()]),
        })
        .await;
        let document = location_only(server.addr.port(), &[]);
        let consent = reflecting(server.addr);
        for key in ["lookup.rpc", "watch.rpc"] {
            let binding = reflect(&document, key, &consent).await;
            assert!(binding.is_ok(), "case {case}, {key}: {:?}", binding.err());
        }
        let refused = reflect(&document, "collect.rpc", &consent).await.err();
        assert!(
            matches!(refused, Some(ResolveError::SchemaRange(Class::Unusable, _))),
            "case {case}: {refused:?}"
        );
        assert_eq!(server.probe.calls(), 0, "case {case}");
    }
}

/// What this side does not allow still ends the lookup, also over an import nobody needs.
#[tokio::test]
async fn a_limit_of_this_side_is_not_an_import_the_server_lacks() {
    let absent = "local/b1/absent.proto";
    let mut stock = provided_set().file.remove(0);
    stock.dependency.push(absent.into());
    let server = Loopback::scripted(move |request| match request {
        MessageRequest::FileByFilename(_) => Reply::Hang,
        _ => Reply::Files(vec![stock.clone()]),
    })
    .await;
    let short = Grant::new(server.addr, Duration::from_millis(500))
        .expect("grant")
        .authorize_reflection();
    let document = location_only(server.addr.port(), &[]);
    let refused = reflect(&document, "lookup.rpc", &short).await.err();
    assert_eq!(
        refused,
        Some(ResolveError::Reflection(ReflectionFailure::DeadlineElapsed))
    );
}

/// A server need not send what a file imports, nor say that it imports anything. A type is
/// found by its name in whatever was sent, and one that is in no file is asked for by name,
/// the innermost full name it can mean first (GRPC-P-17). A method that needs one the server
/// does not give is refused, and no other.
#[tokio::test]
async fn a_type_is_found_by_name_and_asked_for_where_no_import_leads_to_it() {
    let declares = |name: &str, package: &str, message: &str, of: Option<&str>| {
        let field = of.map(|of| FieldDescriptorProto {
            name: Some("held".into()),
            number: Some(1),
            label: Some(1),
            r#type: Some(11),
            type_name: Some(of.into()),
            ..FieldDescriptorProto::default()
        });
        FileDescriptorProto {
            name: Some(name.into()),
            package: Some(package.into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some(message.into()),
                field: field.into_iter().collect(),
                ..DescriptorProto::default()
            }],
            ..FileDescriptorProto::default()
        }
    };
    let mut stock = provided_set().file.remove(0);
    for method in &mut stock.service[0].method {
        match method.name() {
            // Written as compilers write it, and as some servers do.
            "Watch" => method.output_type = Some(".far.Full".into()),
            "Lookup" => method.output_type = Some("far.Relative".into()),
            "Collect" => method.output_type = Some(".far.Gone".into()),
            _ => {}
        }
    }
    let files = [
        // One of them needs another in turn.
        (
            "far.Full",
            declares("full.proto", "far", "Full", Some(".far.Deep")),
        ),
        ("far.Deep", declares("deep.proto", "far", "Deep", None)),
        (
            "far.Relative",
            declares("relative.proto", "far", "Relative", None),
        ),
    ];
    let lookup = [
        "local.b1.Stock",
        "local.b1.far.Relative",
        "local.far.Relative",
        "far.Relative",
    ];
    let watch = ["local.b1.Stock", "far.Full", "far.Deep"];
    let collect = ["local.b1.Stock", "far.Gone"];
    for at_once in [false, true] {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (told, files, stock) = (asked.clone(), files.clone(), stock.clone());
        let server = Loopback::scripted(move |request| {
            let MessageRequest::FileContainingSymbol(symbol) = request else {
                return Reply::Error(Code::Unimplemented);
            };
            told.lock().unwrap().push(symbol.clone());
            if symbol == "local.b1.Stock" {
                let more = files
                    .iter()
                    .filter(|_| at_once)
                    .map(|(_, file)| file.clone());
                return Reply::Files([stock.clone()].into_iter().chain(more).collect());
            }
            (files.iter().find(|(declared, _)| declared == symbol))
                .map_or(Reply::Error(Code::NotFound), |(_, file)| {
                    Reply::Files(vec![file.clone()])
                })
        })
        .await;
        let document = location_only(server.addr.port(), &[]);
        let consent = reflecting(server.addr);
        for (key, asks) in [
            ("watch.rpc", &watch[..]),
            ("lookup.rpc", &lookup),
            ("collect.rpc", &collect),
        ] {
            let case = format!("{key}, all at once: {at_once}");
            let binding = reflect(&document, key, &consent).await.err();
            if key == "collect.rpc" {
                assert!(
                    matches!(binding, Some(ResolveError::SchemaRange(Class::Unusable, _))),
                    "{case}: {binding:?}"
                );
            } else {
                assert_eq!(binding, None, "{case}");
            }
            // What was sent already is not asked for.
            let known = at_once && key != "collect.rpc";
            let asks = if known { &asks[..1] } else { asks };
            let asked = std::mem::take(&mut *asked.lock().unwrap());
            assert_eq!(asked, asks, "{case}");
        }
        assert_eq!(server.probe.calls(), 0);
    }
}
