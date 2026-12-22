//! Descriptor drift on the wire. Five controls, labelled 2 to 6 here and in the
//! `[record]` rows: a renumbered response field (2), what pinned request bytes mean to a
//! drifted peer (3), unknown names before dispatch (4), undeclared enum numbers (5) and
//! an unresolved `Any` (6). Each is called through a pinned binding and through the same
//! binding refreshed to a candidate descriptor, beside `Catalog::compare`'s verdict.
//!
//! The file reads `tests/cross/base.obi.json` and `tests/fixtures/drift.json` only;
//! every other descriptor is derived from them by SDK edits, as `cross.rs` builds its
//! inputs. Loopback 127.0.0.1 only.
//!
//! The synthetic server holds no descriptor. It records each request message as
//! bytes and answers `Lookup` with scripted bytes and status `OK`, so every outcome
//! below is the client's reading of a successful RPC. The request side is read in the
//! test, under the candidate descriptor a drifted peer would hold.
//!
//! Rows marked `[record]` go to stderr (`-- --nocapture`). Control 5 leaves the reading
//! open: the test admits each reading `enum_reading` names and records which one
//! occurred.
use std::{
    convert::Infallible,
    future::Future,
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
    Catalog, Change, Event, Failure, FieldChange, GrpcBinding, Interaction, LocalFailure,
    LoopbackGrant, Names, Refusal, Side, Verdict,
};
use openbindings::{Document, Edit, JsonRef, JsonValue};
use prost::{
    Message as _,
    bytes::{Buf as _, BufMut as _, Bytes},
};
use prost_reflect::{DynamicMessage, MessageDescriptor, Value};
use tokio::net::TcpListener;
use tokio_stream::{StreamExt as _, wrappers::TcpListenerStream};
use tonic::{
    Request, Response, Status, Streaming,
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder},
    codegen::{Service, http},
    server::{Grpc, NamedService, StreamingService},
    transport::Server,
};

const BASE: &str = include_str!("cross/base.obi.json");
const DRIFT: &str = include_str!("fixtures/drift.json");
const CONTENT: &str = "/sources/rpc/data/content";
const FILES: &str = "/sources/rpc/data/content/file";
/// `stock.proto`, the base fixture's one file.
const STOCK: &str = "/sources/rpc/data/content/file/0";
const LOOKUP: &str = "lookupStock.rpc";
const LOOKUP_PATH: &str = "/local.b1.Stock/Lookup";
const SKU: &str = r#"{"sku":"tea"}"#;
const CODE: &str = r#"{"code":"tea"}"#;
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Synthetic server: no descriptor, bytes in and bytes out

/// One RPC as the server read it.
#[derive(Clone, Debug)]
struct Call {
    path: String,
    requests: Vec<Bytes>,
}

/// TCP connections accepted, RPCs read, and the bytes `Lookup` is answered with.
#[derive(Clone, Default)]
struct Probe {
    accepted: Arc<AtomicUsize>,
    calls: Arc<Mutex<Vec<Call>>>,
    reply: Arc<Mutex<Bytes>>,
}

impl Probe {
    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    fn answer(&self, reply: Bytes) {
        *self.reply.lock().unwrap() = reply;
    }
}

type Pending<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

/// `local.b1.Stock` routed by name, as generated servers are, with every method read
/// through [`RawCodec`].
#[derive(Clone)]
struct Raw(Probe);

impl NamedService for Raw {
    const NAME: &'static str = "local.b1.Stock";
}

impl<B> Service<http::Request<B>> for Raw
where
    B: http_body::Body + Send + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>> + Send + 'static,
{
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = Pending<Self::Response, Infallible>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        let handler = Scripted {
            path: request.uri().path().to_owned(),
            probe: self.0.clone(),
        };
        Box::pin(async move { Ok(Grpc::new(RawCodec).streaming(handler, request).await) })
    }
}

/// Reads every request message, records the call, then answers `Lookup` with one
/// scripted message and `OK`. Any other method is `UNIMPLEMENTED`.
struct Scripted {
    path: String,
    probe: Probe,
}

impl StreamingService<Bytes> for Scripted {
    type Response = Bytes;
    type ResponseStream = tokio_stream::Once<Result<Bytes, Status>>;
    type Future = Pending<Response<Self::ResponseStream>, Status>;

