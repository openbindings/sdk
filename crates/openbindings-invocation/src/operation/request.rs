//! Closed operation opening payload with one explicit addressing form.
use crate::{
    BoundaryFailure, CarrierErrorKind,
    boundary::{encode, object, shape, string},
    carrier::{self, Address, SelectionError},
    value,
};
use openbindings::{ConformantDocument, JsonLimits, JsonRef, JsonValue};
use openbindings_context::Context;
use serde::{Serialize, Serializer, ser::SerializeMap};
use std::borrow::Cow;

/// One operation address. Binding selection is caller policy, never context.
#[derive(Clone)]
pub enum OperationAddress {
    /// An operation key or alias and optional caller-ordered binding keys.
    Operation {
        /// Exact name in the document's flat operation key-and-alias namespace.
        name: String,
        /// If present, a nonempty ordered list with no implicit fallback.
        selection: Option<Vec<String>>,
    },
    /// An explicit binding; derive its operation without selecting alternatives.
    Binding(String),
}
/// An immutable original interface, address and opaque attempt context.
#[derive(Clone)]
pub struct OperationRequest {
    /// Complete original conformant interface snapshot.
    pub interface: ConformantDocument,
    /// Exactly one addressing form.
    pub address: OperationAddress,
    /// Optional opaque context, unchanged when forwarded to the provider.
    pub context: Option<Context>,
}
impl OperationRequest {
    /// Address an operation key or alias without choosing among its bindings.
    pub fn operation(interface: ConformantDocument, name: impl Into<String>) -> Self {
        Self {
            interface,
            address: OperationAddress::Operation {
                name: name.into(),
                selection: None,
            },
            context: None,
        }
    }
    /// Address one binding directly.
    pub fn binding(interface: ConformantDocument, binding: impl Into<String>) -> Self {
        Self {
            interface,
            address: OperationAddress::Binding(binding.into()),
            context: None,
        }
    }
    /// Address an operation with an explicit ordered binding selection.
    pub fn selection(
        interface: ConformantDocument,
        name: impl Into<String>,
        selection: Vec<String>,
    ) -> Self {
        Self {
            interface,
            address: OperationAddress::Operation {
                name: name.into(),
                selection: Some(selection),
            },
            context: None,
        }
    }
    /// Supply context only for this request.
    #[must_use]
    pub fn with_context(mut self, context: Context) -> Self {
        self.context = Some(context);
        self
    }
    /// Check local address shape without serialization, resolution or provider work.
    /// Third-party operation invokers can share the SDK's admission checks.
    /// # Errors
    /// Rejects empty ordered selections and empty names within them. Operation
    /// and binding names, including empty strings, are resolved at invocation.
    pub fn admit(&self) -> Result<(), BoundaryFailure> {
        let OperationAddress::Operation {
            selection: Some(keys),
            ..
        } = &self.address
        else {
            return Ok(());
        };
        match carrier::selection(keys.is_empty(), keys.iter().any(String::is_empty)) {
            Some(SelectionError::EmptyList) => {
                Err(shape(CarrierErrorKind::EmptyArray, "/selection"))
            }
            Some(SelectionError::EmptyKey) => Err(shape(
                CarrierErrorKind::EmptyString("selection"),
                "/selection",
            )),
            None => Ok(()),
        }
    }
    /// Admit an exact closed opening payload and prove document conformance.
    /// For a borrowed frame, pass `&frame.to_owned()`; this retains its shared
    /// exact storage with a reference-count clone.
    ///
    /// # Errors
    /// Rejects malformed/ambiguous outer fields, addressing or document admission,
    /// and context that repeats a decoded member name at any depth.
    pub fn from_json(value: &JsonValue) -> Result<Self, BoundaryFailure> {
        Self::from_json_ref(value.view())
    }
    /// Admit a borrowed exact opening payload, retaining original JSON owners.
    /// # Errors
    /// Returns the same local failures as [`Self::from_json`].
    fn from_json_ref(value: JsonRef<'_>) -> Result<Self, BoundaryFailure> {
        object(value, carrier::OPEN, "")?;
        let selection = value.get("selection");
        let address = match carrier::address(
            value.get("operation"),
            value.get("binding"),
            selection.is_some(),
        ) {
            Some(Address::Operation(name)) => {
                let name = string(name, "/operation")?.into_owned();
                let selection = selection
                    .map(|keys| {
                        keys.elements()
                            .ok_or_else(|| {
                                shape(CarrierErrorKind::FieldType("selection"), "/selection")
                            })?
                            .map(|key| string(key, "/selection").map(Cow::into_owned))
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .transpose()?;
                OperationAddress::Operation { name, selection }
            }
            Some(Address::Binding(key)) => {
                OperationAddress::Binding(string(key, "/binding")?.into_owned())
            }
            None => return Err(shape(CarrierErrorKind::InvalidAddress, "")),
        };
        let request = Self {
            interface: value::interface(value)?,
            address,
            context: value::context(value)?,
        };
        request.admit()?;
        Ok(request)
    }
    /// Encode the opening payload with default exact-JSON limits.
    /// # Errors
    /// Rejects malformed addressing, unsupported native reference transfer,
    /// or a local encoding resource limit.
    pub fn to_json(&self) -> Result<JsonValue, BoundaryFailure> {
        self.to_json_with_limits(JsonLimits::default())
    }
    /// Encode under explicit bounds without copying into lossy value carriers.
    /// # Errors
    /// Rejects malformed addressing, unsupported native reference transfer,
    /// or a local encoding resource limit.
    pub fn to_json_with_limits(&self, limits: JsonLimits) -> Result<JsonValue, BoundaryFailure> {
        self.admit()?;
        value::transferable(&self.interface)?;
        encode(&Fields(self), limits)
    }
}
impl std::fmt::Debug for OperationRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationRequest").finish_non_exhaustive()
    }
}
struct Fields<'a>(&'a OperationRequest);
impl Serialize for Fields<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let request = self.0;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("interface", &request.interface.value().to_owned())?;
        match &request.address {
            OperationAddress::Binding(key) => map.serialize_entry("binding", key)?,
            OperationAddress::Operation { name, selection } => {
                map.serialize_entry("operation", name)?;
                if let Some(selection) = selection {
                    map.serialize_entry("selection", selection)?;
                }
            }
        }
        if let Some(context) = &request.context {
            map.serialize_entry("context", context.value().value())?;
        }
        map.end()
    }
}

impl std::fmt::Debug for OperationAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Binding(_) => f.write_str("Binding { .. }"),
            Self::Operation { selection, .. } => f
                .debug_struct("Operation")
                .field("selection_present", &selection.is_some())
                .finish_non_exhaustive(),
        }
    }
}
