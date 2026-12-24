//! Operation addressing and caller-owned binding selection.
mod request;
use crate::{
    BindingRequest, BoundaryFailure, CancellationToken, ContextChallenge, Invocation,
    InvocationError, InvocationLimits, LimitError,
    binding::{self, BindingInvoker, CanActOnKind, error},
};
use openbindings::{Binding, ConformantDocument};
pub use request::{OperationAddress, OperationRequest};
use std::{fmt, future::Future, sync::Arc};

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

/// Resolves the requested operation and runs its selected binding.
/// Applications may evaluate values independently before sending or after receiving.
pub struct DefaultOperationInvoker<P> {
    provider: P,
    limits: InvocationLimits,
}
impl<P> fmt::Debug for DefaultOperationInvoker<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DefaultOperationInvoker")
            .finish_non_exhaustive()
    }
}
impl<P: BindingInvoker> DefaultOperationInvoker<P> {
    /// Route calls through the supplied provider using default handoff limits.
    pub fn new(provider: P) -> Self {
        Self {
            provider,
            limits: InvocationLimits::default(),
        }
    }
    /// Select finite queue and encoding bounds for later attempts.
    /// # Errors
    /// Rejects invalid finite handoff limits.
    pub fn with_limits(mut self, limits: InvocationLimits) -> Result<Self, LimitError> {
        self.limits = limits.validate()?;
        Ok(self)
    }
}
impl<P: CanActOnKind> DefaultOperationInvoker<P> {
    /// Resolve an address and select its binding without context, schema work or
    /// provider work other than [`CanActOnKind::can_act_on`] queries.
    /// Read the binding's source, load the context you keep for it, then invoke or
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
impl<P: BindingInvoker + CanActOnKind> DefaultOperationInvoker<P> {
    /// Resolve and select, then return a lazy output-driven attempt. Input
    /// and output handoffs make no claim that a value passed a schema check.
    /// # Errors
    /// Returns malformed-request admission separately from the attempt terminal.
    pub fn invoke<'a>(
        &'a self,
        request: OperationRequest,
        control: CancellationToken,
    ) -> Result<
        Invocation<impl Future<Output = Result<(), InvocationError>> + 'a + use<'a, P>>,
        BoundaryFailure,
    > {
        request.admit()?;
        let selected = resolve(&self.provider, request);
        let binding = selected
            .as_ref()
            .ok()
            .map(|request| request.binding.clone());
        let invocation = binding::invoke(&self.provider, self.limits, selected, control)?;
        Ok(match binding {
            Some(binding) => invocation.with_selected_binding(binding),
            None => invocation,
        })
    }
    /// Resolve and select exactly as invocation, then run advisory work only.
    /// # Errors
    /// Returns malformed-request admission before creating advisory work.
    pub fn preflight<'a>(
        &'a self,
        request: OperationRequest,
        control: CancellationToken,
    ) -> Result<
        impl Future<Output = Result<OperationPreflightResult, InvocationError>> + 'a + use<'a, P>,
        BoundaryFailure,
    > {
        request.admit()?;
        let selected = resolve(&self.provider, request);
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
) -> Result<BindingRequest, InvocationError> {
    let OperationRequest {
        interface,
        address,
        context,
    } = request;
    let binding = select(provider, &interface, &address)?;
    Ok(BindingRequest {
        interface,
        binding: binding.key().to_owned(),
        context,
    })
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
                        .find(|binding| provider.can_act_on(&binding.source().kind()))
                }
                None => {
                    let mut supported = operation
                        .bindings()
                        .into_iter()
                        .filter(|binding| provider.can_act_on(&binding.source().kind()));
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
/// Identify an operation, select a binding and relay its values and outcome.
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
impl<P: BindingInvoker + CanActOnKind> OperationInvoker for DefaultOperationInvoker<P> {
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
