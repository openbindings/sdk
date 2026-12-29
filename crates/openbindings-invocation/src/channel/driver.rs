//! Shared lazy invocation lifecycle, independent of binding or operation policy.
use super::Shared;
use crate::{CancellationToken, InvocationError, binding::invocation_relay};
use std::{
    future::{Future, poll_fn},
    pin::pin,
    sync::Arc,
    task::Poll,
};

/// Keep the GAT projection outside the state machine to preserve conditional Send.
pub(crate) fn drive<F: Future<Output = Result<(), InvocationError>>>(
    start: impl FnOnce() -> Result<F, InvocationError>,
    external: CancellationToken,
    shared: Arc<Shared>,
    finish: fn(Result<(), InvocationError>, &Shared) -> Result<(), InvocationError>,
) -> impl Future<Output = Result<(), InvocationError>> {
    // Attach cancellation before exposing either handle. The registration
    // lives with the lazy driver, even if output is never polled.
    let relay = invocation_relay(&external, &shared);
    async move {
        let _relay = relay;
        let local = shared.control();
        // A caller wake can drive this invocation while the parent is
        // still notifying siblings. Its flag is already set, even if
        // the relay to this call has not run yet.
        if local.is_cancelled() || external.is_cancelled() {
            return Err(InvocationError::cancelled());
        }
        let mut cancelled = pin!(local.cancelled());
        let mut job = pin!(start()?);
        poll_fn(|cx| {
            if let Some(outcome) = shared.outcome() {
                return Poll::Ready(outcome);
            }
            // As on first entry, an earlier sibling wake can drive this
            // call before our own relay fires. Observe the parent again
            // before giving the provider another poll.
            if cancelled.as_mut().poll(cx).is_ready() || external.is_cancelled() {
                return Poll::Ready(Err(InvocationError::cancelled()));
            }
            let result = job.as_mut().poll(cx);
            if let Some(outcome) = shared.outcome() {
                Poll::Ready(outcome)
            } else if local.is_cancelled() {
                Poll::Ready(Err(InvocationError::cancelled()))
            } else {
                result.map(|result| finish(result, &shared))
            }
        })
        .await
    }
}