    fn call(&mut self, request: Request<Streaming<Bytes>>) -> Self::Future {
        let path = self.path.clone();
        let probe = self.probe.clone();
        Box::pin(async move {
            let mut messages = request.into_inner();
            let mut requests = Vec::new();
            while let Some(message) = messages.message().await? {
                requests.push(message);
            }
            let reply = probe.reply.lock().unwrap().clone();
            let scripted = path == LOOKUP_PATH;
            probe.calls.lock().unwrap().push(Call { path, requests });
            if !scripted {
                return Err(Status::unimplemented("not scripted"));
            }
            Ok(Response::new(tokio_stream::once(Ok(reply))))
        })
    }
}

/// Message bodies pass as they are, in both directions.
struct RawCodec;

impl Codec for RawCodec {
    type Encode = Bytes;
    type Decode = Bytes;
    type Encoder = RawCodec;
    type Decoder = RawCodec;

    fn encoder(&mut self) -> RawCodec {
        RawCodec
    }
    fn decoder(&mut self) -> RawCodec {
        RawCodec
    }
}

impl Encoder for RawCodec {
    type Item = Bytes;
    type Error = Status;

    fn encode(&mut self, item: Bytes, dst: &mut EncodeBuf<'_>) -> Result<(), Status> {
        dst.put_slice(&item);
        Ok(())
    }
}

impl Decoder for RawCodec {
    type Item = Bytes;
    type Error = Status;

    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> {
        Ok(Some(src.copy_to_bytes(src.remaining())))
    }
}

async fn serve(reply: Bytes) -> (SocketAddr, Probe) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener");
    let addr = listener.local_addr().expect("listener address");
    let probe = Probe::default();
    probe.answer(reply);
    let accepted = probe.accepted.clone();
    let incoming = TcpListenerStream::new(listener).map(move |connection| {
        accepted.fetch_add(1, Ordering::SeqCst);
        connection
    });
    tokio::spawn(
        Server::builder()
            .add_service(Raw(probe.clone()))
            .serve_with_incoming(incoming),
    );
    (addr, probe)
}

// ---------------------------------------------------------------------------
// Wire format, read without any descriptor

/// The top-level field numbers of one message, in order. Groups do not occur here.
fn numbers(wire: &[u8]) -> Vec<u32> {
    let mut at = 0;
    let mut found = Vec::new();
    while at < wire.len() {
        let key = varint(wire, &mut at);
        let number = u32::try_from(key >> 3).expect("a field number");
        let skip = match key & 7 {
            0 => {
                varint(wire, &mut at);
                0
            }
            1 => 8,
            2 => usize::try_from(varint(wire, &mut at)).expect("a length"),
            5 => 4,
            other => panic!("wire type {other} does not occur here"),
        };
        at += skip;
        assert!(at <= wire.len(), "field {number} is truncated");
        found.push(number);
    }
    found
}

fn varint(wire: &[u8], at: &mut usize) -> u64 {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let byte = *wire.get(*at).expect("a complete varint");
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
    }
    panic!("a varint longer than ten bytes");
}

/// One length-delimited field with a one-byte key and length.
fn delimited(number: u8, payload: &[u8]) -> Vec<u8> {
    assert!(number < 16, "one-byte keys only");
    let length = u8::try_from(payload.len())
        .ok()
        .filter(|length| *length < 0x80)
        .expect("one-byte lengths only");
    [&[(number << 3) | 2, length][..], payload].concat()
}

/// `count = 7` and `detail = Any { type_url, value }`, as a peer would send them.
fn level_with_any(type_name: &str, payload: &[u8]) -> Bytes {
    let url = format!("type.googleapis.com/{type_name}");
    let any = [delimited(1, url.as_bytes()), delimited(2, payload)].concat();
    let mut level = vec![0x08, 0x07];
    level.extend(delimited(2, &any));
    Bytes::from(level)
}

/// What a peer holding `descriptor` makes of one request message: the numbers it
/// declares, the numbers it does not, and the message decoded under it.
struct Read {
    declared: Vec<u32>,
    unknown: Vec<u32>,
    message: DynamicMessage,
}

fn read_as(descriptor: &MessageDescriptor, wire: &[u8]) -> Read {
    let (declared, unknown): (Vec<u32>, Vec<u32>) = numbers(wire)
        .into_iter()
        .partition(|number| descriptor.get_field(*number).is_some());
    let message = DynamicMessage::decode(descriptor.clone(), wire).expect("decodes");
    Read {
        declared,
        unknown,
        message,
    }
}

