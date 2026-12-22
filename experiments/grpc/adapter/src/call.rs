//! The adapter. One invocation is one RPC on the resolved method's route; the
//! method's declared kind selects the handle, and nothing here names a method.
//! Values cross as dynamic messages, streamed outputs are delivered as response
//! messages arrive, a single response is delivered only with final status `OK`, and
//! the final status classifies the outcome (GRPC-P-04 to GRPC-P-06).
//!
//! A spawned driver task owns the RPC and forwards outputs through a bounded channel,
//! so input submission and output consumption never wait on each other. The terminal
//! is recorded in the shared lifecycle, first writer wins, and is read once the
//! channel drains.
//!
//! Server-first bidirectional startup: the undispatched request side sits behind a
//! [`Gate`] that a bidirectional call's [`Outputs`] can also reach. Whichever handle
//! first needs the RPC opens it, exactly once: a first value or `close()` as for
//! client streaming, or an output poll with input open and nothing sent. An output poll
//! dispatches no other shape.
use std::{
    fmt,
    future::{Future, poll_fn},
    net::SocketAddr,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use openbindings::JsonValue;
use prost::{
    Message as _,
    bytes::{Buf as _, Bytes},
};
use prost_reflect::{DynamicMessage, MessageDescriptor};
use tokio::{
    sync::{mpsc, oneshot},
    task::AbortHandle,
    time::Instant,
};
use tokio_stream::Stream;
use tonic::{
    Request, Status, Streaming,
    client::Grpc,
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder},
    codegen::http::uri::PathAndQuery,
    transport::{Channel, Endpoint},
};

use crate::{
    bound::{self, Overflow},
    budget::{self, Budget},
    error::{Failure, LocalFailure, MessageBound, Refusal, SendError, ValueError},
    host::{LoopbackGrant, Metadata},
    protojson,
    resolve::{GrpcBinding, Shape},
};

const INPUT_BUFFER: usize = 1;
const OUTPUT_BUFFER: usize = 1;

/// One observable step of an invocation's output side.
#[derive(Clone, Debug)]
pub enum Event {
    /// One response message as a caller-facing value.
    Output(JsonValue),
    /// Final status `OK`.
    Completed,
    /// Unsuccessful completion. Outputs already delivered stand.
    Failed(Failure),
}

/// The handle the resolved method's declared kind selects.
pub enum Interaction {
    /// A unary method.
    Unary(Unary),
    /// A server-streaming method.
    ServerStreaming(ServerStreaming),
    /// A client-streaming method.
    ClientStreaming(ClientStreaming),
    /// A bidirectional method.
    Bidirectional(Bidirectional),
}

impl fmt::Debug for Interaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unary(_) => "Interaction::Unary",
            Self::ServerStreaming(_) => "Interaction::ServerStreaming",
            Self::ClientStreaming(_) => "Interaction::ClientStreaming",
            Self::Bidirectional(_) => "Interaction::Bidirectional",
        })
    }
}

/// Zero or one input value, one output value.
pub struct Unary(Target);
/// Zero or one input value, one output value per response message.
pub struct ServerStreaming(Target);
/// Input values until the caller closes input, one output value.
pub struct ClientStreaming(Target);
/// Interleaved input and output values; output never waits for input to close.
pub struct Bidirectional(Target);

impl Unary {
    /// Unmarshal `input` (absence is the empty request message) and dispatch. An
    /// input that does not unmarshal, or whose encoding exceeds the grant's message
    /// bound, is refused before dispatch.
    pub fn start(self, input: Option<&JsonValue>) -> Result<Outputs, Refusal> {
        start_single(self.0, input)
    }
}
impl ServerStreaming {
    /// As [`Unary::start`]; the outputs then carry one value per response message.
    pub fn start(self, input: Option<&JsonValue>) -> Result<Outputs, Refusal> {
        start_single(self.0, input)
    }
}
impl ClientStreaming {
    /// Open the input and output sides. Dispatch happens at the first input value
    /// that unmarshals within the message bound, or at close with zero values.
    pub fn start(self) -> (Inputs, Outputs) {
        start_streaming(self.0, false)
    }
}
impl Bidirectional {
    /// Open the input and output sides; nothing is dispatched yet. The RPC opens at
    /// whichever comes first: a first input value or `close()`, as for
    /// [`ClientStreaming::start`], or output demand (polling [`Outputs::next`]), which
    /// dispatches with input open and nothing sent, so a server that speaks first is
    /// heard. A first value sent before any output demand is still refused before
    /// dispatch if it does not unmarshal or exceeds the bound; once the RPC is open,
    /// every value follows the later-value rule. The deadline runs from dispatch.
    pub fn start(self) -> (Inputs, Outputs) {
        start_streaming(self.0, true)
    }
}

