//! Bounded channels with a single caller-owned output driver. Provider handles
//! exchange exact values with the caller.
pub(crate) mod driver;
mod policy;
mod signal;
pub(crate) mod terminal;
#[cfg(test)]
mod tests;
use self::policy::POLL_CREDITS;
use self::signal::{Signal, Waiter};
use self::terminal::Closer;
use crate::{
    CancellationToken, InvocationError,
    boundary::{BoundaryFailure, refused},
};
use futures_core::Stream;
use openbindings::JsonValue;
use std::{
    collections::VecDeque,
    error::Error,
    fmt,
    future::{Future, poll_fn},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

type Outcome = Result<(), InvocationError>;

/// Queue capacities, optional value admission policy and error encoding budget.
/// Start from `Default` and set the fields to change; later versions may add limits.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct InvocationLimits {
    /// Accepted inputs awaiting provider delivery.
    pub input_capacity: usize,
    /// Committed outputs awaiting the caller, plus at most one pending emission.
    pub output_capacity: usize,
    /// Optional maximum token bytes for each input or output value; no cap by default.
    /// Values are already parsed when this is checked. This policy does not bound
    /// parsing allocations or retained parent arenas; JSON parsing has its own limits.
    pub max_value_bytes: Option<usize>,
    /// Maximum encoded terminal error or advisory challenge bytes. An error over
    /// this limit becomes `ERR_EXECUTION_FAILED`, so a refusal that large no longer
    /// tells the caller that nothing was done.
    pub max_error_bytes: usize,
}
impl Default for InvocationLimits {
    fn default() -> Self {
        Self {
            input_capacity: policy::INPUT_CAPACITY,
            output_capacity: policy::OUTPUT_CAPACITY,
            max_value_bytes: policy::VALUE_BYTES,
            max_error_bytes: policy::ERROR_BYTES,
        }
    }
}
/// Invalid finite handoff policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitError;
impl fmt::Display for LimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "capacities must be positive; terminal limit must be at least {} bytes",
            policy::MIN_ERROR_BYTES
        )
    }
}
impl std::error::Error for LimitError {}
impl InvocationLimits {
    pub(crate) fn validate(self) -> Result<Self, LimitError> {
        if self.input_capacity < policy::MIN_CAPACITY
            || self.output_capacity < policy::MIN_CAPACITY
            || self.max_error_bytes < policy::MIN_ERROR_BYTES
        {
            Err(LimitError)
        } else {
            Ok(self)
        }
    }
}
/// Local caller submission result. The output terminal remains authoritative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriteError {
    /// No further input can be accepted.
    Closed,
    /// This value exceeds the configured token-byte allowance.
    ValueTooLarge,
}
impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "input is closed",
            Self::ValueTooLarge => "value exceeds the handoff byte limit",
        })
    }
}
impl std::error::Error for WriteError {}

/// The caller-visible ordered events of one invocation.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum OutputEvent {
    /// One caller-facing value. Delivery makes no claim about schema
    /// satisfaction or eventual completion.
    Output(JsonValue),
    /// The provider declined further input while output may continue.
    InputClosed,
    /// Normal terminal completion. No event follows it.
    Complete,
    /// Unsuccessful terminal completion. Earlier values are not retracted.
    Error(InvocationError),
}

/// An ordered invocation frame and the selected binding on the first operation frame.
pub struct OutputFrame {
    /// The key selected by an operation invoker, present only on its first frame.
    pub binding: Option<String>,
    /// The output, input closure or terminal outcome carried by the frame.
    pub event: OutputEvent,
}
impl fmt::Debug for OutputFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputFrame")
            .field("binding_present", &self.binding.is_some())
            .field("event", &self.event)
            .finish()
    }
}

