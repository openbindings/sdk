//! Loopback tests against a synthetic proto3 server on 127.0.0.1. The adapter is
//! reached only through a conformant OBI, the selected binding and the descriptor
//! set the source carries; the generated code below is the server's, never a client.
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
    Bidirectional, Class, ClientStreaming, Code, DialAddress, Event, Failure, Grant, GrantError,
    GrpcBinding, Interaction, LocalFailure, Refusal, ResolveError, SendError, ServerStreaming,
    Shape, Unary,
};
use h2::Reason;
use openbindings::{ConformantDocument, JsonValue, validate_document};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::{
    Stream,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{Request, Response, Status, Streaming, transport::Server};

#[path = "input_end/mod.rs"]
mod input_end;
use input_end::{Telling, reset};

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const FIXTURE: &str = include_str!("fixtures/stock.obi.json");
const DEADLINE: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Synthetic server

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

struct StockService {
    calls: Arc<AtomicUsize>,
    trial_header: Arc<Mutex<Option<String>>>,
    exchange_ends: mpsc::UnboundedSender<&'static str>,
}

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let header = request
            .metadata()
            .get("x-trial")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        *self.trial_header.lock().unwrap() = header;
        match request.into_inner().sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            _ => Err(Status::not_found("unknown sku")),
        }
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut notes = request.into_inner();
        let ends = self.exchange_ends.clone();
        let (replies, outgoing) = mpsc::channel(4);
        tokio::spawn(async move {
            let end = loop {
                match notes.message().await {
                    Ok(Some(note)) if note.text == "fail" => {
                        let _ = replies
                            .send(Err(Status::failed_precondition("fail requested")))
                            .await;
                        break "failed";
                    }
                    Ok(Some(note)) => {
                        if replies.send(Ok(note)).await.is_err() {
                            break "response-closed";
                        }
                    }
                    Ok(None) => break "half-closed",
                    Err(status) if reset(&status) == Some(Reason::CANCEL) => break "cancelled",
                    Err(_) => break "reset",
                }
            };
            let _ = ends.send(end);
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(outgoing))))
    }
}

struct Loopback {
    addr: SocketAddr,
    calls: Arc<AtomicUsize>,
    trial_header: Arc<Mutex<Option<String>>>,
    exchange_ends: mpsc::UnboundedReceiver<&'static str>,
}

impl Loopback {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let (ends, exchange_ends) = mpsc::unbounded_channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let trial_header = Arc::new(Mutex::new(None));
        let service = StockService {
            calls: calls.clone(),
            trial_header: trial_header.clone(),
            exchange_ends: ends,
        };
        tokio::spawn(
            Server::builder()
                .add_service(Telling(StockServer::new(service)))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        Self {
            addr,
            calls,
            trial_header,
            exchange_ends,
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn grant(&self) -> Grant {
        Grant::new(self.addr, DEADLINE).expect("loopback grant")
    }
    async fn exchange_end(&mut self) -> &'static str {
        tokio::time::timeout(Duration::from_secs(5), self.exchange_ends.recv())
            .await
            .expect("the server observed the end of the exchange")
            .expect("server running")
    }
}

// ---------------------------------------------------------------------------
// Documents and helpers

/// The fixture with its location pointed at `port`, after exact textual edits.
fn document(port: u16, edits: &[(&str, &str)]) -> ConformantDocument {
    let mut text = FIXTURE.replace("PORT", &port.to_string());
    for (from, to) in edits {
        assert!(
            text.contains(from),
            "fixture edit target {from:?} is missing"
        );
        text = text.replacen(from, to, 1);
    }
    conformant(&text)
}

/// One operation `op` bound as `b` to source `rpc`, with the given source object and
/// binding data members (`""` for none).
fn single(source: &str, binding_data: &str) -> ConformantDocument {
    conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{"op":{{}}}},"sources":{{"rpc":{source}}},"bindings":{{"b":{{"operation":"op","source":"rpc"{binding_data}}}}}}}"#
    ))
}