struct Target {
    channel: Channel,
    path: PathAndQuery,
    request: MessageDescriptor,
    response: MessageDescriptor,
    shape: Shape,
    budget: Budget,
    metadata: Vec<Metadata>,
    max_message_bytes: usize,
}

pub(crate) fn interaction(
    binding: &GrpcBinding,
    destination: SocketAddr,
    grant: &LoopbackGrant,
    budget: Budget,
) -> Interaction {
    // Plaintext HTTP/2 to exactly the authorized socket address. Lazy: no I/O until
    // the first dispatch. Connecting is also bounded by the budget's instant.
    let channel = Endpoint::from_shared(format!("http://{destination}"))
        .expect("a socket address is a valid authority")
        .connect_timeout(grant.deadline)
        .connect_lazy();
    let target = Target {
        channel,
        path: binding.path.clone(),
        request: binding.method.input(),
        response: binding.method.output(),
        shape: binding.shape,
        budget,
        metadata: grant.metadata.clone(),
        max_message_bytes: grant.max_message_bytes,
    };
    match binding.shape {
        Shape::Unary => Interaction::Unary(Unary(target)),
        Shape::ServerStreaming => Interaction::ServerStreaming(ServerStreaming(target)),
        Shape::ClientStreaming => Interaction::ClientStreaming(ClientStreaming(target)),
        Shape::Bidirectional => Interaction::Bidirectional(Bidirectional(target)),
    }
}

fn start_single(target: Target, input: Option<&JsonValue>) -> Result<Outputs, Refusal> {
    let message = match input {
        None => DynamicMessage::new(target.request.clone()),
        Some(value) => protojson::input_message(&target.request, value).map_err(Refusal::Input)?,
    };
    bound::check(message.encoded_len(), target.max_message_bytes).map_err(Refusal::InputBound)?;
    let shared = Shared::new(None);
    let (events_tx, events) = mpsc::channel(OUTPUT_BUFFER);
    let messages = tokio_stream::once(Outgoing::Message(message));
    shared.launch(drive(target, messages, events_tx, shared.clone()));
    Ok(Outputs {
        events,
        shared,
        terminal: None,
        gate: None,
    })
}

/// `on_demand`: the outputs may open the RPC (bidirectional only).
fn start_streaming(target: Target, on_demand: bool) -> (Inputs, Outputs) {
    let (stop_tx, stop) = oneshot::channel();
    let shared = Shared::new(Some(stop_tx));
    let (events_tx, events) = mpsc::channel(OUTPUT_BUFFER);
    let request = target.request.clone();
    let max_message_bytes = target.max_message_bytes;
    let gate = Gate::new(Launch {
        target,
        events: events_tx,
        stop,
    });
    let outputs = Outputs {
        events,
        shared: shared.clone(),
        terminal: None,
        gate: on_demand.then(|| gate.clone()),
    };
    let inputs = Inputs {
        request,
        max_message_bytes,
        state: InputState::Pending(gate),
        shared,
    };
    (inputs, outputs)
}

/// The output side. Dropping it before a terminal event cancels the RPC.
pub struct Outputs {
    events: mpsc::Receiver<Event>,
    shared: Arc<Shared>,
    terminal: Option<Event>,
    /// Bidirectional only, until the first poll of [`Self::next`].
    gate: Option<Gate>,
}

impl Outputs {
    /// The next output value, or the terminal event. A terminal event repeats on
    /// later calls. For a bidirectional call not yet dispatched, the first poll
    /// dispatches with input open and nothing sent; a future never polled opens
    /// nothing.
    pub async fn next(&mut self) -> Event {
        if let Some(terminal) = &self.terminal {
            return terminal.clone();
        }
        if let Some(gate) = self.gate.take() {
            gate.open(&self.shared);
        }
        let event = match self.events.recv().await {
            Some(event) => event,
            None => self.shared.terminal(),
        };
        if !matches!(event, Event::Output(_)) {
            self.terminal = Some(event.clone());
        }
        event
    }