struct State {
    input: VecDeque<JsonValue>,
    undelivered_inputs: usize,
    output: VecDeque<JsonValue>,
    caller_closed: bool,
    provider_closed: bool,
    // Number of earlier values still ahead of the one pending notice.
    before_input_closed: Option<usize>,
    terminal: Option<Outcome>,
    diagnostic: Option<Arc<dyn Error + Send + Sync + 'static>>,
    finding: Option<BoundaryFailure>,
    emitted: bool,
    credits: usize,
    active_poll: bool,
    yield_notified: bool,
}
pub(crate) struct Shared {
    state: Mutex<State>,
    signal: Arc<Signal>,
    provider_read: Arc<Signal>,
    provider_write: Arc<Signal>,
    local: CancellationToken,
    limits: InvocationLimits,
}
struct PollEpoch(Arc<Shared>);
impl Drop for PollEpoch {
    fn drop(&mut self) {
        self.0.end_poll();
    }
}
impl Shared {
    pub(crate) fn new(limits: InvocationLimits) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                input: VecDeque::new(),
                undelivered_inputs: 0,
                output: VecDeque::new(),
                caller_closed: false,
                provider_closed: false,
                before_input_closed: None,
                terminal: None,
                diagnostic: None,
                finding: None,
                emitted: false,
                credits: POLL_CREDITS,
                active_poll: false,
                yield_notified: false,
            }),
            signal: Arc::default(),
            provider_read: Arc::default(),
            provider_write: Arc::default(),
            local: CancellationToken::new(),
            limits,
        })
    }
    pub(crate) fn control(&self) -> CancellationToken {
        self.local.clone()
    }
    pub(crate) fn outcome(&self) -> Option<Outcome> {
        self.state.lock().unwrap().terminal.clone()
    }
    fn report_diagnostic(&self, diagnostic: Arc<dyn Error + Send + Sync + 'static>) {
        let previous = {
            let mut state = self.state.lock().unwrap();
            if state.terminal.is_some() {
                return;
            }
            state.diagnostic.replace(diagnostic)
        };
        // The provider's destructor may call back into this attempt.
        drop(previous);
    }
    pub(crate) fn record_finding(&self, finding: BoundaryFailure) {
        let mut state = self.state.lock().unwrap();
        if state.terminal.is_none() {
            state.finding.get_or_insert(finding);
        }
    }
    fn notify(&self) {
        self.provider_read.notify();
        self.provider_write.notify();
        self.signal.notify();
    }
    fn finish_locked(state: &mut State, outcome: Outcome) -> VecDeque<JsonValue> {
        state.terminal = Some(outcome);
        Self::close_locked(state, Closer::Settlement)
    }
    /// Returns the discarded values, so they are dropped outside the lock.
    fn close_locked(state: &mut State, by: Closer) -> VecDeque<JsonValue> {
        let closing = terminal::close(by, state.provider_closed);
        match by {
            Closer::Caller => state.caller_closed = true,
            Closer::Provider | Closer::Settlement => state.provider_closed = true,
        }
        if closing.notice {
            state.before_input_closed = Some(state.output.len());
        }
        if closing.discard {
            std::mem::take(&mut state.input)
        } else {
            VecDeque::new()
        }
    }
    pub(crate) fn settle(&self, outcome: Outcome) -> bool {
        // A settled invocation keeps its terminal. Dropping a completed
        // invocation offers a cancellation; do not encode one to discard it.
        if self.state.lock().unwrap().terminal.is_some() {
            return false;
        }
        let error = outcome.as_ref().err();
        let oversized = error.is_some_and(|error| !error.fits_handoff(self.limits.max_error_bytes));
        let released = {
            use terminal::Action;
            let mut state = self.state.lock().unwrap();
            let late = error.is_some_and(|error| {
                terminal::forbidden_challenges(state.emitted).contains(&error.code())
            });
            let result = match terminal::action(state.terminal.is_some(), oversized, late) {
                Action::PreserveSettled => return false,
                Action::Refuse(refusal) => {
                    let (finding, error) = refused(refusal);
                    state.finding.get_or_insert(finding);
                    Err(error)
                }
                Action::Pass => outcome,
            };
            Self::finish_locked(&mut state, result)
        };
        self.announce_terminal(released);
        true
    }
    fn announce_terminal(&self, released: VecDeque<JsonValue>) {
        drop(released);
        self.local.cancel();
        self.notify();
    }
    /// The caller's handle is gone. Input that is still open broke off, which is
    /// never the end of input, so the attempt is cancelled. One lock covers the
    /// check and the terminal: a provider sees open input or a cancelled call.
    fn abandon_input(&self) {
        let released = {
            let mut state = self.state.lock().unwrap();
            // Every terminal also closes provider input.
            if state.caller_closed || state.provider_closed {
                return;
            }
            Self::finish_locked(&mut state, Err(InvocationError::cancelled()))
        };
        self.announce_terminal(released);
    }
    fn close_input(&self, by: Closer) {
        let released = Self::close_locked(&mut self.state.lock().unwrap(), by);
        drop(released);
        self.notify();
    }
    fn begin_poll(self: &Arc<Self>) -> PollEpoch {
        // Establish cleanup before any callback can unwind from credit renewal.
        let epoch = PollEpoch(self.clone());
        let wake = {
            let mut state = self.state.lock().unwrap();
            let wake = state.credits == 0;
            state.credits = POLL_CREDITS;
            state.active_poll = true;
            state.yield_notified = false;
            wake
        };
        if wake {
            self.provider_read.notify();
            self.provider_write.notify();
        }
        epoch
    }
    fn end_poll(&self) {
        let wake = {
            let mut state = self.state.lock().unwrap();
            state.active_poll = false;
            state.terminal.is_some()
        };
        if wake {
            self.provider_read.notify();
            self.provider_write.notify();
        }
    }
    // Call only when an I/O operation can make progress or return Ready. An
    // already blocked poll must not consume credits and invent a busy wake loop.
    fn credit(state: &mut State) -> (bool, bool) {
        if state.terminal.is_some() {
            (!state.active_poll, false)
        } else if state.credits > 0 {
            state.credits -= 1;
            (true, false)
        } else {
            (false, !std::mem::replace(&mut state.yield_notified, true))
        }
    }
}

