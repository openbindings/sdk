//! Exact carriage of binding context (OpenBindings §3), shared by invocation, pulling and kind checking.
#![doc = include_str!("../README.md")]
#![warn(missing_docs)]
use openbindings::{JsonObject, JsonStringRef, JsonValue};
use std::fmt;

mod admission;
mod carrier;
pub use carrier::{CarrierError, CarrierErrorKind};

/// A failure at a fixed carrier location: the root or one named field.
fn at(kind: CarrierErrorKind, location: &'static str) -> CarrierError {
    CarrierError::new(kind, Some(location.parse().expect("fixed carrier pointer")))
}

/// Version of the adopted context document, independent of the SDK version.
#[cfg_attr(not(test), allow(dead_code))]
const CONTEXT_VERSION: &str = "0.1";
/// Exact interfaces repository revision whose context document is applied.
#[allow(dead_code)] // Read by tools/verify-authority-pins.py.
const APPLIED_INTERFACE_REVISION: &str = "97d21f023074a0cd47152ae3386dde6fd5b01eff";

/// One opaque context object, supplied by value for an attempt.
///
/// Its members have no SDK interpretation. Cloning retains the exact immutable
/// value, including nulls, large numbers and unknown members. Decoded member
/// names must be unique in every object, including objects inside arrays.
#[derive(Clone)]
pub struct Context(JsonObject);
impl Context {
    /// Retain an object without interpreting its members or combining sources.
    ///
    /// # Errors
    /// Returns [`CarrierErrorKind::DuplicateMember`], located at the context's
    /// root, when any object in the context, at any depth and including objects
    /// inside arrays, repeats a decoded member name.
    ///
    /// Refusing repeated names is SDK admission policy: the context document is
    /// silent on duplicates, and parsers that keep the first or the last value
    /// would read the same bytes differently (the reason OBI-01 refuses them in
    /// documents).
    pub fn new(value: JsonObject) -> Result<Self, CarrierError> {
        if admission::UNIQUE_CONTEXT_MEMBERS && value.value().has_duplicate_names() {
            return Err(at(CarrierErrorKind::DuplicateMember, ""));
        }
        Ok(Self(value))
    }
    /// Borrow the exact context object. Presence remains distinct from omission.
    pub fn value(&self) -> &JsonObject {
        &self.0
    }
    /// Consume the context wrapper while retaining the exact object.
    pub fn into_value(self) -> JsonObject {
        self.0
    }
}
impl TryFrom<JsonValue> for Context {
    type Error = CarrierError;
    fn try_from(value: JsonValue) -> Result<Self, Self::Error> {
        Self::new(
            JsonObject::try_from(value).map_err(|_| at(CarrierErrorKind::ExpectedObject, ""))?,
        )
    }
}
impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context").finish_non_exhaustive()
    }
}

impl<const N: usize> admission::Closed<N> {
    fn scan(&self, value: &JsonObject) -> Result<[admission::Fact; N], CarrierError> {
        use admission::Fact;
        let mut facts = [Fact::Missing; N];
        for member in value.value().view().members().expect("object view") {
            let name = member.name.as_str();
            let Some(index) = self.0.iter().position(|key| name.as_deref() == Some(*key)) else {
                return Err(at(CarrierErrorKind::UnexpectedMember, ""));
            };
            if facts[index] != Fact::Missing {
                return Err(at(CarrierErrorKind::DuplicateMember, ""));
            }
            facts[index] = match member.value.as_string() {
                Some(text) if text.utf16_units().next().is_none() => Fact::EmptyString,
                Some(_) => Fact::Text,
                None if member.value.members().is_some() => Fact::Object,
                None => Fact::Other,
            };
        }
        Ok(facts)
    }
}