    /// Cancel the RPC. Undelivered outputs are discarded; delivered ones stand.
    pub fn cancel(&mut self) {
        if self.terminal.is_none() {
            self.shared.cancel(LocalFailure::Cancelled);
            self.terminal = Some(Event::Failed(Failure::Local(LocalFailure::Cancelled)));
            self.events.close();
        }
    }
}

impl Drop for Outputs {
    fn drop(&mut self) {
        if self.terminal.is_none() {
            self.shared.cancel(LocalFailure::Cancelled);
        }
    }
}

/// The input side of a client-streaming or bidirectional invocation. Close it to
/// end input; dropping it unclosed cancels the RPC instead of half-closing.
pub struct Inputs {
    request: MessageDescriptor,
    max_message_bytes: usize,
    state: InputState,
    shared: Arc<Shared>,
}

enum InputState {
    /// Not yet dispatched by this handle; a bidirectional call's outputs may have.
    Pending(Gate),
    Open {
        messages: mpsc::Sender<DynamicMessage>,
        closed: Arc<AtomicBool>,
    },
    Done,
}

/// The undispatched request side, under one lock, so exactly one handle opens it.
#[derive(Clone)]
struct Gate(Arc<Mutex<Opening>>);

enum Opening {
    /// Nothing dispatched.
    Pending(Box<Launch>),
    /// The outputs dispatched with input open and nothing queued; the input side
    /// has not yet taken the sender.
    Opened {
        messages: mpsc::Sender<DynamicMessage>,
        closed: Arc<AtomicBool>,
    },
    /// Taken, or the invocation had already ended when the outputs tried to open it.
    Spent,
}

impl Gate {
    fn new(launch: Launch) -> Self {
        Self(Arc::new(Mutex::new(Opening::Pending(Box::new(launch)))))
    }
    fn lock(&self) -> MutexGuard<'_, Opening> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn take(&self) -> Opening {
        std::mem::replace(&mut *self.lock(), Opening::Spent)
    }
    /// Output demand: dispatch with input open and nothing queued, unless the input
    /// side already dispatched, refused or the invocation already ended.
    fn open(&self, shared: &Arc<Shared>) {
        let mut opening = self.lock();
        match std::mem::replace(&mut *opening, Opening::Spent) {
            Opening::Pending(launch) => {
                if let Some((messages, closed)) = launch.start(shared, None, false) {
                    *opening = Opening::Opened { messages, closed };
                }
            }
            other => *opening = other,
        }
    }
}

struct Launch {
    target: Target,
    events: mpsc::Sender<Event>,
    stop: oneshot::Receiver<()>,
}

impl Launch {
    /// Dispatch with `first`, if any, already queued; `closed` dispatches with input
    /// already ended.
    fn start(
        self,
        shared: &Arc<Shared>,
        first: Option<DynamicMessage>,
        closed: bool,
    ) -> Option<(mpsc::Sender<DynamicMessage>, Arc<AtomicBool>)> {
        let (messages, receiver) = mpsc::channel(INPUT_BUFFER);
        let closed = Arc::new(AtomicBool::new(closed));
        if let Some(message) = first {
            messages
                .try_send(message)
                .expect("a fresh channel has capacity for the first message");
        }
        let stream = RequestStream {
            messages: receiver,
            closed: closed.clone(),
            stop: self.stop,
            done: false,
        };
        shared
            .launch(drive(self.target, stream, self.events, shared.clone()))
            .then_some((messages, closed))
    }
}

/// Why an input value is not sent: it does not unmarshal, or its encoding exceeds the
/// grant's message bound. Both are decided before the value is queued.
enum Unsent {
    Value(ValueError),
    Bound(MessageBound),
}

impl Unsent {
    /// As the first value: nothing is dispatched.
    fn refusal(&self) -> Refusal {
        match self {
            Self::Value(error) => Refusal::Input(error.clone()),
            Self::Bound(bound) => Refusal::InputBound(*bound),
        }
    }
    fn refused(self) -> SendError {
        match self {
            Self::Value(error) => SendError::Refused(error),
            Self::Bound(bound) => SendError::RefusedBound(bound),
        }
    }
    /// As a later value: the RPC in flight is cancelled.
    fn cancellation(&self) -> LocalFailure {
        match self {
            Self::Value(error) => LocalFailure::InputRejected(error.clone()),
            Self::Bound(bound) => LocalFailure::InputBound(*bound),
        }
    }
    fn rejected(self) -> SendError {
        match self {
            Self::Value(error) => SendError::Rejected(error),
            Self::Bound(bound) => SendError::RejectedBound(bound),
        }
    }
}

