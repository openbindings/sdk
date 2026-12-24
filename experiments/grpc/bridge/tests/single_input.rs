//! Unary and server-streaming input through the SDK is complete only at the SDK's
//! graceful end of input. Written against the bridge's public API alone.
//!
//! The synthetic peer keeps its own records: accepted connections, calls, calls that
//! arrived before the test's close marker, and calls carrying the grant's credential.
//! The test sets the marker immediately before `InvocationInput::close`. A send `Ok`
//! is queue acceptance only; "delivered" means only what the SDK documents for
//! `undelivered_inputs`: returned to the provider by a receive.
use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use grpc_kind_trial::{Code, Event, Failure, Grant, GrpcBinding, Interaction, Sent};
use grpc_sdk_bridge_trial::{AdapterOutcome, Bridge, Host, Reach};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use openbindings_context::Context;
use openbindings_invocation::{
    CancellationToken, DefaultOperationInvoker, InvocationError, InvocationLimits,
    InvocationOutput, OperationRequest, OutputEvent,
};
use tokio::net::TcpListener;
use tokio_stream::{Stream, StreamExt, wrappers::TcpListenerStream};
use tonic::{Request, Response, Status, Streaming, metadata::MetadataMap, transport::Server};

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const FIXTURE: &str = include_str!("../../adapter/tests/fixtures/stock.obi.json");
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
/// The only wall-clock window: SDK output is driven this long with input open. A
/// correct bridge yields nothing however long it lasts; it need only be long enough
/// for an early loopback dispatch to reach the peer.
const HOLD: Duration = Duration::from_millis(500);
/// The credential the grant carries. Synthetic.
const CREDENTIAL: (&str, &str) = ("authorization", "Bearer synthetic-i1");
/// The single-input operations, each with its own binding `<operation>.rpc`.
const SINGLE: [&str; 2] = ["lookup", "watch"];
const TEA: &str = r#"{"sku":"tea"}"#;
const COFFEE: &str = r#"{"sku":"coffee"}"#;

// ---------------------------------------------------------------------------
// Synthetic peer

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

#[derive(Clone, Default)]
struct Records {
    connections: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    early: Arc<AtomicUsize>,
    credentials: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
}

impl Records {
    fn arrive(&self, metadata: &MetadataMap) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.closed.load(Ordering::SeqCst) {
            self.early.fetch_add(1, Ordering::SeqCst);
        }
        if metadata.get(CREDENTIAL.0).is_some() {
            self.credentials.fetch_add(1, Ordering::SeqCst);
        }
    }
}

struct StockService(Records);

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.0.arrive(request.metadata());
        match request.into_inner().sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            _ => Err(Status::not_found("unknown sku")),
        }
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.0.arrive(request.metadata());
        if request.into_inner().sku != "tea" {
            return Err(Status::not_found("unknown sku"));
        }
        let levels = [Ok(StockLevel { count: 7 }), Ok(StockLevel { count: 8 })];
        Ok(Response::new(Box::pin(tokio_stream::iter(levels))))
    }

    async fn collect(&self, _: Request<Streaming<Note>>) -> Result<Response<StockLevel>, Status> {
        Err(Status::unimplemented("not used by these tests"))
    }

    type ExchangeStream = Replies<Note>;

    async fn exchange(
        &self,
        _: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        Err(Status::unimplemented("not used by these tests"))
    }
}

struct Peer {
    addr: SocketAddr,
    records: Records,
}

impl Peer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let records = Records::default();
        let connections = records.connections.clone();
        let incoming = TcpListenerStream::new(listener).map(move |accepted| {
            if accepted.is_ok() {
                connections.fetch_add(1, Ordering::SeqCst);
            }
            accepted
        });
        tokio::spawn(
            Server::builder()
                .add_service(StockServer::new(StockService(records.clone())))
                .serve_with_incoming(incoming),
        );
        Self { addr, records }
    }
    /// Exactly the listener's address, plaintext from `grpc://`, with a credential.
    fn grant(&self) -> Grant {
        Grant::new(self.addr, DEADLINE)
            .expect("loopback grant")
            .with_metadata(CREDENTIAL.0, CREDENTIAL.1)
            .expect("credential metadata")
    }
    fn invoker(&self, limits: InvocationLimits) -> DefaultOperationInvoker<Bridge> {
        DefaultOperationInvoker::new(Bridge::new(Host::new(Reach::Only(self.addr), DEADLINE)))
            .with_limits(limits)
            .expect("valid limits")
    }
    /// Set the close marker; call immediately before `InvocationInput::close`.
    fn mark_closed(&self) {
        self.records.closed.store(true, Ordering::SeqCst);
    }
    /// (connections, calls, calls before the close marker, calls with the credential)
    fn seen(&self) -> (usize, usize, usize, usize) {
        let r = &self.records;
        (
            r.connections.load(Ordering::SeqCst),
            r.calls.load(Ordering::SeqCst),
            r.early.load(Ordering::SeqCst),
            r.credentials.load(Ordering::SeqCst),
        )
    }
}

