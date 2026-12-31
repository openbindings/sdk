//! Binding invocation and advisory preflight over an explicitly supplied provider.
use crate::{
    BindingRequest, BoundaryFailure, CancellationToken, ContextChallenge, Invocation,
    InvocationError, InvocationLimits, ProviderIo,
    boundary::refused,
    channel::{Shared, terminal::provider_refusal},
    roles::{binding_stop, preflight_exclusions, preflight_stop},
};
use std::{
    future::{Future, poll_fn},
    pin::pin,
    sync::Arc,
    task::Poll,
};

/// Execute an explicitly addressed binding. Neither method selects a binding or
/// validates operation values. Futures may borrow provider configuration and need
/// not implement Send. The provider owns kind-defined effects and cleanup.
/// See [writing a kind implementation](https://github.com/openbindings/sdk/blob/main/docs/writing-a-kind.md)
/// for a complete implementation and the future-drop cancellation model.
pub trait BindingInvoker {
    /// Lazy invocation work, completed with exactly one terminal result.
    type Invoke<'a>: Future<Output = Result<(), InvocationError>>
    where
        Self: 'a;
    /// Separate advisory work. A provider without a prediction can return Ready.
    type Preflight<'a>: Future<Output = Result<Option<ContextChallenge>, InvocationError>>
    where
        Self: 'a;
    /// Run the selected binding. CONTEXT_REQUIRED precedes every output and
    /// observable operation effect; ERR_REFUSED precedes operation effects.
    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        io: ProviderIo,
        control: CancellationToken,
    ) -> Self::Invoke<'a>;
    /// Report a prediction without consuming input, emitting output, dispatching
    /// the requested operation or spending its approval. Ordinary errors carry
    /// no prediction; `ERR_REFUSED` predicts refusal of the same input.
    /// `Ok(None)` means no prediction, not a promise invocation will proceed.
    /// With `type Preflight<'a> = std::future::Ready<Result<Option<ContextChallenge>, InvocationError>>`,
    /// a provider with no prediction implements the body as `std::future::ready(Ok(None))`.
    /// The [binding-invoker interface](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/binding-invoker/README.md)
    /// states that `null` is always conformant, even if invocation needs context.
    fn handle_preflight<'a>(
        &'a self,
        request: BindingRequest,
        control: CancellationToken,
    ) -> Self::Preflight<'a>;
}
/// Optional SDK routing knowledge for operation-name selection. This is not a
/// portable kind-support query. Explicit binding invocation does not consult it.
/// A provider without routing knowledge implements `can_act_on` as `false`,
/// never a blanket `true`. Operation-name selection then fails closed with
/// `ERR_BINDING_NOT_FOUND`; explicit bindings are unaffected.
pub trait CanActOnKind {
    /// Whether this configuration can attempt the source's exact kind string.
    fn can_act_on(&self, kind: &str) -> bool;
}
macro_rules! forward { ($($wrapper:ty),+) => { $(
    impl<P: BindingInvoker + ?Sized> BindingInvoker for $wrapper {
        type Invoke<'a> = P::Invoke<'a> where Self: 'a;
        type Preflight<'a> = P::Preflight<'a> where Self: 'a;
        fn handle_invoke<'a>(&'a self, request: BindingRequest, io: ProviderIo,
            control: CancellationToken) -> Self::Invoke<'a> { (**self).handle_invoke(request, io, control) }
        fn handle_preflight<'a>(&'a self, request: BindingRequest,
            control: CancellationToken) -> Self::Preflight<'a> { (**self).handle_preflight(request, control) }
    }
    impl<P: CanActOnKind + ?Sized> CanActOnKind for $wrapper {
        fn can_act_on(&self, kind: &str) -> bool { (**self).can_act_on(kind) }
    }
)+ }; }
forward!(&P, Box<P>, Arc<P>, std::rc::Rc<P>);

pub(crate) fn require_binding(request: &BindingRequest) -> Result<(), InvocationError> {
    if let Some(code) = binding_stop(request.interface.binding(&request.binding).is_some()) {
        return Err(error(code));
    }
    Ok(())
}
pub(crate) fn error(code: &str) -> InvocationError {
    InvocationError::new(code, None).expect("SDK-owned nonempty error code")
}
pub(crate) fn provider_result(
    result: Result<(), InvocationError>,
    shared: &Shared,
) -> Result<(), InvocationError> {
    result.map_err(|error| {
        // Only the operation layer can fail to select. Its own errors never pass here.
        let Some(refusal) = provider_refusal(error.code()) else {
            return error;
        };
        let (finding, error) = refused(refusal);
        shared.record_finding(finding);
        error
    })
}
pub(crate) fn preflight<
    'a,
    P: BindingInvoker + ?Sized,
    T: 'a,
    M: FnOnce(Option<ContextChallenge>) -> T + 'a,