impl Inputs {
    /// Unmarshal and send one input value. Returns once the value is queued, which
    /// does not establish that the server consumed it.
    pub async fn send(&mut self, value: &JsonValue) -> Result<(), SendError> {
        let limit = self.max_message_bytes;
        let message = protojson::input_message(&self.request, value)
            .map_err(Unsent::Value)
            .and_then(|message| {
                bound::check(message.encoded_len(), limit).map_err(Unsent::Bound)?;
                Ok(message)
            });
        let opening = match &self.state {
            InputState::Pending(gate) => Some(gate.take()),
            _ => None,
        };
        match opening {
            // Nothing dispatched: the first value decides dispatch.
            Some(Opening::Pending(launch)) => {
                self.state = InputState::Done;
                return match message {
                    Err(unsent) => {
                        let refusal = Failure::Refused(unsent.refusal());
                        let _ = launch.events.try_send(Event::Failed(refusal));
                        Err(unsent.refused())
                    }
                    Ok(message) => match launch.start(&self.shared, Some(message), false) {
                        Some((messages, closed)) => {
                            self.state = InputState::Open { messages, closed };
                            Ok(())
                        }
                        None => Err(SendError::Ended),
                    },
                };
            }
            // Output demand already dispatched: this is a later value.
            Some(Opening::Opened { messages, closed }) => {
                self.state = InputState::Open { messages, closed };
            }
            Some(Opening::Spent) => {
                self.state = InputState::Done;
                return Err(SendError::Ended);
            }
            None => {}
        }
        if let InputState::Open { messages, .. } = &self.state {
            return match message {
                Ok(message) => messages.send(message).await.map_err(|_| SendError::Ended),
                Err(unsent) => {
                    // The RPC is in flight: no un-dispatch, only cancellation.
                    self.shared.cancel(unsent.cancellation());
                    self.state = InputState::Done;
                    Err(unsent.rejected())
                }
            };
        }
        Err(SendError::Closed)
    }

    /// Close input. With no value sent and nothing dispatched, this dispatches with
    /// zero request messages; otherwise it half-closes.
    pub fn close(&mut self) -> Result<(), SendError> {
        let state = match std::mem::replace(&mut self.state, InputState::Done) {
            InputState::Pending(gate) => match gate.take() {
                Opening::Pending(launch) => {
                    return match launch.start(&self.shared, None, true) {
                        Some(_) => Ok(()),
                        None => Err(SendError::Ended),
                    };
                }
                Opening::Opened { messages, closed } => InputState::Open { messages, closed },
                Opening::Spent => return Err(SendError::Ended),
            },
            state => state,
        };
        match state {
            InputState::Open { messages, closed } => {
                closed.store(true, Ordering::SeqCst);
                drop(messages);
                Ok(())
            }
            _ => Err(SendError::Closed),
        }
    }
}

impl Drop for Inputs {
    fn drop(&mut self) {
        if !matches!(self.state, InputState::Done) {
            self.shared.cancel(LocalFailure::InputAbandoned);
        }
    }
}

/// Lifecycle shared by the handles and the driver.
struct Shared {
    state: Mutex<SharedState>,
}

#[derive(Default)]
struct SharedState {
    /// The first terminal, from the driver or from a cancellation. Never replaced.
    terminal: Option<Event>,
    driver: Option<AbortHandle>,
    stop_request: Option<oneshot::Sender<()>>,
}