// ---------------------------------------------------------------------------
// Documents: the base fixture, a drift set as its content, or an SDK edit of it

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap_or_else(|error| panic!("test JSON {text:?}: {error}"))
}

fn string(text: &str) -> JsonValue {
    JsonValue::string(text).unwrap_or_else(|error| panic!("test string: {error}"))
}

fn base(port: u16) -> Document {
    Document::parse(BASE.replace(":PORT", &format!(":{port}")))
        .unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

/// Apply edits one at a time through the SDK, so each addresses the previous result.
fn edited(document: &Document, edits: &[Edit]) -> Document {
    edits.iter().fold(document.clone(), |document, edit| {
        document
            .edit(std::slice::from_ref(edit))
            .unwrap_or_else(|error| panic!("edit refused: {}", error.code()))
    })
}

/// Guard an edit target, so a changed fixture fails here and not as a verdict.
fn expect_at(document: &Document, pointer: &str, expected: &str) {
    let found = document
        .value()
        .at(pointer)
        .and_then(JsonRef::as_str)
        .map(|text| text.into_owned());
    assert_eq!(
        found.as_deref(),
        Some(expected),
        "fixture edit target {pointer}"
    );
}

/// The base document carrying the drift set `name` as its content.
fn drifted(port: u16, name: &str) -> Document {
    let fixture = json(DRIFT);
    let set = fixture
        .get("sets")
        .and_then(|sets| sets.get(name))
        .unwrap_or_else(|| panic!("no set {name}"))
        .to_owned();
    edited(&base(port), &[Edit::set_at(CONTENT, set)])
}

fn lookup_binding(document: &Document) -> GrpcBinding {
    let proof = document
        .validate()
        .unwrap_or_else(|refusal| panic!("{refusal}"))
        .conformant()
        .expect("a conformant OBI");
    let binding = proof
        .binding(LOOKUP)
        .unwrap_or_else(|| panic!("no binding {LOOKUP}"));
    GrpcBinding::resolve(&binding).unwrap_or_else(|error| panic!("{LOOKUP}: {error}"))
}

/// The drift report for `pinned` against the candidate document's content.
fn compare(candidate: &Document, pinned: &GrpcBinding) -> Verdict {
    let value = candidate.value();
    let content = value.at(CONTENT).expect("candidate content");
    Catalog::from_content(content)
        .unwrap_or_else(|error| panic!("candidate content: {error}"))
        .compare(pinned)
        .verdict
}

fn changes(verdict: Verdict) -> Vec<Change> {
    match verdict {
        Verdict::Changed(changes) => changes,
        other => panic!("expected changes, got {other:?}"),
    }
}

fn names(name: &str) -> Names {
    Names {
        name: name.into(),
        json_name: name.into(),
    }
}

// ---------------------------------------------------------------------------
// Invocations

type Outcome = Result<Vec<Event>, Refusal>;

/// One unary `Lookup`: a refusal, or every event up to the terminal.
async fn lookup(binding: &GrpcBinding, addr: SocketAddr, input: &str) -> Outcome {
    let grant = LoopbackGrant::new(addr, DEADLINE).expect("loopback grant");
    let Interaction::Unary(call) = binding.authorize(&grant).expect("authorized") else {
        panic!("{LOOKUP} is unary");
    };
    let mut outputs = call.start(Some(&json(input)))?;
    let mut events = Vec::new();
    loop {
        let event = tokio::time::timeout(WAIT, outputs.next())
            .await
            .expect("an event within the wait");
        let terminal = !matches!(event, Event::Output(_));
        events.push(event);
        if terminal {
            return Ok(events);
        }
    }
}

/// The value of a call that delivered exactly one output, then `Completed`.
fn rendered(outcome: &Outcome) -> Option<&JsonValue> {
    match outcome.as_deref() {
        Ok([Event::Output(value), Event::Completed]) => Some(value),
        _ => None,
    }
}

fn completes_with(outcome: &Outcome, expected: &str) -> bool {
    rendered(outcome).is_some_and(|value| value.semantic_eq(&json(expected)) == Some(true))
}

fn describe(outcome: &Outcome) -> String {
    match outcome {
        Err(refusal) => format!("Refused({refusal:?})"),
        Ok(events) => events
            .iter()
            .map(|event| match event {
                Event::Output(value) => value.text().into_owned(),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(" then "),
    }
}

// ---------------------------------------------------------------------------
// Control 2: a renumbered response field, served by a peer holding `fields`

#[tokio::test]
async fn a_renumbered_response_field_completes_empty_under_the_pin_and_renders_once_refreshed() {
    let (addr, probe) = serve(Bytes::new()).await;
    let pinned = lookup_binding(&base(addr.port()));
    let candidate = drifted(addr.port(), "fields");
    let refreshed = lookup_binding(&candidate);
    // The drifted peer encodes its answer under its own descriptor.
    let mut level = DynamicMessage::new(refreshed.method().output());
    level.set_field_by_name("count", Value::I32(7));
    level.set_field_by_name("held", Value::I32(5));
    let reply = Bytes::from(level.encode_to_vec());
    assert_eq!(numbers(&reply), [2, 3], "the candidate's numbers");
    probe.answer(reply);

    let under_pin = lookup(&pinned, addr, SKU).await;
    let under_refresh = lookup(&refreshed, addr, CODE).await;
    // An answer with no fields at all, under the pin, for comparison.
    probe.answer(Bytes::new());
    let empty_answer = lookup(&pinned, addr, SKU).await;
    let changes = changes(compare(&candidate, &pinned));
    eprintln!("[record] control 2 | pinned    | {}", describe(&under_pin));
    eprintln!(
        "[record] control 2 | refreshed | {}",
        describe(&under_refresh)
    );
    eprintln!(
        "[record] control 2 | pinned, empty answer | {}",
        describe(&empty_answer)
    );
    eprintln!("[record] control 2 | Catalog::compare | {changes:?}");

    // The server's OK stands, and the value it sent is not in the pinned output.
    assert!(completes_with(&under_pin, "{}"), "{}", describe(&under_pin));
    assert!(
        completes_with(&under_refresh, r#"{"count":7,"held":5}"#),
        "{}",
        describe(&under_refresh)
    );
    // The caller cannot tell it from a peer that sent nothing.
    assert_eq!(describe(&under_pin), describe(&empty_answer));
    // Only the report shows it: wire-visible, not name-visible.
    let renumbered = Change::Field {
        side: Side::Response,
        message: "local.b1.StockLevel".into(),
        change: FieldChange::Renumbered {
            name: "count".into(),
            pinned: 1,
            candidate: 2,
        },
    };
    assert!(changes.contains(&renumbered), "{changes:?}");
    assert!(renumbered.wire_visible() && !renumbered.name_visible());
    assert_eq!(probe.calls().len(), 3, "every call reached the server");
}

// ---------------------------------------------------------------------------
// Control 3: what the pinned client's request bytes mean to the drifted peer

#[tokio::test]
async fn the_drifted_peer_reads_the_pinned_request_bytes() {
    let (addr, probe) = serve(Bytes::from_static(&[0x08, 0x07])).await;
    let document = base(addr.port());
    let pinned = lookup_binding(&document);

    // `fields`: the request field is renamed `sku` to `code` at number 1.
    let renamed = lookup_binding(&drifted(addr.port(), "fields"));
    // Derived by one SDK edit: `sku` renumbered from 1 to 2.
    let field = format!("{STOCK}/messageType/0/field/0");
    expect_at(&document, &format!("{field}/name"), "sku");
    let number = format!("{field}/number");
    let candidate = edited(&document, &[Edit::set_at(number.as_str(), json("2"))]);
    let renumbered = lookup_binding(&candidate);

    // The reply carries `count` at 1, as the pin declares it.
    let outcomes = [
        lookup(&pinned, addr, SKU).await,
        lookup(&renamed, addr, CODE).await,
        lookup(&renumbered, addr, SKU).await,
    ];
    for outcome in &outcomes {
        eprintln!("[record] control 3 | reply count@1 | {}", describe(outcome));
    }
    // The renumbering edit touches the request only, so the pin and it render `count`.
    for outcome in [&outcomes[0], &outcomes[2]] {
        assert!(
            completes_with(outcome, r#"{"count":7}"#),
            "{}",
            describe(outcome)
        );
    }
    // `fields` also renumbers `StockLevel.count` 1 to 2: its client drops number 1 and
    // completes empty, as control 2 does in the other direction.
    assert!(
        completes_with(&outcomes[1], "{}"),
        "{}",
        describe(&outcomes[1])
    );
    let calls = probe.calls();
    assert_eq!(calls.len(), 3);
    for call in &calls {
        assert_eq!((call.path.as_str(), call.requests.len()), (LOOKUP_PATH, 1));
    }
    let (from_pin, from_renamed, from_renumbered) = (
        &calls[0].requests[0],
        &calls[1].requests[0],
        &calls[2].requests[0],
    );
    // A rename leaves the bytes as they were.
    assert_eq!(from_pin, from_renamed);

    // The peer holding `fields` reads the pinned `sku` as its `code`: nothing unknown.
    let read = read_as(&renamed.method().input(), from_pin);
    let code = read.message.get_field_by_name("code");
    eprintln!(
        "[record] control 3 | fields peer reads pinned bytes | declared {:?}, unknown {:?}, code {code:?}",
        read.declared, read.unknown
    );
    assert_eq!(read.declared, [1]);
    assert!(read.unknown.is_empty());
    assert_eq!(code.as_deref(), Some(&Value::String("tea".into())));

    // The peer holding the renumbered descriptor gets an unknown field and no `sku`,
    // and still answered OK; nothing on the client side shows it.
    let read = read_as(&renumbered.method().input(), from_pin);
    let has_sku = read.message.has_field_by_name("sku");
    eprintln!(
        "[record] control 3 | renumbered peer reads pinned bytes | declared {:?}, unknown {:?}, sku present {has_sku}",
        read.declared, read.unknown
    );
    assert!(read.declared.is_empty());
    assert_eq!(read.unknown, [1]);
    assert!(!has_sku);
    // Refreshed, the same input travels at the candidate's number.
    assert_eq!(numbers(from_renumbered), [2]);

    let verdict = compare(&candidate, &pinned);
    eprintln!("[record] control 3 | Catalog::compare (renumbered) | {verdict:?}");
    let change = Change::Field {
        side: Side::Request,
        message: "local.b1.Item".into(),
        change: FieldChange::Renumbered {
            name: "sku".into(),
            pinned: 1,
            candidate: 2,
        },
    };
    assert!(change.wire_visible() && !change.name_visible());
    assert_eq!(verdict, Verdict::Changed(vec![change]));
    let renamed_change = Change::Field {
        side: Side::Request,
        message: "local.b1.Item".into(),
        change: FieldChange::Renamed {
            number: 1,
            pinned: names("sku"),
            candidate: names("code"),
        },
    };
    let fields = changes(compare(&drifted(addr.port(), "fields"), &pinned));
    assert!(fields.contains(&renamed_change), "{fields:?}");
    assert!(!renamed_change.wire_visible() && renamed_change.name_visible());
    // The response drift behind the empty `fields` outcome above.
    let response_change = Change::Field {
        side: Side::Response,
        message: "local.b1.StockLevel".into(),
        change: FieldChange::Renumbered {
            name: "count".into(),
            pinned: 1,
            candidate: 2,
        },
    };
    assert!(fields.contains(&response_change), "{fields:?}");
}

// ---------------------------------------------------------------------------
// Control 4: the other side's input name, refused before any connection

#[tokio::test]
async fn drifted_input_names_are_refused_before_any_connection() {
    let (addr, probe) = serve(Bytes::from_static(&[0x08, 0x07])).await;
    let pinned = lookup_binding(&base(addr.port()));
    let refreshed = lookup_binding(&drifted(addr.port(), "fields"));

    let refusals = [
        lookup(&pinned, addr, CODE).await,
        lookup(&refreshed, addr, SKU).await,
    ];
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (accepted, calls) = (probe.accepted(), probe.calls());
    for outcome in &refusals {
        eprintln!("[record] control 4 | {}", describe(outcome));
        assert!(
            matches!(outcome, Err(Refusal::Input(_))),
            "{}",
            describe(outcome)
        );
    }
    assert_eq!(
        (accepted, calls.len()),
        (0, 0),
        "TCP connections and RPCs at the peer after refusals"
    );

    // The same server, each side with its own name.
    let controls = [
        lookup(&pinned, addr, SKU).await,
        lookup(&refreshed, addr, CODE).await,
    ];
    for outcome in &controls {
        assert!(rendered(outcome).is_some(), "{}", describe(outcome));
    }
    assert!(probe.accepted() >= 1);
    assert_eq!(probe.calls().len(), 2);
}

// ---------------------------------------------------------------------------
// Control 5: an enum number the pinned descriptor does not declare

const LEVEL_WITH_STATE: &str = r#"[
  {"name":"count","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"count"},
  {"name":"state","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.b1.State","jsonName":"state"}]"#;
const READY: &str = r#"{"name":"STATE_UNSPECIFIED","number":0},{"name":"READY","number":1}"#;
const HELD: &str = r#",{"name":"HELD","number":5}"#;

/// The base document with `StockLevel.state` (number 2) of enum `local.b1.State`,
/// whose values are `values`, in a file of `syntax`: open under proto3, closed under
/// proto2.
fn with_state(port: u16, syntax: &str, values: &str) -> Document {
    let document = base(port);
    expect_at(
        &document,
        &format!("{STOCK}/messageType/1/name"),
        "StockLevel",
    );
    let (syntax_at, enums_at, fields_at) = (
        format!("{STOCK}/syntax"),
        format!("{STOCK}/enumType"),
        format!("{STOCK}/messageType/1/field"),
    );
    let enums = format!(r#"[{{"name":"State","value":[{values}]}}]"#);
    edited(
        &document,
        &[
            Edit::set_at(syntax_at.as_str(), string(syntax)),
            Edit::set_at(enums_at.as_str(), json(&enums)),
            Edit::set_at(fields_at.as_str(), json(LEVEL_WITH_STATE)),
        ],
    )
}

/// The reading of `state = 5` that occurred, among the three admitted.
fn enum_reading(outcome: &Outcome) -> Option<&'static str> {
    if completes_with(outcome, r#"{"count":7,"state":5}"#) {
        return Some("Completed, state printed as the number 5");
    }
    if completes_with(outcome, r#"{"count":7}"#) {
        return Some("Completed, state omitted (kept as an unknown field)");
    }
    matches!(
        outcome.as_deref(),
        Ok([Event::Failed(Failure::Local(LocalFailure::ResponseDecode(
            _
        )))])
    )
    .then_some("Failed(Local(ResponseDecode))")
}

#[tokio::test]
async fn an_undeclared_enum_number_in_a_response_is_recorded() {
    let declared = Bytes::from_static(&[0x08, 0x07, 0x10, 0x01]);
    let undeclared = Bytes::from_static(&[0x08, 0x07, 0x10, 0x05]);
    let (addr, probe) = serve(declared.clone()).await;
    for syntax in ["proto3", "proto2"] {
        let pinned = lookup_binding(&with_state(addr.port(), syntax, READY));
        probe.answer(declared.clone());
        let control = lookup(&pinned, addr, SKU).await;
        assert!(
            completes_with(&control, r#"{"count":7,"state":"READY"}"#),
            "{syntax}: {}",
            describe(&control)
        );
        probe.answer(undeclared.clone());
        let outcome = lookup(&pinned, addr, SKU).await;
        let reading = enum_reading(&outcome);
        eprintln!(
            "[record] control 5 | {syntax} pinned, state = 5 | {reading:?} | {}",
            describe(&outcome)
        );
        assert!(reading.is_some(), "{syntax}: {}", describe(&outcome));
    }

    // Refreshed to a candidate that declares 5: the same bytes render by name.
    let pinned = lookup_binding(&with_state(addr.port(), "proto3", READY));
    let candidate = with_state(addr.port(), "proto3", &format!("{READY}{HELD}"));
    let refreshed = lookup_binding(&candidate);
    let outcome = lookup(&refreshed, addr, SKU).await;
    eprintln!(
        "[record] control 5 | proto3 refreshed, state = 5 | {}",
        describe(&outcome)
    );
    assert!(
        completes_with(&outcome, r#"{"count":7,"state":"HELD"}"#),
        "{}",
        describe(&outcome)
    );
    let changes = changes(compare(&candidate, &pinned));
    eprintln!("[record] control 5 | Catalog::compare | {changes:?}");
    let added = Change::Value {
        side: Side::Response,
        enumeration: "local.b1.State".into(),
        change: FieldChange::Added {
            number: 5,
            name: "HELD".into(),
        },
    };
    assert!(changes.contains(&added), "{changes:?}");
    assert_eq!(probe.calls().len(), 5, "every call reached the server");
}

// ---------------------------------------------------------------------------
// Control 6: an `Any` whose `@type` the pin cannot resolve

const ANY_FILE: &str = r#"{"name":"google/protobuf/any.proto","package":"google.protobuf","syntax":"proto3","messageType":[
  {"name":"Any","field":[
    {"name":"type_url","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"typeUrl"},
    {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"value"}]}]}"#;
const RESERVE_FILE: &str = r#"{"name":"reserve.proto","package":"local.b1","syntax":"proto3","messageType":[
  {"name":"Reserve","field":[{"name":"n","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"n"}]}]}"#;
const LEVEL_WITH_DETAIL: &str = r#"[
  {"name":"count","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"count"},
  {"name":"detail","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Any","jsonName":"detail"}]"#;

/// The base document with `extra` files before `stock.proto`, which imports
/// `any.proto` and gains `StockLevel.detail` (number 2, `google.protobuf.Any`).
fn with_any(port: u16, extra: &[&str]) -> Document {
    let document = base(port);
    let stock = document.value().at(STOCK).expect("stock.proto").to_owned();
    let files: Vec<String> = extra
        .iter()
        .map(|file| (*file).to_owned())
        .chain([stock.text().into_owned()])
        .collect();
    let files = json(&format!("[{}]", files.join(",")));
    let document = edited(&document, &[Edit::set_at(FILES, files)]);
    let at = format!("{FILES}/{}", extra.len());
    expect_at(&document, &format!("{at}/messageType/1/name"), "StockLevel");
    let (dependency, fields) = (
        format!("{at}/dependency"),
        format!("{at}/messageType/1/field"),
    );
    edited(
        &document,
        &[
            Edit::set_at(
                dependency.as_str(),
                json(r#"["google/protobuf/any.proto"]"#),
            ),
            Edit::set_at(fields.as_str(), json(LEVEL_WITH_DETAIL)),
        ],
    )
}

#[tokio::test]
async fn an_unresolved_any_in_a_response_fails_locally_unlike_an_unknown_field() {
    let (addr, probe) = serve(level_with_any("local.b1.Note", &delimited(1, b"a"))).await;
    let pinned = lookup_binding(&with_any(addr.port(), &[ANY_FILE]));
    let candidate = with_any(addr.port(), &[ANY_FILE, RESERVE_FILE]);
    let refreshed = lookup_binding(&candidate);

    // A payload the pin declares renders with its `@type`.
    let control = lookup(&pinned, addr, SKU).await;
    assert!(
        completes_with(
            &control,
            r#"{"count":7,"detail":{"@type":"type.googleapis.com/local.b1.Note","text":"a"}}"#
        ),
        "{}",
        describe(&control)
    );

    // `n = 3` under a type only the candidate declares.
    probe.answer(level_with_any("local.b1.Reserve", &[0x08, 0x03]));
    let under_pin = lookup(&pinned, addr, SKU).await;
    let under_refresh = lookup(&refreshed, addr, SKU).await;
    let changes = changes(compare(&candidate, &pinned));
    eprintln!("[record] control 6 | pinned    | {}", describe(&under_pin));
    eprintln!(
        "[record] control 6 | refreshed | {}",
        describe(&under_refresh)
    );
    eprintln!("[record] control 6 | Catalog::compare | {changes:?}");

    // The server answered OK; the pin fails locally. Contrast control 2's `Completed`.
    assert!(
        matches!(
            under_pin.as_deref(),
            Ok([Event::Failed(Failure::Local(LocalFailure::ResponseDecode(
                _
            )))])
        ),
        "{}",
        describe(&under_pin)
    );
    assert!(
        completes_with(
            &under_refresh,
            r#"{"count":7,"detail":{"@type":"type.googleapis.com/local.b1.Reserve","n":3}}"#
        ),
        "{}",
        describe(&under_refresh)
    );
    let payload = Change::AnyPayload {
        side: Side::Response,
        message: "local.b1.Reserve".into(),
        pinned_only: false,
    };
    assert!(changes.contains(&payload), "{changes:?}");
    assert!(!payload.wire_visible() && payload.name_visible());
    assert_eq!(probe.calls().len(), 3, "every call reached the server");
}