/// A producer's message and object-form schema of the context it requests.
///
/// This proves the closed carrier shape only. It does not prove JSON Schema
/// validity, evaluate that schema, trust the producer, acquire values or grant
/// permission to disclose anything. Schema contents remain exact and opaque.
#[derive(Clone)]
pub struct ContextChallenge(JsonObject);
impl ContextChallenge {
    /// Check the closed `{message, schema}` carrier and retain its original JSON.
    ///
    /// # Errors
    /// Returns a [`CarrierError`] for missing, repeated, unknown or incorrectly
    /// shaped outer fields, including an empty message: a field failure is
    /// labelled and located at `message` or `schema`, a repeated or unknown member
    /// at the challenge's root.
    pub fn from_json(value: JsonObject) -> Result<Self, CarrierError> {
        use admission::Problem;
        let facts = admission::CHALLENGE.scan(&value)?;
        admission::challenge(facts).map_err(|(problem, key, location)| {
            let kind = match problem {
                Problem::Missing => CarrierErrorKind::MissingField(key),
                Problem::Empty => CarrierErrorKind::EmptyString(key),
                Problem::Type => CarrierErrorKind::FieldType(key),
            };
            at(kind, location)
        })?;
        Ok(Self(value))
    }
    /// Borrow the producer's exact message, including any unpaired UTF-16 units.
    /// Use [`JsonStringRef::as_str`] when Unicode scalar text is needed.
    pub fn message(&self) -> JsonStringRef<'_> {
        self.0
            .value()
            .get("message")
            .and_then(|value| value.as_string())
            .expect("admitted message")
    }
    /// Retain the original object-form schema and all its annotations.
    pub fn schema(&self) -> JsonObject {
        self.0
            .value()
            .get("schema")
            .expect("admitted schema")
            .to_owned()
            .as_object()
            .expect("admitted schema object")
    }
    /// Borrow the complete original challenge for exact forwarding.
    pub fn value(&self) -> &JsonObject {
        &self.0
    }
}
impl TryFrom<JsonValue> for ContextChallenge {
    type Error = CarrierError;
    fn try_from(value: JsonValue) -> Result<Self, Self::Error> {
        Self::from_json(
            JsonObject::try_from(value).map_err(|_| at(CarrierErrorKind::ExpectedObject, ""))?,
        )
    }
}
impl fmt::Debug for ContextChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextChallenge").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn context_version_matches_the_adopted_document() {
        assert_eq!(super::CONTEXT_VERSION, "0.1");
    }
}

/// A source operation's answer asking for context to reach the source.
#[derive(Clone)]
pub struct ContextChallengeResult {
    value: JsonObject,
    challenge: ContextChallenge,
}
impl ContextChallengeResult {
    /// Wrap a challenge as `{challenge}` within the default JSON admission limits.
    pub fn new(challenge: ContextChallenge) -> Result<Self, CarrierError> {
        let limits = openbindings::JsonLimits::default();
        let exact = challenge.value().value();
        if exact.encoded_len().saturating_add(14) > limits.max_bytes {
            return Err(CarrierErrorKind::InputLimit.into());
        }
        let value = JsonValue::parse(format!(r#"{{"challenge":{}}}"#, exact.text()))
            .map_err(|_| CarrierError::from(CarrierErrorKind::InputLimit))?;
        Self::from_json(value)
    }

    /// Admit the published answer and retain its original JSON.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        let value = value
            .as_object()
            .map_err(|_| at(CarrierErrorKind::ExpectedObject, ""))?;
        let mut names = std::collections::BTreeSet::new();
        for member in value.value().view().members().expect("object view") {
            let name = member.name.as_string().expect("member name");
            if !names.insert(name.utf16_units().collect::<Vec<_>>()) {
                return Err(at(CarrierErrorKind::DuplicateMember, ""));
            }
        }
        let challenge = value
            .value()
            .get("challenge")
            .ok_or_else(|| at(CarrierErrorKind::MissingField("challenge"), "/challenge"))?;
        let challenge = ContextChallenge::try_from(challenge.to_owned()).map_err(|error| {
            let path = error
                .pointer()
                .and_then(|pointer| pointer.as_str())
                .unwrap_or("");
            CarrierError::new(
                error.kind(),
                Some(
                    format!("/challenge{path}")
                        .parse()
                        .expect("fixed challenge pointer"),
                ),
            )
        })?;
        Ok(Self { value, challenge })
    }

    /// Borrow the source's exact context challenge.
    pub fn challenge(&self) -> &ContextChallenge {
        &self.challenge
    }

    /// Borrow the original answer, including any metadata.
    pub fn value(&self) -> &JsonObject {
        &self.value
    }
}
impl fmt::Debug for ContextChallengeResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextChallengeResult")
            .finish_non_exhaustive()
    }
}
