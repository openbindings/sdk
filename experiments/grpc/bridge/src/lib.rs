//! Isolated experiment: the sibling gRPC adapter (`grpc-kind-trial`)
//! behind the SDK's [`BindingInvoker`]. See `README.md` for coverage, the
//! counterexample and limits.
//!
//! The bridge only translates. The adapter interprets the binding, applies the
//! host's [`LoopbackGrant`] and owns the RPC. The SDK owns admission, selection,
//! cancellation and framing. Nothing is retried, validated, aggregated or forwarded
//! beyond what the grant carries, and request context is not read.
//!
//! Server-first bidirectional startup: once the call is authorized, input the SDK
//! already holds when the provider first runs is the adapter's first value, decided
//! before dispatch exactly as a direct first `send` is. With nothing held and the attempt
//! not cancelled, the relay's first output poll is output demand, and the adapter
//! dispatches with input open.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::{
    fmt,
    future::{Future, Ready, poll_fn, ready},
    pin::{Pin, pin},
    sync::Arc,
    task::Poll,
};

use grpc_kind_trial::{
    Event, Failure, GrpcBinding, Inputs, Interaction, LoopbackGrant, Outputs, PROTOTYPE_KIND,
    Refusal, ResolveError,
};
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
    InvocationError, ProviderInput, ProviderIo, ProviderOutput,
};

/// A binding invoker for exactly [`PROTOTYPE_KIND`], under one host-supplied grant.
#[derive(Debug)]
pub struct Bridge {
    grant: LoopbackGrant,
}

impl Bridge {
    /// Invoke every binding under `grant`, which the host supplies explicitly.
    pub fn new(grant: LoopbackGrant) -> Self {
        Self { grant }
    }
}

/// The adapter's own account of an unsuccessful attempt, reported unchanged as the
/// attempt's local diagnostic. The portable terminal carries only an SDK code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdapterOutcome {
    /// [`GrpcBinding::resolve`] refused the binding; nothing was sent.
    Unresolved(ResolveError),
    /// [`GrpcBinding::authorize`] or a single-input `start` refused; nothing was sent.
    Refused(Refusal),
    /// The adapter's terminal [`Event::Failed`].
    Failed(Failure),
}

// Fixed text: the variants can quote locations or input values.
impl fmt::Display for AdapterOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unresolved(_) => "the adapter could not resolve the binding",
            Self::Refused(_) => "the adapter refused before dispatch",
            Self::Failed(_) => "the adapter reported an unsuccessful end",
        })
    }
}
impl std::error::Error for AdapterOutcome {}

impl CanActOnKind for Bridge {
    fn can_act_on(&self, kind: &str) -> bool {
        kind == PROTOTYPE_KIND
    }
}

impl BindingInvoker for Bridge {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;

    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        io: ProviderIo,
        control: CancellationToken,
    ) -> Self::Invoke<'a> {
        // SDK cancellation drops this future, which drops the adapter's handles:
        // the adapter then cancels its RPC. That happens only between polls, so the
        // token is still needed where one poll goes from reading input to dispatching
        // without a value or end of input: bidirectional output demand.
        Box::pin(async move {
            let (mut source, mut sink) = io.split();
            let binding = request
                .interface
                .binding(&request.binding)
                .ok_or_else(InvocationError::binding_not_found)?;
            let binding = GrpcBinding::resolve(&binding)
                .map_err(|error| report(&sink, AdapterOutcome::Unresolved(error)))?;
            let interaction = binding
                .authorize(&self.grant)
                .map_err(|refusal| report(&sink, AdapterOutcome::Refused(refusal)))?;
            let started = match interaction {
                Interaction::Unary(call) => call.start(at_most_one(&mut source).await?.as_ref()),
                Interaction::ServerStreaming(call) => {
                    call.start(at_most_one(&mut source).await?.as_ref())
                }
                Interaction::ClientStreaming(call) => {
                    let (inputs, outputs) = call.start();
                    return exchange(inputs, outputs, source, &mut sink).await;
                }
                Interaction::Bidirectional(call) => {
                    let (mut inputs, outputs) = call.start();
                    // Authorized, nothing dispatched. What the SDK already holds goes
                    // first, through the adapter's own first-value path; a refusal or
                    // a dispatch then surfaces on outputs. With nothing held, the
                    // relay's first poll dispatches.
                    let held = already_available(&mut source).await;
                    // A cancelled attempt also reads as pending, whatever was queued or
                    // closed, and that is not output demand. Checked after the read: the
                    // SDK records the terminal before it cancels this token. A cancel
                    // landing after this check can still race the dispatch.
                    if control.is_cancelled() {
                        return Err(InvocationError::cancelled());
                    }
                    match held {
                        Poll::Ready(Some(value)) => {
                            let _ = inputs.send(&value).await;
                        }
                        Poll::Ready(None) => {
                            let _ = inputs.close();
                        }
                        Poll::Pending => {}
                    }
                    return exchange(inputs, outputs, source, &mut sink).await;
                }
            };
            let outputs =
                started.map_err(|refusal| report(&sink, AdapterOutcome::Refused(refusal)))?;
            relay(outputs, &mut sink).await
        })
    }

    fn handle_preflight<'a>(
        &'a self,
        _request: BindingRequest,
        _control: CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(Ok(None))
    }
}

