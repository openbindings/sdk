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
//! Only a caller who gives up the outputs aborts the driver. An input that ends the call
//! asks the driver to stop, which first takes what has arrived.
//!
//! Server-first bidirectional startup: the undispatched request side sits behind a
//! [`Gate`] that a bidirectional call's [`Outputs`] can also reach. Whichever handle
//! first needs the RPC opens it, exactly once: a first value or `close()` as for
//! client streaming, or an output poll with input open and nothing sent. An output poll
//! dispatches no other shape.
use std::{
    collections::BTreeSet,
    fmt,
    future::{Future, poll_fn},
    pin::{Pin, pin},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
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
    sync::{mpsc, oneshot, watch},
    task::AbortHandle,
    time::{Instant, timeout_at},
};
use tokio_stream::Stream;
use tonic::{
    Request, Status, Streaming,
    client::Grpc,
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder},
    codegen::http::uri::PathAndQuery,
};

use crate::{
    adapt::Adapter,
    bound::{self, End, Observed, PREFIX},
    budget::Budget,
    connect::Dial,
    error::{
        ConnectFailure, Failure, LocalFailure, MessageBound, ReflectionFailure, Refusal,
        ResolveError, SendError, ValueError,
    },
    host::{Grant, Metadata},
    lookup::{self, Lookup, Need},
    protojson,
    resolve::{GrpcBinding, Shape},
};

const INPUT_BUFFER: usize = 1;
const OUTPUT_BUFFER: usize = 1;
/// The most of an answer that waits unread: hyper's receive window for one stream, and one
/// HTTP/2 frame that tonic holds.
const UNREAD: usize = 2 * 1024 * 1024 + 16 * 1024;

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

impl Interaction {
    /// Whether this call may have been sent. Taken before `start`, it outlives the call.
    pub fn sent(&self) -> Sent {
        match self {
            Self::Unary(Unary(target))
            | Self::ServerStreaming(ServerStreaming(target))
            | Self::ClientStreaming(ClientStreaming(target))
            | Self::Bidirectional(Bidirectional(target)) => target.sent.clone(),
        }
    }
}

/// Whether the bound RPC may have left this side, for whoever has to decide if a call that
/// ended badly is safe to make again. It turns true before the request is handed to the
/// HTTP/2 connection, and never back. Reflection is not counted: a server that never got the
/// call may still have been asked for its schema.
#[derive(Clone, Debug, Default)]
pub struct Sent(Arc<AtomicBool>);

