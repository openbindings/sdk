#![doc = include_str!("../README.md")]
#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod build;
mod erased;
mod error;
mod model;
mod queries;
pub use build::{KindDescriptionBuilder, KindSummaryBuilder};
pub use erased::{
    BoxKindDescriptor, BoxSourceChecker, LocalBoxKindDescriptor, LocalBoxSourceChecker,
};
pub use error::{CheckFailure, CheckRejection, KindError};
pub use model::{
    CheckDescription, CheckResult, CheckSourceRequest, CheckedSource, DescribeKindRequest,
    InvokeDescription, KindDescription, KindSummary, PullDescription,
};
pub use openbindings_context::{
    CarrierError, CarrierErrorKind, Context, ContextChallenge, ContextChallengeResult,
};
pub use openbindings_internal_cancellation::{Cancellation, CancellationToken};
pub use queries::{
    DescriptionLimits, KindDescriptor, KindDescriptorExt, SourceChecker, SourceCheckerExt,
};

/// Version of the adopted kind-descriptor interface, independent of SDK version.
pub const INTERFACE_VERSION: &str = "0.1";
/// Exact interface publication used by this companion.
#[allow(dead_code)] // Read by tools/verify-authority-pins.py.
const APPLIED_INTERFACE_REVISION: &str = "c86799a3994aea2dd6bb722816f9573a41d37d20";

/// Operation key for `listKinds` in the pinned kind-descriptor interface.
pub const LIST_KINDS: &str = "openbindings.kind-descriptor.listKinds";
/// Operation key for `describeKind` in the pinned kind-descriptor interface.
pub const DESCRIBE_KIND: &str = "openbindings.kind-descriptor.describeKind";
/// Operation key for `checkSource` in the pinned kind-descriptor interface.
pub const CHECK_SOURCE: &str = "openbindings.kind-descriptor.checkSource";
