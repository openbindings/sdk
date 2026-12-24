//! What a reflected schema lacks is asked for when a message needs it (GRPC-P-17): the
//! type an `Any` names, an extension by name in an input and by number in a response.
//! `G-` numbers are the kind's conformance cases.
//!
//! One scripted HTTP/2 peer answers reflection from a table and the bound method with
//! fixed bytes, and records everything it was asked. Loopback 127.0.0.1 only.
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use grpc_kind_trial::{
    Code, Event, Failure, Grant, GrpcBinding, Interaction, LocalFailure, ReflectionFailure,
    ReflectionVersion, Refusal, ResolveError, SendError,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost::{Message as _, bytes::Bytes};
use prost_reflect::ReflectMessage as _;
use prost_types::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorProto, MethodDescriptorProto,
    ServiceDescriptorProto,
    descriptor_proto::ExtensionRange,
    field_descriptor_proto::{Label, Type},
};
use tokio::{net::TcpListener, sync::watch, time::timeout};
use tonic::codegen::http::{HeaderMap, HeaderValue, Request, Response};
use tonic_reflection::pb::v1::{
    ErrorResponse, FileDescriptorResponse, ServerReflectionRequest, ServerReflectionResponse,
    server_reflection_request::MessageRequest, server_reflection_response::MessageResponse,
};

const WAIT: Duration = Duration::from_secs(5);
const DEADLINE: Duration = Duration::from_secs(10);
const SHORT: Duration = Duration::from_millis(400);
const MARKER: &str = "synthetic-marker-not-a-secret";

// ---------------------------------------------------------------------------
// The schema, one file for each thing that has to be asked for

fn field(name: &str, number: i32, kind: &str) -> FieldDescriptorProto {
    let (r#type, type_name) = match kind {
        "string" => (Type::String, None),
        message => (Type::Message, Some(message.to_owned())),
    };
    FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(Label::Optional.into()),
        r#type: Some(r#type.into()),
        type_name,
        ..FieldDescriptorProto::default()
    }
}

fn message(name: &str, field: Vec<FieldDescriptorProto>) -> DescriptorProto {
    DescriptorProto {
        name: Some(name.into()),
        field,
        ..DescriptorProto::default()
    }
}

fn file(name: &str, package: &str, syntax: &str, imports: &[&str]) -> FileDescriptorProto {
    FileDescriptorProto {
        name: Some(name.into()),
        package: Some(package.into()),
        syntax: Some(syntax.into()),
        dependency: imports.iter().map(|import| (*import).into()).collect(),
        ..FileDescriptorProto::default()
    }
}

/// `t.v1.S` with unary `U` and bidirectional `B` over `M`, which has a string, an `Any`
/// and room for extensions.
fn bound() -> FileDescriptorProto {
    let mut m = message(
        "M",
        vec![
            field("s", 1, "string"),
            field("a", 2, ".google.protobuf.Any"),
        ],
    );
    m.extension_range = vec![ExtensionRange {
        start: Some(100),
        end: Some(200),
        options: None,
    }];
    let method = |name: &str, streaming| MethodDescriptorProto {
        name: Some(name.into()),
        input_type: Some(".t.v1.M".into()),
        output_type: Some(".t.v1.M".into()),
        client_streaming: Some(streaming),
        server_streaming: Some(streaming),
        ..MethodDescriptorProto::default()
    };
    FileDescriptorProto {
        message_type: vec![m],
        service: vec![ServiceDescriptorProto {
            name: Some("S".into()),
            method: vec![method("U", false), method("B", true)],
            ..ServiceDescriptorProto::default()
        }],
        ..file("t.proto", "t.v1", "proto2", &["google/protobuf/any.proto"])
    }
}

/// `p.v1.P`, whose own import is a third file.
fn payload() -> FileDescriptorProto {
    let fields = vec![field("p", 1, "string"), field("q", 2, ".q.v1.Q")];
    FileDescriptorProto {
        message_type: vec![message("P", fields)],
        ..file("p.proto", "p.v1", "proto3", &["q.proto"])
    }
}