impl Sent {
    /// `false` says that the call was not sent, once it is over: a start was refused, the
    /// outputs gave their terminal event or were cancelled, or every handle is dropped.
    /// Before that, it may still be sent.
    pub fn may_have_been_sent(&self) -> bool {
        self.0.load(Ordering::SeqCst)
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
    /// Apply the binding's `input`, unmarshal the result (absence is the empty request
    /// message) and dispatch. An input for which that fails, or whose encoding exceeds the
    /// grant's message bound, is refused before dispatch. If the server first has to be
    /// asked for a type or an extension the input names, that follows this return, and a
    /// refusal then comes from the outputs as [`Failure::Refused`].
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
    dial: Dial,
    path: PathAndQuery,
    request: MessageDescriptor,
    response: MessageDescriptor,
    /// What a message may still need, for a reflected schema.
    request_lookup: Option<Lookup>,
    response_lookup: Option<Lookup>,
    shape: Shape,
    adapter: Adapter,
    budget: Budget,
    metadata: Vec<Metadata>,
    max_message_bytes: usize,
    sent: Sent,
}

pub(crate) fn interaction(
    binding: &GrpcBinding,
    adapter: Adapter,
    dial: Dial,
    grant: &Grant,
    budget: Budget,
) -> Interaction {
    let reflected = binding.reflected.as_ref();
    let target = Target {
        request_lookup: reflected.and_then(|reflected| reflected.request.clone()),
        response_lookup: reflected.and_then(|reflected| reflected.response.clone()),
        dial,
        path: binding.path.clone(),
        request: binding.method.input(),
        response: binding.method.output(),
        shape: binding.shape,
        adapter,
        budget,
        metadata: grant.metadata.clone(),
        max_message_bytes: grant.max_message_bytes,
        sent: Sent::default(),
    };
    match binding.shape {
        Shape::Unary => Interaction::Unary(Unary(target)),
        Shape::ServerStreaming => Interaction::ServerStreaming(ServerStreaming(target)),
        Shape::ClientStreaming => Interaction::ClientStreaming(ClientStreaming(target)),
        Shape::Bidirectional => Interaction::Bidirectional(Bidirectional(target)),
    }
}

fn start_single(target: Target, input: Option<&JsonValue>) -> Result<Outputs, Refusal> {
    let input = (target.adapter.input(input)).map_err(Refusal::Input)?;
    let shared = Shared::new(None);
    let (events_tx, events) = mpsc::channel(OUTPUT_BUFFER);
    // `None` if the server has to be asked first.
    let request = match (&target.request_lookup, input.as_deref()) {
        (Some(lookup), Some(value)) => lookup.ready(&target.request, needed_by(value)),
        _ => Some(target.request.clone()),
    };
    match (request, input) {
        (None, Some(value)) => {
            let value = value.into_owned();
            shared.launch(look_up_and_drive(target, value, events_tx, shared.clone()));
        }
        (request, input) => {
            let request = request.unwrap_or_else(|| target.request.clone());
            let message = message(&request, input.as_deref(), target.max_message_bytes)
                .map_err(|unsent| unsent.refusal())?;
            let messages = tokio_stream::once(Outgoing::Message(message));
            shared.launch(drive(target, messages, events_tx, shared.clone()));
        }
    }
    Ok(Outputs {
        events,
        shared,
        terminal: None,
        gate: None,
    })
}

/// `value` as a message that can be sent. Without one no field is set (GRPC-P-33).
fn message(
    request: &MessageDescriptor,
    value: Option<&JsonValue>,
    limit: usize,
) -> Result<DynamicMessage, Unsent> {
    let message = match value {
        Some(value) => protojson::input_message(request, value),
        None => protojson::no_input(request),
    }
    .map_err(Unsent::Value)?;
    bound::check(message.encoded_len(), limit).map_err(Unsent::Bound)?;
    Ok(message)
}

pub(crate) fn check_input(
    binding: &GrpcBinding,
    adapter: &Adapter,
    input: Option<&JsonValue>,
    grant: &Grant,
) -> Result<(), Refusal> {
    let single = matches!(binding.shape, Shape::Unary | Shape::ServerStreaming);
    if input.is_none() && !single {
        // No value, no message.
        return Ok(());
    }
    let value = adapter.input(input).map_err(Refusal::Input)?;
    let lookup = (binding.reflected.as_ref()).and_then(|reflected| reflected.request.as_ref());
    let request = match (lookup, value.as_deref()) {
        (Some(lookup), Some(value)) => lookup.ready(&binding.method.input(), needed_by(value)),
        _ => Some(binding.method.input()),
    };
    let Some(request) = request else {
        return Ok(());
    };
    message(&request, value.as_deref(), grant.max_message_bytes)
        .map(drop)
        .map_err(|unsent| unsent.refusal())
}

fn needed_by(value: &JsonValue) -> impl Fn(&MessageDescriptor) -> BTreeSet<Need> {
    |request| lookup::needed_by_input(request, value)
}

/// `request` in a schema that has what `value` names, as far as the server has it.
async fn looked_up(
    lookup: &Lookup,
    request: &MessageDescriptor,
    value: &JsonValue,
    deadline: Option<Instant>,
) -> Result<MessageDescriptor, Unsent> {
    match deadline {
        Some(deadline) => lookup.complete(request, deadline, needed_by(value)).await,
        None => Err(ReflectionFailure::DeadlineElapsed.into()),
    }
    .map_err(|error| Unsent::Lookup(Box::new(error)))
}

/// As [`drive`], for a value the server is asked about first. The bound RPC is not open
/// while it is, so a value that cannot be sent is refused.
async fn look_up_and_drive(
    target: Target,
    value: JsonValue,
    events: mpsc::Sender<Event>,
    shared: Arc<Shared>,
) {
    let message = match &target.request_lookup {
        Some(lookup) => {
            let deadline = shared.deadline(target.budget);
            looked_up(lookup, &target.request, &value, deadline)
                .await
                .and_then(|request| message(&request, Some(&value), target.max_message_bytes))
        }
        None => message(&target.request, Some(&value), target.max_message_bytes),
    };
    match message {
        Ok(message) => {
            let messages = tokio_stream::once(Outgoing::Message(message));
            drive(target, messages, events, shared).await;
        }
        Err(unsent) => shared.finish(refused(unsent.refusal())),
    }
}

/// `on_demand`: the outputs may open the RPC (bidirectional only).
fn start_streaming(target: Target, on_demand: bool) -> (Inputs, Outputs) {
    let (stop_tx, stop) = oneshot::channel();
    let shared = Shared::new(Some(stop_tx));
    let (events_tx, events) = mpsc::channel(OUTPUT_BUFFER);
    let request = target.request.clone();
    let lookup = target.request_lookup.clone();
    let adapter = target.adapter.clone();
    let budget = target.budget;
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
        lookup,
        adapter,
        budget,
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
/// end input; dropping it unclosed cancels the RPC instead of half-closing. When a value that
/// cannot be sent, or that drop, ends the call, the outputs first give the values that had
/// arrived, and then the server's own end if its answer was complete.
pub struct Inputs {
    request: MessageDescriptor,
    lookup: Option<Lookup>,
    adapter: Adapter,
    budget: Budget,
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

/// Why an input value is not sent: it does not unmarshal, its encoding exceeds the grant's
/// message bound, or the server could not be asked what it needs. All are decided before
/// the value is queued.
enum Unsent {
    Value(ValueError),
    Bound(MessageBound),
    Lookup(Box<ResolveError>),
}

impl Unsent {
    /// As the first value: nothing is dispatched.
    fn refusal(&self) -> Refusal {
        match self {
            // No judgment of the value.
            _ if self.is_late() => Refusal::DeadlineElapsed,
            Self::Value(error) => Refusal::Input(error.clone()),
            Self::Bound(bound) => Refusal::InputBound(*bound),
            Self::Lookup(error) => Refusal::InputLookup(error.clone()),
        }
    }
    /// Whether the deadline passed while the server was asked.
    fn is_late(&self) -> bool {
        let late = ResolveError::Reflection(ReflectionFailure::DeadlineElapsed);
        matches!(self, Self::Lookup(error) if **error == late)
    }
    fn refused(self) -> SendError {
        match self {
            Self::Value(error) => SendError::Refused(error),
            Self::Bound(bound) => SendError::RefusedBound(bound),
            Self::Lookup(error) => SendError::RefusedLookup(error),
        }
    }
    /// As a later value: the RPC in flight is cancelled.
    fn cancellation(&self) -> LocalFailure {
        match self {
            _ if self.is_late() => LocalFailure::DeadlineElapsed,
            Self::Value(error) => LocalFailure::InputRejected(error.clone()),
            Self::Bound(bound) => LocalFailure::InputBound(*bound),
            Self::Lookup(error) => LocalFailure::InputLookup(error.clone()),
        }
    }
    fn rejected(self) -> SendError {
        match self {
            Self::Value(error) => SendError::Rejected(error),
            Self::Bound(bound) => SendError::RejectedBound(bound),
            Self::Lookup(error) => SendError::RejectedLookup(error),
        }
    }
}

impl Inputs {
    /// Apply the binding's `input` to one value, unmarshal and send it. Returns once the
    /// value is queued, which does not establish that the server consumed it. If the value
    /// names a type or an extension the reflected schema lacks, the server is asked for it
    /// first, within the call's deadline, which then runs from here if nothing was
    /// dispatched before.
    pub async fn send(&mut self, value: &JsonValue) -> Result<(), SendError> {
        if matches!(self.state, InputState::Done) {
            return Err(SendError::Closed);
        }
        let value = self.adapter.input(Some(value)).map_err(Unsent::Value);
        let request = match (&self.lookup, &value) {
            (Some(lookup), Ok(Some(value))) => {
                match lookup.ready(&self.request, needed_by(value)) {
                    Some(request) => Ok(request),
                    None => {
                        let deadline = self.shared.deadline(self.budget);
                        tokio::select! {
                            request = looked_up(lookup, &self.request, value, deadline) => request,
                            // Nobody waits for the answer any more.
                            () = self.shared.over() => return Err(SendError::Ended),
                        }
                    }
                }
            }
            _ => Ok(self.request.clone()),
        };
        let message = value.and_then(|value| {
            let value = value.as_deref();
            request.and_then(|request| message(&request, value, self.max_message_bytes))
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
                        let _ = launch.events.try_send(refused(unsent.refusal()));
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
                // The driver may not have stopped yet.
                Ok(_) if *self.shared.over.borrow() => Err(SendError::Ended),
                Ok(message) => messages.send(message).await.map_err(|_| SendError::Ended),
                Err(unsent) => {
                    // Dispatched. Whether the RPC is open yet, the driver knows.
                    self.shared.give_up(unsent.cancellation());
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
            self.shared.give_up(LocalFailure::InputAbandoned);
        }
    }
}

/// Lifecycle shared by the handles and the driver.
struct Shared {
    state: Mutex<SharedState>,
    /// The one instant that bounds the invocation, fixed by whatever first needs it.
    /// `None` if it had passed by then.
    deadline: OnceLock<Option<Instant>>,
    /// Whether the RPC is over: a terminal is recorded, or waits for what had arrived.
    over: watch::Sender<bool>,
    /// Why the input ends the call, for the driver.
    given_up: watch::Sender<Option<LocalFailure>>,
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
            deadline: OnceLock::new(),
            over: watch::Sender::new(false),
            given_up: watch::Sender::new(None),
        })
    }
    /// The invocation's instant, or `None` once it has passed.
    fn deadline(&self, budget: Budget) -> Option<Instant> {
        let now = Instant::now();
        (self.deadline)
            .get_or_init(|| budget.at(now).map(|(deadline, _)| deadline))
            .filter(|deadline| *deadline > now)
    }
    /// Once the RPC is over.
    async fn over(&self) {
        // The sender is `self`, so waiting ends only with the value.
        let _ = self.over.subscribe().wait_for(|over| *over).await;
    }
    /// The input ends the call for `reason`. What had arrived by then is the caller's
    /// (GRPC-P-47, GRPC-P-52), so the driver ends it, without waiting for the server.
    fn give_up(&self, reason: LocalFailure) {
        if self.lock().driver.is_none() {
            // Nothing dispatched.
            return self.cancel(reason);
        }
        self.given_up.send_replace(Some(reason));
    }
    /// Once the input ends the call: why.
    async fn given_up(&self) -> LocalFailure {
        let mut given_up = self.given_up.subscribe();
        // The sender is `self`, so waiting ends only with a reason.
        let reason = given_up.wait_for(Option::is_some).await;
        (reason.ok())
            .and_then(|reason| reason.clone())
            .unwrap_or(LocalFailure::InputAbandoned)
    }
    /// Why the call goes no further, if it does not.
    fn stopped(&self, deadline: Instant) -> Option<LocalFailure> {
        let late = || (Instant::now() >= deadline).then_some(LocalFailure::DeadlineElapsed);
        self.given_up.borrow().clone().or_else(late)
    }
    /// `step`, or why the call goes no further if that comes first.
    async fn within<T>(
        &self,
        deadline: Instant,
        step: impl Future<Output = T>,
    ) -> Result<T, LocalFailure> {
        let step = async {
            tokio::select! {
                // What is there is taken.
                biased;
                done = step => Ok(done),
                reason = self.given_up() => Err(reason),
            }
        };
        (timeout_at(deadline, step).await).unwrap_or(Err(LocalFailure::DeadlineElapsed))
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
    /// End the request stream with a reset rather than a half-close. The driver does so only
    /// once it reads no more: our reset could take the place of the server's end.
    fn stop_request(&self) {
        if let Some(stop) = self.lock().stop_request.take() {
            let _ = stop.send(());
        }
    }
    /// Mark the call as sent, unless it has ended. A cancellation holds the same lock, so
    /// one that came first keeps the call from being sent, and what [`Sent`] says after it
    /// stays so. Aborting the driver alone would let a step that is running go on to send.
    fn sends(&self, sent: &Sent) -> bool {
        let state = self.lock();
        let goes_on = state.terminal.is_none();
        if goes_on {
            sent.0.store(true, Ordering::SeqCst);
        }
        goes_on
    }
    /// The RPC is over, and takes no more input. Its terminal waits for what had arrived.
    fn close(&self) {
        self.over.send_replace(true);
        self.stop_request();
    }
    /// Record the driver's terminal unless a cancellation came first.
    fn finish(&self, terminal: Event) {
        self.lock().terminal.get_or_insert(terminal);
        self.close();
    }
    /// Once a terminal is recorded the RPC is over: a late cancellation neither
    /// replaces it nor aborts a driver still delivering outputs received before it.
    fn cancel(&self, reason: LocalFailure) {
        let mut state = self.lock();
        if state.terminal.is_some() {
            return;
        }
        state.terminal = Some(local(reason));
        self.over.send_replace(true);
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

/// What had arrived when the driver stopped. The caller gets it before the terminal.
#[derive(Default)]
struct Undelivered {
    value: Option<JsonValue>,
    /// The messages after it, still to be read.
    messages: Vec<Bytes>,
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
            Poll::Ready(None) if this.closed.load(Ordering::SeqCst) => {
                this.done = true;
                Poll::Ready(None)
            }
            // Gone unclosed: `stop` follows, once the driver has read what arrived.
            Poll::Ready(None) => Poll::Pending,
            Poll::Pending => Poll::Pending,
        }
    }
}

async fn drive<S>(mut target: Target, messages: S, events: mpsc::Sender<Event>, shared: Arc<Shared>)
where
    S: Stream<Item = Outgoing> + Send + 'static,
{
    let Some(deadline) = shared.deadline(target.budget) else {
        // The instant has passed: nothing is opened or sent, and the budget is not
        // renewed for the call.
        shared.finish(refused(Refusal::DeadlineElapsed));
        return;
    };
    let mut undelivered = Undelivered::default();
    let mut terminal = exchange(
        &mut target,
        messages,
        deadline,
        &events,
        &shared,
        &mut undelivered,
    )
    .await;
    shared.close();
    let mut value = undelivered.value;
    // Each is read when the caller has room for the value before it. All of them at once could
    // take minutes, in which the caller sees nothing and the deadline has long passed.
    for wire in undelivered.messages {
        if let Some(value) = value.take()
            && events.send(Event::Output(value)).await.is_err()
        {
            return;
        }
        match read(&target, wire, deadline).await {
            Ok(read) => value = read,
            Err(failure) => {
                // No time to ask the server what this message needs. A reason of this
                // side's that ended the call before stays the reason.
                let late = failure == LocalFailure::DeadlineElapsed;
                if !(late && matches!(terminal, Event::Failed(Failure::Local(_)))) {
                    terminal = local(failure);
                }
                break;
            }
        }
    }
    // Recorded before the last delivery, so a handle dropped from here on cannot
    // replace it. The caller reads it once this sender drops.
    shared.finish(terminal);
    if let Some(value) = value {
        let _ = events.send(Event::Output(value)).await;
    }
}

/// Connects, sends the one RPC and reads it to its end. The connection is this RPC's
/// alone and is given up on return, before the last value waits for the caller.
///
/// Every wait is bounded by `deadline`, and ends when the input ends the call. What has
/// arrived by then stands: every whole message as a value (GRPC-P-47), and the status if the
/// answer is complete (GRPC-P-52). `undelivered` then holds the outputs the caller has yet to
/// take, which precede the terminal.
///
/// A single-response kind never waits on the caller. Its message is held until the final
/// status and is read only on `OK` (GRPC-P-46, GRPC-P-47), so no failure ever follows its
/// value, and any other status decides whatever the message was.
async fn exchange<S>(
    target: &mut Target,
    messages: S,
    deadline: Instant,
    events: &mpsc::Sender<Event>,
    shared: &Shared,
    undelivered: &mut Undelivered,
) -> Event
where
    S: Stream<Item = Outgoing> + Send + 'static,
{
    let single = matches!(target.shape, Shape::Unary | Shape::ClientStreaming);
    let connection = match shared.within(deadline, target.dial.connect()).await {
        Ok(Ok(connection)) => connection,
        Ok(Err(why)) => return refused(Refusal::NotConnected(why)),
        Err(reason) => return unopened(reason),
    };
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return refused(Refusal::DeadlineElapsed);
    }
    let mut request = Request::new(messages);
    // The time left rides as grpc-timeout, and the same instant bounds the RPC locally.
    request.set_timeout(left);
    for entry in &target.metadata {
        entry.apply(request.metadata_mut());
    }
    // tonic still enforces the bound in both directions; the watch records what the
    // server sent, which alone says how the RPC ended (`bound.rs`).
    let (transport, observed) =
        bound::watch(connection.requests(), target.max_message_bytes, single);
    let mut grpc = Grpc::with_origin(transport, target.dial.origin())
        .max_decoding_message_size(target.max_message_bytes)
        .max_encoding_message_size(target.max_message_bytes);
    match shared.within(deadline, grpc.ready()).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return refused(Refusal::NotConnected(ConnectFailure::Closed)),
        Err(reason) => return unopened(reason),
    }
    if let Some(reason) = shared.stopped(deadline) {
        return unopened(reason);
    }
    if !shared.sends(&target.sent) {
        return local(LocalFailure::Cancelled);
    }
    let call = grpc.streaming(request, target.path.clone(), WireCodec);
    let mut responses = match shared.within(deadline, call).await {
        Ok(Ok(response)) => {
            target.adapter.headers(response.metadata().as_ref());
            response.into_inner()
        }
        Ok(Err(_)) => return ended(observed.failure(0)),
        Err(reason) => return local(reason),
    };
    let mut held = None;
    let mut received = 0;
    // How the answer ended, or why this side reads no more of it.
    let end = loop {
        if let Some(reason) = shared.stopped(deadline) {
            break Err(reason);
        }
        let wire = match shared.within(deadline, responses.message()).await {
            Ok(Ok(Some(wire))) => wire,
            Ok(Ok(None)) => break Ok(observed.end(received)),
            Ok(Err(_)) => break Ok(observed.failure(received)),
            Err(reason) => break Err(reason),
        };
        received += 1;
        if single {
            // Further messages are only counted.
            held.get_or_insert(wire);
            continue;
        }
        let value = match shared
            .within(deadline, read(target, wire.clone(), deadline))
            .await
        {
            Ok(Ok(Some(value))) => value,
            // The binding's `output` gives none for this message (GRPC-P-70).
            Ok(Ok(None)) => continue,
            Ok(Err(failure)) => return local(failure),
            Err(reason) => {
                undelivered.messages.push(wire);
                break Err(reason);
            }
        };
        match shared.within(deadline, events.reserve()).await {
            Ok(Ok(permit)) => permit.send(Event::Output(value)),
            Ok(Err(_)) => return local(LocalFailure::Cancelled),
            Err(reason) => {
                undelivered.value = Some(value);
                break Err(reason);
            }
        }
    };
    let end = match end {
        Ok(end) => end,
        Err(reason) => {
            let (rest, end) = arrived(&mut responses, &observed, received).await;
            received += rest.len();
            if single {
                held = held.or(rest.into_iter().next());
            } else {
                undelivered.messages.extend(rest);
            }
            match end {
                Some(end) => end,
                None => return local(reason),
            }
        }
    };
    if !single || end != End::Completed {
        return ended(end);
    }
    let (Some(wire), 1) = (held, received) else {
        return local(LocalFailure::ResponseCardinality { received });
    };
    undelivered.messages.push(wire);
    Event::Completed
}

/// The output value of a response message, if the binding gives one for it. The server is
/// asked first for what the schema lacks.
async fn read(
    target: &Target,
    wire: Bytes,
    deadline: Instant,
) -> Result<Option<JsonValue>, LocalFailure> {
    let response = match &target.response_lookup {
        None => target.response.clone(),
        Some(lookup) => {
            let needs = |response: &_| lookup::needed_by_response(response, &wire);
            match lookup.complete(&target.response, deadline, needs).await {
                Ok(response) => response,
                Err(ResolveError::Reflection(ReflectionFailure::DeadlineElapsed)) => {
                    return Err(LocalFailure::DeadlineElapsed);
                }
                Err(error) => return Err(LocalFailure::ResponseLookup(Box::new(error))),
            }
        }
    };
    let value = protojson::json_from_message(&response, wire)
        .and_then(|value| target.adapter.output(value))
        .map_err(LocalFailure::ResponseDecode)?;
    if target.adapter.has_output() {
        // An evaluation holds the thread. A cancellation gets its turn between two.
        tokio::task::yield_now().await;
    }
    Ok(value)
}

/// What can be read of the answer without waiting: its whole messages, and how it ended,
/// or `None` if it is not complete. More than [`UNREAD`] cannot have arrived.
async fn arrived(
    responses: &mut Streaming<Bytes>,
    observed: &Observed,
    received: usize,
) -> (Vec<Bytes>, Option<End>) {
    let mut rest = Vec::new();
    let mut size = 0;
    loop {
        // Outside tokio's budget, which could make an answer that is here look late.
        let mut next = pin!(tokio::task::unconstrained(responses.message()));
        let next = poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx))).await;
        let received = received + rest.len();
        match next {
            Poll::Ready(Ok(Some(wire))) => {
                size += PREFIX + wire.len();
                rest.push(wire);
                if size > UNREAD {
                    return (rest, None);
                }
            }
            Poll::Ready(Ok(None)) => return (rest, Some(observed.end(received))),
            Poll::Ready(Err(_)) => return (rest, Some(observed.failure(received))),
            Poll::Pending => return (rest, None),
        }
    }
}

