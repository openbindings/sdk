use crate::build::Assembly;
use openbindings::{JsonKind, JsonObject, JsonRef, JsonStringRef, JsonValue};
use openbindings_context::{CarrierError, CarrierErrorKind, Context};
use std::{collections::BTreeSet, fmt};

/// A failure located at one top-level field, named by the last part of its label.
pub(crate) fn at_field(kind: CarrierErrorKind, field: &'static str) -> CarrierError {
    let field = field.rsplit('/').next().expect("fixed field");
    CarrierError::new(
        kind,
        Some(format!("/{field}").parse().expect("fixed field pointer")),
    )
}
fn at_object(kind: CarrierErrorKind) -> CarrierError {
    CarrierError::new(kind, Some("".parse().expect("root pointer")))
}
/// Prefix a nested carrier's location with the field that holds it.
pub(crate) fn in_field(error: CarrierError, field: &'static str) -> CarrierError {
    let pointer = error.pointer().map(|pointer| {
        format!("/{field}{}", pointer.as_str().expect("fixed pointer"))
            .parse()
            .expect("fixed nested pointer")
    });
    CarrierError::new(error.kind(), pointer)
}

pub(crate) fn object(
    value: JsonValue,
    allowed: Option<(&[&str], bool)>,
) -> Result<JsonObject, CarrierError> {
    let object = value
        .as_object()
        .map_err(|_| at_object(CarrierErrorKind::ExpectedObject))?;
    let mut names = BTreeSet::new();
    for member in value.view().members().expect("object") {
        let name = member.name.as_string().expect("member name");
        if !names.insert(name.utf16_units().collect::<Vec<_>>()) {
            return Err(at_object(CarrierErrorKind::DuplicateMember));
        }
        if let Some((fields, extensions)) = allowed
            && !(name
                .as_str()
                .as_deref()
                .is_some_and(|name| fields.contains(&name))
                || (extensions && name.utf16_units().take(2).eq([b'x' as u16, b'-' as u16])))
        {
            return Err(at_object(CarrierErrorKind::UnexpectedMember));
        }
    }
    Ok(object)
}
pub(crate) fn field<'a>(
    object: &'a JsonObject,
    name: &'static str,
) -> Result<JsonRef<'a>, CarrierError> {
    object
        .value()
        .get(name)
        .ok_or_else(|| at_field(CarrierErrorKind::MissingField(name), name))
}
pub(crate) fn string<'a>(
    value: JsonRef<'a>,
    name: &'static str,
    nonempty: bool,
) -> Result<JsonStringRef<'a>, CarrierError> {
    let text = value
        .as_string()
        .ok_or_else(|| at_field(CarrierErrorKind::FieldType(name), name))?;
    if nonempty && text.utf16_units().next().is_none() {
        return Err(at_field(CarrierErrorKind::EmptyString(name), name));
    }
    Ok(text)
}
// Check, pull and invoke each sit at one place in a kind description, and share
// their field names, so their errors name that place.
fn disclosure(
    value: JsonValue,
    description: &'static str,
    executes: &'static str,
) -> Result<JsonObject, CarrierError> {
    let object = object(value, None)?;
    let text = object.value().get("description");
    string(
        text.ok_or_else(|| at_field(CarrierErrorKind::MissingField(description), description))?,
        description,
        true,
    )?;
    let flag = object.value().get("executes");
    flag.ok_or_else(|| at_field(CarrierErrorKind::MissingField(executes), executes))?
        .as_bool()
        .ok_or_else(|| at_field(CarrierErrorKind::FieldType(executes), executes))?;
    Ok(object)
}
fn optional_string(object: &JsonObject, name: &'static str) -> Result<(), CarrierError> {
    if let Some(value) = object.value().get(name) {
        string(value, name, false)?;
    }
    Ok(())
}
fn kind(object: &JsonObject) -> Result<(), CarrierError> {
    string(field(object, "kind")?, "kind", true).map(|_| ())
}
fn supports(object: &JsonObject) -> Result<(), CarrierError> {
    let values = field(object, "supports")?;
    let values = values
        .elements()
        .ok_or_else(|| at_field(CarrierErrorKind::FieldType("supports"), "supports"))?;
    let mut seen = BTreeSet::new();
    for (index, value) in values.enumerate() {
        let at_index = |error: CarrierError| {
            let pointer = format!("/supports/{index}").parse();
            CarrierError::new(error.kind(), Some(pointer.expect("support pointer")))
        };
        let name = string(value, "supports", true).map_err(at_index)?;
        if !seen.insert(name.utf16_units().collect::<Vec<_>>()) {
            return Err(at_index(at_field(
                CarrierErrorKind::DuplicateSupport,
                "supports",
            )));
        }
    }
    Ok(())
}
fn schema(object: &JsonObject, name: &'static str) -> Result<(), CarrierError> {
    if let Some(value) = object.value().get(name)
        && !matches!(value.kind(), JsonKind::Object | JsonKind::Boolean)
    {
        return Err(at_field(CarrierErrorKind::FieldType(name), name));
    }
    Ok(())
}

