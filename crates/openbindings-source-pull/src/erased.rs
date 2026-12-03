//! Boxed twins of the source puller role, for a host that holds several kinds'
//! pullers behind one type.
use crate::{PullFailure, PullOutcome, PullRequest, SourcePuller};
use openbindings_internal_cancellation::CancellationToken;
use std::{fmt, future::Future, pin::Pin};

/// A puller with its native error mapped to the host's.
struct Mapped<K, M> {
    inner: K,
    error: M,
}

macro_rules! boxed_puller {
    (
        $(#[$meta:meta])*
        $name:ident, $erased:ident,
        future: [$($future:tt)*], object: [$($object:tt)*], bounds: [$($bounds:tt)*]
    ) => {
        trait $erased<E> {
            fn erased_pull(
                &self,
                request: PullRequest,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<PullOutcome, PullFailure<E>>> $($future)* + '_>>;
        }
        impl<K, E> $erased<E> for Mapped<K, fn(K::Error) -> E>
        where
            K: SourcePuller + 'static,
            E: 'static,
            $($bounds)*
        {
            fn erased_pull(
                &self,
                request: PullRequest,
                control: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<PullOutcome, PullFailure<E>>> $($future)* + '_>> {
                let (work, error) = (self.inner.handle_pull_source(request, control), self.error);
                Box::pin(async move { work.await.map_err(|failure| failure.map_error(error)) })
            }
        }

        $(#[$meta])*
        pub struct $name<E>(Box<dyn $erased<E> $($object)*>);
        impl<E: 'static> $name<E> {
            /// Box a puller, mapping its native operational error to `E` with
            /// `error`, which may be `std::convert::identity`. Context challenges
            /// pass through unchanged.
            pub fn new<K>(puller: K, error: fn(K::Error) -> E) -> Self
            where
                K: SourcePuller + 'static,
                $($bounds)*
            {
                Self(Box::new(Mapped { inner: puller, error }))
            }
        }
        impl<E> fmt::Debug for $name<E> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
        impl<E> SourcePuller for $name<E> {
            type Error = E;
            type Pull<'a> = Pin<Box<dyn Future<Output = Result<PullOutcome, PullFailure<E>>> $($future)* + 'a>>
            where
                Self: 'a;
            fn handle_pull_source(
                &self,
                request: PullRequest,
                control: CancellationToken,
            ) -> Self::Pull<'_> {
                self.0.erased_pull(request, control)
            }
        }
    };
}

boxed_puller! {
    /// Any `Send + Sync` source puller behind one type, with `Send` futures and its
    /// native error mapped to `E`.
    ///
    /// The role traits' borrowed associated futures keep them from being trait
    /// objects, so a host that serves several kinds holds each kind's puller as
    /// this boxed twin. It implements [`SourcePuller`] itself, so the checked calls
    /// of [`crate::SourcePullerExt`] work over it unchanged. Each call allocates its
    /// future once; a puller used through its own type pays nothing. For local
    /// futures, use [`LocalBoxSourcePuller`].
    BoxSourcePuller, SendPuller,
    future: [+ Send], object: [+ Send + Sync],
    bounds: [K: Send + Sync, for<'a> K::Pull<'a>: Send,]
}
boxed_puller! {
    /// Any source puller behind one type, with local futures, for a host that
    /// polls on one thread or holds `!Send` state. See [`BoxSourcePuller`].
    LocalBoxSourcePuller, LocalPuller,
    future: [], object: [], bounds: []
}