/// One read that does not wait. A pending `ProviderInput::next` that is dropped keeps
/// accepted input for its owner, so `Pending` loses nothing. It means either an open,
/// empty queue or an unsuccessful terminal, which suspends reads; the caller tells them
/// apart by the cancellation token. The SDK documents no promise that a held value is
/// returned by a read that does not wait; at the pinned revision an unsettled attempt
/// returns it, because this is the provider's first I/O in a fresh output poll. Were
/// that ever to fail, `Pending` would only route the first value to the later-value rule.
async fn already_available(source: &mut ProviderInput) -> Poll<Option<JsonValue>> {
    let mut next = pin!(source.next());
    poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx))).await
}

/// The adapter's zero-or-one input, complete only at the SDK's graceful end of
/// input: `None` for no value, else the one value. A second value refuses the
/// attempt before the adapter is started, so nothing is opened or sent; the adapter
/// was not consulted, so no diagnostic is reported. Cancellation is never end of
/// input: the SDK suspends reads and drops this future, and nothing is dispatched.
async fn at_most_one(source: &mut ProviderInput) -> Result<Option<JsonValue>, InvocationError> {
    let first = source.next().await;
    if first.is_some() && source.next().await.is_some() {
        return Err(InvocationError::refused());
    }
    source.close();
    Ok(first)
}

/// Streaming input: forward each value as received and half-close only on the SDK's
/// graceful end of input. The adapter's outputs alone decide the terminal.
async fn exchange(
    mut inputs: Inputs,
    outputs: Outputs,
    mut source: ProviderInput,
    sink: &mut ProviderOutput,
) -> Result<(), InvocationError> {
    let pump = async {
        loop {
            match source.next().await {
                Some(value) => {
                    // A refused or rejected value, or an ended RPC, surfaces on outputs.
                    if inputs.send(&value).await.is_err() {
                        break;
                    }
                }
                None => {
                    let _ = inputs.close();
                    break;
                }
            }
        }
        std::future::pending::<()>().await
    };
    tokio::select! {
        biased;
        result = relay(outputs, sink) => result,
        () = pump => unreachable!("the input pump never finishes"),
    }
}

/// Commit each adapter output as it arrives, then translate the adapter's terminal.
async fn relay(mut outputs: Outputs, sink: &mut ProviderOutput) -> Result<(), InvocationError> {
    loop {
        match outputs.next().await {
            Event::Output(value) => sink.send(value).await?,
            Event::Completed => return Ok(()),
            Event::Failed(failure) => return Err(report(sink, AdapterOutcome::Failed(failure))),
        }
    }
}

/// `ERR_REFUSED` only where the adapter guarantees nothing was dispatched; otherwise
/// `ERR_EXECUTION_FAILED`, which claims no cause. The adapter's outcome itself stays
/// a local diagnostic: no gRPC status or failure class is encoded as a portable code.
fn report(sink: &ProviderOutput, outcome: AdapterOutcome) -> InvocationError {
    let error = match &outcome {
        AdapterOutcome::Unresolved(_)
        | AdapterOutcome::Refused(_)
        | AdapterOutcome::Failed(Failure::Refused(_)) => InvocationError::refused(),
        AdapterOutcome::Failed(_) => InvocationError::execution_failed(),
    };
    sink.report_diagnostic(Arc::new(outcome));
    error
}
