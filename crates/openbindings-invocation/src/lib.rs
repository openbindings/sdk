// A method that returns Self is a builder step; dropping it loses the change.
#![warn(clippy::return_self_not_must_use)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![doc = include_str!("../README.md")]

mod binding;
mod boundary;
mod carrier;
mod channel;
mod erased;
mod error;
mod operation;
mod roles;
mod value;

pub use binding::{BindingInvoker, BindingInvokerExt, CanActOnKind};
pub use boundary::{BoundaryFailure, BoundaryFailureKind};
pub use channel::{
    Invocation, InvocationControl, InvocationInput, InvocationLimits, InvocationOutput, LimitError,
    OutputEvent, OutputFrame, ProviderInput, ProviderIo, ProviderOutput, WriteError,
};
pub use erased::{BoxBindingInvoker, LocalBoxBindingInvoker};
pub use error::InvocationError;
pub use openbindings_context::{CarrierError, CarrierErrorKind, Context, ContextChallenge};
pub use operation::{
    DefaultOperationInvoker, OperationAddress, OperationInvoker, OperationPreflightResult,
    OperationRequest,
};
pub use value::BindingRequest;

/// Version of the binding and operation invocation interfaces, independent of the OpenBindings specification version.
pub const INTERFACE_VERSION: &str = "0.1";
/// Immutable current interfaces revision targeted by this implementation.
#[allow(dead_code)] // Read by tools/verify-authority-pins.py.
const APPLIED_INTERFACE_REVISION: &str = "cefb97e8d86d96ab7a75c877bfbf48b6993b40dd";

pub use openbindings_internal_cancellation::{Cancellation, CancellationToken};

/// Operation key for `invokeBinding` in the pinned binding-invoker interface.
pub const INVOKE_BINDING: &str = "openbindings.binding-invoker.invokeBinding";
/// Operation key for `preflightBinding` in the pinned binding-invoker interface.
pub const PREFLIGHT_BINDING: &str = "openbindings.binding-invoker.preflightBinding";
