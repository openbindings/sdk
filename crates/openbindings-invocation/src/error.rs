//! Portable failures and value-free local boundary diagnostics.

use crate::CarrierErrorKind;
use crate::boundary::{BoundaryFailure, encode, nested_shape, object, shape, string};
use crate::carrier::{DIAGNOSTIC_CODES, ErrorRule, error_rule};
use crate::roles::{CANDIDATES, Unresolved, unresolved};
use openbindings::{JsonLimits, JsonRef, JsonValue};
use openbindings_context::ContextChallenge;
use serde::{Serialize, Serializer};
use std::fmt;

/// An immutable portable unsuccessful-completion record: code and optional data.
///
/// Codes are nonempty Rust strings, so only Unicode scalar values are supported;
/// decoding a code with an unpaired surrogate returns
/// [`CarrierErrorKind::UnpairedString`]. Unknown codes in this domain remain
/// unchanged. Absent data and present JSON null
/// are distinct. Data must be governed portable application data, not raw native
/// errors, credentials, protocol envelopes, stacks, or debugging evidence.
/// Construction checks `CONTEXT_REQUIRED` structurally; the provider remains
/// responsible for its before-output and before-effects guarantees.
///
/// `Display` and `Debug` show only codes the invoker interfaces govern, never
/// application-defined codes or data. `Debug` writes
/// `<redacted>` for any other code, and shows only whether data is present.
#[derive(Clone)]
pub struct InvocationError {
    code: String,
    data: Option<JsonValue>,
}

impl InvocationError {
    /// Check a nonempty code and, for `CONTEXT_REQUIRED`, its challenge data.
    ///
    /// This preserves the exact data snapshot. Its final delivery size is
    /// separately checked by the invocation's resource policy.
    ///
    /// # Errors
    /// Returns a boundary error for a malformed carrier: invalid field types, missing required fields, duplicate members, or unsupported fields. Opaque payloads are preserved.
    pub fn new(code: impl Into<String>, data: Option<JsonValue>) -> Result<Self, BoundaryFailure> {
        let code = code.into();
        let rule = error_rule(&code);
        if rule == ErrorRule::Empty {
            return Err(shape(CarrierErrorKind::EmptyString("code"), "/code"));
        }
        if rule == ErrorRule::Challenge {
            let value = data
                .as_ref()
                .ok_or_else(|| shape(CarrierErrorKind::MissingField("data"), "/data"))?;
            ContextChallenge::try_from(value.clone())
                .map_err(|error| nested_shape(error, "/data"))?;
        }
        Ok(Self { code, data })
    }

    /// Read a closed portable error object without collapsing duplicate fields.
    ///
    /// For a borrowed frame, pass `&frame.to_owned()`; this retains its shared
    /// exact storage with a reference-count clone.
    ///
    /// # Errors
    /// Returns a boundary error for a malformed carrier: invalid field types, missing required fields, duplicate members, or unsupported fields. Opaque payloads are preserved.
    pub fn from_json(value: &JsonValue) -> Result<Self, BoundaryFailure> {
        Self::from_json_ref(value.view())
    }

    /// Read an exact borrowed portable error object, retaining its data owner.
    ///
    /// # Errors
    /// Returns a boundary error for a malformed carrier: invalid field types, missing required fields, duplicate members, or unsupported fields. Opaque payloads are preserved.
    fn from_json_ref(value: JsonRef<'_>) -> Result<Self, BoundaryFailure> {
        object(value, crate::carrier::ERROR, "")?;
        let code = value
            .get("code")
            .ok_or_else(|| shape(CarrierErrorKind::MissingField("code"), "/code"))?;
        Self::new(
            string(code, "/code")?,
            value.get("data").map(JsonRef::to_owned),
        )
    }

    /// Exact governed or implementation-defined Unicode scalar code.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Borrow associated exact application data, preserving absence versus null.
    pub fn data(&self) -> Option<&JsonValue> {
        self.data.as_ref()
    }

