//! Isolated experiment: the sibling gRPC adapter (`grpc-kind-trial`)
//! behind the SDK's [`BindingInvoker`]. See `README.md` for coverage and limits.
//!
//! The bridge only translates. The adapter interprets the binding and owns the RPC. The
//! SDK owns admission, selection, cancellation and framing. For each attempt the bridge
//! builds one grant from the [`Host`]'s limits and that attempt's context, and drops it
//! with the attempt. A bare address that nothing says TLS or plaintext for is reported to
//! the caller as `CONTEXT_REQUIRED`. Whether a server may be asked for its schema is the
//! host's to say, and never the caller's. Nothing is assumed, retried, validated or
//! aggregated.
//!
//! Server-first bidirectional startup: once the call is authorized, input the SDK
//! already holds when the provider first runs is the adapter's first value, decided
//! before dispatch exactly as a direct first `send` is. With nothing held and the attempt
//! not cancelled, the relay's first output poll is output demand, and the adapter
//! dispatches with input open.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod context;
mod pull;
mod schema;

use std::{
    fmt,
    future::{Future, poll_fn},
    pin::{Pin, pin},
    sync::Arc,
    task::Poll,
};

pub use context::{Answer, Host, Reach, Reflection};
use context::{Problem, Supplied, Target};
use grpc_kind_trial::{
    Event, Failure, Grant, GrpcBinding, Inputs, Interaction, LocalFailure, Outputs, PROTOTYPE_KIND,
    Refusal, ResolveError,
};
use openbindings::{Binding, JsonValue};
use openbindings_context::Context;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
    InvocationError, ProviderInput, ProviderIo, ProviderOutput,
};
pub use pull::{PullProblem, Puller};
use tokio::time::{Instant, timeout_at};

/// The kind's identifier for a call that the server ended with a status other than `OK`.
pub const STATUS: &str = "openbindings.grpc.status";
/// The kind's identifier for an answer that is not what the method promises.
pub const RESPONSE: &str = "openbindings.grpc.response";

/// A binding invoker for exactly [`PROTOTYPE_KIND`], under one host's limits.
#[derive(Clone, Debug)]
pub struct Bridge {
    host: Host,
}

impl Bridge {
    /// Invoke every binding under `host`'s limits and each attempt's own context.
    pub fn new(host: Host) -> Self {
        Self { host }
    }

    /// Everything that is decided before anything is dialed or anybody is asked.
    async fn decide(&self, binding: &Binding, context: Option<&Context>) -> Result<Decided, Stop> {
        let supplied = Supplied::read(context)?;
        let Some(location) = context::location(binding) else {
            // Only the adapter says what is wrong with a source.
            let refused = GrpcBinding::resolve(binding).expect_err("a call needs a location");
            return Err(Stop::Outcome(AdapterOutcome::Unresolved(refused)));
        };
        let (grant, target) = self.host.grant(&location, &supplied)?;
        // This grant holds no consent to reflection, so the adapter dials nothing here:
        // it resolves an embedded schema, or says that it would have to reflect.
        let resolved = match GrpcBinding::resolve_reflecting(binding, &grant).await {
            Ok(resolved) => Some(resolved),
            Err(ResolveError::ReflectionNotAuthorized(_)) => None,
            Err(error) => return Err(Stop::Outcome(AdapterOutcome::Unresolved(error))),
        };
        if target.unsettled {
            return Err(Stop::Needs(
                context::challenge(&location),
                checks(resolved, grant),
            ));
        }
        if resolved.is_none() && !self.host.could_reflect(&target) {
            return Err(not_agreed().into());
        }
        Ok(Decided {
            resolved,
            grant,
            target,
            timed: supplied.timeout.is_some(),
        })
    }

    async fn interaction(
        &self,
        binding: &Binding,
        context: Option<&Context>,
    ) -> Result<(Interaction, Option<Instant>), Stop> {
        let begun = Instant::now();
        let Decided {
            resolved,
            grant,
            target,
            timed,
        } = self.decide(binding, context).await?;
        // The caller's own time covers the whole invocation, reflection and waiting for
        // input included (GRPC-P-58). The host's deadline alone is for each RPC, so that a
        // caller who is slow to give input is not cut off.
        let until = timed.then(|| begun + grant.deadline());
        let (resolved, grant) = match resolved {
            Some(resolved) => (resolved, grant),
            None => {
                let agreed = self.host.lets_reflect(&target);
                let agreed = match until {
                    Some(until) => timeout_at(until, agreed)
                        .await
                        .map_err(|_| AdapterOutcome::Refused(Refusal::DeadlineElapsed))?,
                    None => agreed.await,
                };
                if !agreed {
                    return Err(not_agreed().into());
                }
                let grant = grant.authorize_reflection();
                let resolved = match until {
                    Some(until) => {
                        GrpcBinding::resolve_reflecting_until(binding, &grant, until).await
                    }
                    None => GrpcBinding::resolve_reflecting(binding, &grant).await,
                };
                (resolved.map_err(AdapterOutcome::Unresolved)?, grant)
            }
        };
        let interaction = match until {
            Some(until) => resolved.authorize_until(&grant, until),
            None => resolved.authorize(&grant),
        };
        Ok((interaction.map_err(AdapterOutcome::Refused)?, until))
    }
}

