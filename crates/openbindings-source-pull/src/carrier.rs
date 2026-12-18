use openbindings::{JsonKind, JsonObject, JsonRef, JsonStringRef, JsonValue};
use openbindings_context::{CarrierError, CarrierErrorKind};
use std::collections::BTreeSet;

/// Locate a failure at one report row. This is not a nested-field path.
pub(crate) fn at_row(error: CarrierError, collection: &'static str, index: usize) -> CarrierError {
    let pointer = format!("/{collection}/{index}").parse();
    CarrierError::new(error.kind(), Some(pointer.expect("fixed row pointer")))
}
/// Prefix a report row's location for whole-result admission.
pub(crate) fn in_report(error: CarrierError) -> CarrierError {
    let pointer = error.pointer().map(|pointer| {
        format!("/report{}", pointer.as_str().expect("fixed row pointer"))
            .parse()
            .expect("fixed report row pointer")
    });
    CarrierError::new(error.kind(), pointer)
}
pub(crate) fn object(value: JsonValue) -> Result<JsonObject, CarrierError> {
    let object = value
        .as_object()
        .map_err(|_| CarrierError::from(CarrierErrorKind::ExpectedObject))?;
    let mut names = BTreeSet::new();
    for member in value.view().members().expect("object") {
        if !names.insert(
            member
                .name
                .as_string()
                .expect("name")
                .utf16_units()
                .collect::<Vec<_>>(),
        ) {
            return Err(CarrierError::from(CarrierErrorKind::DuplicateMember));
        }
    }
    Ok(object)
}
pub(crate) fn field<'a>(
    object: &'a JsonObject,
    name: &'static str,
) -> Result<JsonRef<'a>, CarrierError> {
    labelled(object, name, name)
}
// Reports a name several carriers share under its carrier, as `existing/message`.
pub(crate) fn labelled<'a>(
    object: &'a JsonObject,
    name: &'static str,
    label: &'static str,
) -> Result<JsonRef<'a>, CarrierError> {
    object
        .value()
        .get(name)
        .ok_or(CarrierError::from(CarrierErrorKind::MissingField(label)))
}
pub(crate) fn string<'a>(
    value: JsonRef<'a>,
    name: &'static str,
    nonempty: bool,
) -> Result<JsonStringRef<'a>, CarrierError> {
    let string = value
        .as_string()
        .ok_or(CarrierError::from(CarrierErrorKind::FieldType(name)))?;
    if nonempty && string.utf16_units().next().is_none() {
        return Err(CarrierError::from(CarrierErrorKind::EmptyString(name)));
    }
    Ok(string)
}
pub(crate) fn optional_string(
    object: &JsonObject,
    name: &'static str,
    nonempty: bool,
) -> Result<(), CarrierError> {
    optional_labelled(object, name, name, nonempty)
}
pub(crate) fn optional_labelled(
    object: &JsonObject,
    name: &'static str,
    label: &'static str,
    nonempty: bool,
) -> Result<(), CarrierError> {
    if let Some(value) = object.value().get(name) {
        string(value, label, nonempty)?;
    }
    Ok(())
}
pub(crate) fn schema(value: JsonRef<'_>, name: &'static str) -> Result<(), CarrierError> {
    if matches!(value.kind(), JsonKind::Object | JsonKind::Boolean) {
        Ok(())
    } else {
        Err(CarrierError::from(CarrierErrorKind::FieldType(name)))
    }
}
pub(crate) fn details(object: &JsonObject, label: &'static str) -> Result<(), CarrierError> {
    if let Some(value) = object.value().get("details")
        && value.kind() != JsonKind::Object
    {
        return Err(CarrierError::from(CarrierErrorKind::FieldType(label)));
    }
    Ok(())
}
/// Admit each carrier in an optional nonempty array.
pub(crate) fn entries<T>(
    object: &JsonObject,
    name: &'static str,
    admit: impl Fn(JsonValue) -> Result<T, CarrierError>,
) -> Result<(), CarrierError> {
    if let Some(value) = object.value().get(name) {
        let entries = value
            .elements()
            .filter(|entries| entries.len() != 0)
            .ok_or(CarrierErrorKind::FieldType(name))?;
        for entry in entries {
            admit(entry.to_owned())?;
        }
    }
    Ok(())
}
pub(crate) fn uses(object: &JsonObject) -> Result<(), CarrierError> {
    if let Some(values) = object.value().get("uses") {
        let mut labels = BTreeSet::new();
        for value in values
            .elements()
            .ok_or(CarrierError::from(CarrierErrorKind::FieldType("uses")))?
        {
            let label = string(value, "uses", true)?;
            if !labels.insert(label.utf16_units().collect::<Vec<_>>()) {
                return Err(CarrierError::from(CarrierErrorKind::DuplicateUse));
            }
        }
    }
    Ok(())
}
pub(crate) fn forbidden(object: &JsonObject, fields: &[&str]) -> bool {
    fields.iter().any(|name| object.value().get(name).is_some())
}
pub(crate) fn boolean(object: &JsonObject, name: &'static str) -> Result<(), CarrierError> {
    if let Some(value) = object.value().get(name)
        && value.kind() != JsonKind::Boolean
    {
        return Err(CarrierError::from(CarrierErrorKind::FieldType(name)));
    }
    Ok(())
}
pub(crate) fn binding(value: JsonValue) -> Result<(), CarrierError> {
    let object = object(value)?;
    string(field(&object, "operation")?, "operation", false)?;
    string(field(&object, "source")?, "source", true)?;
    optional_string(&object, "description", false)?;
    for name in ["idempotent", "deprecated"] {
        boolean(&object, name)?;
    }
    if let Some(preference) = object.value().get("preference") {
        use openbindings_internal_json::decimal::Decimal;
        let number = Decimal::parse(preference.number_text().ok_or(CarrierError::from(
            CarrierErrorKind::FieldType("preference"),
        ))?);
        if !number.is_integer()
            || number.compare(&Decimal::parse("-9007199254740991")).is_lt()
            || number.compare(&Decimal::parse("9007199254740991")).is_gt()
        {
            return Err(CarrierError::from(CarrierErrorKind::FieldType(
                "preference",
            )));
        }
    }
    // Relationships among OpenBindings fields and names are checked on the pulled
    // document; this is the published open Binding carrier's structural check.
    Ok(())
}