>(
    provider: &'a P,
    limits: InvocationLimits,
    request: Result<BindingRequest, InvocationError>,
    external: CancellationToken,
    map: M,
) -> impl Future<Output = Result<T, InvocationError>> + 'a + use<'a, P, T, M> {
    let local = CancellationToken::new();
    let provider_control = local.clone();
    map_preflight(
        preflight_job(
            request,
            move |request| provider.handle_preflight(request, provider_control),
            limits,
            external,
            local,
        ),
        map,
    )
}
async fn map_preflight<T, F: Future<Output = Result<Option<ContextChallenge>, InvocationError>>>(
    work: F,
    map: impl FnOnce(Option<ContextChallenge>) -> T,
) -> Result<T, InvocationError> {
    work.await.map(map)
}

async fn preflight_job<F: Future<Output = Result<Option<ContextChallenge>, InvocationError>>>(
    request: Result<BindingRequest, InvocationError>,
    start: impl FnOnce(BindingRequest) -> F,
    limits: InvocationLimits,
    external: CancellationToken,
    local: CancellationToken,
) -> Result<Option<ContextChallenge>, InvocationError> {
    let cancel_on_drop = CancelOnDrop(local.clone());
    let _relay = cancellation_relay(&external, &local);
    let withdrawn = local.is_cancelled() || external.is_cancelled();
    let oversized = !withdrawn
        && request
            .as_ref()
            .is_err_and(|error| !error.fits_handoff(limits.max_error_bytes));
    if let Some(code) = preflight_stop(withdrawn, oversized, false) {
        return Err(error(code));
    }
    let request = request?;
    require_binding(&request)?;
    let mut cancelled = pin!(local.cancelled());
    let mut job = pin!(start(request));
    // Protect constructor panics, then cancel before the provider future drops.
    let _cancel_before_job_drop = cancel_on_drop;
    poll_fn(|cx| {
        // A sibling can resume this check while the caller is waking
        // cancellation listeners, before our own relay has run.
        let withdrawn = cancelled.as_mut().poll(cx).is_ready() || external.is_cancelled();
        if let Some(code) = preflight_stop(withdrawn, false, false) {
            return Poll::Ready(Err(error(code)));
        }
        let result = job.as_mut().poll(cx);
        let withdrawn = local.is_cancelled();
        let (oversized, excluded) = match &result {
            Poll::Ready(Ok(Some(challenge))) if !withdrawn => (
                challenge.value().value().encoded_len() > limits.max_error_bytes,
                false,
            ),
            Poll::Ready(Err(err)) if !withdrawn => {
                let excluded = preflight_exclusions(true).any(|code| code == err.code());
                (
                    !excluded && !err.fits_handoff(limits.max_error_bytes),
                    excluded,
                )
            }
            _ => (false, false),
        };
        match preflight_stop(withdrawn, oversized, excluded) {
            Some(code) => Poll::Ready(Err(error(code))),
            None => result,
        }
    })
    .await
}
struct CancelOnDrop(CancellationToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
// Shared with the other asynchronous companions; scoped to this call.
pub(crate) use openbindings_internal_cancellation::relay as cancellation_relay;

/// External cancellation revokes shared handoffs synchronously. Independently
/// polled provider handles cannot release accepted values after cancel returns.
pub(crate) fn invocation_relay(
    external: &CancellationToken,
    shared: &Arc<Shared>,
) -> crate::Cancellation {
    struct Cancel(Arc<Shared>);
    impl std::task::Wake for Cancel {
        fn wake(self: Arc<Self>) {
            self.0.settle(Err(InvocationError::cancelled()));
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.settle(Err(InvocationError::cancelled()));
        }
    }
    let waker = std::task::Waker::from(Arc::new(Cancel(shared.clone())));
    let mut registration = external.cancelled();
    if std::pin::Pin::new(&mut registration)
        .poll(&mut std::task::Context::from_waker(&waker))
        .is_ready()
    {
        shared.settle(Err(InvocationError::cancelled()));
    }
    registration
}

/// Checked binding calls. Import this trait to call a [`BindingInvoker`].
/// Implementers provide `handle_*` hooks; this blanket implementation owns admission,
/// cancellation and result checks. Explicit hook calls bypass these checks.
pub trait BindingInvokerExt: BindingInvoker {
    /// Admit a request and return a lazy, output-driven invocation.
    /// # Errors
    /// Returns local request admission failure before any provider work.
    fn invoke(
        &self,
        request: BindingRequest,
        control: CancellationToken,
    ) -> Result<Invocation<impl Future<Output = Result<(), InvocationError>>>, BoundaryFailure>;
    /// Invoke with caller-selected handoff limits.
    /// # Errors
    /// Rejects invalid limits or malformed requests before any provider work.
    fn invoke_with_limits(
        &self,
        request: BindingRequest,
        control: CancellationToken,
        limits: InvocationLimits,
    ) -> Result<Invocation<impl Future<Output = Result<(), InvocationError>>>, BoundaryFailure>;
    /// Admit an advisory request without constructing invocation I/O.
    /// `None` means no prediction; it does not promise invocation will proceed.
    /// # Errors
    /// Returns local request admission failure before advisory work.
    fn preflight(
        &self,
        request: BindingRequest,
        control: CancellationToken,
    ) -> Result<
        impl Future<Output = Result<Option<ContextChallenge>, InvocationError>>,
        BoundaryFailure,
    >;
    /// Preflight with caller-selected error/challenge encoding limits.
    /// # Errors
    /// Rejects invalid limits or malformed requests before advisory work.
    fn preflight_with_limits(
        &self,
        request: BindingRequest,
        control: CancellationToken,
        limits: InvocationLimits,
    ) -> Result<
        impl Future<Output = Result<Option<ContextChallenge>, InvocationError>>,
        BoundaryFailure,
    >;
}
impl<P: BindingInvoker + ?Sized> BindingInvokerExt for P {
    fn invoke(
        &self,
        request: BindingRequest,
        control: CancellationToken,
    ) -> Result<Invocation<impl Future<Output = Result<(), InvocationError>>>, BoundaryFailure>
    {
        invoke(self, InvocationLimits::default(), Ok(request), control)
    }
    fn invoke_with_limits(
        &self,
        request: BindingRequest,
        control: CancellationToken,
        limits: InvocationLimits,
    ) -> Result<Invocation<impl Future<Output = Result<(), InvocationError>>>, BoundaryFailure>
    {
        invoke(self, limits.validate()?, Ok(request), control)
    }
    fn preflight(
        &self,
        request: BindingRequest,
        control: CancellationToken,
    ) -> Result<
        impl Future<Output = Result<Option<ContextChallenge>, InvocationError>>,
        BoundaryFailure,
    > {
        preflight_call(self, InvocationLimits::default(), request, control)
    }
    fn preflight_with_limits(
        &self,
        request: BindingRequest,
        control: CancellationToken,
        limits: InvocationLimits,
    ) -> Result<
        impl Future<Output = Result<Option<ContextChallenge>, InvocationError>>,
        BoundaryFailure,
    > {
        preflight_call(self, limits.validate()?, request, control)
    }
}

pub(crate) fn invoke<'a, P: BindingInvoker + ?Sized>(
    provider: &'a P,
    limits: InvocationLimits,
    request: Result<BindingRequest, InvocationError>,
    control: CancellationToken,
) -> Result<
    Invocation<impl Future<Output = Result<(), InvocationError>> + 'a + use<'a, P>>,
    BoundaryFailure,
> {
    if let Ok(request) = &request {
        request.admit()?;
    }
    let shared = Shared::new(limits);
    let local = shared.control();
    let io = ProviderIo::new(shared.clone());
    let future = crate::channel::driver::drive(
        move || {
            // Selection failures belong to the invocation. Keep them out of
            // provider_result, which forbids provider-owned selection errors.
            let request = request?;
            require_binding(&request)?;
            Ok(provider.handle_invoke(request, io, local))
        },
        control,
        shared.clone(),
        provider_result,
    );
    Ok(Invocation::from_parts(shared, future))
}

pub(crate) fn preflight_call<'a, P: BindingInvoker + ?Sized>(
    provider: &'a P,
    limits: InvocationLimits,
    request: BindingRequest,
    control: CancellationToken,
) -> Result<
    impl Future<Output = Result<Option<ContextChallenge>, InvocationError>> + 'a + use<'a, P>,
    BoundaryFailure,
> {
    request.admit()?;
    Ok(preflight(
        provider,
        limits,
        Ok(request),
        control,
        std::convert::identity,
    ))
}