impl Shared {
    fn new(stop_request: Option<oneshot::Sender<()>>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SharedState {
                stop_request,
                ..SharedState::default()
            }),
        })
    }
    fn lock(&self) -> MutexGuard<'_, SharedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn launch(&self, driver: impl Future<Output = ()> + Send + 'static) -> bool {
        let mut state = self.lock();
        if state.terminal.is_some() {
            return false;
        }
        state.driver = Some(tokio::spawn(driver).abort_handle());
        true
    }
    /// Record the driver's terminal unless a cancellation came first, then end the
    /// request stream with a reset rather than a half-close.
    fn finish(&self, terminal: Event) {
        let mut state = self.lock();
        state.terminal.get_or_insert(terminal);
        if let Some(stop) = state.stop_request.take() {
            let _ = stop.send(());
        }
    }
    /// Once a terminal is recorded the RPC is over: a late cancellation neither
    /// replaces it nor aborts a driver still delivering outputs received before it.
    fn cancel(&self, reason: LocalFailure) {
        let mut state = self.lock();
        if state.terminal.is_some() {
            return;
        }
        state.terminal = Some(local(reason));
        if let Some(stop) = state.stop_request.take() {
            let _ = stop.send(());
        }
        if let Some(driver) = state.driver.take() {
            driver.abort();
        }
    }
    fn terminal(&self) -> Event {
        self.lock()
            .terminal
            .clone()
            .unwrap_or(local(LocalFailure::Cancelled))
    }
}

/// A request item. `Abort` makes the encoder fail, which resets the HTTP/2 stream:
/// an abandoned or cancelled input side must never look like a half-close.
enum Outgoing {
    Message(DynamicMessage),
    Abort,
}

struct RequestStream {
    messages: mpsc::Receiver<DynamicMessage>,
    closed: Arc<AtomicBool>,
    stop: oneshot::Receiver<()>,
    done: bool,
}

