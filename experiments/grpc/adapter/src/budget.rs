//! When the bound call's deadline falls. Through [`crate::GrpcBinding::authorize`] each
//! call gets the grant's deadline counted from its own dispatch.
//! An explicit attempt ([`crate::GrpcBinding::attempt`]) instead fixes one absolute
//! instant before its reflection begins, and its bound call draws on what is left.
//!
//! Every RPC also carries its span as `grpc-timeout`, and tonic's channel enforces that
//! header with its own client timer. That timer is armed from the same instant, so it
//! falls in the same timer tick as the local `timeout_at`, and wins the tick because
//! `timeout_at` polls the RPC first. [`expired_locally`] tells it from a peer's status.
use std::{error::Error, time::Duration};

use tokio::time::Instant;
use tonic::{Status, TimeoutExpired};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Budget {
    /// This span, counted from the call's dispatch. Fresh for every invocation.
    FromDispatch(Duration),
    /// One attempt's instant. Never moved, renewed or shared with another attempt.
    Until(Instant),
}

impl Budget {
    /// At dispatch time `now`: the instant that bounds every wait of the call, and the
    /// span sent as `grpc-timeout`. `None` once an attempt's instant has passed, in which
    /// case the call is not dispatched.
    pub(crate) fn at(self, now: Instant) -> Option<(Instant, Duration)> {
        match self {
            Self::FromDispatch(span) => Some((now + span, span)),
            Self::Until(deadline) => deadline
                .checked_duration_since(now)
                .filter(|left| !left.is_zero())
                .map(|left| (deadline, left)),
        }
    }
}

/// Whether `status` is tonic's client timer for the `grpc-timeout` this crate set,
/// rather than a status the peer sent. tonic reports that timer as `CANCELLED`
/// "Timeout expired" and keeps the [`TimeoutExpired`] it raised in the status's source
/// chain. A status read off the wire has no source, so a peer's `CANCELLED` with the
/// same message stays the peer's. Neither code nor message is consulted.
pub(crate) fn expired_locally(status: &Status) -> bool {
    let mut source = Error::source(status);
    while let Some(error) = source {
        if error.is::<TimeoutExpired>() {
            return true;
        }
        source = error.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn from_dispatch_is_fresh_at_every_dispatch() {
        let start = Instant::now();
        for later in [Duration::ZERO, SECOND, 60 * SECOND] {
            let now = start + later;
            assert_eq!(
                Budget::FromDispatch(2 * SECOND).at(now),
                Some((now + 2 * SECOND, 2 * SECOND)),
                "{later:?}"
            );
        }
    }

    #[test]
    fn an_attempt_instant_only_shrinks_and_is_never_renewed() {
        let start = Instant::now();
        let end = start + 4 * SECOND;
        let budget = Budget::Until(end);
        assert_eq!(budget.at(start), Some((end, 4 * SECOND)));
        // 3 s spent in reflection, a fallback or the caller: the call gets the rest.
        assert_eq!(budget.at(start + 3 * SECOND), Some((end, SECOND)));
        for spent in [4 * SECOND, 5 * SECOND, 60 * SECOND] {
            assert_eq!(budget.at(start + spent), None, "{spent:?}");
        }
        // Asking again changes nothing: there is no state to reset.
        assert_eq!(budget.at(start + 3 * SECOND), Some((end, SECOND)));
    }

    #[test]
    fn reflection_and_call_stay_within_one_deadline_only_under_an_attempt() {
        let (start, deadline) = (Instant::now(), 4 * SECOND);
        let reflected = start + 3 * SECOND;
        let (independent, sent) = Budget::FromDispatch(deadline).at(reflected).expect("fresh");
        assert_eq!((independent - start, sent), (7 * SECOND, deadline));
        let (shared, sent) = Budget::Until(start + deadline)
            .at(reflected)
            .expect("1 s left");
        assert_eq!((shared - start, sent), (deadline, SECOND));
    }

    #[test]
    fn a_status_without_tonics_timer_in_its_source_chain_is_never_local() {
        // A peer's CANCELLED as read off the wire: tonic's own code and message, no source.
        let peer = Status::cancelled("Timeout expired");
        assert!(!expired_locally(&peer));
        // `from_error` hands a boxed status back as it is, still without a source.
        assert!(!expired_locally(&Status::from_error(Box::new(peer))));
        // A source of any other type is not tonic's timer, whatever it says.
        let other = Status::from_error(Box::new(std::io::Error::other("Timeout expired")));
        assert!(Error::source(&other).is_some());
        assert!(!expired_locally(&other));
    }
}