/// A lazy invocation. The output half alone drives provider work.
/// Dropping an unused invocation leaves the provider unstarted.
///
/// ```compile_fail
/// #![deny(unused_must_use)]
/// use openbindings_invocation::{CancellationToken, Invocation, InvocationLimits};
/// Invocation::new(InvocationLimits::default(), CancellationToken::new(), |_, _| async {
///     Ok(())
/// }).unwrap();
/// ```
///
/// Explicitly dropping an invocation is allowed, for example when abandoning an
/// attempt before it starts.
///
/// ```
/// #![deny(unused_must_use)]
/// use openbindings_invocation::{CancellationToken, Invocation, InvocationLimits};
/// let invocation = Invocation::new(
///     InvocationLimits::default(), CancellationToken::new(), |_, _| async { Ok(()) },
/// ).unwrap();
/// drop(invocation);
/// ```
#[must_use = "invocations are lazy; provider work does not run unless the output is polled"]
pub struct Invocation<F: Future<Output = Outcome>> {
    input: InvocationInput,
    output: InvocationOutput<F>,
}
impl<F: Future<Output = Outcome>> fmt::Debug for Invocation<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invocation").finish_non_exhaustive()
    }
}
impl<F: Future<Output = Outcome>> Invocation<F> {
    pub(crate) fn from_parts(shared: Arc<Shared>, future: F) -> Self {
        Self {
            input: InvocationInput {
                shared: shared.clone(),
            },
            output: InvocationOutput {
                waiter: Waiter::new(shared.signal.clone()),
                shared,
                future: Some(Box::pin(future)),
                exhausted: false,
                selected_binding: None,
            },
        }
    }
    /// Build a lazy invocation from caller-selected limits and provider work.
    /// The closure is called only when output is polled, with connected I/O and
    /// an attempt-local cancellation token. Cancellation, drop, backpressure and
    /// terminal framing use the SDK lifecycle. No async runtime is started.
    ///
    /// Operation invokers resolve bindings before relaying caller-facing values.
    /// Evaluate operation schemas separately when needed. This constructor
    /// permits operation-owned error codes. Binding hooks have stricter checks.
    /// # Errors
    /// Rejects invalid handoff limits before constructing provider work.
    pub fn new(
        limits: InvocationLimits,
        control: CancellationToken,
        start: impl FnOnce(ProviderIo, CancellationToken) -> F,
    ) -> Result<Invocation<impl Future<Output = Outcome>>, LimitError> {
        let shared = Shared::new(limits.validate()?);
        let local = shared.control();
        let io = ProviderIo::new(shared.clone());
        let future = driver::drive(
            move || Ok(start(io, local)),
            control,
            shared.clone(),
            |result, _| result,
        );
        Ok(Invocation::from_parts(shared, future))
    }
    /// Name the binding a third-party operation invoker selected for this attempt.
    /// The key is delivered once, on the first output frame. An empty string is
    /// no binding key: it is ignored and keeps a key named before.
    pub fn with_selected_binding(mut self, binding: String) -> Self {
        if crate::roles::binding_key_allowed(binding.is_empty()) {
            self.output.selected_binding = Some(binding);
        }
        self
    }
    /// Split the bounded input owner from the provider-driving output owner.
    /// Poll both halves concurrently in the caller's chosen runtime. To send no
    /// value, still bind the input half and [close](InvocationInput::close) it:
    /// `let (_, output)` drops it at once, which cancels the call.
    pub fn split(self) -> (InvocationInput, InvocationOutput<F>) {
        (self.input, self.output)
    }
    /// Observe completion or cancel this attempt independently of either half.
    pub fn control(&self) -> InvocationControl {
        self.output.control()
    }
}

