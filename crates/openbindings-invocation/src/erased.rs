//! Boxed twins of the binding invoker role, for a host that holds several kinds'
//! invokers behind one type.
use crate::{
    BindingInvoker, BindingRequest, CancellationToken, ContextChallenge, InvocationError,
    InvocationSupport, ProviderIo,
};
use std::{fmt, future::Future, pin::Pin};

type Invoked = Result<(), InvocationError>;
type Preflighted = Result<Option<ContextChallenge>, InvocationError>;

macro_rules! boxed_invoker {
    (
        $(#[$meta:meta])*
        $name:ident, $erased:ident,
        future: [$($future:tt)*], object: [$($object:tt)*], bounds: [$($bounds:tt)*]
    ) => {
        trait $erased {
            fn erased_invoke<'a>(
                &'a self,
                request: BindingRequest,
                io: ProviderIo,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Invoked> $($future)* + 'a>>;
            fn erased_preflight<'a>(
                &'a self,
                request: BindingRequest,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Preflighted> $($future)* + 'a>>;
            fn erased_can_invoke(&self, kind: &str) -> bool;
        }
        impl<I> $erased for I
        where
            I: BindingInvoker + InvocationSupport + 'static,
            $($bounds)*
        {
            fn erased_invoke<'a>(
                &'a self,
                request: BindingRequest,
                io: ProviderIo,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Invoked> $($future)* + 'a>> {
                Box::pin(self.handle_invoke(request, io, control))
            }
            fn erased_preflight<'a>(
                &'a self,
                request: BindingRequest,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Preflighted> $($future)* + 'a>> {
                Box::pin(self.handle_preflight(request, control))
            }
            fn erased_can_invoke(&self, kind: &str) -> bool {
                self.can_invoke(kind)
            }
        }

        $(#[$meta])*
        pub struct $name(Box<dyn $erased $($object)*>);
        impl $name {
            /// Box an invoker. Its hooks and routing answer are forwarded unchanged.
            pub fn new<I>(invoker: I) -> Self
            where
                I: BindingInvoker + InvocationSupport + 'static,
                $($bounds)*
            {
                Self(Box::new(invoker))
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
        impl BindingInvoker for $name {
            type Invoke<'a> = Pin<Box<dyn Future<Output = Invoked> $($future)* + 'a>>;
            type Preflight<'a> = Pin<Box<dyn Future<Output = Preflighted> $($future)* + 'a>>;
            fn handle_invoke<'a>(
                &'a self,
                request: BindingRequest,
                io: ProviderIo,
                control: CancellationToken,
            ) -> Self::Invoke<'a> {
                self.0.erased_invoke(request, io, control)
            }
            fn handle_preflight<'a>(
                &'a self,
                request: BindingRequest,
                control: CancellationToken,
            ) -> Self::Preflight<'a> {
                self.0.erased_preflight(request, control)
            }
        }
        impl InvocationSupport for $name {
            fn can_invoke(&self, kind: &str) -> bool {
                self.0.erased_can_invoke(kind)
            }
        }
    };
}

boxed_invoker! {
    /// Any `Send + Sync` binding invoker behind one type, with `Send` futures.
    ///
    /// The role traits' borrowed associated futures keep them from being trait
    /// objects, so a host that routes among several kinds holds each kind's invoker
    /// as this boxed twin. It implements [`BindingInvoker`] and
    /// [`InvocationSupport`] itself, so the checked calls of
    /// [`crate::BindingInvokerExt`] and [`crate::DefaultOperationInvoker`] work
    /// over it unchanged. Each call allocates its future once; an invoker used
    /// through its own type pays nothing. For local futures, use
    /// [`LocalBoxBindingInvoker`].
    ///
    /// ```
    /// # use openbindings_invocation::*;
    /// # use std::future::{Ready, ready};
    /// # struct Echo;
    /// # impl BindingInvoker for Echo {
    /// #     type Invoke<'a> = Ready<Result<(), InvocationError>>;
    /// #     type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    /// #     fn handle_invoke<'a>(&'a self, _: BindingRequest, _: ProviderIo, _: CancellationToken) -> Self::Invoke<'a> { ready(Ok(())) }
    /// #     fn handle_preflight<'a>(&'a self, _: BindingRequest, _: CancellationToken) -> Self::Preflight<'a> { ready(Ok(None)) }
    /// # }
    /// # impl InvocationSupport for Echo { fn can_invoke(&self, kind: &str) -> bool { kind == "example.echo" } }
    /// use std::collections::BTreeMap;
    /// let mut invokers: BTreeMap<&str, BoxBindingInvoker> = BTreeMap::new();
    /// invokers.insert("example.echo", BoxBindingInvoker::new(Echo));
    /// assert!(invokers["example.echo"].can_invoke("example.echo"));
    /// ```
    BoxBindingInvoker, SendInvoker,
    future: [+ Send], object: [+ Send + Sync],
    bounds: [I: Send + Sync, for<'a> I::Invoke<'a>: Send, for<'a> I::Preflight<'a>: Send,]
}
boxed_invoker! {
    /// Any binding invoker behind one type, with local futures, for a host that
    /// polls on one thread or holds `!Send` state. See [`BoxBindingInvoker`].
    LocalBoxBindingInvoker, LocalInvoker,
    future: [], object: [], bounds: []
}
