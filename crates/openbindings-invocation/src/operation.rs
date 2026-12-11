//! Operation addressing, caller-owned selection, and typed value validation.
use crate::ContextChallenge;
mod prepared;
mod request;
use crate::{
    BindingRequest, BoundaryFailure, CancellationToken, Invocation, InvocationError,
    InvocationLimits, LimitError, ProviderIo,
    binding::{self, BindingInvoker, CanActOnKind, error},
    channel::{self, Shared},
};
use openbindings::{
    Binding, ConformantDocument, Detail, ExternalSchemas, JsonValue, NoVerdictReason, Operation,
    PreparationFailure, PreparationFailureKind, PreparationLimits, PreparedSchema, Schema,
    SchemaEvaluator, SchemaValidator, ValueOutcome,
};
pub use prepared::{BindingChoice, OperationPreparationFailure, PreparedOperation};
pub use request::{OperationAddress, OperationRequest};
use std::{
    fmt,
    future::{Future, poll_fn},
    pin::pin,
    sync::Arc,
    task::Poll,
};

/// The selected binding and its advisory context answer.
pub struct OperationPreflightResult {
    /// The key the operation invoker selected for this preflight.
    pub binding: String,
    /// The selected binding's challenge, or no challenge for this attempt.
    pub challenge: Option<ContextChallenge>,
}
impl fmt::Debug for OperationPreflightResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OperationPreflightResult")
            .field("challenge_present", &self.challenge.is_some())
            .finish_non_exhaustive()
    }
}

/// The operation schema governing a caller-facing value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Input checked before provider delivery.
    Input,
    /// Output checked before delivery; one that does not pass is delivered as
    /// [`OutputEvent::Unvalidated`](crate::OutputEvent::Unvalidated).
    Output,
}
impl Direction {
    /// The corresponding operation field spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }
}
/// Original typed evidence; preparation does not fabricate a per-value outcome.
#[derive(Debug)]
pub enum ValidationEvidence {
    /// The declared schema could not be prepared.
    Preparation(PreparationFailure),
    /// Evaluating this value did not establish satisfaction.
    Evaluation(ValueOutcome),
}
/// Local evidence that a value did not pass its operation's schema: the input
/// that ended the invocation, or an output delivered unvalidated. Never portable
/// error data.
pub struct ValidationFailure {
    direction: Direction,
    evidence: ValidationEvidence,
}
impl ValidationFailure {
    /// Evidence from an operation invoker's own check of one value.
    pub fn new(direction: Direction, evidence: ValidationEvidence) -> Self {
        Self {
            direction,
            evidence,
        }
    }
    /// Which of the operation's schemas governs the value.
    pub fn direction(&self) -> Direction {
        self.direction
    }
    /// The code an operation invoker reports: `ERR_OPERATION_VALIDATION_FAILED`
    /// for a value that fails the schema, `ERR_SCHEMA_UNRESOLVED` for a check
    /// that gives no verdict.
    pub fn code(&self) -> &'static str {
        match &self.evidence {
            ValidationEvidence::Evaluation(ValueOutcome::Fails { .. }) => {
                "ERR_OPERATION_VALIDATION_FAILED"
            }
            _ => "ERR_SCHEMA_UNRESOLVED",
        }
    }
    /// Inspect original preparation or per-value evidence deliberately.
    pub fn evidence(&self) -> &ValidationEvidence {
        &self.evidence
    }
}
impl fmt::Debug for ValidationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidationFailure")
            .field("direction", &self.direction)
            .field(
                "stage",
                &match self.evidence {
                    ValidationEvidence::Preparation(_) => "preparation",
                    ValidationEvidence::Evaluation(_) => "evaluation",
                },
            )
            .finish_non_exhaustive()
    }
}
type CheckResult = Result<(), (InvocationError, Option<Arc<ValidationFailure>>)>;