/// Cancellation and terminal observation for one attempt; it never drives work.
#[derive(Clone)]
pub struct InvocationControl {
    shared: Arc<Shared>,
}
impl fmt::Debug for InvocationControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvocationControl").finish_non_exhaustive()
    }
}
impl InvocationControl {
    /// Select cancellation if the attempt is still unsettled. No rollback claim.
    /// The provider future is never polled again and is dropped at the output
    /// handle's next poll or when that handle is dropped.
    pub fn cancel(&self) {
        self.shared.settle(Err(InvocationError::cancelled()));
    }
    /// Owned terminal snapshot; queued output may still precede its event.
    pub fn outcome(&self) -> Option<Outcome> {
        self.shared.outcome()
    }
    /// Accepted input values that were never returned to the provider by a
    /// receive operation. `None` until the invocation ends; then a stable count,
    /// including values released by provider closure, failure or cancellation.
    /// Delivery does not establish that the provider processed a value.
    pub fn undelivered_inputs(&self) -> Option<usize> {
        let state = self.shared.state.lock().unwrap();
        state.terminal.as_ref().map(|_| state.undelivered_inputs)
    }
    /// Local value-free admission or provider boundary evidence.
    pub fn boundary_failure(&self) -> Option<BoundaryFailure> {
        self.shared.state.lock().unwrap().finding.clone()
    }
    /// The latest diagnostic the provider reported for this attempt, or `None`.
    /// It is available as soon as reported and stays readable after the terminal.
    /// Use `downcast_ref` to read the kind's type and [`Error::source`] for its cause.
    pub fn diagnostic(&self) -> Option<Arc<dyn Error + Send + Sync + 'static>> {
        self.shared.state.lock().unwrap().diagnostic.clone()
    }
}

