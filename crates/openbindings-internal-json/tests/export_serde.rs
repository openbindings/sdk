//! Exact values export their JSON only when serialized: parsed selections
//! borrow their authored spelling, native values own a fresh export, and
//! serializing either never leaves a cached representation behind.
use openbindings_internal_json::{JsonLimits, JsonValue, ValueConversionErrorKind};
use serde::Serialize;
use std::{borrow::Cow, collections::BTreeMap, fmt::Debug};

// Spellings serde_json would never produce: an exponent, escapes, a big
// integer, a negative zero and whitespace inside the selected container.
const SOURCE: &str = r#"{"outer":{"n":1.0E+2,"s":"A\/","big":123456789012345678901234567890,"list":[ -0.0 , true ]}}"#;
const SELECTED: &str =
    r#"{"n":1.0E+2,"s":"A\/","big":123456789012345678901234567890,"list":[ -0.0 , true ]}"#;

#[derive(Serialize)]
struct Typed {
    id: u128,
    ratio: f64,
    label: &'static str,
    tags: Vec<&'static str>,
    missing: Option<bool>,
}
fn typed() -> Typed {
    Typed {
        id: u128::MAX,
        ratio: 0.1,
        label: "quote \" slash \\ tab \t",
        tags: vec!["a", "b"],
        missing: None,
    }
}
// Accepts the native constructor's result whether or not it is fallible.
trait Native {
    fn into_value(self) -> JsonValue;
}
impl Native for JsonValue {
    fn into_value(self) -> JsonValue {
        self
    }
}
impl<E: Debug> Native for Result<JsonValue, E> {
    fn into_value(self) -> JsonValue {
        self.expect("the typed value has a native representation")
    }
}
fn native() -> JsonValue {
    JsonValue::from_native(&typed()).into_value()
}
fn limited(max_bytes: usize) -> JsonLimits {
    let mut limits = JsonLimits::default();
    limits.max_bytes = max_bytes;
    limits
}
fn assert_borrows_text(value: &JsonValue) {
    match value.export_json() {
        Cow::Borrowed(text) => {
            assert_eq!(text, value.text());
            assert_eq!(text.as_ptr(), value.text().as_ptr());
        }
        Cow::Owned(_) => panic!("a parsed value's export must borrow its text"),
    }
}
fn assert_owned_export(value: &JsonValue, expected: &str) {
    match value.export_json() {
        Cow::Owned(text) => assert_eq!(text, expected),
        Cow::Borrowed(_) => panic!("a native value's export must be owned by the caller"),
    }
}

#[test]
fn nested_exact_selections_and_native_values_serialize_through_their_export() {
    let parsed = JsonValue::parse(SOURCE).unwrap();
    let selected = parsed.at("/outer").unwrap().to_owned();
    let number = parsed.at("/outer/n").unwrap().to_owned();
    let native = native();
    let source = (
        parsed.original_source().as_ptr(),
        parsed.original_source().len(),
    );

    assert_eq!(selected.text(), SELECTED);
    assert_borrows_text(&selected);
    assert_borrows_text(&number);
    let exported = native.export_json().into_owned();
    assert_eq!(native.encoded_len(), exported.len());
    assert_eq!(selected.encoded_len(), SELECTED.len());
    // The native export is the typed value's JSON, in whatever spelling.
    let reference = JsonValue::parse(serde_json::to_vec(&typed()).unwrap()).unwrap();
    assert_eq!(
        JsonValue::parse(&exported).unwrap().semantic_eq(&reference),
        Some(true)
    );

    let nested = BTreeMap::from([
        ("native", vec![&native]),
        ("number", vec![&number]),
        ("selected", vec![&selected, &selected]),
    ]);
    let expected = format!(
        r#"{{"native":[{exported}],"number":[1.0E+2],"selected":[{SELECTED},{SELECTED}]}}"#
    );
    for _ in 0..3 {
        assert_eq!(serde_json::to_vec(&native).unwrap(), exported.as_bytes());
        assert_eq!(serde_json::to_vec(&selected).unwrap(), SELECTED.as_bytes());
        assert_eq!(serde_json::to_vec(&nested).unwrap(), expected.as_bytes());
        let converted = JsonValue::from_serializable(&nested).unwrap();
        assert_eq!(converted.text(), expected);
        assert_eq!(
            JsonValue::from_serializable(&native).unwrap().text(),
            exported
        );
    }

    // Admission is decided by the encoded length, at the same byte boundary
    // as before, for the nested container and for a native value alone.
    assert!(JsonValue::from_serializable_with_limits(&nested, limited(expected.len())).is_ok());
    let error =
        JsonValue::from_serializable_with_limits(&nested, limited(expected.len() - 1)).unwrap_err();
    assert_eq!(error.kind(), ValueConversionErrorKind::Limit);
    assert!(JsonValue::from_serializable_with_limits(&native, limited(exported.len())).is_ok());
    let error =
        JsonValue::from_serializable_with_limits(&native, limited(exported.len() - 1)).unwrap_err();
    assert_eq!(error.kind(), ValueConversionErrorKind::Limit);
    assert_eq!(error.pointer(), Some(""));

    // Serializing retained nothing: parsed values still borrow the same
    // source, and the native value still exports a fresh owned copy.
    assert_eq!(
        (
            parsed.original_source().as_ptr(),
            parsed.original_source().len()
        ),
        source
    );
    assert_borrows_text(&selected);
    assert_borrows_text(&number);
    assert_owned_export(&native, &exported);
    assert_eq!(native.encoded_len(), exported.len());
}
