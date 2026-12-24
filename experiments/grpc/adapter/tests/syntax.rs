//! `FileDescriptorProto.syntax` on both pool paths. prost-reflect 0.16.5 panics on any
//! syntax but absent, `"proto2"` or `"proto3"`; the adapter decides first, in
//! `descriptor::build_files`, which the embedded and reflected paths share, and writes an
//! Editions file as proto2.
//!
//! Prefixes: `declared_` is behaviour the draft or `descriptor.proto` states;
//! `coverage_` is this prototype's declared limitation; `control_` pins behaviour that
//! must not move.
//!
//! One loopback server per case serves `local.b1.Stock` and scripted `v1` reflection for
//! the same files the embedded twin carries. Every reflection stream and every
//! application RPC is counted. Nothing else is dialed.
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use grpc_kind_trial::{Event, Grant, GrpcBinding, Interaction, Refusal, ResolveError};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost::Message as _;
use prost_types::FileDescriptorProto;
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::{
    Stream,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{Request, Response, Status, Streaming, transport::Server};
use tonic_reflection::pb::v1::{
    FileDescriptorResponse, ServerReflectionRequest, ServerReflectionResponse,
    server_reflection_request::MessageRequest,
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

const DEADLINE: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Fixture: the bound proto3 file imports two riders that no bound closure reaches

/// Wire-compatible with `proto/stock.proto` for `Lookup`, the one method bound here.
const STOCK: &str = r#"{"name":"stock.proto","package":"local.b1","syntax":"proto3","dependency":["a.proto","b.proto"],
 "messageType":[
  {"name":"Item","field":[{"name":"sku","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"sku"}]},
  {"name":"StockLevel","field":[{"name":"count","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"count"}]}],
 "service":[{"name":"Stock","method":[{"name":"Lookup","inputType":".local.b1.Item","outputType":".local.b1.StockLevel"}]}]}"#;
const A: &str = r#"{"name":"a.proto","package":"local.a","syntax":"proto2",
 "messageType":[{"name":"A","field":[{"name":"note","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"note"}]}]}"#;
const B: &str = r#"{"name":"b.proto","package":"local.b","syntax":"proto3",
 "messageType":[{"name":"B","field":[{"name":"note","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"note"}]}]}"#;

/// (file, package, syntax as carried). Edits rewrite exactly this pair.
const FILES: [(&str, &str, &str); 3] = [
    ("stock.proto", "local.b1", "proto3"),
    ("a.proto", "local.a", "proto2"),
    ("b.proto", "local.b", "proto3"),
];

/// `edition = EDITION_2023` (field 14, varint 1000), appended to a reflected file whose
/// syntax is `"editions"` so both paths carry what a compiler would emit.
const EDITION_2023_FIELD: [u8; 3] = [0x70, 0xE8, 0x07];

/// One file's `syntax`: `None` removes the member.
type Override = (&'static str, Option<&'static str>);

enum Expect {
    /// Both paths resolve and `Lookup` completes on each.
    Resolves,
    /// The embedded path resolves and completes. Reflection reads files into types that
    /// have no edition, and withholds the set.
    ReflectionLosesFeatures,
    /// `NotCovered`, naming this, on both paths: a prototype limitation.
    Limitation(&'static str),
    /// `Descriptor`, naming this file and value, on both paths: invalid content.
    Invalid(&'static str, &'static str),
}

const CASES: &[(&str, &[Override], Expect)] = &[
    (
        "baseline: proto3 bound file, proto2 and proto3 riders",
        &[],
        Expect::Resolves,
    ),
    (
        "absent syntax reads as proto2",
        &[("a.proto", None)],
        Expect::Resolves,
    ),
    (
        "absent syntax on the bound file",
        &[("stock.proto", None)],
        Expect::Resolves,
    ),
    (
        "a proto2 bound file",
        &[("stock.proto", Some("proto2"))],
        Expect::Resolves,
    ),
    (
        "an Editions rider, unreachable",
        &[("a.proto", Some("editions"))],
        Expect::ReflectionLosesFeatures,
    ),
    (
        "an Editions bound file",
        &[("stock.proto", Some("editions"))],
        Expect::ReflectionLosesFeatures,
    ),
    (
        "an explicitly empty syntax",
        &[("a.proto", Some(""))],
        Expect::Limitation("explicitly empty"),
    ),
    (
        "a value descriptor.proto does not define",
        &[("a.proto", Some("proto4"))],
        Expect::Invalid("a.proto", "proto4"),
    ),
    (
        "values are case-sensitive",
        &[("b.proto", Some("Proto3"))],
        Expect::Invalid("b.proto", "Proto3"),
    ),
    (
        "invalid content outranks a limitation in another file",
        &[("a.proto", Some("editions")), ("b.proto", Some("proto4"))],
        Expect::Invalid("b.proto", "proto4"),
    ),
    (
        "the same, files swapped",
        &[("a.proto", Some("proto4")), ("b.proto", Some("editions"))],
        Expect::Invalid("a.proto", "proto4"),
    ),
];

/// The embedded set's JSON after `overrides`.
fn content(overrides: &[Override]) -> String {
    let mut text = format!(r#"{{"file":[{}]}}"#, [STOCK, A, B].join(","));
    for (name, syntax) in overrides {
        let (_, package, carried) = FILES
            .iter()
            .find(|(file, _, _)| file == name)
            .expect("fixture file");
        let from = format!(r#""package":"{package}","syntax":"{carried}""#);
        let to = match syntax {
            None => format!(r#""package":"{package}""#),
            Some("editions") => {
                format!(r#""package":"{package}","syntax":"editions","edition":"EDITION_2023""#)
            }
            Some(value) => format!(r#""package":"{package}","syntax":"{value}""#),
        };
        assert!(
            text.contains(&from),
            "fixture edit target {from:?} is missing"
        );
        text = text.replacen(&from, &to, 1);
    }
    text
}

/// The baseline set as the adapter builds it, so the reflected twin starts from the
/// very descriptors the embedded path carries.
fn baseline() -> BTreeMap<String, FileDescriptorProto> {
    let binding = resolve(&obi(1, Some(content(&[]).as_str()))).expect("the baseline set resolves");
    let pool = binding.method().input().parent_pool().clone();
    pool.files()
        .map(|file| (file.name().to_owned(), file.file_descriptor_proto().clone()))
        .collect()
}

/// The reflected twin after `overrides`, encoded per file.
fn served(overrides: &[Override]) -> BTreeMap<String, Vec<u8>> {
    let mut files = baseline();
    for (name, syntax) in overrides {
        files.get_mut(*name).expect("fixture file").syntax = syntax.map(str::to_owned);
    }
    files
        .into_iter()
        .map(|(name, file)| {
            let mut bytes = file.encode_to_vec();
            if file.syntax.as_deref() == Some("editions") {
                bytes.extend(EDITION_2023_FIELD);
            }
            (name, bytes)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Documents, grants, invocations

/// One binding `lookup` to `local.b1.Stock/Lookup`; location-only when `content` is `None`.
fn obi(port: u16, content: Option<&str>) -> ConformantDocument {
    let content = content
        .map(|set| format!(r#","content":{set}"#))
        .unwrap_or_default();
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"lookup":{{}}}},"sources":{{"rpc":{{"kind":"local.grpc.ac13","data":{{"location":"grpc://127.0.0.1:{port}"{content}}}}}}},"bindings":{{"lookup":{{"operation":"lookup","source":"rpc","data":{{"selector":"local.b1.Stock/Lookup"}}}}}}}}"#
    );
    conformant(&text)
}

fn conformant(text: &str) -> ConformantDocument {
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

fn resolve(doc: &ConformantDocument) -> Result<GrpcBinding, ResolveError> {
    GrpcBinding::resolve(&doc.binding("lookup").expect("binding key"))
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

/// One `Lookup` run to its end: each output's text, then the terminal event.
async fn lookup(binding: &GrpcBinding, grant: &Grant) -> Vec<String> {
    let Interaction::Unary(call) = binding.authorize(grant).expect("authorized") else {
        panic!("Lookup is unary");
    };
    let mut outputs = call
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    let mut seen = Vec::new();
    loop {
        match outputs.next().await {
            Event::Output(value) => seen.push(value.text().into_owned()),
            terminal => {
                seen.push(format!("{terminal:?}"));
                return seen;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Synthetic server: `Lookup`, plus scripted `v1` reflection on the same address

#[derive(Clone, Default)]
struct Probe {
    streams: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}

impl Probe {
    /// (reflection streams, application RPCs)
    fn seen(&self) -> (usize, usize) {
        (
            self.streams.load(Ordering::SeqCst),
            self.calls.load(Ordering::SeqCst),
        )
    }
}

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

struct StockService {
    calls: Arc<AtomicUsize>,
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

    async fn watch(&self, _: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(Status::unimplemented("not bound here"))
    }

    async fn collect(&self, _: Request<Streaming<Note>>) -> Result<Response<StockLevel>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(Status::unimplemented("not bound here"))
    }

    type ExchangeStream = Replies<Note>;

    async fn exchange(
        &self,
        _: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(Status::unimplemented("not bound here"))
    }
}

/// Answers the service symbol with `stock.proto` and each file request by name.
struct Scripted {
    files: Arc<BTreeMap<String, Vec<u8>>>,
    streams: Arc<AtomicUsize>,
}

#[tonic::async_trait]
impl ServerReflection for Scripted {
    type ServerReflectionInfoStream = ReceiverStream<Result<ServerReflectionResponse, Status>>;

    async fn server_reflection_info(
        &self,
        request: Request<Streaming<ServerReflectionRequest>>,
    ) -> Result<Response<Self::ServerReflectionInfoStream>, Status> {
        self.streams.fetch_add(1, Ordering::SeqCst);
        let files = self.files.clone();
        let mut asks = request.into_inner();
        let (replies, outgoing) = mpsc::channel(4);
        tokio::spawn(async move {
            while let Ok(Some(ask)) = asks.message().await {
                let name = match ask.message_request {
                    Some(MessageRequest::FileContainingSymbol(symbol))
                        if symbol == "local.b1.Stock" =>
                    {
                        "stock.proto".to_owned()
                    }
                    Some(MessageRequest::FileByFilename(name)) => name,
                    // Anything else ends the stream, which the adapter reports.
                    _ => break,
                };
                let Some(file) = files.get(&name) else { break };
                let answer = ServerReflectionResponse {
                    valid_host: String::new(),
                    original_request: None,
                    message_response: Some(MessageResponse::FileDescriptorResponse(
                        FileDescriptorResponse {
                            file_descriptor_proto: vec![file.clone()],
                        },
                    )),
                };
                if replies.send(Ok(answer)).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(outgoing)))
    }
}

async fn serve(files: BTreeMap<String, Vec<u8>>) -> (SocketAddr, Probe) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener");
    let addr = listener.local_addr().expect("listener address");
    let probe = Probe::default();
    let reflection = ServerReflectionServer::new(Scripted {
        files: Arc::new(files),
        streams: probe.streams.clone(),
    });
    tokio::spawn(
        Server::builder()
            .add_service(StockServer::new(StockService {
                calls: probe.calls.clone(),
            }))
            .add_service(reflection)
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    (addr, probe)
}

// ---------------------------------------------------------------------------
// Embedded and reflected: one decision, and a refusal sends nothing

#[tokio::test]
async fn declared_syntax_is_decided_once_for_both_paths_and_refusal_sends_nothing() {
    for (why, overrides, expect) in CASES {
        let (addr, probe) = serve(served(overrides)).await;
        let grant = Grant::new(addr, DEADLINE)
            .expect("loopback grant")
            .authorize_reflection();
        let from_content = resolve(&obi(addr.port(), Some(content(overrides).as_str())));
        let location_only = obi(addr.port(), None);
        let from_reflection = GrpcBinding::resolve_reflecting(
            &location_only.binding("lookup").expect("binding key"),
            &grant,
        )
        .await;
        // Same outcome; reflection ran once; the bound method was not called.
        if !matches!(expect, Expect::ReflectionLosesFeatures) {
            assert_eq!(
                from_content.as_ref().err(),
                from_reflection.as_ref().err(),
                "{why}"
            );
        }
        assert_eq!(probe.seen(), (1, 0), "{why}");
        match expect {
            Expect::Resolves => {
                for binding in [from_content, from_reflection] {
                    let binding = binding.unwrap_or_else(|error| panic!("{why}: {error}"));
                    let seen = lookup(&binding, &grant).await;
                    assert_eq!(seen.len(), 2, "{why}: {seen:?}");
                    assert_eq!(
                        seen.last().map(String::as_str),
                        Some("Completed"),
                        "{why}: {seen:?}"
                    );
                }
                assert_eq!(probe.seen(), (1, 2), "{why}");
            }
            Expect::ReflectionLosesFeatures => {
                let error = from_reflection.expect_err("refused");
                assert!(
                    matches!(&error, ResolveError::NotCovered(form) if form.contains("without its features")),
                    "{why}: {error:?}"
                );
                let binding = from_content.unwrap_or_else(|error| panic!("{why}: {error}"));
                let seen = lookup(&binding, &grant).await;
                assert_eq!(
                    seen.last().map(String::as_str),
                    Some("Completed"),
                    "{why}: {seen:?}"
                );
                assert_eq!(probe.seen(), (1, 1), "{why}");
            }
            Expect::Limitation(mention) => {
                let error = from_content.expect_err("refused");
                assert!(
                    matches!(&error, ResolveError::NotCovered(form) if form.contains(mention)),
                    "{why}: {error:?}"
                );
                assert!(
                    error
                        .to_string()
                        .starts_with("not covered by this prototype: "),
                    "{why}: {error}"
                );
            }
            Expect::Invalid(file, value) => {
                let error = from_content.expect_err("refused");
                assert!(
                    matches!(&error, ResolveError::Descriptor(text) if text.contains(file) && text.contains(value)),
                    "{why}: {error:?}"
                );
                assert!(error.to_string().starts_with("content: "), "{why}: {error}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// A set with an Editions file and an `Any` that could name its message, offline

const ANY_PROTO: &str = r#"{"name":"google/protobuf/any.proto","package":"google.protobuf","syntax":"proto3","messageType":[
  {"name":"Any","field":[
    {"name":"type_url","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"typeUrl"},
    {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"value"}]}]}"#;
const SVC_PROTO: &str = r#"{"name":"svc.proto","package":"local.svc","syntax":"proto3","dependency":["google/protobuf/any.proto"],
 "messageType":[
  {"name":"Plain","field":[{"name":"text","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"text"}]},
  {"name":"Reply"},
  {"name":"Envelope","field":[{"name":"any","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Any","jsonName":"any"}]}],
 "service":[{"name":"Svc","method":[
  {"name":"Plain","inputType":".local.svc.Plain","outputType":".local.svc.Reply"},
  {"name":"Envelope","inputType":".local.svc.Envelope","outputType":".local.svc.Reply"}]}]}"#;
/// Edition 2023, default features.
const ED_PROTO: &str = r#"{"name":"ed.proto","package":"local.ed","syntax":"editions","edition":"EDITION_2023",
 "messageType":[{"name":"Ed","field":[{"name":"x","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"x"}]}],
 "service":[{"name":"EdSvc","method":[{"name":"Call","inputType":".local.ed.Ed","outputType":".local.ed.Ed"}]}]}"#;
const ED_HEADER: &str = r#""syntax":"editions","edition":"EDITION_2023""#;

const KEYS: [(&str, &str); 3] = [
    ("plain", "local.svc.Svc/Plain"),
    ("envelope", "local.svc.Svc/Envelope"),
    ("ed", "local.ed.EdSvc/Call"),
];
/// Never dialed; location and grant agree so authorization passes.
const LOOPBACK: &str = "127.0.0.1:9";

fn any_set(ed: &str) -> ConformantDocument {
    let content = format!(r#"{{"file":[{}]}}"#, [ANY_PROTO, ed, SVC_PROTO].join(","));
    let operations: Vec<String> = KEYS
        .iter()
        .map(|(key, _)| format!(r#""{key}":{{}}"#))
        .collect();
    let bindings: Vec<String> = KEYS
        .iter()
        .map(|(key, selector)| {
            format!(r#""{key}":{{"operation":"{key}","source":"rpc","data":{{"selector":"{selector}"}}}}"#)
        })
        .collect();
    conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{{}}},"sources":{{"rpc":{{"kind":"local.grpc.ac13","data":{{"location":"grpc://{LOOPBACK}","content":{content}}}}}}},"bindings":{{{}}}}}"#,
        operations.join(","),
        bindings.join(",")
    ))
}

fn resolve_key(doc: &ConformantDocument, key: &str) -> Result<GrpcBinding, ResolveError> {
    GrpcBinding::resolve(&doc.binding(key).expect("binding key"))
}

/// Unmarshal one unary input as `Unary::start` does; an accepted value's `Outputs` is
/// dropped before the current-thread runtime polls its driver, so nothing is dialed.
fn value(doc: &ConformantDocument, key: &str, input: &str) -> Result<(), Refusal> {
    let binding = resolve_key(doc, key).unwrap_or_else(|error| panic!("{key}: {error}"));
    let destination: SocketAddr = LOOPBACK.parse().expect("socket address");
    let grant = Grant::new(destination, Duration::from_secs(1)).expect("loopback grant");
    let Interaction::Unary(call) = binding.authorize(&grant).expect("authorized") else {
        panic!("{key}: not unary");
    };
    call.start(Some(&json(input))).map(drop)
}

#[tokio::test]
async fn an_any_names_a_message_of_a_proto3_or_an_editions_file() {
    assert!(
        ED_PROTO.contains(ED_HEADER),
        "fixture edit target is missing"
    );
    for ed in [
        ED_PROTO.to_owned(),
        ED_PROTO.replacen(ED_HEADER, r#""syntax":"proto3""#, 1),
    ] {
        let doc = any_set(&ed);
        for (key, _) in KEYS {
            resolve_key(&doc, key).unwrap_or_else(|error| panic!("{key}: {error}"));
        }
        // Resolution over the whole carried set.
        for input in [
            r#"{"any":{"@type":"type.googleapis.com/local.ed.Ed","x":"a"}}"#,
            r#"{"any":{"@type":"type.googleapis.com/local.svc.Plain","text":"a"}}"#,
        ] {
            assert_eq!(value(&doc, "envelope", input), Ok(()), "{input}");
        }
        let refused = value(
            &doc,
            "envelope",
            r#"{"any":{"@type":"type.googleapis.com/local.ed.Missing"}}"#,
        );
        assert!(matches!(refused, Err(Refusal::Input(_))), "{refused:?}");
    }
}