macro_rules! carrier {
    ($name:ident, $description:literal) => {
        #[doc = $description]
        #[derive(Clone)]
        pub struct $name(JsonObject);
        impl $name {
            /// Borrow the exact admitted object, including allowed output members.
            pub fn value(&self) -> &JsonObject {
                &self.0
            }
        }
        impl TryFrom<JsonValue> for $name {
            type Error = CarrierError;
            fn try_from(value: JsonValue) -> Result<Self, Self::Error> {
                Self::from_json(value)
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
    };
}
macro_rules! kind_accessor {
    () => {
        /// Borrow the provider's exact kind string without normalization.
        pub fn kind(&self) -> JsonStringRef<'_> {
            self.0
                .value()
                .get("kind")
                .and_then(|value| value.as_string())
                .expect("admitted kind")
        }
    };
}
macro_rules! supports_accessor {
    () => {
        /// Iterate the distinct claimed operation keys in their authored order.
        pub fn supports(&self) -> impl ExactSizeIterator<Item = JsonStringRef<'_>> {
            self.0
                .value()
                .get("supports")
                .expect("admitted supports")
                .elements()
                .expect("array")
                .map(|value| value.as_string().expect("admitted operation key"))
        }
    };
}
carrier!(
    KindSummary,
    "One kind and the operation keys this implementation claims to perform under it."
);
impl KindSummary {
    /// Admit the open listing-entry carrier and its distinct operation-key claims.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        let object = object(value, None)?;
        kind(&object)?;
        supports(&object)?;
        optional_string(&object, "description")?;
        Ok(Self(object))
    }
    kind_accessor!();
    supports_accessor!();
    /// Borrow an optional description, retaining absence and an empty string distinctly.
    pub fn description(&self) -> Option<JsonStringRef<'_>> {
        self.0
            .value()
            .get("description")
            .and_then(|value| value.as_string())
    }
}
carrier!(
    CheckDescription,
    "A check's human-readable disclosure and whether it executes something the source names."
);
impl CheckDescription {
    /// Admit the open check-disclosure carrier; this does not grant permission to execute.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        disclosure(value, "check/description", "check/executes").map(Self)
    }
    /// Borrow the exact nonempty disclosure.
    pub fn description(&self) -> JsonStringRef<'_> {
        self.0
            .value()
            .get("description")
            .and_then(|value| value.as_string())
            .expect("admitted description")
    }
    /// Whether the implementation says its check executes something the source data names.
    pub fn executes(&self) -> bool {
        self.0
            .value()
            .get("executes")
            .and_then(|value| value.as_bool())
            .expect("admitted executes")
    }
}
carrier!(
    PullDescription,
    "A pull's human-readable disclosure and whether it executes something the source names."
);
impl PullDescription {
    /// Admit the open pull-disclosure carrier; this does not grant permission to execute.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        disclosure(value, "pull/description", "pull/executes").map(Self)
    }
    /// Borrow the exact nonempty disclosure.
    pub fn description(&self) -> JsonStringRef<'_> {
        self.0
            .value()
            .get("description")
            .and_then(|value| value.as_string())
            .expect("admitted description")
    }
    /// Whether the implementation says its pull executes something the source data names.
    pub fn executes(&self) -> bool {
        self.0
            .value()
            .get("executes")
            .and_then(|value| value.as_bool())
            .expect("admitted executes")
    }
}
carrier!(
    InvokeDescription,
    "An invocation's human-readable disclosure and whether it executes something the source names."
);
impl InvokeDescription {
    /// Admit the open invocation-disclosure carrier; this does not grant permission to execute.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        disclosure(value, "invoke/description", "invoke/executes").map(Self)
    }
    /// Borrow the exact nonempty disclosure.
    pub fn description(&self) -> JsonStringRef<'_> {
        self.0
            .value()
            .get("description")
            .and_then(|value| value.as_string())
            .expect("admitted description")
    }
    /// Whether the implementation says its invocation executes something the source or binding data names.
    pub fn executes(&self) -> bool {
        self.0
            .value()
            .get("executes")
            .and_then(|value| value.as_bool())
            .expect("admitted executes")
    }
}
carrier!(
    KindDescription,
    "A kind's description, per-operation claims, operation disclosures and two data schemas."
);
// The operation keys a disclosure stands for. The source-pull and invocation roles own
// these as public constants; the kind description keeps its own copy so that it does
// not depend on either role, and a unit test holds the copies equal.
const PULL_SOURCE: &str = "openbindings.source-puller.pullSource";
const INVOKE_BINDING: &str = "openbindings.binding-invoker.invokeBinding";