// ---------------------------------------------------------------------------
// Helpers

async fn bounded<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(WAIT, future)
        .await
        .expect("bounded wait elapsed")
}

fn document(port: u16) -> ConformantDocument {
    validate_document(FIXTURE.replace("PORT", &port.to_string()).as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

fn request(peer: &Peer, operation: &str) -> OperationRequest {
    OperationRequest::operation(document(peer.addr.port()), operation).with_context(context())
}
/// The synthetic credential, as this attempt's context.
fn context() -> Context {
    let text = format!(
        r#"{{"metadata":{{"{}":"{}"}}}}"#,
        CREDENTIAL.0, CREDENTIAL.1
    );
    Context::try_from(json(&text)).expect("context")
}

/// The direct adapter's values and terminal for `input`, on a peer of its own.
async fn direct(operation: &str, input: Option<&str>) -> (Vec<String>, Event) {
    let peer = Peer::start().await;
    let document = document(peer.addr.port());
    let binding = document
        .binding(&format!("{operation}.rpc"))
        .expect("binding key");
    let input = input.map(json);
    let started = match GrpcBinding::resolve(&binding)
        .expect("resolves")
        .authorize(&peer.grant())
        .expect("authorized")
    {
        Interaction::Unary(call) => call.start(input.as_ref()),
        Interaction::ServerStreaming(call) => call.start(input.as_ref()),
        other => panic!("expected a single-input kind, got {other:?}"),
    };
    let mut outputs = started.expect("dispatched");
    let mut values = Vec::new();
    loop {
        match bounded(outputs.next()).await {
            Event::Output(value) => values.push(value.text().to_string()),
            terminal => return (values, terminal),
        }
    }
}

/// The next event, skipping `InputClosed` (framing only).
async fn next_event<F>(output: &mut InvocationOutput<F>) -> Option<OutputEvent>
where
    F: Future<Output = Result<(), InvocationError>>,
{
    loop {
        match bounded(output.next()).await {
            Some(OutputEvent::InputClosed) => continue,
            other => return other,
        }
    }
}

/// Every value up to the terminal, and the terminal.
async fn drain<F>(output: &mut InvocationOutput<F>) -> (Vec<String>, Option<OutputEvent>)
where
    F: Future<Output = Result<(), InvocationError>>,
{
    let mut values = Vec::new();
    loop {
        match next_event(output).await {
            Some(OutputEvent::Output(value)) => values.push(value.text().to_string()),
            other => return (values, other),
        }
    }
}

/// Drive SDK output for [`HOLD`] with input still open; every event seen, unskipped.
async fn hold_open<F>(output: &mut InvocationOutput<F>) -> Vec<OutputEvent>
where
    F: Future<Output = Result<(), InvocationError>>,
{
    let mut seen = Vec::new();
    let _ = tokio::time::timeout(HOLD, async {
        while let Some(event) = output.next().await {
            seen.push(event);
        }
    })
    .await;
    seen
}

fn encoded(event: Option<OutputEvent>) -> String {
    match event {
        Some(OutputEvent::Error(error)) => error.to_json().expect("encodes").text().into_owned(),
        other => panic!("expected an SDK error, got {other:?}"),
    }
}

fn limits(input_capacity: usize) -> InvocationLimits {
    let mut limits = InvocationLimits::default();
    limits.input_capacity = input_capacity;
    limits
}

// ---------------------------------------------------------------------------
// End of input, not first value, completes the request

#[tokio::test]
async fn accepted_value_dispatches_only_after_sdk_close() {
    for operation in SINGLE {
        let (expected, terminal) = direct(operation, Some(TEA)).await;
        assert!(matches!(terminal, Event::Completed), "{operation}: direct");

        let peer = Peer::start().await;
        let invoker = peer.invoker(InvocationLimits::default());
        let call = invoker
            .invoke(request(&peer, operation), CancellationToken::new())
            .expect("admitted");
        let control = call.control();
        let (mut input, mut output) = call.split();
        bounded(input.send(json(TEA))).await.expect("accepted");

        let held = hold_open(&mut output).await;
        assert_eq!(
            peer.seen(),
            (0, 0, 0, 0),
            "{operation}: peer reached while input open"
        );
        assert!(
            held.is_empty(),
            "{operation}: frames while input open: {held:?}"
        );
        assert!(
            !input.is_closed(),
            "{operation}: provider declined open input"
        );

        peer.mark_closed();
        input.close();
        let (values, terminal) = drain(&mut output).await;
        assert_eq!(values, expected, "{operation}: values match direct");
        assert!(
            matches!(terminal, Some(OutputEvent::Complete)),
            "{operation}: {terminal:?}"
        );
        // One connection, one call, none before the close, the credential on it.
        assert_eq!(peer.seen(), (1, 1, 0, 1), "{operation}: peer records");
        assert_eq!(control.undelivered_inputs(), Some(0), "{operation}");
    }
}

#[tokio::test]
async fn close_with_no_value_is_the_empty_message() {
    for operation in SINGLE {
        let (values, terminal) = direct(operation, None).await;
        assert!(values.is_empty(), "{operation}: direct values");
        let direct = match terminal {
            Event::Failed(failure) => failure,
            other => panic!("{operation}: direct terminal {other:?}"),
        };
        assert!(
            matches!(
                direct,
                Failure::Status {
                    code: Code::NotFound,
                    ..
                }
            ),
            "{operation}"
        );

        let peer = Peer::start().await;
        let invoker = peer.invoker(InvocationLimits::default());
        let call = invoker
            .invoke(request(&peer, operation), CancellationToken::new())
            .expect("admitted");
        let control = call.control();
        let (mut input, mut output) = call.split();
        peer.mark_closed();
        input.close();
        let (values, terminal) = drain(&mut output).await;
        assert!(values.is_empty(), "{operation}: values");
        assert_eq!(encoded(terminal), r#"{"code":"openbindings.grpc.status"}"#);
        let diagnostic = control.diagnostic().expect("a reported diagnostic");
        assert_eq!(
            diagnostic.downcast_ref::<AdapterOutcome>(),
            Some(&AdapterOutcome::Failed(direct)),
            "{operation}"
        );
        assert_eq!(peer.seen(), (1, 1, 0, 1), "{operation}: peer records");
        assert_eq!(control.undelivered_inputs(), Some(0), "{operation}");
    }
}

// ---------------------------------------------------------------------------
// A second value refuses before anything is opened

#[tokio::test]
async fn second_value_is_refused_before_any_connection() {
    for operation in SINGLE {
        let peer = Peer::start().await;
        let invoker = peer.invoker(InvocationLimits::default());
        let call = invoker
            .invoke(request(&peer, operation), CancellationToken::new())
            .expect("admitted");
        let control = call.control();
        let (mut input, mut output) = call.split();
        bounded(input.send(json(TEA))).await.expect("accepted");
        // Default capacity is one: the second send waits for the bridge's first read,
        // so output is driven concurrently. Close follows the second send.
        let (second, terminal) = tokio::join!(
            async {
                let sent = bounded(input.send(json(COFFEE))).await;
                peer.mark_closed();
                input.close();
                sent
            },
            next_event(&mut output),
        );
        assert_eq!(peer.seen(), (0, 0, 0, 0), "{operation}: peer reached");
        assert_eq!(
            second,
            Ok(()),
            "{operation}: second value accepted, not declined"
        );
        assert_eq!(
            encoded(terminal),
            r#"{"code":"ERR_REFUSED"}"#,
            "{operation}"
        );
        let diagnostic = control.diagnostic().expect("a reported diagnostic");
        assert_eq!(
            diagnostic.downcast_ref::<AdapterOutcome>(),
            Some(&AdapterOutcome::TooManyInputs),
            "{operation}"
        );
        // Both values were returned to the bridge by a receive.
        assert_eq!(control.undelivered_inputs(), Some(0), "{operation}");
        assert!(
            bounded(output.next()).await.is_none(),
            "{operation}: after terminal"
        );
    }
}

#[tokio::test]
async fn values_after_the_second_stay_undelivered() {
    for operation in SINGLE {
        let peer = Peer::start().await;
        let invoker = peer.invoker(limits(3));
        let call = invoker
            .invoke(request(&peer, operation), CancellationToken::new())
            .expect("admitted");
        let control = call.control();
        let (mut input, mut output) = call.split();
        // All three fit the queue before the provider first runs.
        for value in [TEA, COFFEE, TEA] {
            bounded(input.send(json(value))).await.expect("accepted");
        }
        peer.mark_closed();
        input.close();
        let terminal = next_event(&mut output).await;
        assert_eq!(peer.seen(), (0, 0, 0, 0), "{operation}: peer reached");
        assert_eq!(
            encoded(terminal),
            r#"{"code":"ERR_REFUSED"}"#,
            "{operation}"
        );
        let diagnostic = control.diagnostic().expect("a reported diagnostic");
        assert_eq!(
            diagnostic.downcast_ref::<AdapterOutcome>(),
            Some(&AdapterOutcome::TooManyInputs),
            "{operation}"
        );
        // Two returned by a receive; the third was released unread at the terminal.
        assert_eq!(control.undelivered_inputs(), Some(1), "{operation}");
    }
}

// ---------------------------------------------------------------------------
// Cancellation stays separate from end of input

#[tokio::test]
async fn cancellation_after_an_accepted_value_dispatches_nothing() {
    for operation in SINGLE {
        let peer = Peer::start().await;
        let invoker = peer.invoker(InvocationLimits::default());

        // InvocationControl::cancel, then a late close.
        let call = invoker
            .invoke(request(&peer, operation), CancellationToken::new())
            .expect("admitted");
        let control = call.control();
        let (mut input, mut output) = call.split();
        bounded(input.send(json(TEA))).await.expect("accepted");
        let held = hold_open(&mut output).await;
        assert_eq!(
            peer.seen(),
            (0, 0, 0, 0),
            "{operation}: peer reached while input open"
        );
        assert!(
            held.is_empty(),
            "{operation}: frames while input open: {held:?}"
        );
        control.cancel();
        assert_eq!(
            encoded(next_event(&mut output).await),
            r#"{"code":"ERR_CANCELLED"}"#
        );
        peer.mark_closed();
        input.close();
        assert!(
            bounded(output.next()).await.is_none(),
            "{operation}: after terminal"
        );
        assert!(control.diagnostic().is_none(), "{operation}: diagnostic");
        // The accepted value was returned to the bridge by a receive before the cancel.
        assert_eq!(control.undelivered_inputs(), Some(0), "{operation}");

        // Dropping the SDK output, then a late close.
        let call = invoker
            .invoke(request(&peer, operation), CancellationToken::new())
            .expect("admitted");
        let control = call.control();
        let (mut input, mut output) = call.split();
        bounded(input.send(json(TEA))).await.expect("accepted");
        let held = hold_open(&mut output).await;
        assert!(
            held.is_empty(),
            "{operation}: frames while input open: {held:?}"
        );
        drop(output);
        input.close();
        let outcome = control.outcome().expect("settled by the drop");
        assert_eq!(outcome.expect_err("cancelled").code(), "ERR_CANCELLED");
        assert_eq!(control.undelivered_inputs(), Some(0), "{operation}");

        // Neither cancelled attempt dispatches later.
        tokio::time::sleep(HOLD).await;
        assert_eq!(
            peer.seen(),
            (0, 0, 0, 0),
            "{operation}: peer reached after cancel"
        );
    }
}

// What a host is told about each attempt

/// How far a test takes a call before it drops it.
#[derive(Clone, Copy, Debug)]
enum Until {
    ItsEnd,
    AnOutput,
    ItsInputIsAccepted,
    ASecondValue,
}

#[tokio::test]
async fn a_host_learns_whether_the_call_may_have_been_sent() {
    for (until, sent) in [
        (Until::ItsEnd, true),
        (Until::AnOutput, true),
        (Until::ItsInputIsAccepted, false),
        (Until::ASecondValue, false),
    ] {
        let peer = Peer::start().await;
        let told: Arc<Mutex<Vec<Sent>>> = Arc::default();
        let tell = told.clone();
        let host = Host::new(Reach::Only(peer.addr), DEADLINE)
            .watching(move |sent| tell.lock().unwrap().push(sent));
        let invoker = DefaultOperationInvoker::new(Bridge::new(host))
            .with_limits(limits(2))
            .expect("valid limits");
        let call = invoker
            .invoke(request(&peer, "watch"), CancellationToken::new())
            .expect("admitted");
        let (mut input, mut output) = call.split();
        bounded(input.send(json(TEA))).await.expect("accepted");
        match until {
            Until::ItsInputIsAccepted => {
                assert!(hold_open(&mut output).await.is_empty(), "{until:?}");
            }
            Until::ASecondValue => {
                bounded(input.send(json(COFFEE))).await.expect("accepted");
                let refused = next_event(&mut output).await;
                assert_eq!(encoded(refused), r#"{"code":"ERR_REFUSED"}"#, "{until:?}");
            }
            Until::AnOutput => {
                input.close();
                let first = next_event(&mut output).await;
                assert!(matches!(first, Some(OutputEvent::Output(_))), "{until:?}");
            }
            Until::ItsEnd => {
                input.close();
                let (outputs, end) = drain(&mut output).await;
                assert_eq!(outputs.len(), 2, "{until:?}");
                assert!(matches!(end, Some(OutputEvent::Complete)), "{until:?}");
            }
        }
        drop((input, output));
        let told = told.lock().unwrap();
        assert_eq!(told.len(), 1, "{until:?}: told once for each attempt");
        assert_eq!(told[0].may_have_been_sent(), sent, "{until:?}");
        assert_eq!(peer.seen().1 > 0, sent, "{until:?}: what the peer got");
    }
}
