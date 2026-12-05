// A method that returns Self is a builder step; dropping it loses the change.
#![warn(clippy::return_self_not_must_use)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![doc = include_str!("../README.md")]

mod binding;
mod boundary;
mod channel;
mod erased;
mod error;
mod operation;
mod value;

pub use binding::{BindingInvoker, BindingInvokerExt, InvocationSupport};
pub use boundary::{BoundaryFailure, BoundaryFailureKind};
pub use channel::{
    Invocation, InvocationControl, InvocationInput, InvocationLimits, InvocationOutput, LimitError,
    OutputEvent, OutputFrame, ProviderInput, ProviderIo, ProviderOutput, WriteError,
};
pub use erased::{BoxBindingInvoker, LocalBoxBindingInvoker};
pub use error::InvocationError;
pub use openbindings_context::{CarrierError, CarrierErrorKind, Context, ContextChallenge};
pub use operation::{
    BindingChoice, DefaultOperationInvoker, Direction, OperationAddress, OperationInvoker,
    OperationPreflightResult, OperationPreparationFailure, OperationRequest, PreparedOperation,
    ValidationEvidence, ValidationFailure,
};
pub use value::BindingRequest;

/// Version of the binding and operation invocation interfaces, independent of the OpenBindings specification version.
pub const INTERFACE_VERSION: &str = "0.1";
/// Immutable current interfaces revision targeted by this implementation.
#[allow(dead_code)] // Read by tools/verify-authority-pins.py.
const APPLIED_INTERFACE_REVISION: &str = "c86799a3994aea2dd6bb722816f9573a41d37d20";

pub use openbindings_internal_cancellation::{Cancellation, CancellationToken};

/// Operation key for `invokeBinding` in the pinned binding-invoker interface.
pub const INVOKE_BINDING: &str = "openbindings.binding-invoker.invokeBinding";
/// Operation key for `preflightBinding` in the pinned binding-invoker interface.
pub const PREFLIGHT_BINDING: &str = "openbindings.binding-invoker.preflightBinding";
