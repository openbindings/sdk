use crate::{CarrierError, model};
use openbindings::{JsonObject, JsonStringRef, JsonValue};
use std::fmt;

/// The check's answer that it will not stand behind the proposed source.
#[derive(Clone)]
pub struct CheckRejection {
    value: JsonObject,
    rejection: JsonObject,
}
impl CheckRejection {
    /// Admit `{rejection: {code, message}}` with nonempty exact strings.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        let value = model::object(value, None)?;
        let details = model::field(&value, "rejection")?;
        let rejection = (|| {
            let rejection = model::object(details.to_owned(), None)?;
            model::string(model::field(&rejection, "code")?, "code", true)?;
            model::string(model::field(&rejection, "message")?, "message", true)?;
            Ok(rejection)
        })()
        .map_err(|error| model::in_field(error, "rejection"))?;
        Ok(Self { value, rejection })
    }
    /// Borrow the kind's exact rejection code.
    pub fn code(&self) -> JsonStringRef<'_> {
        self.rejection
            .value()
            .get("code")
            .and_then(|v| v.as_string())
            .expect("admitted code")
    }
    /// Borrow the exact message intended for the person checking the entry.
    pub fn message(&self) -> JsonStringRef<'_> {
        self.rejection
            .value()
            .get("message")
            .and_then(|v| v.as_string())
            .expect("admitted message")
    }
    /// Retain optional rejection data, distinguishing absence from JSON null.
    pub fn data(&self) -> Option<JsonValue> {
        self.rejection
            .value()
            .get("data")
            .map(|value| value.to_owned())
    }
    /// Borrow the complete original answer.
    pub fn value(&self) -> &JsonObject {
        &self.value
    }
}
impl fmt::Debug for CheckRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckRejection").finish_non_exhaustive()
    }
}

/// An unsuccessful source check, distinct from local caller admission or limits.
#[derive(Clone)]
#[non_exhaustive]
pub enum CheckFailure<E = std::convert::Infallible> {
    /// The provider cooperatively stopped a cancelled call; not a portable rejection code.
    Cancelled,
    /// Native acquisition, decoding or carrier-admission failure. This makes no
    /// claim that the kind rejected the proposed entry.
    Operational(E),
}
impl<E> CheckFailure<E> {
    /// Transform the native operational error. Cancellation bypasses the closure.
    #[inline]
    pub fn map_error<F>(self, map: impl FnOnce(E) -> F) -> CheckFailure<F> {
        match self {
            Self::Operational(error) => CheckFailure::Operational(map(error)),
            Self::Cancelled => CheckFailure::Cancelled,
        }
    }
}
impl<E> fmt::Debug for CheckFailure<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "CheckFailure::Cancelled",
            Self::Operational(_) => "CheckFailure::Operational { .. }",
        })
    }
}
impl<E: fmt::Display> fmt::Display for CheckFailure<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("source checking was cancelled"),
            Self::Operational(_) => f.write_str("source checking could not complete"),
        }
    }
}
impl<E: std::error::Error + 'static> std::error::Error for CheckFailure<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Operational(error) => Some(error),
            _ => None,
        }
    }
}

/// Local caller failures are distinct from the provider's own failure type.
#[non_exhaustive]
pub enum KindError<E> {
    /// The provider's unsuccessful result, without converting it to a verdict.
    Provider(E),
    /// The caller cancelled the attempt.
    Cancelled,
    /// The response names a different kind from the request.
    KindMismatch,
    /// A configured carrier handoff bound was reached. Formatting omits the label; match to read it.
    LimitExceeded(&'static str),
}
impl<E> KindError<E> {
    /// Transform only the provider failure, preserving local caller failures
    /// without calling the closure for them.
    /// For source checks, map the nested [`CheckFailure`] separately.
    #[inline]
    pub fn map_error<F>(self, map: impl FnOnce(E) -> F) -> KindError<F> {
        match self {
            Self::Provider(error) => KindError::Provider(map(error)),
            Self::Cancelled => KindError::Cancelled,
            Self::KindMismatch => KindError::KindMismatch,
            Self::LimitExceeded(resource) => KindError::LimitExceeded(resource),
        }
    }
}
impl<E> fmt::Debug for KindError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(_) => f.write_str("KindError::Provider { .. }"),
            Self::Cancelled => f.write_str("KindError::Cancelled"),
            Self::KindMismatch => f.write_str("KindError::KindMismatch"),
            Self::LimitExceeded(_) => f.write_str("KindError::LimitExceeded { .. }"),
        }
    }
}
impl<E: fmt::Display> fmt::Display for KindError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(_) => {
                f.write_str("the provider did not complete the request successfully")
            }
            Self::Cancelled => f.write_str("the caller cancelled the request"),
            Self::KindMismatch => f.write_str("the response names a different kind"),
            Self::LimitExceeded(_) => {
                f.write_str("the carrier exceeds the configured handoff limit")
            }
        }
    }
}
impl<E: std::error::Error + 'static> std::error::Error for KindError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Provider(error) => Some(error),
            _ => None,
        }
    }
}