    /// Retain a validated context challenge when this is `CONTEXT_REQUIRED`.
    ///
    /// This cheap clone retains the backing arena. It is neither a trust verdict
    /// on the asserted target nor permission to resolve or release credentials.
    pub fn context_required(&self) -> Option<ContextChallenge> {
        (error_rule(&self.code) == ErrorRule::Challenge).then(|| {
            ContextChallenge::try_from(self.data.as_ref().expect("checked challenge data").clone())
                .expect("admitted challenge")
        })
    }

    /// Encode the portable shape under the default finite exact-JSON limits.
    ///
    /// The object around `data` counts as one level of nesting. Data that uses all
    /// 10,000 default levels needs [`Self::to_json_with_limits`] here and larger
    /// limits at the receiver. TypeScript does not count that object.
    ///
    /// # Errors
    /// Returns an error if the carrier cannot be serialized or its encoded JSON exceeds the admission limits.
    pub fn to_json(&self) -> Result<JsonValue, BoundaryFailure> {
        self.to_json_with_limits(JsonLimits::default())
    }

    /// Encode under explicit byte, nesting and node limits, preserving exact data.
    ///
    /// # Errors
    /// Returns an error if the carrier cannot be serialized or its encoded JSON exceeds the admission limits.
    pub fn to_json_with_limits(&self, limits: JsonLimits) -> Result<JsonValue, BoundaryFailure> {
        crate::boundary::encode_with(limits, |writer| self.write_envelope(writer))
    }

    fn write_envelope(&self, mut writer: impl std::io::Write) -> std::io::Result<()> {
        writer.write_all(b"{\"code\":")?;
        serde_json::to_writer(&mut writer, &self.code).map_err(std::io::Error::other)?;
        if let Some(data) = &self.data {
            writer.write_all(b",\"data\":")?;
            // An admitted application object may use any member name.
            // Its exact export needs no second generic Serde conversion.
            data.write_json(&mut writer)?;
        }
        writer.write_all(b"}")
    }

    // Both sides of a local handoff already have the admitted value. Charge
    // precisely the same bytes as public encoding, without imposing a new
    // parser budget on that value. A wire consumer still has its own limits.
    pub(crate) fn fits_handoff(&self, max_bytes: usize) -> bool {
        struct Remaining(usize);

        impl std::io::Write for Remaining {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 = self
                    .0
                    .checked_sub(bytes.len())
                    .ok_or_else(|| std::io::Error::other("invocation error byte limit"))?;
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        self.write_envelope(Remaining(max_bytes)).is_ok()
    }

    /// Refuse before any observable effect of the requested operation.
    ///
    /// The provider may use this only when it can uphold that guarantee.
    pub fn refused() -> Self {
        Self::without_data("ERR_REFUSED")
    }

    /// Report that the addressed binding is absent.
    pub fn binding_not_found() -> Self {
        Self::without_data("ERR_BINDING_NOT_FOUND")
    }

    /// List every candidate. Parser limits are for input. The interface has
    /// already admitted these keys, and only the handoff budget bounds an error.
    pub(crate) fn binding_selection_required<'a>(keys: impl Iterator<Item = &'a str>) -> Self {
        let mut limits = JsonLimits::default();
        (limits.max_bytes, limits.max_nodes) = (usize::MAX, usize::MAX);
        let data = std::collections::BTreeMap::from([(CANDIDATES, keys.collect::<Vec<_>>())]);
        match encode(&data, limits) {
            Ok(data) => Self {
                code: unresolved(Unresolved::Ambiguous).into(),
                data: Some(data),
            },
            Err(_) => Self::execution_failed(),
        }
    }

    /// Record caller cancellation without claiming remote rollback or no effects.
    pub fn cancelled() -> Self {
        Self::without_data("ERR_CANCELLED")
    }

    /// Complete unsuccessfully without making a dispatch-state or cause claim.
    pub fn execution_failed() -> Self {
        Self::without_data("ERR_EXECUTION_FAILED")
    }