fn inner() -> FileDescriptorProto {
    let fields = vec![
        field("q", 1, "string"),
        field("a", 2, ".google.protobuf.Any"),
    ];
    FileDescriptorProto {
        message_type: vec![message("Q", fields)],
        ..file("q.proto", "q.v1", "proto3", &["google/protobuf/any.proto"])
    }
}

/// The extension `x.v1.note` of `t.v1.M`, a string with the number 100.
fn extension() -> FileDescriptorProto {
    let mut note = field("note", 100, "string");
    note.extendee = Some(".t.v1.M".into());
    FileDescriptorProto {
        extension: vec![note],
        ..file("x.proto", "x.v1", "proto2", &["t.proto"])
    }
}

// ---------------------------------------------------------------------------
// The peer

/// How the peer answers one reflection request.
#[derive(Clone)]
enum Reply {
    File(Box<FileDescriptorProto>),
    Error(Code),
    /// No answer, and the stream stays open.
    Silence,
    /// No answer, and the stream ends with this status.
    End(Code),
}

type Table = BTreeMap<&'static str, Reply>;

/// Everything about [`bound`], [`payload`], [`inner`] and [`extension`].
fn table() -> Table {
    let any = prost_types::Any::default().descriptor();
    let any = any.parent_file().file_descriptor_proto().clone();
    [
        ("t.v1.S", bound()),
        ("t.proto", bound()),
        ("google/protobuf/any.proto", any),
        ("p.v1.P", payload()),
        ("q.proto", inner()),
        ("x.v1.note", extension()),
        ("t.v1.M#100", extension()),
    ]
    .into_iter()
    .map(|(name, file)| (name, Reply::File(Box::new(file))))
    .collect()
}

/// What the peer saw, in order: `t.v1.S` for a symbol or file asked for, `M#7` for an
/// extension, `call` for a bound RPC and its messages' octets after it.
type Log = Arc<Mutex<Vec<String>>>;

struct Peer {
    addr: SocketAddr,
    log: Log,
    /// Connections that are open now.
    open: watch::Receiver<usize>,
}

impl Peer {
    /// The bound methods answer each request message with `answer`, or with that message.
    async fn start(table: Table, answer: Option<&'static [u8]>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let addr = listener.local_addr().expect("address");
        let log = Log::default();
        let (count, open) = watch::channel(0);
        let (table, seen, count) = (Arc::new(table), log.clone(), Arc::new(count));
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let (table, seen, count) = (table.clone(), seen.clone(), count.clone());
                tokio::spawn(async move {
                    count.send_modify(|open| *open += 1);
                    let mut connection = h2::server::handshake(socket).await.expect("HTTP/2");
                    while let Some(Ok((request, respond))) = connection.accept().await {
                        let marker = request.headers().get("x-trial-marker");
                        assert_eq!(marker.map(HeaderValue::as_bytes), Some(MARKER.as_bytes()));
                        tokio::spawn(rpc(request, respond, table.clone(), answer, seen.clone()));
                    }
                    count.send_modify(|open| *open -= 1);
                });
            }
        });
        Self { addr, log, open }
    }

    /// What was seen since the last time.
    fn seen(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }

    async fn closed(&mut self) {
        let closed = self.open.wait_for(|open| *open == 0);
        timeout(WAIT, closed)
            .await
            .expect("every connection is given up")
            .expect("the peer runs");
    }
}

