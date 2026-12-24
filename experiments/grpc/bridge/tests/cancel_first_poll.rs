//! Cancellation that completes during the bridge's first poll must not be followed by a
//! dispatch on output demand.
//!
//! The provider's first poll resolves the binding and authorizes before it reads input,
//! so another thread can cancel in that window. [`Preempted`] fixes that interleaving
//! instead of racing for it: it cancels as the poll begins and holds the poll's return
//! for `PREEMPTED`, as a descheduled caller thread would. The runtime runs on a thread
//! of its own, so a spawned driver and the peer progress meanwhile.
//!
//! | Test | Role |
//! | --- | --- |
//! | `cancellation_during_the_first_poll_dispatches_nothing` | the `exchange` rows need the bridge's own cancellation check; `collect` and `lookup` are guards |
//! | `the_same_harness_without_cancellation_dispatches_on_demand` | control: shows the harness would see a dial |
use std::{
    future::{Future, poll_fn},
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    thread::JoinHandle,
    time::Duration,
};

use grpc_sdk_bridge_trial::{Bridge, Host, Reach};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use openbindings_context::Context;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, DefaultOperationInvoker,
    InvocationError, OperationRequest, OutputEvent, ProviderIo,
};
use tokio::{
    net::TcpListener,
    runtime::{Builder, Handle},
    sync::{mpsc, oneshot},
};
use tokio_stream::{
    StreamExt as _,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{Request, Response, Status, Streaming, transport::Server};

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const FIXTURE: &str = include_str!("../../adapter/tests/fixtures/stock.obi.json");
/// The grant's credential. Synthetic.
const CREDENTIAL: (&str, &str) = ("authorization", "Bearer synthetic-first-poll");
const TEA: &str = r#"{"sku":"tea"}"#;
const NOTE: &str = r#"{"text":"queued"}"#;
const GREETING: &str = r#"{"text":"hello"}"#;
const DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);
/// How long the first poll's return is held: ample for a loopback dial and RPC.
const PREEMPTED: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------
// The interleaving

/// [`Bridge`], with its first poll held open and, if `cancel`, cancelled as it begins.
struct Preempted {
    bridge: Bridge,
    external: CancellationToken,
    cancel: bool,
}

impl CanActOnKind for Preempted {
    fn can_act_on(&self, kind: &str) -> bool {
        self.bridge.can_act_on(kind)
    }
}

impl BindingInvoker for Preempted {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
    type Preflight<'a> = <Bridge as BindingInvoker>::Preflight<'a>;

    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        io: ProviderIo,
        control: CancellationToken,
    ) -> Self::Invoke<'a> {
        let mut inner = self.bridge.handle_invoke(request, io, control);
        let mut first = true;
        Box::pin(poll_fn(move |cx| {
            let first = std::mem::replace(&mut first, false);
            if first && self.cancel {
                // Returns only once the SDK has settled the attempt as cancelled.
                self.external.cancel();
            }
            let result = inner.as_mut().poll(cx);
            if first {
                std::thread::sleep(PREEMPTED);
            }
            result
        }))
    }

    fn handle_preflight<'a>(
        &'a self,
        request: BindingRequest,
        control: CancellationToken,
    ) -> Self::Preflight<'a> {
        self.bridge.handle_preflight(request, control)
    }
}

/// A current-thread runtime driven by its own OS thread until dropped.
struct Background {
    handle: Handle,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Background {
    fn start() -> Self {
        let (stop, stopped) = oneshot::channel::<()>();
        let (handles, handle) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let runtime = Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            handles
                .send(runtime.handle().clone())
                .expect("test running");
            let _ = runtime.block_on(stopped);
        });
        Self {
            handle: handle.recv().expect("runtime started"),
            stop: Some(stop),
            thread: Some(thread),
        }
    }
    /// Run `future` on this thread, bounded, with the runtime driven by its own.
    fn run<F: Future>(&self, future: F) -> F::Output {
        self.handle.block_on(async {
            tokio::time::timeout(WAIT, future)
                .await
                .expect("bounded wait elapsed")
        })
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Synthetic peer: `exchange` greets before reading anything.

#[derive(Default)]
struct Records {
    connections: AtomicUsize,
    rpcs: AtomicUsize,
    authorization: Mutex<Vec<String>>,
}

struct Service(Arc<Records>);

impl Service {
    fn opened<T>(&self, request: &Request<T>) {
        self.0.rpcs.fetch_add(1, SeqCst);
        if let Some(value) = request.metadata().get(CREDENTIAL.0) {
            let value = value.to_str().expect("an ASCII credential").to_owned();
            self.0.authorization.lock().unwrap().push(value);
        }
    }
}

#[tonic::async_trait]
impl Stock for Service {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.opened(&request);
        Ok(Response::new(StockLevel { count: 7 }))
    }

    type WatchStream = ReceiverStream<Result<StockLevel, Status>>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.opened(&request);
        Err(Status::unimplemented("not used here"))
    }

    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        self.opened(&request);
        Err(Status::unimplemented("not used here"))
    }

    type ExchangeStream = ReceiverStream<Result<Note, Status>>;

    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        self.opened(&request);
        let mut notes = request.into_inner();
        let (replies, outgoing) = mpsc::channel(4);
        tokio::spawn(async move {
            let greeting = Note {
                text: "hello".into(),
            };
            let _ = replies.send(Ok(greeting)).await;
            while let Ok(Some(_)) = notes.message().await {}
        });
        Ok(Response::new(ReceiverStream::new(outgoing)))
    }
}

