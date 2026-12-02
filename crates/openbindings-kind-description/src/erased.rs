//! Boxed twins of the kind descriptor and source checker roles, for a host that
//! holds several kinds' providers behind one type.
use crate::{
    CheckFailure, CheckSourceRequest, CheckedSource, DescribeKindRequest, KindDescription,
    KindDescriptor, KindSummary, SourceChecker,
};
use openbindings_internal_cancellation::CancellationToken;
use std::{fmt, future::Future, pin::Pin};

/// A provider with its native error mapped to the host's.
struct Mapped<K, M> {
    inner: K,
    error: M,
}

macro_rules! boxed_descriptor {
    (
        $(#[$meta:meta])*
        $name:ident, $erased:ident,
        future: [$($future:tt)*], object: [$($object:tt)*], bounds: [$($bounds:tt)*]
    ) => {
        trait $erased<E> {
            fn erased_list(
                &self,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<KindSummary>, E>> $($future)* + '_>>;
            fn erased_describe(
                &self,
                request: DescribeKindRequest,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<KindDescription, E>> $($future)* + '_>>;
        }
        impl<K, E> $erased<E> for Mapped<K, fn(K::Error) -> E>
        where
            K: KindDescriptor + 'static,
            E: 'static,
            $($bounds)*
        {
            fn erased_list(
                &self,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<KindSummary>, E>> $($future)* + '_>> {
                let (work, error) = (self.inner.handle_list_kinds(control), self.error);
                Box::pin(async move { work.await.map_err(error) })
            }
            fn erased_describe(
                &self,
                request: DescribeKindRequest,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<KindDescription, E>> $($future)* + '_>> {
                let (work, error) = (self.inner.handle_describe_kind(request, control), self.error);
                Box::pin(async move { work.await.map_err(error) })
            }
        }

        $(#[$meta])*
        pub struct $name<E>(Box<dyn $erased<E> $($object)*>);
        impl<E: 'static> $name<E> {
            /// Box a descriptor, mapping its native error to `E` with `error`, which
            /// may be `std::convert::identity`. Its hooks are forwarded unchanged.
            pub fn new<K>(descriptor: K, error: fn(K::Error) -> E) -> Self
            where
                K: KindDescriptor + 'static,
                $($bounds)*
            {
                Self(Box::new(Mapped { inner: descriptor, error }))
            }
        }
        impl<E> fmt::Debug for $name<E> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
        impl<E> KindDescriptor for $name<E> {
            type Error = E;
            type List<'a> = Pin<Box<dyn Future<Output = Result<Vec<KindSummary>, E>> $($future)* + 'a>>
            where
                Self: 'a;
            type Describe<'a> = Pin<Box<dyn Future<Output = Result<KindDescription, E>> $($future)* + 'a>>
            where
                Self: 'a;
            fn handle_list_kinds(&self, control: CancellationToken) -> Self::List<'_> {
                self.0.erased_list(control)
            }
            fn handle_describe_kind(
                &self,
                request: DescribeKindRequest,
                control: CancellationToken,
            ) -> Self::Describe<'_> {
                self.0.erased_describe(request, control)
            }
        }
    };
}

macro_rules! boxed_checker {
    (
        $(#[$meta:meta])*
        $name:ident, $erased:ident,
        future: [$($future:tt)*], object: [$($object:tt)*], bounds: [$($bounds:tt)*]
    ) => {
        trait $erased<E> {
            fn erased_check(
                &self,
                request: CheckSourceRequest,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<CheckedSource, CheckFailure<E>>> $($future)* + '_>>;
        }
        impl<K, E> $erased<E> for Mapped<K, fn(K::Error) -> E>
        where
            K: SourceChecker + 'static,
            E: 'static,
            $($bounds)*
        {
            fn erased_check(
                &self,
                request: CheckSourceRequest,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<CheckedSource, CheckFailure<E>>> $($future)* + '_>> {
                let (work, error) = (self.inner.handle_check_source(request, control), self.error);
                Box::pin(async move { work.await.map_err(|failure| failure.map_error(error)) })
            }
        }

        $(#[$meta])*
        pub struct $name<E>(Box<dyn $erased<E> $($object)*>);
        impl<E: 'static> $name<E> {
            /// Box a checker, mapping its native operational error to `E` with
            /// `error`, which may be `std::convert::identity`. Rejections and context
            /// challenges pass through unchanged.
            pub fn new<K>(checker: K, error: fn(K::Error) -> E) -> Self
            where
                K: SourceChecker + 'static,
                $($bounds)*
            {
                Self(Box::new(Mapped { inner: checker, error }))
            }
        }
        impl<E> fmt::Debug for $name<E> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
        impl<E> SourceChecker for $name<E> {
            type Error = E;
            type Check<'a> = Pin<Box<dyn Future<Output = Result<CheckedSource, CheckFailure<E>>> $($future)* + 'a>>
            where
                Self: 'a;
            fn handle_check_source(
                &self,
                request: CheckSourceRequest,
                control: CancellationToken,
            ) -> Self::Check<'_> {
                self.0.erased_check(request, control)
            }
        }
    };
}

boxed_descriptor! {
    /// Any `Send + Sync` kind descriptor behind one type, with `Send` futures and
    /// its native error mapped to `E`.
    ///
    /// The role traits' borrowed associated futures keep them from being trait
    /// objects, so a host that serves several kinds holds each kind's descriptor
    /// as this boxed twin. It implements [`KindDescriptor`] itself, so the checked
    /// calls of [`crate::KindDescriptorExt`] work over it unchanged. Each call
    /// allocates its future once; a descriptor used through its own type pays
    /// nothing. For local futures, use [`LocalBoxKindDescriptor`].
    BoxKindDescriptor, SendDescriptor,
    future: [+ Send], object: [+ Send + Sync],
    bounds: [K: Send + Sync, for<'a> K::List<'a>: Send, for<'a> K::Describe<'a>: Send,]
}
boxed_descriptor! {
    /// Any kind descriptor behind one type, with local futures, for a host that
    /// polls on one thread or holds `!Send` state. See [`BoxKindDescriptor`].
    LocalBoxKindDescriptor, LocalDescriptor,
    future: [], object: [], bounds: []
}
boxed_checker! {
    /// Any `Send + Sync` source checker behind one type, with `Send` futures and
    /// its native error mapped to `E`. It implements [`SourceChecker`], so
    /// [`crate::SourceCheckerExt`] works over it. See [`BoxKindDescriptor`].
    BoxSourceChecker, SendChecker,
    future: [+ Send], object: [+ Send + Sync],
    bounds: [K: Send + Sync, for<'a> K::Check<'a>: Send,]
}
boxed_checker! {
    /// Any source checker behind one type, with local futures. See
    /// [`BoxSourceChecker`].
    LocalBoxSourceChecker, LocalChecker,
    future: [], object: [], bounds: []
}
