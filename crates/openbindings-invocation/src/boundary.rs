//! Local invocation admission and bounded encoding, separate from wire failures.
use crate::{CarrierError, CarrierErrorKind, InvocationError, channel::terminal::Refusal};
use openbindings::{JsonKind, JsonLimits, JsonRef, JsonValue};
use serde::Serialize;
use std::{borrow::Cow, collections::BTreeSet, fmt};

/// A local request, provider-result or resource-policy failure.
/// This record never becomes portable invocation error data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundaryFailure {
    kind: BoundaryFailureKind,
    path: &'static str,
}
impl BoundaryFailure {
    /// The structural or local policy cause.
    pub fn kind(&self) -> BoundaryFailureKind {
        self.kind.clone()
    }
    /// A fixed SDK path; no authored member name is copied into it.
    pub fn path(&self) -> &'static str {
        self.path
    }
}
impl fmt::Display for BoundaryFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            BoundaryFailureKind::Carrier(_) => {
                write!(f, "invalid invocation carrier at {}", self.path)
            }
            kind => write!(f, "{kind:?} at {}", self.path),
        }
    }
}
impl std::error::Error for BoundaryFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            BoundaryFailureKind::Carrier(error) => Some(error),
            _ => None,
        }
    }
}

/// Reasons local invocation admission cannot proceed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BoundaryFailureKind {
    /// Caller-selected invocation limits cannot form a valid handoff.
    InvalidLimits,
    /// The opening or response carrier has the wrong shape.
    Carrier(CarrierError),
    /// The supplied interface does not have a current conformance proof.
    InvalidDocument,
    /// This proof uses native references the current opening payload cannot convey.
    UnsupportedNativeReferences,
    /// An encoded value exceeds the selected exact-JSON bounds.
    EncodingLimit,
    /// A binding provider used an operation-layer reserved failure code.
    ReservedProviderCode,
    /// A terminal exceeds its finite byte allowance.
    TerminalResourceLimit,
    /// An output exceeds its finite byte allowance.
    OutputResourceLimit,
    /// A context challenge followed committed output.
    ChallengeAfterOutput,
}
pub(crate) fn failure(kind: BoundaryFailureKind, path: &'static str) -> BoundaryFailure {
    BoundaryFailure { kind, path }
}
/// The local evidence for a refused handoff, and the error its caller sees.
pub(crate) fn refused(refusal: Refusal) -> (BoundaryFailure, InvocationError) {
    let kind = match refusal {
        Refusal::TerminalResourceLimit => BoundaryFailureKind::TerminalResourceLimit,
        Refusal::ChallengeAfterOutput => BoundaryFailureKind::ChallengeAfterOutput,
        Refusal::OutputResourceLimit => BoundaryFailureKind::OutputResourceLimit,
        Refusal::ReservedProviderCode => BoundaryFailureKind::ReservedProviderCode,
    };
    let (path, code) = refusal.report();
    (failure(kind, path), crate::binding::error(code))
}
pub(crate) fn shape(kind: CarrierErrorKind, path: &'static str) -> BoundaryFailure {
    let pointer = path.parse().expect("fixed carrier pointer");
    failure(
        BoundaryFailureKind::Carrier(CarrierError::new(kind, Some(pointer))),
        path,
    )
}

pub(crate) fn nested_shape(error: CarrierError, path: &'static str) -> BoundaryFailure {
    let suffix = error.pointer().and_then(|p| p.as_str()).unwrap_or("");
    let pointer = format!("{path}{suffix}")
        .parse()
        .expect("fixed carrier pointer");
    failure(
        BoundaryFailureKind::Carrier(CarrierError::new(error.kind(), Some(pointer))),
        path,
    )
}

pub(crate) fn object(
    value: JsonRef<'_>,
    allowed: &[&str],
    path: &'static str,
) -> Result<(), BoundaryFailure> {
    let fields = value
        .members()
        .ok_or_else(|| shape(CarrierErrorKind::ExpectedObject, path))?;
    let mut seen = BTreeSet::new();
    for field in fields {
        let name = string(field.name, path)?;
        // Retain the equal allowed name rather than the decoded text.
        let Some(&name) = allowed.iter().find(|allowed| **allowed == name) else {
            return Err(shape(CarrierErrorKind::UnexpectedMember, path));
        };
        if !seen.insert(name) {
            return Err(shape(CarrierErrorKind::DuplicateMember, path));
        }
    }
    Ok(())
}
pub(crate) fn required<'a>(
    value: JsonRef<'a>,
    name: &'static str,
    path: &'static str,
) -> Result<JsonRef<'a>, BoundaryFailure> {
    value
        .get(name)
        .ok_or_else(|| shape(CarrierErrorKind::MissingField(name), path))
}
pub(crate) fn string<'a>(
    value: JsonRef<'a>,
    path: &'static str,
) -> Result<Cow<'a, str>, BoundaryFailure> {
    value.as_str().ok_or_else(|| {
        shape(
            if value.kind() == JsonKind::String {
                CarrierErrorKind::UnpairedString
            } else {
                CarrierErrorKind::FieldType(path.trim_start_matches('/'))
            },
            path,
        )
    })
}
pub(crate) fn nonempty(value: &str, path: &'static str) -> Result<(), BoundaryFailure> {
    if value.is_empty() {
        Err(shape(
            CarrierErrorKind::EmptyString(path.trim_start_matches('/')),
            path,
        ))
    } else {
        Ok(())
    }
}
pub(crate) fn encode<T: Serialize>(
    value: &T,
    limits: JsonLimits,
) -> Result<JsonValue, BoundaryFailure> {
    encode_with(limits, |writer| {
        serde_json::to_writer(writer, value).map_err(std::io::Error::other)
    })
}

/// Bound the bytes while writing and validate the entire resulting document
/// against exactly the caller's parser limits.
pub(crate) fn encode_with(
    limits: JsonLimits,
    write: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
) -> Result<JsonValue, BoundaryFailure> {
    struct Output {
        bytes: Vec<u8>,
        maximum: usize,
    }
    impl std::io::Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.maximum.saturating_sub(self.bytes.len()) {
                return Err(std::io::Error::other("invocation JSON byte limit"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Output {
        bytes: Vec::new(),
        maximum: limits.max_bytes,
    };
    write(&mut output).map_err(|_| failure(BoundaryFailureKind::EncodingLimit, ""))?;
    JsonValue::parse_owned_with_limits(output.bytes, limits)
        .map_err(|_| failure(BoundaryFailureKind::EncodingLimit, ""))
}

impl From<crate::LimitError> for BoundaryFailure {
    fn from(_: crate::LimitError) -> Self {
        failure(BoundaryFailureKind::InvalidLimits, "/limits")
    }
}