impl KindDescription {
    /// Admit the open description carrier without evaluating either data schema.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        let object = object(value, None)?;
        kind(&object)?;
        supports(&object)?;
        string(field(&object, "description")?, "description", true)?;
        schema(&object, "sourceData")?;
        schema(&object, "bindingData")?;
        if let Some(check) = object.value().get("check") {
            CheckDescription::from_json(check.to_owned())
                .map_err(|error| in_field(error, "check"))?;
        }
        let operations = field(&object, "supports")?;
        let declares_check = operations
            .elements()
            .expect("admitted supports")
            .any(|value| value.as_str().as_deref() == Some(crate::CHECK_SOURCE));
        let has_check = object.value().get("check").is_some();
        if declares_check != has_check {
            return Err(at_field(
                CarrierErrorKind::InconsistentCheckSupport,
                "check",
            ));
        }
        for (name, operation, error) in [
            (
                "pull",
                PULL_SOURCE,
                CarrierErrorKind::InconsistentPullSupport,
            ),
            (
                "invoke",
                INVOKE_BINDING,
                CarrierErrorKind::InconsistentInvokeSupport,
            ),
        ] {
            let disclosure = object.value().get(name);
            let supported = operations
                .elements()
                .expect("admitted supports")
                .any(|value| value.as_str().as_deref() == Some(operation));
            if supported != disclosure.is_some() {
                return Err(at_field(error, name));
            }
            if let Some(value) = disclosure {
                match name {
                    "pull" => {
                        PullDescription::from_json(value.to_owned())
                            .map_err(|error| in_field(error, "pull"))?;
                    }
                    _ => {
                        InvokeDescription::from_json(value.to_owned())
                            .map_err(|error| in_field(error, "invoke"))?;
                    }
                }
            }
        }
        Ok(Self(object))
    }
    kind_accessor!();
    supports_accessor!();
    /// Borrow the exact nonempty kind description.
    pub fn description(&self) -> JsonStringRef<'_> {
        self.0
            .value()
            .get("description")
            .and_then(|value| value.as_string())
            .expect("admitted description")
    }
    /// Retain the optional check disclosure independently of this owner.
    pub fn check(&self) -> Option<CheckDescription> {
        self.0
            .value()
            .get("check")
            .map(|value| CheckDescription(value.to_owned().as_object().expect("admitted check")))
    }
    /// Retain the pull disclosure, present exactly when the kind claims pullSource.
    pub fn pull(&self) -> Option<PullDescription> {
        self.0
            .value()
            .get("pull")
            .map(|value| PullDescription(value.to_owned().as_object().expect("admitted pull")))
    }
    /// Retain the call disclosure, present exactly when the kind claims invokeBinding.
    pub fn invoke(&self) -> Option<InvokeDescription> {
        self.0
            .value()
            .get("invoke")
            .map(|value| InvokeDescription(value.to_owned().as_object().expect("admitted invoke")))
    }
    /// Retain the optional exact source-data schema. Absence is not an empty schema.
    pub fn source_data(&self) -> Option<JsonValue> {
        self.0
            .value()
            .get("sourceData")
            .map(|value| value.to_owned())
    }
    /// Retain the optional exact binding-data schema as JSON. The document
    /// validator establishes conformance for schemas it admits.
    pub fn binding_data(&self) -> Option<JsonValue> {
        self.0
            .value()
            .get("bindingData")
            .map(|value| value.to_owned())
    }
}
carrier!(
    DescribeKindRequest,
    "The closed request identifying one kind to describe."
);
impl DescribeKindRequest {
    /// Construct the closed request from a nonempty kind name.
    ///
    /// # Errors
    /// Rejects an empty kind or exceeded default exact-JSON admission limits.
    pub fn new(kind: impl Into<String>) -> Result<Self, CarrierError> {
        Self::from_json(request_value(
            kind.into(),
            None,
            None,
            openbindings::JsonLimits::default(),
        )?)
    }
    /// Admit exactly the required kind field.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        let object = object(value, Some((&["kind"], false)))?;
        kind(&object)?;
        Ok(Self(object))
    }
    kind_accessor!();
}
carrier!(
    CheckSourceRequest,
    "A proposed source kind/data pair with separate optional context."
);
impl CheckSourceRequest {
    /// Construct a request from a nonempty kind, optional exact data and opaque
    /// object context. Omission remains distinct from JSON null; nested values
    /// retain number spellings and unpaired UTF-16 units. Data may retain duplicate
    /// nested members; an admitted [`Context`] has none.
    ///
    /// # Errors
    /// Rejects an empty kind or exceeded default exact-JSON admission limits.
    pub fn new(
        kind: impl Into<String>,
        data: Option<JsonValue>,
        context: Option<Context>,
    ) -> Result<Self, CarrierError> {
        Self::new_with_limits(kind, data, context, openbindings::JsonLimits::default())
    }
    /// Build a check request under explicit exact-JSON admission limits.
    ///
    /// # Errors
    /// Rejects an empty kind or a request beyond the supplied limits.
    pub fn new_with_limits(
        kind: impl Into<String>,
        data: Option<JsonValue>,
        context: Option<Context>,
        limits: openbindings::JsonLimits,
    ) -> Result<Self, CarrierError> {
        Self::from_json(request_value(kind.into(), data, context, limits)?)
    }
    /// Admit kind, optional data and optional object context without interpreting them.
    ///
    /// # Errors
    /// Rejects carrier shape failures, including [`CarrierErrorKind::DuplicateMember`]
    /// for context in which any object, at any depth, repeats a decoded member name.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        let object = object(value, Some((&["kind", "data", "context"], false)))?;
        kind(&object)?;
        if let Some(context) = object.value().get("context") {
            Context::try_from(context.to_owned()).map_err(|error| match error.kind() {
                CarrierErrorKind::DuplicateMember => {
                    at_field(CarrierErrorKind::DuplicateMember, "context")
                }
                _ => at_field(CarrierErrorKind::FieldType("context"), "context"),
            })?;
        }
        Ok(Self(object))
    }
    kind_accessor!();
    /// Retain the exact proposed data, distinguishing omission from JSON null.
    pub fn data(&self) -> Option<JsonValue> {
        self.0.value().get("data").map(|value| value.to_owned())
    }
    /// Retain the caller's opaque context without merging or interpreting members.
    pub fn context(&self) -> Option<Context> {
        self.0
            .value()
            .get("context")
            .map(|value| Context::try_from(value.to_owned()).expect("admitted context"))
    }
}