struct Peer {
    addr: SocketAddr,
    records: Arc<Records>,
}

impl Peer {
    async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let records = Arc::new(Records::default());
        let counted = records.clone();
        let incoming = TcpListenerStream::new(listener).map(move |connection| {
            counted.connections.fetch_add(1, SeqCst);
            connection
        });
        tokio::spawn(
            Server::builder()
                .add_service(StockServer::new(Service(records.clone())))
                .serve_with_incoming(incoming),
        );
        Self { addr, records }
    }
    /// Accepted connections, opened RPCs and the credentials they carried.
    fn seen(&self) -> (usize, usize, Vec<String>) {
        (
            self.records.connections.load(SeqCst),
            self.records.rpcs.load(SeqCst),
            self.records.authorization.lock().unwrap().clone(),
        )
    }
    fn document(&self) -> ConformantDocument {
        validate_document(
            FIXTURE
                .replace("PORT", &self.addr.port().to_string())
                .as_bytes(),
        )
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
    }
    fn invoker(&self, cancel: bool) -> (DefaultOperationInvoker<Preempted>, CancellationToken) {
        let external = CancellationToken::new();
        let invoker = DefaultOperationInvoker::new(Preempted {
            bridge: Bridge::new(Host::new(Reach::Only(self.addr), DEADLINE)),
            external: external.clone(),
            cancel,
        });
        (invoker, external)
    }
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}
/// The synthetic credential, as this attempt's context.
fn context() -> Context {
    let text = format!(
        r#"{{"metadata":{{"{}":"{}"}}}}"#,
        CREDENTIAL.0, CREDENTIAL.1
    );
    Context::try_from(json(&text)).expect("context")
}

// ---------------------------------------------------------------------------

#[test]
fn cancellation_during_the_first_poll_dispatches_nothing() {
    let runtime = Background::start();
    // Guards first. With a value queued, the SDK releases it at cancellation, so the
    // bridge's read is pending in every row.
    let rows = [
        ("lookup", Some(TEA), true),
        ("collect", Some(NOTE), false),
        ("exchange", None, false),
        ("exchange", Some(NOTE), false),
    ];
    for (operation, value, close) in rows {
        let what = format!("{operation} with {value:?}, close={close}");
        let peer = runtime.run(Peer::start());
        let (invoker, external) = peer.invoker(true);
        let call = invoker
            .invoke(
                OperationRequest::operation(peer.document(), operation).with_context(context()),
                external,
            )
            .expect("admitted");
        let control = call.control();
        let (mut input, mut output) = call.split();
        if let Some(value) = value {
            runtime.run(input.send(json(value))).expect("accepted");
        }
        if close {
            input.close();
        }

        match runtime.run(output.next()) {
            Some(OutputEvent::Error(error)) => assert_eq!(error.code(), "ERR_CANCELLED", "{what}"),
            other => panic!("{what}: expected cancellation, got {other:?}"),
        }
        assert_eq!(
            control.undelivered_inputs(),
            Some(usize::from(value.is_some())),
            "{what}: the bridge read input"
        );
        assert_eq!(
            peer.seen(),
            (0, 0, Vec::new()),
            "{what}: dispatched after cancellation completed"
        );
    }
}

#[test]
fn the_same_harness_without_cancellation_dispatches_on_demand() {
    let runtime = Background::start();
    let peer = runtime.run(Peer::start());
    let (invoker, external) = peer.invoker(false);
    let (mut input, mut output) = invoker
        .invoke(
            OperationRequest::operation(peer.document(), "exchange").with_context(context()),
            external,
        )
        .expect("admitted")
        .split();
    match runtime.run(output.next()) {
        Some(OutputEvent::Output(value)) => assert_eq!(value.text().into_owned(), GREETING),
        other => panic!("expected the greeting, got {other:?}"),
    }
    assert_eq!(peer.seen(), (1, 1, vec![CREDENTIAL.1.to_owned()]));
    input.close();
    let end = runtime.run(output.next());
    assert!(matches!(end, Some(OutputEvent::Complete)), "{end:?}");
}