async fn rpc(
    request: Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<Bytes>,
    table: Arc<Table>,
    answer: Option<&'static [u8]>,
    log: Log,
) {
    let reflection = request.uri().path().contains("ServerReflection");
    if !reflection {
        log.lock().unwrap().push("call".into());
    }
    let mut head = Response::new(());
    let grpc = HeaderValue::from_static("application/grpc");
    head.headers_mut().insert("content-type", grpc);
    let mut stream = respond.send_response(head, false).expect("headers");
    let mut body = request.into_body();
    let mut held = Vec::new();
    while let Some(Ok(data)) = body.data().await {
        let _ = body.flow_control().release_capacity(data.len());
        held.extend_from_slice(&data);
        while let Some(message) = framed(&mut held) {
            let answer = if reflection {
                match reflect(&message, &table, &log) {
                    Ok(Some(answer)) => answer,
                    Ok(None) => continue,
                    Err(code) => {
                        let _ = stream.send_trailers(ending(code));
                        return;
                    }
                }
            } else {
                log.lock().unwrap().push(hex(&message));
                answer.map_or(message, <[u8]>::to_vec)
            };
            let mut frame = vec![0];
            let size = u32::try_from(answer.len()).expect("a small answer");
            frame.extend_from_slice(&size.to_be_bytes());
            frame.extend_from_slice(&answer);
            let _ = stream.send_data(frame.into(), false);
        }
    }
    let _ = stream.send_trailers(ending(Code::Ok));
}

fn ending(code: Code) -> HeaderMap {
    let mut trailers = HeaderMap::new();
    trailers.insert("grpc-status", HeaderValue::from(code as i32));
    trailers
}

/// The next whole message in `held`, taken out.
fn framed(held: &mut Vec<u8>) -> Option<Vec<u8>> {
    let size: [u8; 4] = held.get(1..5)?.try_into().expect("four octets");
    let end = 5 + usize::try_from(u32::from_be_bytes(size)).expect("a size");
    (held.len() >= end).then(|| held.drain(..end).skip(5).collect())
}

