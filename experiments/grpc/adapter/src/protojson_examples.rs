//! Ordinary values through the adapter's own ProtoJSON conversion, in both directions:
//! `input_message` (SDK value to message) and `json_from_message` (response bytes to SDK
//! value), the functions `call.rs` uses.
//!
//! Wire bytes and emitted members are written by hand. Nothing is dialed. Only singular
//! `int32`, string, enum and `bytes` fields are covered, and `bytes` only as one padded
//! standard base64 value.
#![cfg(test)]

use openbindings::{JsonKind, JsonMember, JsonValue};
use prost::Message as _;
use prost_reflect::{DynamicMessage, MessageDescriptor};

use crate::{descriptor, protojson};

/// Proto3 `Order`. `display_name` and `state` have JSON names that are not their
/// lowerCamelCase forms. `reserved_count` and `prior_state` are proto3 `optional`, each in
/// its synthetic oneof; the other fields have no presence.
const CONTENT: &str = r#"{"file":[{"name":"order.proto","package":"local.examples","syntax":"proto3",
  "messageType":[{"name":"Order","field":[
    {"name":"quantity","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"quantity"},
    {"name":"display_name","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"label"},
    {"name":"reserved_count","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":0,"proto3Optional":true,"jsonName":"reservedCount"},
    {"name":"state","number":4,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.examples.State","jsonName":"currentState"},
    {"name":"prior_state","number":5,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.examples.State","oneofIndex":1,"proto3Optional":true,"jsonName":"priorState"},
    {"name":"payload","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"payload"}],
    "oneofDecl":[{"name":"_reserved_count"},{"name":"_prior_state"}]}],
  "enumType":[{"name":"State","value":[
    {"name":"STATE_UNSPECIFIED","number":0},{"name":"READY","number":1},{"name":"HELD","number":5}]}]}]}"#;

/// Every field but `payload`: 7, "tea", 2, READY, HELD. A key is `number << 3 | wire type`.
const FULL: &[u8] = &[
    0x08, 0x07, 0x12, 0x03, b't', b'e', b'a', 0x18, 0x02, 0x20, 0x01, 0x28, 0x05,
];
/// What `FULL` is emitted as, sorted by member name.
const FULL_EMITTED: &[(&str, &str)] = &[
    ("currentState", r#""READY""#),
    ("label", r#""tea""#),
    ("priorState", r#""HELD""#),
    ("quantity", "7"),
    ("reservedCount", "2"),
];

fn order() -> MessageDescriptor {
    let content = JsonValue::parse(CONTENT).expect("test descriptor JSON");
    descriptor::pool(content.view())
        .expect("test descriptor set")
        .get_message_by_name("local.examples.Order")
        .expect("Order")
}

fn read(input: &str) -> DynamicMessage {
    let value = JsonValue::parse(input).expect("test JSON");
    protojson::input_message(&order(), &value)
        .unwrap_or_else(|error| panic!("{input}: refused: {error}"))
}

/// The members the adapter emits for `wire`, sorted by name. A string keeps its quotes, so
/// `7` and `"7"` differ.
fn emitted(wire: &[u8]) -> Vec<(String, String)> {
    let value = protojson::json_from_message(&order(), wire.to_vec().into())
        .unwrap_or_else(|error| panic!("{wire:02x?}: {error}"));
    let mut members: Vec<_> = (value.view().members().expect("an object"))
        .map(|JsonMember { name, value }| {
            let name = name.as_str().expect("a member name").to_string();
            let shown = match value.kind() {
                JsonKind::Number => value.number_text().expect("number token").to_owned(),
                JsonKind::String => format!("{:?}", value.as_str().expect("a string")),
                _ => panic!("{name}: neither a number nor a string"),
            };
            (name, shown)
        })
        .collect();
    members.sort();
    members
}

#[track_caller]
fn assert_emitted(wire: &[u8], expected: &[(&str, &str)]) {
    let expected: Vec<_> = (expected.iter())
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    assert_eq!(emitted(wire), expected, "{wire:02x?}");
}

#[test]
fn json_names_and_enum_names_cross_both_ways() {
    let input = r#"{"quantity":7,"label":"tea","reservedCount":2,"currentState":"READY","priorState":"HELD"}"#;
    assert_eq!(read(input).encode_to_vec(), FULL);
    assert_emitted(FULL, FULL_EMITTED);
}

/// The proto names and enum numbers are read as the same message, which is then emitted
/// under JSON names and enum names only.
#[test]
fn proto_names_and_enum_numbers_are_read_but_not_emitted() {
    let input =
        r#"{"quantity":7,"display_name":"tea","reserved_count":2,"state":1,"prior_state":5}"#;
    let wire = read(input).encode_to_vec();
    assert_eq!(wire, FULL);
    assert_emitted(&wire, FULL_EMITTED);
}

#[test]
fn an_optional_zero_is_kept_and_an_absent_field_is_not_emitted() {
    let absent = read("{}");
    let zero = read(r#"{"reservedCount":0,"priorState":"STATE_UNSPECIFIED"}"#);
    for name in ["reserved_count", "prior_state"] {
        assert!(!absent.has_field_by_name(name), "{name}: absent");
        assert!(zero.has_field_by_name(name), "{name}: zero");
    }
    assert!(absent.encode_to_vec().is_empty());
    assert_emitted(&[], &[]);

    let wire = [0x18, 0x00, 0x28, 0x00];
    assert_eq!(zero.encode_to_vec(), wire);
    assert_emitted(
        &wire,
        &[
            ("priorState", r#""STATE_UNSPECIFIED""#),
            ("reservedCount", "0"),
        ],
    );
}

/// Opaque data, such as a piece of an image. It is not UTF-8, it holds a NUL, and its base64
/// needs `+`, `/` and padding.
#[test]
fn bytes_cross_as_padded_standard_base64() {
    let wire = [0x32, 0x04, 0xfb, 0xff, 0x00, 0x80];
    assert_eq!(read(r#"{"payload":"+/8AgA=="}"#).encode_to_vec(), wire);
    assert_emitted(&wire, &[("payload", r#""+/8AgA==""#)]);
}

/// Not a round trip of the JSON: a default given to a field without presence, or `null`
/// given to an optional one, is the absent value and is not emitted.
#[test]
fn defaults_without_presence_and_null_read_as_absent() {
    for input in [
        r#"{"quantity":0,"label":"","currentState":"STATE_UNSPECIFIED"}"#,
        r#"{"reservedCount":null,"priorState":null}"#,
    ] {
        let wire = read(input).encode_to_vec();
        assert!(wire.is_empty(), "{input}: {wire:02x?}");
        assert_emitted(&wire, &[]);
    }
}