/// Sole caller input owner. This type carries no provider future.
///
/// Only [`close`](Self::close) finishes input. Dropping this handle before that
/// says that the input broke off, and cancels the call: output ends with
/// `ERR_CANCELLED`, and accepted values that the provider has not received are
/// released. A sending task that owns the handle therefore needs no cleanup when
/// it returns early:
///
/// ```
/// use openbindings::JsonValue;
/// use openbindings_invocation::InvocationInput;
///
/// async fn send_lines(
///     mut input: InvocationInput,
///     lines: impl Iterator<Item = std::io::Result<String>>,
/// ) -> Result<(), Box<dyn std::error::Error>> {
///     for line in lines {
///         // Each `?` that returns here drops `input`, which cancels the call.
///         input.send(JsonValue::parse(line?)?).await?;
///     }
///     input.close(); // Every value was sent, so the input is finished.
///     Ok(())
/// }
/// ```
///
/// Dropping the handle changes nothing after `close`, after the provider stopped
/// taking input, or after the call ended.
pub struct InvocationInput {
    shared: Arc<Shared>,
}
impl fmt::Debug for InvocationInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvocationInput").finish_non_exhaustive()
    }
}
impl InvocationInput {
    /// Accept one exact value into the bounded queue; this is not dispatch acknowledgement.
    /// Dropping a pending send accepts no value. Poll output concurrently to drive work.
    /// After termination, [`InvocationControl::undelivered_inputs`] counts
    /// accepted values that were never returned to the provider by a receive.
    ///
    /// # Errors
    /// Returns Closed after either input half closes, even for an oversized value.
    /// While input is open, ValueTooLarge rejects that value without closing
    /// input. After the last value, call [`close`](Self::close) so a
    /// provider waiting for end of input can finish.
    pub async fn send(&mut self, value: JsonValue) -> Result<(), WriteError> {
        let max = self.shared.limits.max_value_bytes;
        match policy::write(self.is_closed(), || {
            max.is_some_and(|limit| value.encoded_len() > limit)
        }) {
            policy::Write::Closed => return Err(WriteError::Closed),
            policy::Write::TooLarge => return Err(WriteError::ValueTooLarge),
            policy::Write::TryQueue => {}
        }
        let mut value = Some(value);
        let mut waiter = Waiter::new(self.shared.signal.clone());
        poll_fn(|cx| {
            waiter.register(cx.waker());
            let result = {
                let mut state = self.shared.state.lock().unwrap();
                if state.caller_closed || state.provider_closed {
                    Poll::Ready(Err(WriteError::Closed))
                } else if state.input.len() < self.shared.limits.input_capacity {
                    state
                        .input
                        .push_back(value.take().expect("uncompleted send"));
                    state.undelivered_inputs += 1;
                    Poll::Ready(Ok(()))
                } else {
                    Poll::Pending
                }
            };
            if result.is_ready() {
                self.shared.provider_read.notify();
                self.shared.signal.notify();
            }
            result
        })
        .await
    }
    /// Finish input. Idempotently stops new submissions; already accepted input
    /// still drains.
    pub fn close(&mut self) {
        self.shared.close_input(Closer::Caller);
    }
    /// Whether caller or provider has stopped accepting further input.
    pub fn is_closed(&self) -> bool {
        let state = self.shared.state.lock().unwrap();
        state.caller_closed || state.provider_closed
    }
    /// Wait for either input owner to close. This does not drive provider work.
    pub async fn closed(&self) {
        let mut waiter = Waiter::new(self.shared.signal.clone());
        poll_fn(|cx| {
            waiter.register(cx.waker());
            if self.is_closed() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await
    }
}
impl Drop for InvocationInput {
    fn drop(&mut self) {
        self.shared.abandon_input();
    }
}

/// Sole output owner and driver. No SDK task is spawned. Dropping it cancels
/// unsettled local work and releases the provider future outside channel locks.
pub struct InvocationOutput<F: Future<Output = Outcome>> {
    shared: Arc<Shared>,
    future: Option<Pin<Box<F>>>,
    waiter: Waiter,
    exhausted: bool,
    selected_binding: Option<String>,
}
impl<F: Future<Output = Outcome>> fmt::Debug for InvocationOutput<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvocationOutput").finish_non_exhaustive()
    }
}
impl<F: Future<Output = Outcome>> InvocationOutput<F> {
    /// Observe or cancel this attempt without retaining its provider future.
    pub fn control(&self) -> InvocationControl {
        InvocationControl {
            shared: self.shared.clone(),
        }
    }
    /// Read one ordered event, driving provider work cooperatively. After a
    /// Complete/Error event all subsequent reads return None. Like the
    /// event Stream, this consumes the frame without returning its binding.
    /// Use [`Self::next_frame`] to read the selected binding.
    #[allow(clippy::should_implement_trait)]
    pub async fn next(&mut self) -> Option<OutputEvent> {
        self.next_frame().await.map(|frame| frame.event)
    }
    /// Read one ordered frame. The first frame after binding selection carries
    /// its key, including an error, input closure or completion with no output.
    pub async fn next_frame(&mut self) -> Option<OutputFrame> {
        // The scoped registration releases this task's waker if the read is dropped.
        self.waiter.clear();
        let mut waiter = Waiter::new(self.shared.signal.clone());
        poll_fn(|cx| {
            waiter.register(cx.waker());
            self.poll_frame(cx)
        })
        .await
    }
    fn poll_frame(&mut self, _cx: &mut Context<'_>) -> Poll<Option<OutputFrame>> {
        if self.exhausted {
            return Poll::Ready(None);
        }
        if self.shared.outcome().is_none()
            && let Some(future) = &mut self.future
        {
            let epoch = self.shared.begin_poll();
            // A retained provider future may keep this proxy, but never the
            // scoped output read's caller waker. Waiter owns that registration.
            let waker = std::task::Waker::from(self.shared.signal.clone());
            let outcome = future.as_mut().poll(&mut Context::from_waker(&waker));
            if let Poll::Ready(outcome) = outcome {
                self.shared.settle(outcome);
            }
            drop(epoch);
        }
        if self.shared.outcome().is_some() {
            drop(self.future.take());
        }
        let result = {
            let mut state = self.shared.state.lock().unwrap();
            use terminal::Delivery;
            match terminal::delivery(
                state.terminal.is_some(),
                !state.output.is_empty(),
                state.before_input_closed == Some(0),
            ) {
                Delivery::InputClosed => {
                    state.before_input_closed = None;
                    Poll::Ready(Some(OutputEvent::InputClosed))
                }
                Delivery::Output => {
                    if let Some(ahead) = &mut state.before_input_closed {
                        *ahead = ahead.saturating_sub(1);
                    }
                    let value = state.output.pop_front().expect("committed output");
                    Poll::Ready(Some(OutputEvent::Output(value)))
                }
                Delivery::Terminal => {
                    self.exhausted = true;
                    Poll::Ready(Some(match state.terminal.as_ref().expect("settled") {
                        Ok(()) => OutputEvent::Complete,
                        Err(error) => OutputEvent::Error(error.clone()),
                    }))
                }
                Delivery::Wait => Poll::Pending,
            }
        };
        if result.is_ready() {
            self.shared.provider_write.notify();
        }
        result.map(|event| {
            event.map(|event| OutputFrame {
                binding: self.selected_binding.take(),
                event,
            })
        })
    }
}
impl<F: Future<Output = Outcome>> Stream for InvocationOutput<F> {
    type Item = OutputEvent;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<OutputEvent>> {
        let this = self.get_mut();
        this.waiter.register(cx.waker());
        let result = this
            .poll_frame(cx)
            .map(|frame| frame.map(|frame| frame.event));
        if result.is_ready() {
            this.waiter.clear();
        }
        result
    }
}
impl<F: Future<Output = Outcome>> Drop for InvocationOutput<F> {
    fn drop(&mut self) {
        self.waiter.clear();
        self.shared.settle(Err(InvocationError::cancelled()));
        let released = {
            let mut state = self.shared.state.lock().unwrap();
            std::mem::take(&mut state.output)
        };
        drop(released);
        drop(self.future.take());
    }
}