fn checks(resolved: Option<GrpcBinding>, grant: Grant) -> Option<Box<(GrpcBinding, Grant)>> {
    resolved.map(|resolved| Box::new((resolved, grant)))
}

/// The source holds no schema, and the host does not let the server be asked for it.
fn not_agreed() -> AdapterOutcome {
    AdapterOutcome::Unresolved(ResolveError::ReflectionNotAuthorized(NOT_AGREED))
}
const NOT_AGREED: &str =
    "the source holds no schema, and this host does not let the server be asked for one";

/// An attempt that lacks nothing its caller could give.
struct Decided {
    /// `None` if the server has to be asked for the schema.
    resolved: Option<GrpcBinding>,
    /// Without consent to that.
    grant: Grant,
    target: Target,
    /// Whether the caller said how long the invocation may take.
    timed: bool,
}

/// Why nothing of the bound method was sent.
enum Stop {
    /// With what still tells whether an input can be sent, if the source has the schema.
    Needs(ContextChallenge, Option<Box<(GrpcBinding, Grant)>>),
    Outcome(AdapterOutcome),
}
impl From<AdapterOutcome> for Stop {
    fn from(outcome: AdapterOutcome) -> Self {
        Self::Outcome(outcome)
    }
}
impl From<Problem> for Stop {
    fn from(problem: Problem) -> Self {
        Self::Outcome(match problem {
            Problem::Context(why) => AdapterOutcome::Context(why),
            Problem::Refused(refusal) => AdapterOutcome::Refused(refusal),
        })
    }
}

/// The adapter's own account of an unsuccessful attempt, reported unchanged as the
/// attempt's local diagnostic. The portable terminal carries a code and nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdapterOutcome {
    /// The attempt's context cannot be used as it is; nothing was sent.
    Context(String),
    /// The adapter could not resolve the binding. Reflection may have been asked;
    /// the bound method was not called.
    Unresolved(ResolveError),
    /// [`GrpcBinding::authorize`] or a single-input `start` refused; nothing was sent.
    Refused(Refusal),
    /// A second input value came for a method that takes one; nothing was sent.
    TooManyInputs,
    /// The adapter's terminal [`Event::Failed`].
    Failed(Failure),
}