/// Explicit provider, evaluator and external resources. No global cache or async runtime.
pub struct DefaultOperationInvoker<P, E> {
    provider: P,
    evaluator: E,
    external: ExternalSchemas,
    limits: InvocationLimits,
    preparation: PreparationLimits,
    detail: Detail,
}
impl<P, E> fmt::Debug for DefaultOperationInvoker<P, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DefaultOperationInvoker")
            .finish_non_exhaustive()
    }
}
impl<P: BindingInvoker, E: SchemaEvaluator> DefaultOperationInvoker<P, E> {
    /// Retain explicit dependencies. This does not prepare or judge any schema.
    pub fn new(provider: P, evaluator: E, external: ExternalSchemas) -> Self {
        Self {
            provider,
            evaluator,
            external,
            limits: InvocationLimits::default(),
            preparation: PreparationLimits::default(),
            detail: Detail::Outcome,
        }
    }
    /// Select finite queue and encoding bounds for later attempts.
    /// # Errors
    /// Rejects invalid finite handoff limits.
    pub fn with_limits(mut self, limits: InvocationLimits) -> Result<Self, LimitError> {
        self.limits = limits.validate()?;
        Ok(self)
    }
    /// Select explicit schema environment preparation bounds.
    #[must_use]
    pub fn with_preparation_limits(mut self, limits: PreparationLimits) -> Self {
        self.preparation = limits;
        self
    }
    /// Ask for local diagnostic detail without changing validation verdicts.
    #[must_use]
    pub fn with_validation_detail(mut self, detail: Detail) -> Self {
        self.detail = detail;
        self
    }
}
impl<P: CanActOnKind, E> DefaultOperationInvoker<P, E> {
    /// Resolve an address and select its binding without context, schema work or
    /// provider work other than [`CanActOnKind::can_act_on`] queries.
    /// Read the binding's source, load that source's context, then invoke or
    /// preflight an explicit [`OperationAddress::Binding`] with the selected key
    /// and that context. Selection alone does not pin a later operation address.
    /// # Errors
    /// Returns invocation's resolution terminals: `ERR_OPERATION_NOT_FOUND`,
    /// `ERR_BINDING_NOT_FOUND` or `ERR_BINDING_SELECTION_REQUIRED`. Every ordered
    /// selection key is checked before any support query. Explicit bindings
    /// bypass binding selection.
    /// This method does not admit the address: an empty ordered list or an empty
    /// key in that list returns `ERR_BINDING_NOT_FOUND`. Invocation and preflight instead
    /// reject those malformed lists with a [`BoundaryFailure`].
    pub fn select(
        &self,
        interface: &ConformantDocument,
        address: &OperationAddress,
    ) -> Result<Binding, InvocationError> {
        select(&self.provider, interface, address)
    }
}
impl<P: BindingInvoker + CanActOnKind, E: SchemaEvaluator> DefaultOperationInvoker<P, E> {
    /// Resolve and select, then return a lazy output-driven attempt. Schemas are
    /// prepared only as values reach their direction; absent schemas bypass gating.
    /// # Errors
    /// Returns malformed-request admission separately from the attempt terminal.
    pub fn invoke<'a>(
        &'a self,
        request: OperationRequest,
        control: CancellationToken,
    ) -> Result<
        Invocation<impl Future<Output = Result<(), InvocationError>> + 'a + use<'a, P, E>>,
        BoundaryFailure,
    > {
        request.admit()?;
        let selected = resolve(&self.provider, request);
        let binding = selected
            .as_ref()
            .ok()
            .map(|(request, _)| request.binding.clone());
        let schemas = selected
            .as_ref()
            .map(|(_, operation)| [operation.input(), operation.output()])
            .unwrap_or([None, None]);
        let shared = Shared::new(self.limits, schemas.each_ref().map(Option::is_some));
        let mut gates = schemas.map(|schema| {
            schema.map(|schema| Gate {
                schema,
                evaluator: &self.evaluator,
                external: &self.external,
                limits: self.preparation,
                detail: self.detail,
                prepared: None,
            })
        });
        let provider = &self.provider;
        let io = ProviderIo::new(shared.clone());
        let local = shared.control();
        let future = drive(
            move || {
                let (request, _) = selected?;
                Ok(provider.handle_invoke(request, io, local))
            },
            move |direction, value, control| {
                let index = match direction {
                    Direction::Input => 0,
                    Direction::Output => 1,
                };
                gates[index]
                    .as_mut()
                    .expect("only declared directions request a check")
                    .check(direction, value, control)
            },
            control,
            shared.clone(),
        );
        let invocation = Invocation::from_parts(shared, future);
        Ok(match binding {
            Some(binding) => invocation.with_selected_binding(binding),
            None => invocation,
        })
    }
    /// Resolve and select exactly as invocation, then run advisory work only.
    /// This future borrows P, never E: local evaluators do not constrain its Send.
    /// # Errors
    /// Returns malformed-request admission before creating advisory work.
    pub fn preflight<'a>(
        &'a self,
        request: OperationRequest,
        control: CancellationToken,
    ) -> Result<
        impl Future<Output = Result<OperationPreflightResult, InvocationError>> + 'a + use<'a, P, E>,
        BoundaryFailure,
    > {
        request.admit()?;
        let selected = resolve(&self.provider, request).map(|(request, _)| request);
        let binding = selected
            .as_ref()
            .ok()
            .map(|request| request.binding.clone());
        Ok(binding::preflight(
            &self.provider,
            self.limits,
            selected,
            control,
            move |challenge| OperationPreflightResult {
                binding: binding.expect("successful preflight selected a binding"),
                challenge,
            },
        ))
    }
}
fn resolve<P: CanActOnKind>(
    provider: &P,
    request: OperationRequest,
) -> Result<(BindingRequest, Operation), InvocationError> {
    let OperationRequest {
        interface,
        address,
        context,
    } = request;
    let binding = select(provider, &interface, &address)?;
    let operation = binding.operation();
    Ok((
        BindingRequest {
            interface,
            binding: binding.key().to_owned(),
            context,
        },
        operation,
    ))
}
fn select<P: CanActOnKind>(
    provider: &P,
    interface: &ConformantDocument,
    address: &OperationAddress,
) -> Result<Binding, InvocationError> {
    match address {
        // Explicit addressing bypasses binding selection, including for providers
        // whose optional routing knowledge cannot describe this binding.
        OperationAddress::Binding(key) => interface
            .binding(key)
            .ok_or_else(InvocationError::binding_not_found),
        OperationAddress::Operation { name, selection } => {
            let operation = interface
                .operation_identified_by(name)
                .ok_or_else(|| error("ERR_OPERATION_NOT_FOUND"))?;
            let binding = match selection {
                Some(keys) => {
                    // Admit the entire list before any support query or prefix choice.
                    for key in keys {
                        if !interface
                            .binding(key)
                            .is_some_and(|binding| binding.operation_key() == operation.key())
                        {
                            return Err(InvocationError::binding_not_found());
                        }
                    }
                    keys.iter()
                        .map(|key| interface.binding(key).expect("candidate key established"))
                        .find(|binding| provider.can_act_on(binding.source().kind()))
                }
                None => {
                    let mut supported = operation
                        .bindings()
                        .into_iter()
                        .filter(|binding| provider.can_act_on(binding.source().kind()));
                    let first = supported.next();
                    if let Some(second) = supported.next() {
                        return Err(InvocationError::binding_selection_required(
                            first.into_iter().chain([second]).chain(supported),
                        ));
                    }
                    first
                }
            };
            binding.ok_or_else(InvocationError::binding_not_found)
        }
    }
}
struct Gate<'a, E: SchemaEvaluator> {
    schema: Schema,
    evaluator: &'a E,
    external: &'a ExternalSchemas,
    limits: PreparationLimits,
    detail: Detail,
    prepared: Option<Result<PreparedSchema<E::Validator>, PreparationFailure>>,
}
impl<E: SchemaEvaluator> Gate<'_, E> {
    fn check(
        &mut self,
        direction: Direction,
        value: &JsonValue,
        control: &CancellationToken,
    ) -> CheckResult {
        let prepared = self.prepared.get_or_insert_with(|| {
            self.schema
                .prepare_with_control(self.evaluator, self.external, &self.limits, control)
        });
        match prepared {
            Ok(prepared) => evaluate(prepared, direction, value, self.detail, control),
            Err(failure) => reject(direction, ValidationEvidence::Preparation(failure.clone())),
        }
    }
}
fn evaluate<V: SchemaValidator>(
    prepared: &PreparedSchema<V>,
    direction: Direction,
    value: &JsonValue,
    detail: Detail,
    control: &CancellationToken,
) -> CheckResult {
    let outcome = if detail == Detail::Explain {
        prepared.explain_with_control(value, control)
    } else {
        prepared.evaluate_with_control(value, control)
    };
    if matches!(outcome, ValueOutcome::Satisfies) {
        Ok(())
    } else {
        reject(direction, ValidationEvidence::Evaluation(outcome))
    }
}
fn reject(direction: Direction, evidence: ValidationEvidence) -> CheckResult {
    let cancelled = match &evidence {
        ValidationEvidence::Preparation(failure) => {
            matches!(failure.kind, PreparationFailureKind::Cancelled)
        }
        ValidationEvidence::Evaluation(outcome) => matches!(
            outcome,
            ValueOutcome::NoVerdict { detail } if detail.reason == NoVerdictReason::Cancelled
        ),
    };
    let failure = ValidationFailure::new(direction, evidence);
    let code = if cancelled {
        "ERR_CANCELLED"
    } else {
        failure.code()
    };
    Err((error(code), Some(Arc::new(failure))))
}
async fn drive<F: Future<Output = Result<(), InvocationError>>>(
    start: impl FnOnce() -> Result<F, InvocationError>,
    mut check: impl FnMut(Direction, &JsonValue, &CancellationToken) -> CheckResult,
    external: CancellationToken,
    shared: Arc<Shared>,
) -> Result<(), InvocationError> {
    let local = shared.control();
    let _relay = binding::invocation_relay(&external, &shared);
    if local.is_cancelled() {
        return Err(InvocationError::cancelled());
    }
    let mut cancelled = pin!(local.cancelled());
    let mut job = pin!(start()?);
    poll_fn(|cx| {
        loop {
            if let Some(outcome) = shared.outcome() {
                return Poll::Ready(outcome);
            }
            if cancelled.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(InvocationError::cancelled()));
            }
            let result = job.as_mut().poll(cx);
            if let Some(outcome) = shared.outcome() {
                return Poll::Ready(outcome);
            }
            if local.is_cancelled() {
                return Poll::Ready(Err(InvocationError::cancelled()));
            }
            if let Poll::Ready(result) = result {
                return Poll::Ready(binding::provider_result(result, &shared));
            }
            let mut progress = false;
            for (channel, direction) in [
                (channel::Direction::Input, Direction::Input),
                (channel::Direction::Output, Direction::Output),
            ] {
                if let Some(pending) = shared.pending_check(channel) {
                    progress = true;
                    let result = check(direction, &pending.value, &local);
                    // Observed cancellation is global, independent of the slot's live
                    // identity, even if the evaluator or another handle withdrew it.
                    if local.is_cancelled()
                        || result
                            .as_ref()
                            .err()
                            .is_some_and(|(error, _)| error.code() == "ERR_CANCELLED")
                    {
                        shared.settle(Err(InvocationError::cancelled()));
                    } else {
                        shared.checked(pending, result);
                    }
                    if let Some(outcome) = shared.outcome() {
                        return Poll::Ready(outcome);
                    }
                }
            }
            if !progress {
                return Poll::Pending;
            }
        }
    })
    .await
}