impl Stream for RequestStream {
    type Item = Outgoing;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Outgoing>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        if Pin::new(&mut this.stop).poll(cx).is_ready() {
            this.done = true;
            return Poll::Ready(Some(Outgoing::Abort));
        }
        match this.messages.poll_recv(cx) {
            Poll::Ready(Some(message)) => Poll::Ready(Some(Outgoing::Message(message))),
            Poll::Ready(None) => {
                this.done = true;
                if this.closed.load(Ordering::SeqCst) {
                    Poll::Ready(None)
                } else {
                    Poll::Ready(Some(Outgoing::Abort))
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

async fn drive<S>(target: Target, messages: S, events: mpsc::Sender<Event>, shared: Arc<Shared>)
where
    S: Stream<Item = Outgoing> + Send + 'static,
{
    let Some((deadline, timeout)) = target.budget.at(Instant::now()) else {
        // An attempt's instant has passed: nothing is opened or sent, and the budget
        // is not renewed for the call.
        shared.finish(local(LocalFailure::DeadlineElapsed));
        return;
    };
    let mut request = Request::new(messages);
    // The time left rides as grpc-timeout, and the same instant bounds the RPC locally.
    request.set_timeout(timeout);
    for entry in &target.metadata {
        entry.apply(request.metadata_mut());
    }
    let mut undelivered = None;
    let terminal = exchange(target, request, deadline, &events, &mut undelivered).await;
    // Recorded before the last delivery, so a handle dropped from here on cannot
    // replace it. The caller reads it once this sender drops.
    shared.finish(terminal);
    if let Some(value) = undelivered {
        let _ = events.send(Event::Output(value)).await;
    }
}

/// Every wait on the peer is bounded by `deadline`. A wait on the caller is bounded
/// by the same instant, but on expiry the peer's terminal stands if it has already
/// arrived. `undelivered` then holds the output in hand, which arrived before it.
///
/// A single-response kind never waits on the caller. Its one value is held until the
/// final status and handed over through `undelivered` only on `OK` (§9.2), so no
/// failure ever follows it; any other terminal discards it.
async fn exchange<S>(
    target: Target,
    request: Request<S>,
    deadline: Instant,
    events: &mpsc::Sender<Event>,
    undelivered: &mut Option<JsonValue>,
) -> Event
where
    S: Stream<Item = Outgoing> + Send + 'static,
{
    let single = matches!(target.shape, Shape::Unary | Shape::ClientStreaming);
    // tonic still enforces the bound in both directions; the watch only records
    // whether a response prefix exceeded it (`bound.rs`).
    let (channel, overflow) = bound::watch(target.channel, target.max_message_bytes);
    let mut grpc = Grpc::new(channel)
        .max_decoding_message_size(target.max_message_bytes)
        .max_encoding_message_size(target.max_message_bytes);
    match tokio::time::timeout_at(deadline, grpc.ready()).await {
        Ok(Ok(_)) => {}
        Ok(Err(_)) => return local(LocalFailure::Transport),
        Err(_) => return local(LocalFailure::DeadlineElapsed),
    }
    let call = grpc.streaming(request, target.path, WireCodec);
    let mut responses = match tokio::time::timeout_at(deadline, call).await {
        Ok(Ok(response)) => response.into_inner(),
        // No response body has passed the watch yet, so only the timer can be ours.
        Ok(Err(status)) => return final_status(&status),
        Err(_) => return local(LocalFailure::DeadlineElapsed),
    };
    let mut held = None;
    let mut received = 0;
    loop {
        let Ok(next) = tokio::time::timeout_at(deadline, responses.message()).await else {
            return local(LocalFailure::DeadlineElapsed);
        };
        let wire = match next {
            Ok(Some(wire)) => wire,
            Ok(None) if single && received == 0 => {
                return local(LocalFailure::ResponseCardinality { received });
            }
            Ok(None) => {
                *undelivered = held;
                return Event::Completed;
            }
            Err(status) => return ended(&status, &overflow),
        };
        received += 1;
        if single && received > 1 {
            return local(LocalFailure::ResponseCardinality { received });
        }
        let value = match protojson::json_from_message(&target.response, wire) {
            Ok(value) => value,
            Err(error) => return local(LocalFailure::ResponseDecode(error)),
        };
        if single {
            held = Some(value);
            continue;
        }
        match tokio::time::timeout_at(deadline, events.reserve()).await {
            Ok(Ok(permit)) => permit.send(Event::Output(value)),
            Ok(Err(_)) => return local(LocalFailure::Cancelled),
            Err(_) => {
                return match arrived_terminal(&mut responses, &overflow).await {
                    Some(terminal) => {
                        *undelivered = Some(value);
                        terminal
                    }
                    None => local(LocalFailure::DeadlineElapsed),
                };
            }
        }
    }
}

/// The peer's terminal if it can be read without waiting. A further response
/// message is not read on: past the deadline it is discarded, as at any deadline.
async fn arrived_terminal(responses: &mut Streaming<Bytes>, overflow: &Overflow) -> Option<Event> {
    let mut next = pin!(responses.message());
    match poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx))).await {
        Poll::Ready(Ok(None)) => Some(Event::Completed),
        Poll::Ready(Err(status)) => Some(ended(&status, overflow)),
        Poll::Ready(Ok(Some(_))) | Poll::Pending => None,
    }
}

/// A status tonic yields while reading responses. If the watch recorded a response
/// prefix over the grant's bound, tonic refused that message with a status of its own,
/// whose code a server may also send. Otherwise it is classified as [`final_status`]
/// classifies it. The two local records cannot both be present: tonic's timer covers
/// only the wait for response headers, and the watch sees only body bytes.
fn ended(status: &Status, overflow: &Overflow) -> Event {
    match overflow.get() {
        Some(bound) => local(LocalFailure::ResponseBound(bound)),
        None => final_status(status),
    }
}

/// A non-OK status as the terminal. tonic's own timer for this call's `grpc-timeout`
/// is the local deadline; every other status is the peer's, code only.
fn final_status(status: &Status) -> Event {
    if budget::expired_locally(status) {
        local(LocalFailure::DeadlineElapsed)
    } else {
        Event::Failed(Failure::Status(status.code()))
    }
}

fn local(failure: LocalFailure) -> Event {
    Event::Failed(Failure::Local(failure))
}

/// Requests encode dynamic messages; responses stay wire bytes until the driver
/// decodes them, so a decode failure is distinguishable from a received status.
struct WireCodec;

impl Codec for WireCodec {
    type Encode = Outgoing;
    type Decode = Bytes;
    type Encoder = WireEncoder;
    type Decoder = WireDecoder;

    fn encoder(&mut self) -> WireEncoder {
        WireEncoder
    }
    fn decoder(&mut self) -> WireDecoder {
        WireDecoder
    }
}

struct WireEncoder;

impl Encoder for WireEncoder {
    type Item = Outgoing;
    type Error = Status;

    fn encode(&mut self, item: Outgoing, dst: &mut EncodeBuf<'_>) -> Result<(), Status> {
        match item {
            Outgoing::Message(message) => message
                .encode(dst)
                .map_err(|error| Status::internal(error.to_string())),
            Outgoing::Abort => Err(Status::cancelled("invocation ended locally")),
        }
    }
}

struct WireDecoder;

impl Decoder for WireDecoder {
    type Item = Bytes;
    type Error = Status;

    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> {
        Ok(Some(src.copy_to_bytes(src.remaining())))
    }
}