fn request_value(
    kind: String,
    data: Option<JsonValue>,
    context: Option<Context>,
    limits: openbindings::JsonLimits,
) -> Result<JsonValue, CarrierError> {
    if kind.is_empty() {
        return Err(at_field(CarrierErrorKind::EmptyString("kind"), "kind"));
    }
    let mut carrier = Assembly::with_limits(limits);
    carrier.string("kind", &kind);
    if let Some(data) = &data {
        carrier.json("data", data);
    }
    if let Some(context) = &context {
        carrier.json("context", context.value().value());
    }
    carrier.finish()
}
carrier!(
    SourceEntry,
    "A source entry the kind stands behind; not a document-conformance or availability proof."
);
impl SourceEntry {
    /// Admit OpenBindings source fields and x- extensions. Context is not a source field.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        let object = object(value, Some((&["kind", "data", "description"], true)))?;
        kind(&object)?;
        optional_string(&object, "description")?;
        Ok(Self(object))
    }
    kind_accessor!();
    /// Retain source data exactly; omitted data remains absent.
    pub fn data(&self) -> Option<JsonValue> {
        self.0.value().get("data").map(|value| value.to_owned())
    }
    /// Borrow the optional description derived by the kind.
    pub fn description(&self) -> Option<JsonStringRef<'_>> {
        self.0
            .value()
            .get("description")
            .and_then(|value| value.as_string())
    }
}

