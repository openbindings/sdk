//! One error type for every kind's native error, so the host's boxed role twins
//! share an error type.
use std::{error::Error, fmt};

/// What the host needs of a kind's native error. The role traits ask nothing of it.
pub trait NativeError: Error + Send + Sync + 'static {}
impl<E: Error + Send + Sync + 'static> NativeError for E {}

/// Any kind's native error behind one type.
///
/// `Box<dyn Error>` does not implement `Error`, so `PullError<Box<dyn Error>>` has no
/// `source()`. This newtype is an `Error` whose source is the adapter's own value.
/// Its `Display` is fixed text; the adapter's wording is reached only through `source()`.
pub struct KindFault(Box<dyn Error + Send + Sync + 'static>);
impl KindFault {
    /// Keep an adapter's own error for the host's error chain.
    pub fn new(native: impl NativeError) -> Self {
        Self(Box::new(native))
    }
}
impl fmt::Debug for KindFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KindFault { .. }")
    }
}
impl fmt::Display for KindFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the kind's adapter reported a failure of its own")
    }
}
impl Error for KindFault {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.0)
    }
}
