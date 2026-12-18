//! Exact selected tokens and whole sources, parsed and native.
use openbindings_internal_json::JsonValue;
use std::borrow::Cow;

const SOURCE: &str = " {\"a\" : [1.50, \"\\u0041\\ud800\"], \"b\": true }\n";
const SELECTED: &str = "[1.50, \"\\u0041\\ud800\"]";

// The native constructor borrows its typed input and returns a `Result`.
fn native(text: &str) -> JsonValue {
    let typed = serde_json::from_str::<serde_json::Value>(text).unwrap();
    JsonValue::from_native(&typed).unwrap()
}

#[test]
fn parsed_values_borrow_their_exact_source_and_tokens() {
    let value = JsonValue::parse(SOURCE).unwrap();
    let source = value.original_source();
    assert!(matches!(source, Cow::Borrowed(_)));
    assert_eq!(&*source, SOURCE.as_bytes());
    let root = value.text();
    assert!(matches!(root, Cow::Borrowed(_)));
    assert_eq!(root, SOURCE.trim());
    // The root token is borrowed from within the source, not copied.
    assert!(source.as_ptr_range().contains(&root.as_ptr()));
    assert!(matches!(value.bytes(), Cow::Borrowed(bytes) if bytes == SOURCE.trim().as_bytes()));
    let a = value.at("/a").unwrap();
    assert!(matches!(a.text(), Cow::Borrowed(SELECTED)));
    let unpaired = value.at("/a/1").unwrap();
    // The string keeps its escaped spelling, borrowed at its exact source offset.
    let (_, escaped) = SELECTED.split_once(", ").unwrap();
    let escaped = escaped.strip_suffix(']').unwrap();
    let token = unpaired.text();
    assert!(matches!(token, Cow::Borrowed(text) if text == escaped));
    assert_eq!(
        token.as_ptr(),
        source[SOURCE.find(escaped).unwrap()..].as_ptr()
    );
    assert_eq!(value.at("/a/0").unwrap().number_text(), Some("1.50"));
    assert_eq!(unpaired.number_text(), None);
    assert_eq!(value.at("/b").unwrap().number_text(), None);
}

#[test]
fn a_retained_parsed_selection_keeps_its_token_and_whole_source() {
    let selected = {
        let value = JsonValue::parse(SOURCE).unwrap();
        value.at("/a").unwrap().to_owned()
    };
    assert!(matches!(selected.text(), Cow::Borrowed(SELECTED)));
    assert!(matches!(selected.bytes(), Cow::Borrowed(bytes) if bytes == SELECTED.as_bytes()));
    assert!(
        matches!(selected.original_source(), Cow::Borrowed(bytes) if bytes == SOURCE.as_bytes())
    );
}

#[test]
fn native_text_bytes_and_source_delegate_to_export_json() {
    // serde_json refuses unpaired units, so this source has none.
    let value = native(" {\"a\" : [1.50, \"x\\\"\\n\"], \"b\": true }\n");
    let root = value.export_json();
    assert_eq!(value.text(), root);
    assert_eq!(&*value.bytes(), root.as_bytes());
    assert_eq!(&*value.original_source(), root.as_bytes());
    let a = value.at("/a").unwrap();
    assert_eq!(a.text(), a.export_json());
    // A retained native selection's text is its own; its source is the root's.
    let selected = a.to_owned();
    assert_eq!(selected.text(), a.export_json());
    assert_eq!(&*selected.bytes(), a.export_json().as_bytes());
    assert_eq!(&*selected.original_source(), root.as_bytes());
}