/// An answer to a source check.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CheckResult {
    /// A source entry the kind stands behind.
    Checked(SourceEntry),
    /// The kind declines the proposed entry.
    Rejected(crate::CheckRejection),
    /// The kind needs context to reach the source.
    Challenge(crate::ContextChallengeResult),
}
impl CheckResult {
    /// Admit one of the published check answers.
    ///
    /// The published schema asks that exactly one answer fit. A rejection or
    /// challenge is therefore admitted beside another answer's member that does
    /// not fit, such as `null` for an absent one. An entry admits only source
    /// fields and `x-` extensions.
    pub fn from_json(value: JsonValue) -> Result<Self, CarrierError> {
        let has = |name| value.get(name).is_some();
        match (has("kind"), has("rejection"), has("challenge")) {
            (_, false, false) => SourceEntry::from_json(value).map(Self::Checked),
            (false, true, false) => crate::CheckRejection::from_json(value).map(Self::Rejected),
            (false, false, true) => {
                crate::ContextChallengeResult::from_json(value).map(Self::Challenge)
            }
            _ => Self::one_of(value),
        }
    }
    /// Read an answer with members of several: the one that fits, if no other does.
    fn one_of(value: JsonValue) -> Result<Self, CarrierError> {
        let written = |name| {
            value
                .get(name)
                .is_some_and(|member| member.kind() != JsonKind::Null)
        };
        let written = ["kind", "rejection", "challenge"].map(written);
        let unexpected = at_object(CarrierErrorKind::UnexpectedMember);
        // A schema gives no verdict on repeated names.
        if value.has_duplicate_names() {
            return Err(
                match written.into_iter().filter(|written| *written).count() {
                    0 | 1 => at_object(CarrierErrorKind::DuplicateMember),
                    _ => unexpected,
                },
            );
        }
        let entry = object(value.clone(), None).and_then(|entry| {
            kind(&entry)?;
            optional_string(&entry, "description")
        });
        let rejection = crate::CheckRejection::from_json(value.clone());
        let challenge = crate::ContextChallengeResult::from_json(value);
        match (entry, rejection, challenge) {
            (Err(_), Ok(rejection), Err(_)) => Ok(Self::Rejected(rejection)),
            (Err(_), Err(_), Ok(challenge)) => Ok(Self::Challenge(challenge)),
            // Nothing fits. Beside members written as null, one answer was meant.
            (Err(entry), Err(rejection), Err(challenge)) => Err(match written {
                [true, false, false] => entry,
                [false, true, false] => rejection,
                [false, false, true] => challenge,
                _ => unexpected,
            }),
            _ => Err(unexpected),
        }
    }

    /// Take the checked source entry when the kind stands behind it.
    pub fn into_checked(self) -> Option<SourceEntry> {
        match self {
            Self::Checked(entry) => Some(entry),
            _ => None,
        }
    }

    /// Borrow the exact output carrier.
    pub fn value(&self) -> &JsonObject {
        match self {
            Self::Checked(entry) => entry.value(),
            Self::Rejected(rejection) => rejection.value(),
            Self::Challenge(challenge) => challenge.value(),
        }
    }
}

#[cfg(test)]
mod disclosure_keys {
    #[test]
    fn disclosure_keys_equal_the_constants_their_roles_own() {
        assert_eq!(super::PULL_SOURCE, openbindings_source_pull::PULL_SOURCE);
        assert_eq!(
            super::INVOKE_BINDING,
            openbindings_invocation::INVOKE_BINDING
        );
    }
}