/// How the response ended, as the terminal. Only what the server sent is its status.
fn ended(end: End) -> Event {
    match end {
        End::Completed => Event::Completed,
        End::Status(code, message) => Event::Failed(Failure::Status { code, message }),
        End::NoStatus(why) => Event::Failed(Failure::NoStatus(why)),
        End::Bound(bound) => local(LocalFailure::ResponseBound(bound)),
        End::Compressed => local(LocalFailure::ResponseCompressed),
        End::Malformed => local(LocalFailure::ResponseMalformed),
    }
}

/// How an invocation ends that opened no RPC.
fn refused(refusal: Refusal) -> Event {
    Event::Failed(Failure::Refused(refusal))
}

/// As [`refused`], for what stopped the call: a value that cannot be sent refuses it as long
/// as the RPC is not open (GRPC-P-41).
fn unopened(reason: LocalFailure) -> Event {
    refused(match reason {
        LocalFailure::DeadlineElapsed => Refusal::DeadlineElapsed,
        LocalFailure::InputRejected(error) => Refusal::Input(error),
        LocalFailure::InputBound(bound) => Refusal::InputBound(bound),
        LocalFailure::InputLookup(error) => Refusal::InputLookup(error),
        reason => return local(reason),
    })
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::descriptor;

    /// What [`Sent`] says once the call is given up has to stay so, whatever the driver was
    /// about to do.
    #[test]
    fn a_call_given_up_first_is_not_sent_any_more() {
        for given_up in [false, true] {
            let (shared, sent) = (Shared::new(None), Sent::default());
            if given_up {
                shared.cancel(LocalFailure::Cancelled);
            }
            assert_eq!(shared.sends(&sent), !given_up);
            assert_eq!(sent.may_have_been_sent(), !given_up);
        }
    }

    /// Once the call is over a value is not taken any more, though what had arrived still waits
    /// for the caller and the library still holds the request.
    #[tokio::test]
    async fn a_call_that_is_over_takes_no_value_before_its_terminal() {
        let pool = descriptor::pool_of_text("syntax = \"proto3\"; message M {}").expect("a file");
        let empty = JsonValue::parse(b"{}").expect("JSON");
        for over in [false, true] {
            let (messages, _held) = mpsc::channel(1);
            let shared = Shared::new(None);
            let mut inputs = Inputs {
                request: pool.get_message_by_name("M").expect("declared"),
                lookup: None,
                adapter: Adapter::default(),
                budget: Budget::FromDispatch(Duration::from_secs(60)),
                max_message_bytes: 1024,
                state: InputState::Open {
                    messages,
                    closed: Arc::default(),
                },
                shared: shared.clone(),
            };
            if over {
                shared.close();
            }
            assert!(shared.lock().terminal.is_none());
            let sent = inputs.send(&empty).await;
            assert_eq!(sent, if over { Err(SendError::Ended) } else { Ok(()) });
        }
    }

    /// A server that sees the end of the input takes it for complete, so an input dropped
    /// unclosed never ends: it waits for the driver, and then aborts.
    #[tokio::test]
    async fn only_a_closed_input_ends_the_request() {
        for closes in [false, true] {
            let (sender, messages) = mpsc::channel(1);
            let (stop, stopped) = oneshot::channel();
            let mut request = pin!(RequestStream {
                messages,
                closed: Arc::new(AtomicBool::new(closes)),
                stop: stopped,
                done: false,
            });
            drop(sender);
            let first = poll_fn(|cx| Poll::Ready(request.as_mut().poll_next(cx))).await;
            if closes {
                assert!(matches!(first, Poll::Ready(None)));
                continue;
            }
            assert!(first.is_pending());
            stop.send(()).expect("the request waits");
            let last = poll_fn(|cx| request.as_mut().poll_next(cx)).await;
            assert!(matches!(last, Some(Outgoing::Abort)));
        }
    }
}