/// The provider's independently usable input and output handles.
pub struct ProviderIo {
    input: ProviderInput,
    output: ProviderOutput,
}
impl fmt::Debug for ProviderIo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderIo").finish_non_exhaustive()
    }
}
impl ProviderIo {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self {
            input: ProviderInput {
                waiter: Waiter::new(shared.provider_read.clone()),
                shared: shared.clone(),
            },
            output: ProviderOutput { shared },
        }
    }
    /// Take the sole reader and emitter for independently polled provider work.
    pub fn split(self) -> (ProviderInput, ProviderOutput) {
        (self.input, self.output)
    }
    /// Report a diagnostic to this attempt's host through [`InvocationControl::diagnostic`].
    /// A report replaces the previous one until settlement. Later reports are ignored.
    /// Diagnostics stay local to the attempt and never enter a frame or outcome.
    pub fn report_diagnostic(&self, diagnostic: Arc<dyn Error + Send + Sync + 'static>) {
        self.output.report_diagnostic(diagnostic);
    }
    /// Receive one value or graceful end-of-input. Failure is never clean EOF.
    pub async fn next(&mut self) -> Option<JsonValue> {
        self.input.next().await
    }
    /// Commit one exact output under backpressure.
    ///
    /// # Errors
    /// Returns the winning terminal failure if this emission cannot be committed.
    pub async fn send(&mut self, value: JsonValue) -> Result<(), InvocationError> {
        self.output.send(value).await
    }
    /// Decline further input while allowing output to continue.
    pub fn close_input(&mut self) {
        self.input.close();
    }
}