/// Invoke an operation with identification, binding selection and schema validation.
/// Implementers return the full lazy invocation and own these interface semantics.
/// [`Invocation::new`] supplies lifecycle/framing for third-party implementations;
/// [`DefaultOperationInvoker`] supplies the SDK implementation over a binding invoker.
/// Futures may borrow local state and need not be Send. Concrete implementations
/// can preserve conditional Send; this trait promises no blanket Send bound.
pub trait OperationInvoker {
    /// Admit an operation request and construct a lazy invocation.
    /// # Errors
    /// Returns local admission failure separately from terminal invocation errors.
    fn invoke(
        &self,
        request: OperationRequest,
        control: CancellationToken,
    ) -> Result<Invocation<impl Future<Output = Result<(), InvocationError>>>, BoundaryFailure>;
    /// Resolve/select and perform advisory preflight without invoking the operation.
    /// # Errors
    /// Returns local admission failure before advisory work.
    fn preflight(
        &self,
        request: OperationRequest,
        control: CancellationToken,
    ) -> Result<
        impl Future<Output = Result<OperationPreflightResult, InvocationError>>,
        BoundaryFailure,
    >;
}
impl<P: BindingInvoker + CanActOnKind, E: SchemaEvaluator> OperationInvoker
    for DefaultOperationInvoker<P, E>
{
    fn invoke(
        &self,
        request: OperationRequest,
        control: CancellationToken,
    ) -> Result<Invocation<impl Future<Output = Result<(), InvocationError>>>, BoundaryFailure>
    {
        DefaultOperationInvoker::invoke(self, request, control)
    }
    fn preflight(
        &self,
        request: OperationRequest,
        control: CancellationToken,
    ) -> Result<
        impl Future<Output = Result<OperationPreflightResult, InvocationError>>,
        BoundaryFailure,
    > {
        DefaultOperationInvoker::preflight(self, request, control)
    }
}
macro_rules! forward_operation { ($($wrapper:ty),+) => { $(
    impl<P: OperationInvoker + ?Sized> OperationInvoker for $wrapper {
        fn invoke(&self, request: OperationRequest, control: CancellationToken)
            -> Result<Invocation<impl Future<Output=Result<(),InvocationError>>>, BoundaryFailure> {
            (**self).invoke(request,control)
        }
        fn preflight(&self, request: OperationRequest, control: CancellationToken)
            -> Result<impl Future<Output=Result<OperationPreflightResult, InvocationError>>, BoundaryFailure> {
            (**self).preflight(request,control)
        }
    }
)+ }; }
forward_operation!(&P, Box<P>, Arc<P>, std::rc::Rc<P>);
