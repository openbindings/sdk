#![doc = include_str!("../README.md")]
// A method that returns `Self` is a builder step; dropping its result loses the change.
#![warn(clippy::return_self_not_must_use)]
#![forbid(unsafe_code)]
#[doc(hidden)]
pub mod allocation;
pub mod backend;
mod depth;
#[warn(missing_docs)]
mod export;
#[warn(missing_docs)]
mod json;
#[cfg(test)]
mod probe;
mod raw;
#[doc(hidden)]
pub use raw::scan::scan_for_host;
#[cfg(test)]
mod result_builder;
pub use json::*;
#[warn(missing_docs)]
mod number;
pub use number::JsonNumberRef;
#[warn(missing_docs)]
mod object;
pub use object::{JsonAccessError, JsonObject};
#[warn(missing_docs)]
mod pointer;
pub use pointer::{Pointer, PointerError};

pub mod decimal;
pub mod numeric;
#[warn(missing_docs)]
pub mod work;

#[warn(missing_docs)]
mod conversion;
pub use conversion::{ValueConversionError, ValueConversionErrorKind};
mod construct;

pub use conversion::{NativeBuilder, ValueConversionError as BuildError};