/// Sole provider reader. A cancelled read keeps accepted input for its owner.
/// An unsuccessful terminal suspends reads. Only a graceful close produces EOF.
/// Use the provider cancellation token for independent cleanup.
pub struct ProviderInput {
    shared: Arc<Shared>,
    waiter: Waiter,
}
impl fmt::Debug for ProviderInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderInput").finish_non_exhaustive()
    }
}
impl ProviderInput {
    /// Report a host diagnostic with the same semantics as [`ProviderIo::report_diagnostic`].
    pub fn report_diagnostic(&self, diagnostic: Arc<dyn Error + Send + Sync + 'static>) {
        self.shared.report_diagnostic(diagnostic);
    }
    /// Receive one input, or None after genuine graceful closure.
    #[allow(clippy::should_implement_trait)]
    pub async fn next(&mut self) -> Option<JsonValue> {
        self.waiter.clear();
        let mut waiter = Waiter::new(self.shared.provider_read.clone());
        poll_fn(|cx| {
            waiter.register(cx.waker());
            self.receive()
        })
        .await
    }
    fn receive(&mut self) -> Poll<Option<JsonValue>> {
        let mut notify = false;
        let result = {
            let mut state = self.shared.state.lock().unwrap();
            if matches!(state.terminal, Some(Err(_)))
                || (state.input.is_empty() && !state.provider_closed && !state.caller_closed)
            {
                Poll::Pending
            } else {
                let (credit, wake) = Shared::credit(&mut state);
                notify = wake;
                if !credit {
                    Poll::Pending
                } else {
                    // Provider close drains the queue. Caller close leaves
                    // accepted values available before EOF.
                    let value = state.input.pop_front();
                    if value.is_some() {
                        state.undelivered_inputs -= 1;
                    }
                    Poll::Ready(value)
                }
            }
        };
        if notify || result.is_ready() {
            self.shared.signal.notify();
        }
        result
    }
    /// Decline further input, release unread values, and schedule InputClosed.
    pub fn close(&mut self) {
        self.waiter.clear();
        self.shared.close_input(Closer::Provider);
    }
}
impl Stream for ProviderInput {
    type Item = JsonValue;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<JsonValue>> {
        let this = self.get_mut();
        this.waiter.register(cx.waker());
        let result = this.receive();
        if result.is_ready() {
            this.waiter.clear();
        }
        result
    }
}
impl Drop for ProviderInput {
    fn drop(&mut self) {
        self.close();
    }
}

/// Sole provider emitter. Each output is committed when the send future
/// returns Ready in the same poll.
pub struct ProviderOutput {
    shared: Arc<Shared>,
}
impl fmt::Debug for ProviderOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderOutput").finish_non_exhaustive()
    }
}
impl ProviderOutput {
    /// Report a host diagnostic with the same semantics as [`ProviderIo::report_diagnostic`].
    pub fn report_diagnostic(&self, diagnostic: Arc<dyn Error + Send + Sync + 'static>) {
        self.shared.report_diagnostic(diagnostic);
    }
    /// Commit one output. Dropping a pending send withdraws the value.
    ///
    /// # Errors
    /// Returns the invocation's terminal failure on cancellation,
    /// oversized output or prior failure; after success it returns ERR_CANCELLED.
    pub async fn send(&mut self, value: JsonValue) -> Result<(), InvocationError> {
        let oversized = self
            .shared
            .limits
            .max_value_bytes
            .is_some_and(|maximum| value.encoded_len() > maximum);
        let mut value = Some(value);
        let mut waiter = Waiter::new(self.shared.provider_write.clone());
        poll_fn(|cx| {
            waiter.register(cx.waker());
            let mut notify = false;
            let mut invalid = false;
            let result = {
                let mut state = self.shared.state.lock().unwrap();
                let action = policy::output(
                    state.terminal.is_some(),
                    oversized,
                    state.output.len() >= self.shared.limits.output_capacity,
                    || {
                        let (credit, wake) = Shared::credit(&mut state);
                        notify = wake;
                        credit
                    },
                );
                match action {
                    policy::Output::Wait => Poll::Pending,
                    policy::Output::Settled => Poll::Ready(Err(state
                        .terminal
                        .clone()
                        .expect("settled output")
                        .err()
                        .unwrap_or_else(InvocationError::cancelled))),
                    policy::Output::Refuse => {
                        invalid = true;
                        Poll::Pending
                    }
                    policy::Output::Commit => {
                        state
                            .output
                            .push_back(value.take().expect("uncommitted value"));
                        state.emitted = true;
                        Poll::Ready(Ok(()))
                    }
                }
            };
            if invalid {
                let (finding, error) = refused(terminal::Refusal::OutputResourceLimit);
                self.shared.record_finding(finding);
                self.shared.settle(Err(error));
            }
            if notify || result.is_ready() {
                self.shared.signal.notify();
            }
            result
        })
        .await
    }
}
