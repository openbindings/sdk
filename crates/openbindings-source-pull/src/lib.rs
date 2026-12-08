#![doc = include_str!("../README.md")]
#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod budget;
mod carrier;
mod erased;
mod error;
mod model;
mod pull;
mod relationships;
mod request;
mod validation;
pub use budget::PullLimits;
pub use erased::{BoxSourcePuller, LocalBoxSourcePuller};
pub use error::{PullValidationError, RelationshipError, RelationshipErrorKind, RequestError};
pub use model::*;
pub use openbindings_context::{
    CarrierError, CarrierErrorKind, Context, ContextChallenge, ContextChallengeResult,
};
pub use openbindings_internal_cancellation::{Cancellation, CancellationToken};
pub use pull::{PullError, PullFailure, PullOutcome, SourcePuller, SourcePullerExt};
pub use request::PullRequest;

/// Adopted source-puller interface version, independent of the SDK version.
pub const INTERFACE_VERSION: &str = "0.1";
/// Exact interface publication used by this companion.
#[allow(dead_code)] // Read by tools/verify-authority-pins.py.
const APPLIED_INTERFACE_REVISION: &str = "100cbfbea69de107daf10d3bbf388c3f7b57e59a";

/// Operation key for `pullSource` in the pinned source-puller interface.
pub const PULL_SOURCE: &str = "openbindings.source-puller.pullSource";