/// The answer, or the status that ends the stream instead.
fn reflect(message: &[u8], table: &Table, log: &Log) -> Result<Option<Vec<u8>>, Code> {
    let request = ServerReflectionRequest::decode(message).expect("a reflection request");
    let asked = match request.message_request.expect("a request") {
        MessageRequest::FileContainingSymbol(name) | MessageRequest::FileByFilename(name) => name,
        MessageRequest::FileContainingExtension(extension) => {
            format!(
                "{}#{}",
                extension.containing_type, extension.extension_number
            )
        }
        other => panic!("not expected: {other:?}"),
    };
    log.lock().unwrap().push(asked.clone());
    let answer = match table.get(asked.as_str()) {
        Some(Reply::File(file)) => {
            MessageResponse::FileDescriptorResponse(FileDescriptorResponse {
                file_descriptor_proto: vec![file.encode_to_vec()],
            })
        }
        Some(Reply::Silence) => return Ok(None),
        Some(Reply::End(code)) => return Err(*code),
        reply => MessageResponse::ErrorResponse(ErrorResponse {
            error_code: match reply {
                Some(Reply::Error(code)) => *code as i32,
                _ => Code::NotFound as i32,
            },
            error_message: String::new(),
        }),
    };
    let response = ServerReflectionResponse {
        message_response: Some(answer),
        ..ServerReflectionResponse::default()
    };
    Ok(Some(response.encode_to_vec()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---------------------------------------------------------------------------
// The caller

fn document(addr: SocketAddr, method: &str) -> ConformantDocument {
    with_data(addr, &format!(r#"{{"selector":"t.v1.S/{method}"}}"#))
}

/// The document whose binding has this `data`.
fn with_data(addr: SocketAddr, data: &str) -> ConformantDocument {
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"op":{{}}}},
        "sources":{{"rpc":{{"kind":"local.grpc.ac13","data":{{"location":"grpc://{addr}"}}}}}},
        "bindings":{{"b":{{"operation":"op","source":"rpc","data":{data}}}}}}}"#
    );
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

fn grant(addr: SocketAddr, deadline: Duration) -> Grant {
    Grant::new(addr, deadline)
        .and_then(|grant| grant.with_metadata("x-trial-marker", MARKER))
        .expect("grant")
        .authorize_reflection()
}

/// The binding for `method`, once the peer was asked for its service, and its grant.
async fn reflected(peer: &Peer, method: &str, deadline: Duration) -> (GrpcBinding, Grant) {
    let grant = grant(peer.addr, deadline);
    let document = document(peer.addr, method);
    let binding = document.binding("b").expect("binding");
    let resolved = GrpcBinding::resolve_reflecting(&binding, &grant).await;
    assert_eq!(peer.seen(), ["t.v1.S", "google/protobuf/any.proto"]);
    (resolved.expect("resolves"), grant)
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

/// Every event of one unary call, to its terminal.
async fn call(binding: &GrpcBinding, grant: &Grant, input: &str) -> Vec<Event> {
    let Interaction::Unary(call) = binding.authorize(grant).expect("authorized") else {
        panic!("U is unary");
    };
    let mut outputs = match call.start(Some(&json(input))) {
        Ok(outputs) => outputs,
        Err(refusal) => return vec![Event::Failed(Failure::Refused(refusal))],
    };
    let mut events = Vec::new();
    loop {
        let event = timeout(WAIT, outputs.next()).await.expect("in time");
        let output = matches!(event, Event::Output(_));
        events.push(event);
        if !output {
            return events;
        }
    }
}

#[track_caller]
fn assert_completed(events: &[Event], want: &str) {
    assert!(
        matches!(events, [Event::Output(value), Event::Completed]
            if value.semantic_eq(&json(want)) == Some(true)),
        "{want}: {events:?}"
    );
}

#[track_caller]
fn failure(events: &[Event]) -> &Failure {
    let [Event::Failed(failure)] = events else {
        panic!("not one failure: {events:?}");
    };
    failure
}

const WITH_P: &str = r#"{"a":{"@type":"type.googleapis.com/p.v1.P","p":"x","q":{"q":"y"}}}"#;
/// `M { [100]: "a" }`
const NOTE: &[u8] = &[0xa2, 0x06, 0x01, b'a'];

/// `M { a: Any(p.v1.P { p: "x" }) }`
fn any_response() -> &'static [u8] {
    let url = b"type.googleapis.com/p.v1.P";
    let mut any = vec![0x0a, u8::try_from(url.len()).expect("short")];
    any.extend_from_slice(url);
    any.extend_from_slice(&[0x12, 3, 0x0a, 1, b'x']);
    let mut message = vec![0x12, u8::try_from(any.len()).expect("short")];
    message.extend_from_slice(&any);
    message.leak()
}

// ---------------------------------------------------------------------------
// Tests

/// G-083, going. The second call finds the type, and so does the echoed response.
#[tokio::test]
async fn a_type_an_input_names_is_asked_for_once() {
    let peer = Peer::start(table(), None).await;
    let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
    assert_completed(&call(&binding, &grant, WITH_P).await, WITH_P);
    let seen = peer.seen();
    assert_eq!(seen[..3], ["p.v1.P", "q.proto", "call"], "{seen:?}");
    assert_completed(&call(&binding, &grant, WITH_P).await, WITH_P);
    let seen = peer.seen();
    assert_eq!((seen.len(), seen[0].as_str()), (2, "call"), "{seen:?}");
}

/// G-083, coming.
#[tokio::test]
async fn a_type_only_a_response_names_is_asked_for() {
    let peer = Peer::start(table(), Some(any_response())).await;
    let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
    let events = call(&binding, &grant, r#"{"s":"a"}"#).await;
    let want = r#"{"a":{"@type":"type.googleapis.com/p.v1.P","p":"x"}}"#;
    assert_completed(&events, want);
    assert_eq!(peer.seen(), ["call", "0a0161", "p.v1.P", "q.proto"]);
}

/// A type found this way can name another in turn.
#[tokio::test]
async fn what_an_answer_needs_is_asked_for_in_turn() {
    let mut table = table();
    let deep = FileDescriptorProto {
        message_type: vec![message("D", vec![field("d", 1, "string")])],
        ..file("d.proto", "d.v1", "proto3", &[])
    };
    table.insert("d.v1.D", Reply::File(Box::new(deep)));
    let peer = Peer::start(table, None).await;
    let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
    let input = r#"{"a":{"@type":"a/p.v1.P","q":{"a":{"@type":"a/d.v1.D","d":"z"}}}}"#;
    assert_completed(&call(&binding, &grant, input).await, input);
    let seen = peer.seen();
    assert_eq!(
        seen[..4],
        ["p.v1.P", "q.proto", "d.v1.D", "call"],
        "{seen:?}"
    );
}

/// GRPC-P-69 with a schema that came by reflection: an extension the member map names is
/// asked for before the map is judged, and one the server does not have fits no field.
#[tokio::test]
async fn an_extension_a_member_map_names_is_asked_for_before_the_map_is_judged() {
    let mapped = |addr, input: &str| {
        with_data(
            addr,
            &format!(r#"{{"selector":"t.v1.S/U","input":{input}}}"#),
        )
    };
    let peer = Peer::start(table(), Some(NOTE)).await;
    let grant = grant(peer.addr, DEADLINE);
    let document = mapped(peer.addr, r#"{"s":"a","[x.v1.note]":"b"}"#);
    let binding = document.binding("b").expect("binding");
    let resolved = GrpcBinding::resolve_reflecting(&binding, &grant).await;
    let asked = ["t.v1.S", "google/protobuf/any.proto", "x.v1.note"];
    assert_eq!(peer.seen(), asked);
    let binding = resolved.expect("resolves");
    let events = call(&binding, &grant, r#"{"a":"s","b":"n"}"#).await;
    assert_completed(&events, r#"{"[x.v1.note]":"a"}"#);
    assert_eq!(peer.seen()[..2], ["call", "0a0173a206016e"]);

    let document = mapped(peer.addr, r#"{"[x.v1.none]":"b"}"#);
    let binding = document.binding("b").expect("binding");
    let error = GrpcBinding::resolve_reflecting(&binding, &grant)
        .await
        .err();
    assert!(matches!(error, Some(ResolveError::Slot(_))), "{error:?}");
    let asked = ["t.v1.S", "google/protobuf/any.proto", "x.v1.none"];
    assert_eq!(peer.seen(), asked);
}

/// G-084. That the server has none settles it, so it is not asked again.
#[tokio::test]
async fn a_type_the_server_does_not_have_cannot_be_sent() {
    let peer = Peer::start(table(), None).await;
    let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
    let input = r#"{"a":{"@type":"type.googleapis.com/n.v1.None"}}"#;
    for want in [vec!["n.v1.None"], vec![]] {
        let events = call(&binding, &grant, input).await;
        assert!(
            matches!(failure(&events), Failure::Refused(Refusal::Input(_))),
            "{events:?}"
        );
        assert_eq!(peer.seen(), want, "and no call");
    }
}

/// G-085.
#[tokio::test]
async fn an_extension_is_asked_for_by_name_and_by_number() {
    let want = r#"{"[x.v1.note]":"a"}"#;
    let peer = Peer::start(table(), None).await;
    let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
    assert_completed(&call(&binding, &grant, want).await, want);
    assert_eq!(peer.seen(), ["x.v1.note", "call", "a2060161"]);

    let peer = Peer::start(table(), Some(NOTE)).await;
    let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
    assert_completed(&call(&binding, &grant, "{}").await, want);
    assert_eq!(peer.seen(), ["call", "", "t.v1.M#100"]);
}

/// Number 101 is in the declared range and nobody declares it; 7 is not in the range, so
/// nobody is asked. Both are fields the schema does not have, which are left out
/// (GRPC-P-43).
#[tokio::test]
async fn a_number_nobody_declares_is_left_out() {
    let answer: &[u8] = &[0x0a, 1, b'a', 0xaa, 0x06, 1, b'b', 0x3a, 1, b'c'];
    let peer = Peer::start(table(), Some(answer)).await;
    let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
    let events = call(&binding, &grant, "{}").await;
    assert_completed(&events, r#"{"s":"a"}"#);
    assert_eq!(peer.seen(), ["call", "", "t.v1.M#101"]);
}

/// An answer that is not "none" settles nothing, nor does a stream that ends without one,
/// whatever its status (G-430). The message can then be neither sent nor read. It is no
/// status of the bound RPC, and the next call asks again.
#[tokio::test]
async fn a_lookup_that_fails_is_told_apart_from_the_call() {
    let version = ReflectionVersion::V1;
    let (denied, none) = (Code::PermissionDenied, Code::NotFound);
    for (reply, why) in [
        (
            Reply::Error(denied),
            ReflectionFailure::ErrorResponse {
                version,
                code: denied,
            },
        ),
        (
            Reply::End(none),
            ReflectionFailure::Status {
                version,
                code: none,
            },
        ),
    ] {
        let mut table = table();
        table.insert("p.v1.P", reply);
        let failed = Box::new(ResolveError::Reflection(why));
        let peer = Peer::start(table.clone(), None).await;
        let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
        for _ in 0..2 {
            let events = call(&binding, &grant, WITH_P).await;
            let want = Failure::Refused(Refusal::InputLookup(failed.clone()));
            assert_eq!(*failure(&events), want);
            assert_eq!(peer.seen(), ["p.v1.P"], "and no call");
        }

        let peer = Peer::start(table, Some(any_response())).await;
        let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
        let events = call(&binding, &grant, "{}").await;
        let want = Failure::Local(LocalFailure::ResponseLookup(failed));
        assert_eq!(*failure(&events), want);
    }
}

/// A message without room for extensions has none.
#[tokio::test]
async fn an_extension_is_not_asked_for_where_none_can_be() {
    let peer = Peer::start(table(), None).await;
    let (binding, grant) = reflected(&peer, "U", DEADLINE).await;
    let input = r#"{"a":{"@type":"a/p.v1.P","[x.v1.note]":"a"}}"#;
    let events = call(&binding, &grant, input).await;
    assert!(
        matches!(failure(&events), Failure::Refused(Refusal::Input(_))),
        "{events:?}"
    );
    assert_eq!(peer.seen(), ["p.v1.P", "q.proto"]);
}

#[tokio::test]
async fn a_stream_asks_for_each_value_and_keeps_its_rules() {
    let mut table = table();
    table.insert("p.v1.P", Reply::Error(Code::PermissionDenied));
    let mut peer = Peer::start(table, None).await;
    let (binding, grant) = reflected(&peer, "B", DEADLINE).await;
    let streams = || match binding.authorize(&grant).expect("authorized") {
        Interaction::Bidirectional(call) => call.start(),
        other => panic!("B is bidirectional: {other:?}"),
    };

    // A first value: refused, and nothing was opened.
    let (mut inputs, mut outputs) = streams();
    let refused = inputs.send(&json(WITH_P)).await;
    assert!(
        matches!(refused, Err(SendError::RefusedLookup(_))),
        "{refused:?}"
    );
    let event = timeout(WAIT, outputs.next()).await.expect("in time");
    assert!(
        matches!(
            &event,
            Event::Failed(Failure::Refused(Refusal::InputLookup(_)))
        ),
        "{event:?}"
    );
    assert_eq!(peer.seen(), ["p.v1.P"]);

    // A later value: the call is cancelled, and the output given stands.
    let (mut inputs, mut outputs) = streams();
    let first = r#"{"[x.v1.note]":"a"}"#;
    inputs.send(&json(first)).await.expect("sent");
    let event = timeout(WAIT, outputs.next()).await.expect("in time");
    assert!(
        matches!(&event, Event::Output(value) if value.semantic_eq(&json(first)) == Some(true)),
        "{event:?}"
    );
    let rejected = inputs.send(&json(WITH_P)).await;
    assert!(
        matches!(rejected, Err(SendError::RejectedLookup(_))),
        "{rejected:?}"
    );
    let event = timeout(WAIT, outputs.next()).await.expect("in time");
    assert!(
        matches!(
            &event,
            Event::Failed(Failure::Local(LocalFailure::InputLookup(_)))
        ),
        "{event:?}"
    );
    assert_eq!(peer.seen(), ["x.v1.note", "call", "a2060161", "p.v1.P"]);
    peer.closed().await;
}

/// The lookup draws on the call's deadline, and ends with a call that is given up.
#[tokio::test]
async fn a_server_that_does_not_answer_holds_neither_the_call_nor_a_connection() {
    let mut table = table();
    table.insert("p.v1.P", Reply::Silence);
    let mut peer = Peer::start(table.clone(), None).await;
    let (binding, short) = reflected(&peer, "U", SHORT).await;
    let events = call(&binding, &short, WITH_P).await;
    let late = Failure::Local(LocalFailure::DeadlineElapsed);
    let refused = Failure::Refused(Refusal::DeadlineElapsed);
    assert_eq!(*failure(&events), refused, "going (G-392)");
    assert_eq!(peer.seen(), ["p.v1.P"], "and no call");
    peer.closed().await;

    // Given up while the server is asked, before and after the RPC is open.
    let (binding, grant) = reflected(&peer, "B", DEADLINE).await;
    for opened in [false, true] {
        let Interaction::Bidirectional(call) = binding.authorize(&grant).expect("authorized")
        else {
            panic!("B is bidirectional");
        };
        let (mut inputs, mut outputs) = call.start();
        if opened {
            inputs.send(&json(r#"{"s":"a"}"#)).await.expect("sent");
        }
        let value = json(WITH_P);
        let (sent, ()) = tokio::join!(timeout(WAIT, inputs.send(&value)), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            outputs.cancel();
        });
        assert_eq!(sent.expect("in time"), Err(SendError::Ended), "{opened}");
        peer.closed().await;
    }

    let mut peer = Peer::start(table, Some(any_response())).await;
    let (binding, short) = reflected(&peer, "U", SHORT).await;
    let events = call(&binding, &short, "{}").await;
    assert_eq!(*failure(&events), late, "coming");
    peer.closed().await;
}

/// With `content` the schema is what the document carries (GRPC-P-22).
#[tokio::test]
async fn supplied_content_is_never_added_to() {
    let peer = Peer::start(table(), None).await;
    let any = r#"{"name":"google/protobuf/any.proto","package":"google.protobuf","syntax":"proto3",
      "messageType":[{"name":"Any","field":[
        {"name":"type_url","jsonName":"typeUrl","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING"},
        {"name":"value","jsonName":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES"}]}]}"#;
    let service = r#"{"name":"t.proto","package":"t.v1","syntax":"proto3",
      "dependency":["google/protobuf/any.proto"],
      "messageType":[{"name":"M","field":[
        {"name":"a","jsonName":"a","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE",
         "typeName":".google.protobuf.Any"}]}],
      "service":[{"name":"S","method":[
        {"name":"U","inputType":".t.v1.M","outputType":".t.v1.M"}]}]}"#;
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"op":{{}}}},
        "sources":{{"rpc":{{"kind":"local.grpc.ac13","data":{{"location":"grpc://{}",
          "content":{{"file":[{any},{service}]}}}}}}}},
        "bindings":{{"b":{{"operation":"op","source":"rpc","data":{{"selector":"t.v1.S/U"}}}}}}}}"#,
        peer.addr
    );
    let document = validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI");
    let binding = document.binding("b").expect("binding");
    let grant = grant(peer.addr, DEADLINE);
    let resolved = GrpcBinding::resolve_reflecting(&binding, &grant).await;
    let events = call(&resolved.expect("resolves"), &grant, WITH_P).await;
    assert!(
        matches!(failure(&events), Failure::Refused(Refusal::Input(_))),
        "{events:?}"
    );
    assert_eq!(peer.seen(), Vec::<String>::new());
}
