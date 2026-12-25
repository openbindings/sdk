#![doc = include_str!("../README.md")]
// A method that returns `Self` is a builder step; dropping its result loses the change.
#![warn(clippy::return_self_not_must_use)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
mod json;

mod native;
mod uri;
mod version;
pub use json::*;
pub use version::*;

mod conformance;
mod document;
pub use conformance::effective::api as native_references;
pub use conformance::*;
mod fixed_schema;
pub use document::*;

mod schema;
pub use schema::*;

mod control;
pub use control::*;

#[cfg(feature = "native-qualification")]
#[doc(hidden)]
pub use conformance::effective::qualification;
