use crate::{CarrierError, CarrierErrorKind, Context, RequestError};
use openbindings::{ConformantDocument, Document, JsonStringRef, JsonValue};
use std::{fmt, sync::Arc};

/// A request shape failure at its root or one named field.
fn shape(kind: CarrierErrorKind, location: &'static str) -> RequestError {
    let pointer = location.parse().expect("fixed request pointer");
    RequestError::Shape(CarrierError::new(kind, Some(pointer)))
}

/// One explicit source of an original, immutable conformant document.
/// Clones retain the document, pulled source's key and opaque context without copying them.
#[derive(Clone)]
pub struct PullRequest {
    interface: ConformantDocument,
    source: Arc<str>,
    context: Option<Context>,
    key_prefix: Option<JsonValue>,
}
impl PullRequest {
    /// Retain an original document and an exact source key. The checked caller
    /// establishes that the source exists before constructing provider work.
    pub fn new(interface: ConformantDocument, source: impl Into<String>) -> Self {
        Self {
            interface,
            source: Arc::from(source.into()),
            context: None,
            key_prefix: None,
        }
    }
    /// Supply this attempt's opaque context, without combining or interpreting it.
    #[must_use]
    pub fn with_context(mut self, context: Context) -> Self {
        self.context = Some(context);
        self
    }
    /// Supply a nonempty prefix for keys the puller projects from the source.
    /// A key is any nonempty string, so `billing/` is a prefix like any other.
    /// The puller owns applying it.
    pub fn with_key_prefix(mut self, prefix: impl Into<String>) -> Result<Self, RequestError> {
        let prefix = prefix.into();
        if prefix.is_empty() {
            return Err(shape(
                CarrierErrorKind::EmptyString("keyPrefix"),
                "/keyPrefix",
            ));
        }
        self.key_prefix = Some(
            JsonValue::string(&prefix)
                .map_err(|_| shape(CarrierErrorKind::InputLimit, "/keyPrefix"))?,
        );
        Ok(self)
    }
    /// Borrow the exact prefix sent to the puller, if supplied. A puller that
    /// needs Unicode scalar text can use [`JsonStringRef::as_str`].
    pub fn key_prefix(&self) -> Option<JsonStringRef<'_>> {
        self.key_prefix
            .as_ref()
            .map(|value| value.view().as_string().expect("admitted key prefix"))
    }
    /// Borrow the complete original conformant document.
    pub fn interface(&self) -> &ConformantDocument {
        &self.interface
    }
    /// Borrow the pulled source's key, never an alias or a URI.
    pub fn source(&self) -> &str {
        &self.source
    }
    /// Borrow separately supplied context; absence differs from an empty object.
    pub fn context(&self) -> Option<&Context> {
        self.context.as_ref()
    }
    /// Read the closed published request and require OpenBindings document conformance.
    /// Parsing and this admission precede the caller's handoff limits; callers
    /// accepting bytes should first use explicit exact-JSON admission limits.
    /// Before dispatch the checked caller verifies that the document contains the source to pull.
    ///
    /// # Errors
    /// Returns [`RequestError::Shape`] for a malformed closed carrier, located at
    /// the request's root or the failing field: a repeated outer name, or context
    /// in which any object, at any depth, repeats a decoded member name, is
    /// [`CarrierErrorKind::DuplicateMember`]. Document admission failures are
    /// [`RequestError::Version`] and [`RequestError::Interface`].
    pub fn from_json(value: &JsonValue) -> Result<Self, RequestError> {
        let mut seen = [false; 4];
        for member in value
            .view()
            .members()
            .ok_or_else(|| shape(CarrierErrorKind::ExpectedObject, ""))?
        {
            let index = match member.name.as_str().as_deref() {
                Some("interface") => 0,
                Some("source") => 1,
                Some("context") => 2,
                Some("keyPrefix") => 3,
                _ => return Err(shape(CarrierErrorKind::UnexpectedMember, "")),
            };
            if std::mem::replace(&mut seen[index], true) {
                return Err(shape(CarrierErrorKind::DuplicateMember, ""));
            }
        }
        let source = value
            .get("source")
            .ok_or_else(|| shape(CarrierErrorKind::MissingField("source"), "/source"))?
            .as_str()
            .ok_or_else(|| shape(CarrierErrorKind::FieldType("source"), "/source"))?;
        if source.is_empty() {
            return Err(shape(CarrierErrorKind::EmptyString("source"), "/source"));
        }
        let original = value
            .get("interface")
            .ok_or_else(|| shape(CarrierErrorKind::MissingField("interface"), "/interface"))?;
        let document = Document::from_json(original.to_owned());
        let validation = document.validate().map_err(RequestError::Version)?;
        let interface = validation
            .conformant()
            .ok_or(RequestError::Interface(validation))?;
        let context = value
            .get("context")
            .map(|v| {
                Context::try_from(v.to_owned()).map_err(|error| match error.kind() {
                    CarrierErrorKind::DuplicateMember => {
                        shape(CarrierErrorKind::DuplicateMember, "/context")
                    }
                    _ => shape(CarrierErrorKind::FieldType("context"), "/context"),
                })
            })
            .transpose()?;
        let key_prefix = value
            .get("keyPrefix")
            .map(|prefix| {
                let text = prefix
                    .as_string()
                    .ok_or_else(|| shape(CarrierErrorKind::FieldType("keyPrefix"), "/keyPrefix"))?;
                if text.utf16_units().next().is_none() {
                    return Err(shape(
                        CarrierErrorKind::EmptyString("keyPrefix"),
                        "/keyPrefix",
                    ));
                }
                Ok(prefix.to_owned())
            })
            .transpose()?;
        Ok(Self {
            interface,
            source: source.into(),
            context,
            key_prefix,
        })
    }
}
impl fmt::Debug for PullRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PullRequest")
            .field("context_present", &self.context.is_some())
            .field("key_prefix_present", &self.key_prefix.is_some())
            .finish_non_exhaustive()
    }
}