/// Validate a nonempty list of labels without assigning meaning to opaque data.
pub(crate) fn labels(object: &JsonObject, name: &'static str) -> Result<(), CarrierError> {
    if let Some(value) = object.value().get(name) {
        let values = value
            .elements()
            .ok_or(CarrierError::from(CarrierErrorKind::FieldType(name)))?;
        if values.len() == 0 {
            return Err(CarrierError::from(CarrierErrorKind::FieldType(name)));
        }
        for value in values {
            string(value, name, true)?;
        }
    }
    Ok(())
}
pub(crate) fn removals(object: &JsonObject, allowed: &[&str]) -> Result<(), CarrierError> {
    labels(object, "remove")?;
    if let Some(value) = object.value().get("remove") {
        let mut seen = BTreeSet::new();
        for value in value.elements().expect("removal list") {
            let name = value
                .as_str()
                .ok_or(CarrierError::from(CarrierErrorKind::FieldType("remove")))?;
            // Retain the equal allowed name; the decoded value may own its text.
            let Some(&name) = allowed.iter().find(|allowed| **allowed == name) else {
                return Err(CarrierError::from(CarrierErrorKind::FieldType("remove")));
            };
            if !seen.insert(name) || object.value().get(name).is_some() {
                return Err(CarrierError::from(CarrierErrorKind::FieldType("remove")));
            }
        }
    }
    Ok(())
}