    /// Construct `ERR_TRANSPORT_CLOSED` for a frame bridge or host carrying a call over a frame stream.
    ///
    /// The [Binding Invoker](https://github.com/openbindings/interfaces/blob/c86799a3994aea2dd6bb722816f9573a41d37d20/binding-invoker/README.md#unsuccessful-completion)
    /// defines this code as "The outer transport closed before a terminal frame arrived."
    /// A kind that loses its own connection uses [`Self::execution_failed`]
    /// (`ERR_EXECUTION_FAILED`) when no more specific governed meaning applies.
    pub fn transport_closed() -> Self {
        Self::without_data("ERR_TRANSPORT_CLOSED")
    }

    /// Construct `ERR_FRAME_PROTOCOL` for a frame bridge or host carrying a call over a frame stream.
    ///
    /// The [Binding Invoker](https://github.com/openbindings/interfaces/blob/c86799a3994aea2dd6bb722816f9573a41d37d20/binding-invoker/README.md#unsuccessful-completion)
    /// defines this code as "The caller or peer violated this interface's frame protocol."
    /// A kind whose own service answers with malformed data uses [`Self::execution_failed`]
    /// (`ERR_EXECUTION_FAILED`) when no more specific governed meaning applies.
    pub fn frame_protocol() -> Self {
        Self::without_data("ERR_FRAME_PROTOCOL")
    }

    /// Request context before output and observable operation effects.
    ///
    /// Validation cannot establish the provider's before-effects guarantee.
    pub fn challenge(challenge: ContextChallenge) -> Self {
        Self {
            code: "CONTEXT_REQUIRED".into(),
            data: Some(challenge.value().clone().into_value()),
        }
    }

    fn without_data(code: &str) -> Self {
        Self {
            code: code.into(),
            data: None,
        }
    }
}

impl InvocationError {
    fn diagnostic_code(&self) -> &'static str {
        DIAGNOSTIC_CODES
            .iter()
            .copied()
            .find(|&code| code == self.code())
            .unwrap_or("<redacted>")
    }
}

impl fmt::Debug for InvocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = self.diagnostic_code();
        f.debug_struct("InvocationError")
            .field("code", &code)
            .field("data_present", &self.data.is_some())
            .finish()
    }
}

impl fmt::Display for InvocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invocation completed unsuccessfully: {}",
            self.diagnostic_code()
        )
    }
}

impl std::error::Error for InvocationError {}

impl Serialize for InvocationError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

#[cfg(test)]
mod candidate_probe {
    use super::*;
    #[test]
    fn a_missing_binding_has_the_shared_code() {
        let error = InvocationError::binding_not_found();
        assert_eq!(error.code(), unresolved(Unresolved::Missing));
    }
    #[test]
    fn a_choice_beyond_the_default_input_limits_stays_complete() {
        let count = JsonLimits::default().max_nodes + 1;
        let error = InvocationError::binding_selection_required(std::iter::repeat_n("b", count));
        assert_eq!(error.code(), "ERR_BINDING_SELECTION_REQUIRED");
        let text = error.data().unwrap().text();
        assert!(text.starts_with(r#"{"candidates":["b","b","#));
        assert_eq!(text.matches(r#""b""#).count(), count);
    }
}

#[cfg(test)]
mod budget_probe {
    use super::*;
    #[test]
    fn compare_to_exact_encoded_bytes() {
        for code in ["app", "🔥", "\t\0\n\"\\"] {
            for data in [
                None,
                Some(JsonValue::string("𝄞\r").unwrap()),
                Some(JsonValue::parse(r#"{"$serde_json::private::RawValue":1}"#).unwrap()),
                Some(JsonValue::parse("null").unwrap()),
                Some(JsonValue::parse("0").unwrap()),
                Some(JsonValue::parse(" [ 1.0,   9007199254740993 ] ").unwrap()),
                Some(JsonValue::parse(r#"{"deep":[1,2]}"#).unwrap()),
            ] {
                let err = InvocationError::new(code, data).unwrap();
                let size = err.to_json().unwrap().encoded_len();
                for bound in [0, 1, size - 1, size, size + 1, usize::MAX] {
                    assert_eq!(err.fits_handoff(bound), bound >= size);
                }
            }
        }
    }
}