// Fixed text: the variants can quote locations or input values.
impl fmt::Display for AdapterOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Context(_) => "the attempt's context cannot be used",
            Self::Unresolved(_) => "the adapter could not resolve the binding",
            Self::Refused(_) => "the adapter refused before dispatch",
            Self::TooManyInputs => "the method takes one input value, and more were given",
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
    type Preflight<'a> =
        Pin<Box<dyn Future<Output = Result<Option<ContextChallenge>, InvocationError>> + 'a>>;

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
            let interaction = self.interaction(&binding, request.context.as_ref()).await;
            let (interaction, until) = match interaction {
                Ok(settled) => settled,
                Err(Stop::Outcome(outcome)) => return Err(report(&sink, outcome)),
                Err(Stop::Needs(challenge, checks)) => {
                    if let Some(checks) = checks {
                        can_be_sent(&checks.0, &checks.1, &mut source)
                            .await
                            .map_err(|refusal| report(&sink, AdapterOutcome::Refused(refusal)))?;
                    }
                    return Err(InvocationError::challenge(challenge));
                }
            };
            self.host.watches(&interaction);
            let started = match interaction {
                Interaction::Unary(call) => {
                    let input = in_time(until, &sink, at_most_one(&mut source, &sink)).await?;
                    call.start(input.as_ref())
                }
                Interaction::ServerStreaming(call) => {
                    let input = in_time(until, &sink, at_most_one(&mut source, &sink)).await?;
                    call.start(input.as_ref())
                }
                Interaction::ClientStreaming(call) => {
                    let (mut inputs, outputs) = call.start();
                    // Nothing is opened before the first value, so nothing in the adapter
                    // watches the time until then.
                    match in_time(until, &sink, async { Ok(source.next().await) }).await? {
                        // A refused value surfaces on outputs.
                        Some(value) => drop(inputs.send(&value).await),
                        None => drop(inputs.close()),
                    }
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

    /// The need an attempt with the same context would report. Nothing is dialed and the
    /// host is not asked, so without a schema it cannot say whether the server knows the
    /// method.
    fn handle_preflight<'a>(
        &'a self,
        request: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        Box::pin(async move {
            let binding = request
                .interface
                .binding(&request.binding)
                .ok_or_else(InvocationError::binding_not_found)?;
            match self.decide(&binding, request.context.as_ref()).await {
                Ok(Decided {
                    resolved: Some(resolved),
                    grant,
                    ..
                }) => match resolved.authorize(&grant) {
                    Ok(_) => Ok(None),
                    Err(_) => Err(InvocationError::refused()),
                },
                Ok(_) => Ok(None),
                Err(Stop::Needs(challenge, _)) => Ok(Some(challenge)),
                Err(Stop::Outcome(_)) => Err(InvocationError::refused()),
            }
        })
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

/// Whether the input that the caller has given so far can be sent. One that cannot is
/// refused before anybody is asked for context (GRPC-P-53). Nothing is waited for.
async fn can_be_sent(
    binding: &GrpcBinding,
    grant: &Grant,
    source: &mut ProviderInput,
) -> Result<(), Refusal> {
    let mut given = false;
    loop {
        match already_available(source).await {
            Poll::Ready(Some(value)) => binding.check_input(Some(&value), grant)?,
            Poll::Ready(None) if !given => return binding.check_input(None, grant),
            _ => return Ok(()),
        }
        given = true;
    }
}

/// Wait for the caller's input no longer than the caller's own time. Nothing was opened,
/// so the end of it is a refusal.
async fn in_time<T>(
    until: Option<Instant>,
    sink: &ProviderOutput,
    input: impl Future<Output = Result<T, InvocationError>>,
) -> Result<T, InvocationError> {
    let Some(until) = until else {
        return input.await;
    };
    let given = timeout_at(until, input).await;
    given.unwrap_or_else(|_| {
        let late = AdapterOutcome::Refused(Refusal::DeadlineElapsed);
        Err(report(sink, late))
    })
}

/// The adapter's zero-or-one input, complete only at the SDK's graceful end of
/// input: `None` for no value, else the one value. A second value refuses the
/// attempt before the adapter is started, so nothing is opened or sent. Cancellation is never end of
/// input: the SDK suspends reads and drops this future, and nothing is dispatched.
async fn at_most_one(
    source: &mut ProviderInput,
    sink: &ProviderOutput,
) -> Result<Option<JsonValue>, InvocationError> {
    let first = source.next().await;
    if first.is_some() && source.next().await.is_some() {
        return Err(report(sink, AdapterOutcome::TooManyInputs));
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

/// What the caller is told, as the candidate text's sections 9.4 and 12 have it.
///
/// - `ERR_REFUSED`: the call was never opened, and that is known.
/// - [`STATUS`]: the server itself ended the call with a status other than `OK`.
/// - [`RESPONSE`]: what the server sent cannot become the values that the method promises.
/// - `ERR_EXECUTION_FAILED`: anything else. Whether the method ran is not known. A response
///   that needs a declaration the server gave no answer about is one of these (GRPC-P-52).
///
/// The adapter's outcome itself stays a local diagnostic: no gRPC status leaves with the
/// error.
fn report(sink: &ProviderOutput, outcome: AdapterOutcome) -> InvocationError {
    let error = match &outcome {
        AdapterOutcome::Context(_)
        | AdapterOutcome::Unresolved(_)
        | AdapterOutcome::Refused(_)
        | AdapterOutcome::TooManyInputs
        | AdapterOutcome::Failed(Failure::Refused(_)) => InvocationError::refused(),
        AdapterOutcome::Failed(Failure::Status { .. }) => coded(STATUS),
        AdapterOutcome::Failed(Failure::Local(
            LocalFailure::ResponseDecode(_)
            | LocalFailure::ResponseCardinality { .. }
            | LocalFailure::ResponseCompressed
            | LocalFailure::ResponseMalformed,
        )) => coded(RESPONSE),
        AdapterOutcome::Failed(_) => InvocationError::execution_failed(),
    };
    sink.report_diagnostic(Arc::new(outcome));
    error
}

fn coded(code: &str) -> InvocationError {
    InvocationError::new(code, None).expect("a code without data")
}