fn conformant(text: &str) -> ConformantDocument {
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

fn resolve(document: &ConformantDocument, key: &str) -> Result<GrpcBinding, ResolveError> {
    GrpcBinding::resolve(&document.binding(key).expect("binding key"))
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

fn unary(binding: &GrpcBinding, grant: &Grant) -> Unary {
    match binding.authorize(grant).expect("authorized") {
        Interaction::Unary(call) => call,
        other => panic!("expected unary, got {other:?}"),
    }
}
fn server_streaming(binding: &GrpcBinding, grant: &Grant) -> ServerStreaming {
    match binding.authorize(grant).expect("authorized") {
        Interaction::ServerStreaming(call) => call,
        other => panic!("expected server-streaming, got {other:?}"),
    }
}
fn client_streaming(binding: &GrpcBinding, grant: &Grant) -> ClientStreaming {
    match binding.authorize(grant).expect("authorized") {
        Interaction::ClientStreaming(call) => call,
        other => panic!("expected client-streaming, got {other:?}"),
    }
}
fn bidirectional(binding: &GrpcBinding, grant: &Grant) -> Bidirectional {
    match binding.authorize(grant).expect("authorized") {
        Interaction::Bidirectional(call) => call,
        other => panic!("expected bidirectional, got {other:?}"),
    }
}

fn expect_output(event: Event, expected: &str) {
    match event {
        Event::Output(value) => assert_eq!(
            value.semantic_eq(&json(expected)),
            Some(true),
            "output {} is not {expected}",
            value.text()
        ),
        other => panic!("expected output {expected}, got {other:?}"),
    }
}
fn expect_completed(event: Event) {
    assert!(
        matches!(event, Event::Completed),
        "expected completion, got {event:?}"
    );
}
fn expect_status(event: Event, code: Code) {
    assert!(
        matches!(&event, Event::Failed(Failure::Status { code: c, .. }) if *c == code),
        "expected status {code:?}, got {event:?}"
    );
}

// ---------------------------------------------------------------------------
// The four shapes

#[tokio::test]
async fn unary_emits_one_value_and_absent_input_is_the_empty_message() {
    let server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "lookup.rpc").expect("resolves");
    assert_eq!(binding.shape(), Shape::Unary);
    assert_eq!(binding.path(), "/local.b1.Stock/Lookup");

    let mut outputs = unary(&binding, &server.grant())
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    expect_output(outputs.next().await, r#"{"count":7}"#);
    expect_completed(outputs.next().await);

    // Absent input marshals as the empty Item; the server knows no empty sku.
    let mut outputs = unary(&binding, &server.grant())
        .start(None)
        .expect("dispatched");
    expect_status(outputs.next().await, Code::NotFound);
}

#[tokio::test]
async fn server_streaming_delivers_each_message_as_it_arrives() {
    let server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "watch.rpc").expect("resolves");
    assert_eq!(binding.shape(), Shape::ServerStreaming);
    let mut outputs = server_streaming(&binding, &server.grant())
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    expect_output(outputs.next().await, r#"{"count":7}"#);
    expect_output(outputs.next().await, r#"{"count":8}"#);
    expect_completed(outputs.next().await);
}

#[tokio::test]
async fn client_streaming_counts_the_notes_sent() {
    let server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "collect.rpc").expect("resolves");
    assert_eq!(binding.shape(), Shape::ClientStreaming);
    let (mut inputs, mut outputs) = client_streaming(&binding, &server.grant()).start();
    for text in ["a", "b", "c"] {
        inputs
            .send(&json(&format!(r#"{{"text":"{text}"}}"#)))
            .await
            .expect("sent");
    }
    inputs.close().expect("closed");
    expect_output(outputs.next().await, r#"{"count":3}"#);
    expect_completed(outputs.next().await);
}

#[tokio::test]
async fn zero_input_half_close_sends_no_messages() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);

    let collect = resolve(&document, "collect.rpc").expect("resolves");
    let (mut inputs, mut outputs) = client_streaming(&collect, &server.grant()).start();
    inputs.close().expect("closed");
    // count 0 is a default without presence, so the default printer omits it.
    expect_output(outputs.next().await, "{}");
    expect_completed(outputs.next().await);

    let exchange = resolve(&document, "exchange.rpc").expect("resolves");
    let (mut inputs, mut outputs) = bidirectional(&exchange, &server.grant()).start();
    inputs.close().expect("closed");
    expect_completed(outputs.next().await);
    assert_eq!(server.exchange_end().await, "half-closed");
}

#[tokio::test]
async fn bidirectional_reply_arrives_before_the_next_input() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "exchange.rpc").expect("resolves");
    assert_eq!(binding.shape(), Shape::Bidirectional);
    let (mut inputs, mut outputs) = bidirectional(&binding, &server.grant()).start();
    // Each reply is awaited while input is still open: never gated on input close.
    inputs.send(&json(r#"{"text":"a"}"#)).await.expect("sent");
    expect_output(outputs.next().await, r#"{"text":"a"}"#);
    inputs.send(&json(r#"{"text":"b"}"#)).await.expect("sent");
    expect_output(outputs.next().await, r#"{"text":"b"}"#);
    inputs.close().expect("closed");
    expect_completed(outputs.next().await);
    assert_eq!(server.exchange_end().await, "half-closed");
}

// ---------------------------------------------------------------------------
// Lifecycle

#[tokio::test]
async fn cancel_after_reply_cancels_the_rpc() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "exchange.rpc").expect("resolves");
    let (mut inputs, mut outputs) = bidirectional(&binding, &server.grant()).start();
    inputs.send(&json(r#"{"text":"a"}"#)).await.expect("sent");
    expect_output(outputs.next().await, r#"{"text":"a"}"#);
    outputs.cancel();
    assert!(matches!(
        outputs.next().await,
        Event::Failed(Failure::Local(LocalFailure::Cancelled))
    ));
    // The server sees a reset, never a half-close it could mistake for complete input.
    assert_eq!(server.exchange_end().await, "cancelled");
    drop(inputs);
}

#[tokio::test]
async fn terminal_non_ok_after_prior_output_keeps_the_output() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "exchange.rpc").expect("resolves");
    let (mut inputs, mut outputs) = bidirectional(&binding, &server.grant()).start();
    inputs.send(&json(r#"{"text":"a"}"#)).await.expect("sent");
    expect_output(outputs.next().await, r#"{"text":"a"}"#);
    inputs
        .send(&json(r#"{"text":"fail"}"#))
        .await
        .expect("sent");
    expect_status(outputs.next().await, Code::FailedPrecondition);
    // The terminal repeats; nothing retracts the delivered output.
    expect_status(outputs.next().await, Code::FailedPrecondition);
    assert_eq!(server.exchange_end().await, "failed");
}

#[tokio::test]
async fn dropping_unclosed_input_cancels_rather_than_half_closes() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "exchange.rpc").expect("resolves");
    let (mut inputs, mut outputs) = bidirectional(&binding, &server.grant()).start();
    inputs.send(&json(r#"{"text":"a"}"#)).await.expect("sent");
    expect_output(outputs.next().await, r#"{"text":"a"}"#);
    drop(inputs);
    assert!(matches!(
        outputs.next().await,
        Event::Failed(Failure::Local(LocalFailure::InputAbandoned))
    ));
    assert_eq!(server.exchange_end().await, "cancelled");
}

#[tokio::test]
async fn host_deadline_ends_an_idle_exchange() {
    let server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "exchange.rpc").expect("resolves");
    let grant = Grant::new(server.addr, Duration::from_millis(300)).expect("grant");
    let (mut inputs, mut outputs) = bidirectional(&binding, &grant).start();
    inputs.send(&json(r#"{"text":"a"}"#)).await.expect("sent");
    expect_output(outputs.next().await, r#"{"text":"a"}"#);
    // Either the local timer or the server's grpc-timeout handling may end it first.
    let event = outputs.next().await;
    assert!(
        matches!(
            &event,
            Event::Failed(Failure::Local(LocalFailure::DeadlineElapsed))
                | Event::Failed(Failure::Status {
                    code: Code::DeadlineExceeded | Code::Cancelled,
                    ..
                })
        ),
        "expected the deadline to end the exchange, got {event:?}"
    );
}

// ---------------------------------------------------------------------------
// Input refusal and rejection (GRPC-P-03)

#[tokio::test]
async fn first_input_that_does_not_unmarshal_is_refused_before_dispatch() {
    let server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);

    let lookup = resolve(&document, "lookup.rpc").expect("resolves");
    // Unknown fields are refused, never discarded.
    let refused = unary(&lookup, &server.grant()).start(Some(&json(r#"{"sku":"tea","bogus":1}"#)));
    assert!(matches!(refused.err(), Some(Refusal::Input(_))));
    // Repeated member names are refused rather than letting one occurrence win.
    let refused = unary(&lookup, &server.grant()).start(Some(&json(r#"{"sku":"x","sku":"tea"}"#)));
    assert!(matches!(refused.err(), Some(Refusal::Input(_))));

    let exchange = resolve(&document, "exchange.rpc").expect("resolves");
    let (mut inputs, mut outputs) = bidirectional(&exchange, &server.grant()).start();
    let sent = inputs.send(&json(r#"{"text":5}"#)).await;
    assert!(matches!(sent, Err(SendError::Refused(_))), "{sent:?}");
    assert!(matches!(
        outputs.next().await,
        Event::Failed(Failure::Refused(Refusal::Input(_)))
    ));
    assert!(matches!(
        inputs.send(&json(r#"{"text":"a"}"#)).await,
        Err(SendError::Closed)
    ));

    assert_eq!(server.calls(), 0, "no refused input reached the server");
    // The server was reachable all along.
    let mut outputs = unary(&lookup, &server.grant())
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    expect_output(outputs.next().await, r#"{"count":7}"#);
    assert_eq!(server.calls(), 1);
}

#[tokio::test]
async fn later_input_that_does_not_unmarshal_cancels_the_rpc() {
    let mut server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "exchange.rpc").expect("resolves");
    let (mut inputs, mut outputs) = bidirectional(&binding, &server.grant()).start();
    inputs.send(&json(r#"{"text":"a"}"#)).await.expect("sent");
    expect_output(outputs.next().await, r#"{"text":"a"}"#);
    let sent = inputs.send(&json(r#"{"nope":true}"#)).await;
    assert!(matches!(sent, Err(SendError::Rejected(_))), "{sent:?}");
    assert!(matches!(
        outputs.next().await,
        Event::Failed(Failure::Local(LocalFailure::InputRejected(_)))
    ));
    assert_eq!(server.exchange_end().await, "cancelled");
}

// ---------------------------------------------------------------------------
// Resolution: everything here precedes dispatch

#[test]
fn the_descriptor_alone_determines_the_shape() {
    let document = document(
        1,
        &[(
            r#"{"name": "Lookup", "inputType": ".local.b1.Item", "outputType": ".local.b1.StockLevel"}"#,
            r#"{"name": "Lookup", "inputType": ".local.b1.Item", "outputType": ".local.b1.StockLevel", "serverStreaming": true}"#,
        )],
    );
    // Same operation, same selector; only the carried schema changed.
    let binding = resolve(&document, "lookup.rpc").expect("resolves");
    assert_eq!(binding.shape(), Shape::ServerStreaming);
}

#[test]
fn unknown_or_malformed_selectors_are_refused() {
    for (selector, unknown) in [
        ("local.b1.Stock/Missing", true),
        ("local.b1.stock/Lookup", true), // byte-exact: no case folding
        (".local.b1.Stock/Lookup", false), // GRPC-D-03: no leading dot
        ("local.b1.Stock.Lookup", false),
        ("local.b1.Stock/Lookup/x", false),
        ("/Lookup", false),
    ] {
        let document = document(
            1,
            &[("\"local.b1.Stock/Lookup\"", &format!("{selector:?}"))],
        );
        let error = resolve(&document, "lookup.rpc").unwrap_err();
        if unknown {
            assert_eq!(error, ResolveError::UnknownSelector(selector.into()));
            assert_eq!(error.class(), Some(Class::Unusable), "{selector}");
        } else {
            assert_eq!(error.class(), Some(Class::NotValid), "{selector}");
            assert!(
                matches!(error, ResolveError::Selector(_)),
                "{selector}: {error}"
            );
        }
    }
}

#[test]
fn malformed_descriptor_content_is_refused() {
    for edit in [
        // An unknown member of FileDescriptorProto.
        (
            r#""syntax": "proto3""#,
            r#""syntax": "proto3", "bogus": true"#,
        ),
        // A bracketed member of a message that takes no custom options.
        (
            r#""syntax": "proto3""#,
            r#""syntax": "proto3", "[local.b1.ext]": 1"#,
        ),
        // A wrongly typed member.
        (
            r#""number": 1, "label": "LABEL_OPTIONAL", "type": "TYPE_STRING", "jsonName": "sku""#,
            r#""number": "one", "label": "LABEL_OPTIONAL", "type": "TYPE_STRING", "jsonName": "sku""#,
        ),
    ] {
        let document = document(1, &[edit]);
        let error = resolve(&document, "exchange.rpc").unwrap_err();
        assert!(
            matches!(error, ResolveError::Descriptor(_)),
            "{edit:?}: {error}"
        );
    }
}

#[test]
fn the_schema_range_applies_to_the_bound_closure_only() {
    let document = document(
        1,
        &[
            (
                r#""name": "Item","#,
                r#""name": "Item", "options": {"messageSetWireFormat": true},"#,
            ),
            (
                r#""syntax": "proto3""#,
                r#""syntax": "proto2", "extension": [{"name": "far", "number": 536870912,
                   "extendee": ".local.b1.Item", "label": "LABEL_OPTIONAL",
                   "type": "TYPE_MESSAGE", "typeName": ".local.b1.Item"}]"#,
            ),
        ],
    );
    // Item is now a message set with a number out of range: bindings whose closure reaches it
    // refuse...
    for key in ["lookup.rpc", "watch.rpc"] {
        let error = resolve(&document, key).unwrap_err();
        assert!(
            matches!(error, ResolveError::SchemaRange(Class::NotSupported, _)),
            "{key}: {error}"
        );
    }
    // ...and bindings whose closure does not still resolve.
    for key in ["collect.rpc", "exchange.rpc"] {
        resolve(&document, key).expect("closure excludes Item");
    }
}

#[test]
fn a_type_nothing_declares_refuses_only_the_binding_that_needs_it() {
    let document = document(
        1,
        &[(
            r#""inputType": ".local.b1.Item""#,
            r#""inputType": ".local.b1.Missing""#,
        )],
    );
    let error = resolve(&document, "lookup.rpc").unwrap_err();
    assert_eq!(error.class(), Some(Class::Unusable), "{error}");
    resolve(&document, "exchange.rpc").expect("needs no such type");
}

#[test]
fn source_and_binding_data_outside_this_reading_are_refused() {
    const CONTENT: &str = r#"{"file":[]}"#;
    let source = |data: &str| format!(r#"{{"kind":"local.grpc.ac13","data":{data}}}"#);
    let selector = r#","data":{"selector":"a.S/M"}"#;
    type Case<'a> = (String, &'a str, fn(&ResolveError) -> bool);
    let cases: Vec<Case<'_>> = vec![
        (r#"{"kind":"local.grpc.ac13"}"#.into(), selector, |e| {
            matches!(e, ResolveError::SourceData(_))
        }),
        (source(r#"[]"#), selector, |e| {
            matches!(e, ResolveError::SourceData(_))
        }),
        (
            source(&format!(
                r#"{{"location":"grpc://127.0.0.1:1","content":{CONTENT},"extra":1}}"#
            )),
            selector,
            |e| matches!(e, ResolveError::SourceData(_)),
        ),
        (
            source(r#"{"location":"grpc://127.0.0.1:1","content":5}"#),
            selector,
            |e| matches!(e, ResolveError::SourceData(_)),
        ),
        // Forms the candidate defines that this prototype does not implement.
        (
            source(r#"{"location":"grpc://127.0.0.1:1"}"#),
            selector,
            |e| matches!(e, ResolveError::NotCovered(_)),
        ),
        // The unpublished candidate identifier is not adopted.
        (
            format!(
                r#"{{"kind":"openbindings.grpc@1","data":{{"location":"grpc://127.0.0.1:1","content":{CONTENT}}}}}"#
            ),
            selector,
            |e| matches!(e, ResolveError::KindNotCovered(_)),
        ),
        // Binding data.
        (
            source(&format!(
                r#"{{"location":"grpc://127.0.0.1:1","content":{CONTENT}}}"#
            )),
            "",
            |e| matches!(e, ResolveError::BindingData(_)),
        ),
        (
            source(&format!(
                r#"{{"location":"grpc://127.0.0.1:1","content":{CONTENT}}}"#
            )),
            r#","data":{"selector":"a.S/M","method":"M"}"#,
            |e| matches!(e, ResolveError::BindingData(_)),
        ),
        // Text is read as protoc reads it.
        (
            source(r#"{"location":"grpc://127.0.0.1:1","content":"syntax = proto3;"}"#),
            selector,
            |e| matches!(e, ResolveError::Descriptor(why) if why.contains("line 1, column 10")),
        ),
        // Text and a set that declare nothing are read, and the selector names nothing.
        (
            source(r#"{"location":"grpc://127.0.0.1:1","content":"syntax = \"proto3\";"}"#),
            selector,
            |e| matches!(e, ResolveError::UnknownSelector(_)),
        ),
        (
            source(&format!(
                r#"{{"location":"grpc://127.0.0.1:1","content":{CONTENT}}}"#
            )),
            selector,
            |e| matches!(e, ResolveError::UnknownSelector(_)),
        ),
    ];
    for (source, binding_data, expected) in cases {
        let document = single(&source, binding_data);
        let error = resolve(&document, "b").unwrap_err();
        assert!(expected(&error), "{source} {binding_data}: {error}");
    }
}

/// G-385: DNS itself does not forbid the underscore, and hosts that have one exist.
#[test]
fn a_host_name_may_hold_an_underscore() {
    for host in ["my_service", "_grpc.my_service.example"] {
        let location = format!("grpc://{host}:50051");
        let address = DialAddress::parse(&location).expect("a dial address");
        assert_eq!(address.destination().to_string(), format!("{host}:50051"));
        Grant::replacing(&location, Duration::from_secs(1)).expect("a target");
    }
}

#[test]
fn locations_outside_the_three_dial_forms_are_refused() {
    for location in [
        "grpc://127.0.0.1",
        "grpc://127.0.0.1:50051/",
        "grpc://127.0.0.1:50051/local.b1.Stock",
        "grpc://user@127.0.0.1:50051",
        "grpc://127.0.0.1:50051?x=1",
        "http://127.0.0.1:50051",
        "dns:///127.0.0.1:50051",
        "grpc://::1:50051",
        "grpc://127.0.0.1:0",
        "grpc://127.0.0.1:000080",
        "grpc://127.0.0.1:port",
    ] {
        let document = single(
            &format!(
                r#"{{"kind":"local.grpc.ac13","data":{{"location":"{location}","content":{{"file":[]}}}}}}"#
            ),
            r#","data":{"selector":"a.S/M"}"#,
        );
        let error = resolve(&document, "b").unwrap_err();
        assert!(
            matches!(error, ResolveError::Location(_)),
            "{location}: {error}"
        );
    }
}

#[test]
fn stale_pre_kind_grammar_is_not_a_conformant_document() {
    let stale = r#"{"openbindings":"0.2.0","operations":{"op":{}},
      "sources":{"rpc":{"bindingSpec":"openbindings.grpc@1","location":"grpc://127.0.0.1:1"}},
      "bindings":{"b":{"operation":"op","source":"rpc","selector":"a.S/M"}}}"#;
    let validation = validate_document(stale.as_bytes()).expect("supported version");
    assert!(
        validation.conformant().is_none(),
        "pre-kind fields must migrate into data"
    );
}

// ---------------------------------------------------------------------------
// Binding context: destination, transport and metadata

#[tokio::test]
async fn destination_and_transport_are_checked_before_dispatch() {
    let server = Loopback::start().await;
    let port = server.addr.port();

    // Location and authorization differ only in port.
    let document = document(port, &[]);
    let binding = resolve(&document, "lookup.rpc").expect("resolves");
    let other = Grant::new(
        SocketAddr::from(([127, 0, 0, 1], port.wrapping_add(1))),
        DEADLINE,
    )
    .expect("grant");
    assert!(matches!(
        binding.authorize(&other).err(),
        Some(Refusal::DestinationMismatch { .. })
    ));

    // A bare host:port makes no security claim; the host must elect.
    let bare = document_with_location(port, "127.0.0.1:");
    let binding = resolve(&bare, "lookup.rpc").expect("resolves");
    assert!(matches!(
        binding.authorize(&server.grant()).err(),
        Some(Refusal::TransportElectionRequired)
    ));

    // TLS is determined by the scheme; an election of plaintext cannot change it.
    let tls = document_with_location(port, "grpcs://127.0.0.1:");
    let binding = resolve(&tls, "lookup.rpc").expect("resolves");
    assert!(matches!(
        binding.authorize(&server.grant().elect_plaintext()).err(),
        Some(Refusal::TransportConflict)
    ));

    // A name is another destination than the address it resolves to.
    let named = document_with_location(port, "grpc://localhost:");
    let binding = resolve(&named, "lookup.rpc").expect("resolves");
    assert!(matches!(
        binding.authorize(&server.grant()).err(),
        Some(Refusal::DestinationMismatch { .. })
    ));

    assert_eq!(server.calls(), 0);

    // With an explicit election the bare address dispatches.
    let binding = resolve(&bare, "lookup.rpc").expect("resolves");
    let mut outputs = unary(&binding, &server.grant().elect_plaintext())
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    expect_output(outputs.next().await, r#"{"count":7}"#);
    expect_completed(outputs.next().await);
    assert_eq!(server.calls(), 1);
}

fn document_with_location(port: u16, prefix: &str) -> ConformantDocument {
    document(port, &[("\"grpc://127.0.0.1:", &format!("\"{prefix}"))])
}

#[tokio::test]
async fn only_supplied_metadata_rides_with_the_call() {
    let server = Loopback::start().await;
    let document = document(server.addr.port(), &[]);
    let binding = resolve(&document, "lookup.rpc").expect("resolves");

    let mut outputs = unary(&binding, &server.grant())
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    expect_output(outputs.next().await, r#"{"count":7}"#);
    assert_eq!(*server.trial_header.lock().unwrap(), None);

    let grant = server
        .grant()
        .with_metadata("x-trial", "granted")
        .expect("valid metadata");
    let mut outputs = unary(&binding, &grant)
        .start(Some(&json(r#"{"sku":"tea"}"#)))
        .expect("dispatched");
    expect_output(outputs.next().await, r#"{"count":7}"#);
    assert_eq!(
        server.trial_header.lock().unwrap().as_deref(),
        Some("granted")
    );

    for (key, binary) in [
        ("", false),
        ("X-Trial", false),
        ("grpc-trial", false),
        ("x-trial-bin", false),
        ("x-trial", true),
    ] {
        let refused = if binary {
            server.grant().with_binary_metadata(key, b"\x00")
        } else {
            server.grant().with_metadata(key, "v")
        };
        assert!(matches!(refused, Err(GrantError::Metadata(_))), "{key:?}");
    }
    assert!(matches!(
        server.grant().with_metadata("x-trial", "line\nbreak"),
        Err(GrantError::Metadata(_))
    ));
}
