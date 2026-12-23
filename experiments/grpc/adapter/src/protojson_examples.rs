//! Ordinary values through the adapter's own ProtoJSON conversion, in both directions:
//! `input_message` (SDK value to message) and `json_from_message` (response bytes to SDK
//! value), the functions `call.rs` uses.
//!
//! Wire bytes and emitted members are written by hand. Nothing is dialed. Only singular
//! `int32`, `int64`, `uint64`, string, enum and `bytes` fields, one repeated `int64`, one
//! oneof of a string and an `int32`, and a message of one string, singular and repeated, are
//! covered, and `bytes` only as one padded standard base64 value. A singular message split
//! across several wire records is covered from wire to JSON only, for a message of a string,
//! an `int32` and a repeated string.
#![cfg(test)]

use openbindings::{JsonKind, JsonMember, JsonRef, JsonValue};
use prost::Message as _;
use prost_reflect::{DynamicMessage, MessageDescriptor, Value};

use crate::{descriptor, protojson};

/// Proto3 `Order`. `display_name` and `state` have JSON names that are not their
/// lowerCamelCase forms. `reserved_count` and `prior_state` are proto3 `optional`, each in
/// its synthetic oneof; the other fields have no presence. `Totals` has the 64-bit fields of
/// `StockLevel` in `tests/value_roundtrip.rs`, under the same names and numbers. `Contact` is
/// one real oneof, `channel`, of `email` or `extension`. `Notes` has the two `Note` fields of
/// that `StockLevel`, again under the same names and numbers; the JSON name of `top_note` is
/// `remark`. `Shelf` has one `Draft` type under a singular and a repeated field.
const CONTENT: &str = r#"{"file":[{"name":"order.proto","package":"local.examples","syntax":"proto3",
  "messageType":[{"name":"Order","field":[
    {"name":"quantity","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"quantity"},
    {"name":"display_name","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"label"},
    {"name":"reserved_count","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":0,"proto3Optional":true,"jsonName":"reservedCount"},
    {"name":"state","number":4,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.examples.State","jsonName":"currentState"},
    {"name":"prior_state","number":5,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.examples.State","oneofIndex":1,"proto3Optional":true,"jsonName":"priorState"},
    {"name":"payload","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"payload"}],
    "oneofDecl":[{"name":"_reserved_count"},{"name":"_prior_state"}]},
   {"name":"Totals","field":[
    {"name":"batches","number":4,"label":"LABEL_REPEATED","type":"TYPE_INT64","jsonName":"batches"},
    {"name":"total","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"total"},
    {"name":"capacity","number":7,"label":"LABEL_OPTIONAL","type":"TYPE_UINT64","jsonName":"capacity"}]},
   {"name":"Contact","field":[
    {"name":"email","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","oneofIndex":0,"jsonName":"email"},
    {"name":"extension","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":0,"jsonName":"extension"}],
    "oneofDecl":[{"name":"channel"}]},
   {"name":"Note","field":[
    {"name":"text","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"text"}]},
   {"name":"Notes","field":[
    {"name":"notes","number":5,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.examples.Note","jsonName":"notes"},
    {"name":"top_note","number":10,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.examples.Note","jsonName":"remark"}]},
   {"name":"Draft","field":[
    {"name":"title","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"title"},
    {"name":"copies","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"copies"},
    {"name":"tags","number":3,"label":"LABEL_REPEATED","type":"TYPE_STRING","jsonName":"tags"}]},
   {"name":"Shelf","field":[
    {"name":"draft","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.examples.Draft","jsonName":"draft"},
    {"name":"drafts","number":2,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.examples.Draft","jsonName":"drafts"}]}],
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

fn declared(name: &str) -> MessageDescriptor {
    let content = JsonValue::parse(CONTENT).expect("test descriptor JSON");
    descriptor::pool(content.view())
        .expect("test descriptor set")
        .get_message_by_name(name)
        .expect(name)
}

fn order() -> MessageDescriptor {
    declared("local.examples.Order")
}

fn read(input: &str) -> DynamicMessage {
    let value = JsonValue::parse(input).expect("test JSON");
    protojson::input_message(&order(), &value)
        .unwrap_or_else(|error| panic!("{input}: refused: {error}"))
}

/// The members the adapter emits for `wire`, sorted by name. A string keeps its quotes, so
/// `7` and `"7"` differ.
fn emitted(descriptor: &MessageDescriptor, wire: &[u8]) -> Vec<(String, String)> {
    let value = protojson::json_from_message(descriptor, wire.to_vec().into())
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
    assert_emitted_from(&order(), wire, expected);
}

#[track_caller]
fn assert_emitted_from(descriptor: &MessageDescriptor, wire: &[u8], expected: &[(&str, &str)]) {
    let expected: Vec<_> = (expected.iter())
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    assert_eq!(emitted(descriptor, wire), expected, "{wire:02x?}");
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

/// The text of a JSON string; a number with the same digits is refused.
fn string(value: JsonRef<'_>) -> String {
    assert!(value.kind() == JsonKind::String, "not a JSON string");
    value.as_str().expect("a string").into_owned()
}

/// Through binary64, 2^53 + 1 would become 2^53 and both maxima would round up. Strings and
/// number tokens are read as the same message, which is emitted as strings only, with
/// `batches` in the order given. The wire is that of the test of the same name in
/// `tests/value_roundtrip.rs`, where prost's own codec agrees with it.
#[test]
fn sixty_four_bit_integers_cross_exactly() {
    let totals = declared("local.examples.Totals");
    let wire = [
        // batches, 37 bytes packed: i64::MIN, 2^53 + 1, i64::MAX, -1
        &[0x22u8, 0x25][..],
        &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01],
        &[0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x10],
        &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f],
        &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
        // total = 2^53 + 1
        &[0x30, 0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x10],
        // capacity = u64::MAX
        &[
            0x38, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
        ],
    ]
    .concat();

    for input in [
        r#"{"batches":["-9223372036854775808","9007199254740993","9223372036854775807","-1"],
            "total":"9007199254740993","capacity":"18446744073709551615"}"#,
        r#"{"batches":[-9223372036854775808,9007199254740993,9223372036854775807,-1],
            "total":9007199254740993,"capacity":18446744073709551615}"#,
    ] {
        let value = JsonValue::parse(input).expect("test JSON");
        let message = protojson::input_message(&totals, &value)
            .unwrap_or_else(|error| panic!("{input}: refused: {error}"));
        assert_eq!(message.encode_to_vec(), wire, "{input}");
    }

    let value = protojson::json_from_message(&totals, wire.into()).expect("a JSON value");
    let mut names: Vec<_> = (value.view().members().expect("an object"))
        .map(|JsonMember { name, .. }| name.as_str().expect("a member name").to_string())
        .collect();
    names.sort();
    assert_eq!(names, ["batches", "capacity", "total"]);
    let member = |name: &str| value.view().get(name).expect("an emitted member");
    let batches: Vec<_> = (member("batches").elements().expect("an array"))
        .map(string)
        .collect();
    assert_eq!(
        batches,
        [
            "-9223372036854775808",
            "9007199254740993",
            "9223372036854775807",
            "-1",
        ]
    );
    assert_eq!(string(member("total")), "9007199254740993");
    assert_eq!(string(member("capacity")), "18446744073709551615");
}

/// `input` is read as a `Contact` with only `selected` set and encoded as `wire`, which is
/// emitted as `expected`.
#[track_caller]
fn assert_contact(
    input: &str,
    selected: Option<(&str, Value)>,
    wire: &[u8],
    expected: &[(&str, &str)],
) {
    let contact = declared("local.examples.Contact");
    let value = JsonValue::parse(input).expect("test JSON");
    let message = protojson::input_message(&contact, &value)
        .unwrap_or_else(|error| panic!("{input}: refused: {error}"));
    for name in ["email", "extension"] {
        let set = (message.has_field_by_name(name))
            .then(|| message.get_field_by_name(name).expect(name).into_owned());
        let wanted = (selected.as_ref())
            .filter(|(field, _)| *field == name)
            .map(|(_, value)| value.clone());
        assert_eq!(set, wanted, "{input}: {name}");
    }
    assert_eq!(message.encode_to_vec(), wire, "{input}");
    assert_emitted_from(&contact, wire, expected);
}

/// A selected default is still a selection: it is on the wire and emitted, unlike an unset
/// `channel`. The oneof's own name is never a member.
#[test]
fn a_oneof_keeps_its_selection_even_at_a_default() {
    for field in declared("local.examples.Contact").fields() {
        let channel = field.containing_oneof().expect("a oneof member");
        assert_eq!(channel.name(), "channel");
        assert!(!channel.is_synthetic(), "{}", field.name());
    }

    assert_contact("{}", None, &[], &[]);
    assert_contact(
        r#"{"email":""}"#,
        Some(("email", Value::String(String::new()))),
        &[0x0a, 0x00],
        &[("email", r#""""#)],
    );
    assert_contact(
        r#"{"extension":0}"#,
        Some(("extension", Value::I32(0))),
        &[0x10, 0x00],
        &[("extension", "0")],
    );
    assert_contact(
        r#"{"email":"ada@example.test"}"#,
        Some(("email", Value::String("ada@example.test".into()))),
        b"\x0a\x10ada@example.test",
        &[("email", r#""ada@example.test""#)],
    );
}

/// `input` is read as a `Notes` encoded as `wire`, which is emitted as `expected`. The JSON
/// is compared as values, so member order does not matter. Returns what was read and what was
/// emitted.
#[track_caller]
fn assert_notes(input: &str, wire: &[u8], expected: &str) -> (DynamicMessage, JsonValue) {
    let notes = declared("local.examples.Notes");
    let value = JsonValue::parse(input).expect("test JSON");
    let message = protojson::input_message(&notes, &value)
        .unwrap_or_else(|error| panic!("{input}: refused: {error}"));
    assert_eq!(message.encode_to_vec(), wire, "{input}");

    let value = protojson::json_from_message(&notes, wire.to_vec().into())
        .unwrap_or_else(|error| panic!("{wire:02x?}: {error}"));
    let wanted = JsonValue::parse(expected).expect("test JSON");
    assert_eq!(
        value.semantic_eq(&wanted),
        Some(true),
        "{wire:02x?}: emitted {}, expected {expected}",
        value.text()
    );
    (message, value)
}

/// A singular message field has presence without `optional`. `text` has none, so giving it
/// its default leaves the message empty but still present.
#[test]
fn an_empty_message_is_kept_and_an_absent_one_is_not_emitted() {
    for input in ["{}", r#"{"remark":null}"#, r#"{"notes":[]}"#] {
        let (message, _) = assert_notes(input, &[], "{}");
        assert!(!message.has_field_by_name("top_note"), "{input}");
    }
    for input in [r#"{"remark":{}}"#, r#"{"remark":{"text":""}}"#] {
        let (message, _) = assert_notes(input, &[0x52, 0x00], r#"{"remark":{}}"#);
        assert!(message.has_field_by_name("top_note"), "{input}");
    }
}

/// Unsorted, with a repeat, so neither sorting nor deduplication passes. Field-number order,
/// whatever the order of the members, is this example's chosen expected wire and is checked
/// of this encoder only; Protobuf does not require it.
#[test]
fn repeated_messages_keep_their_order_and_duplicates() {
    let (_, value) = assert_notes(
        r#"{"remark":{"text":"c"},"notes":[{"text":"b"},{"text":"a"},{"text":"b"}]}"#,
        &[
            0x2a, 0x03, 0x0a, 0x01, b'b', // notes, one record each: "b"
            0x2a, 0x03, 0x0a, 0x01, b'a', // "a"
            0x2a, 0x03, 0x0a, 0x01, b'b', // "b"
            0x52, 0x03, 0x0a, 0x01, b'c', // top_note
        ],
        r#"{"notes":[{"text":"b"},{"text":"a"},{"text":"b"}],"remark":{"text":"c"}}"#,
    );
    let notes = value.view().get("notes").expect("an emitted member");
    let texts: Vec<_> = (notes.elements().expect("an array"))
        .map(|note| string(note.get("text").expect("an emitted member")))
        .collect();
    assert_eq!(texts, ["b", "a", "b"]);
}

/// An element has no presence of its own, so an empty one is a zero-length record, emitted as
/// `{}`. It is in the middle, so dropping or moving it fails.
#[test]
fn an_empty_repeated_message_keeps_its_place() {
    assert_notes(
        r#"{"notes":[{"text":"b"},{},{"text":"a"}]}"#,
        &[
            0x2a, 0x03, 0x0a, 0x01, b'b', // "b"
            0x2a, 0x00, // empty
            0x2a, 0x03, 0x0a, 0x01, b'a', // "a"
        ],
        r#"{"notes":[{"text":"b"},{},{"text":"a"}]}"#,
    );
}

/// `wire`, read as a `Shelf`, is emitted as `expected`, compared as values. Returns what was
/// emitted.
#[track_caller]
fn assert_shelf(wire: &[u8], expected: &str) -> JsonValue {
    let shelf = declared("local.examples.Shelf");
    let value = protojson::json_from_message(&shelf, wire.to_vec().into())
        .unwrap_or_else(|error| panic!("{wire:02x?}: {error}"));
    let wanted = JsonValue::parse(expected).expect("test JSON");
    assert_eq!(
        value.semantic_eq(&wanted),
        Some(true),
        "{wire:02x?}: emitted {}, expected {expected}",
        value.text()
    );
    value
}

/// Protobuf has a parser merge the records of a singular message field: fields given in
/// different records are all kept, and repeated ones are concatenated in wire order. The tags
/// are unsorted, with a repeat across records.
#[test]
fn a_split_singular_message_reads_as_one() {
    let expected = r#"{"draft":{"title":"a","copies":2,"tags":["y","x","y"]}}"#;
    let whole: &[u8] = &[
        0x0a, 0x0e, // draft, 14 bytes
        0x0a, 0x01, b'a', // title
        0x10, 0x02, // copies
        0x1a, 0x01, b'y', 0x1a, 0x01, b'x', 0x1a, 0x01, b'y', // tags
    ];
    let split: &[u8] = &[
        0x0a, 0x06, 0x0a, 0x01, b'a', 0x1a, 0x01, b'y', // draft: title, tag "y"
        0x0a, 0x02, 0x10, 0x02, // draft: copies
        0x0a, 0x06, 0x1a, 0x01, b'x', 0x1a, 0x01, b'y', // draft: tags "x", "y"
    ];
    for wire in [whole, split] {
        let value = assert_shelf(wire, expected);
        let draft = value.view().get("draft").expect("an emitted member");
        let tags = draft.get("tags").expect("an emitted member");
        let tags: Vec<_> = (tags.elements().expect("an array")).map(string).collect();
        assert_eq!(tags, ["y", "x", "y"], "{wire:02x?}");
    }
}

/// An empty record makes the message present and changes nothing else, wherever it comes.
#[test]
fn an_empty_record_of_a_split_message_clears_nothing() {
    assert_shelf(&[0x0a, 0x00, 0x0a, 0x00], r#"{"draft":{}}"#);

    let expected = r#"{"draft":{"title":"a","tags":["x"]}}"#;
    assert_shelf(
        &[
            0x0a, 0x00, // draft: empty
            0x0a, 0x06, 0x0a, 0x01, b'a', 0x1a, 0x01, b'x', // draft: title, tag
        ],
        expected,
    );
    assert_shelf(
        &[
            0x0a, 0x06, 0x0a, 0x01, b'a', 0x1a, 0x01, b'x', // draft: title, tag
            0x0a, 0x00, // draft: empty
        ],
        expected,
    );
    assert_shelf(
        &[
            0x0a, 0x03, 0x0a, 0x01, b'a', // draft: title
            0x0a, 0x00, // draft: empty
            0x0a, 0x03, 0x1a, 0x01, b'x', // draft: tag
        ],
        expected,
    );
}

/// The last value of a singular scalar wins across records, even when it is a default written
/// out on the wire. That record is not empty, unlike those above. `title` has no presence, so
/// its default is then not emitted.
#[test]
fn the_last_scalar_of_a_split_message_wins() {
    assert_shelf(
        &[
            0x0a, 0x05, 0x0a, 0x01, b'b', 0x10, 0x03, // draft: title "b", copies 3
            0x0a, 0x05, 0x0a, 0x01, b'a', 0x10, 0x02, // draft: title "a", copies 2
        ],
        r#"{"draft":{"title":"a","copies":2}}"#,
    );
    assert_shelf(
        &[
            0x0a, 0x05, 0x0a, 0x01, b'b', 0x10, 0x03, // draft: title "b", copies 3
            0x0a, 0x02, 0x0a, 0x00, // draft: title ""
        ],
        r#"{"draft":{"copies":3}}"#,
    );
}

/// The same three `Draft` payloads under both fields, interleaved: `drafts` keeps one element
/// per record, the empty one included, while `draft` merges them although they are apart.
#[test]
fn only_the_singular_field_merges_its_records() {
    assert_shelf(
        &[
            0x12, 0x03, 0x0a, 0x01, b'a', // drafts: title
            0x0a, 0x03, 0x0a, 0x01, b'a', // draft: title
            0x12, 0x00, // drafts: empty
            0x0a, 0x00, // draft: empty
            0x12, 0x02, 0x10, 0x02, // drafts: copies
            0x0a, 0x02, 0x10, 0x02, // draft: copies
        ],
        r#"{"draft":{"title":"a","copies":2},"drafts":[{"title":"a"},{},{"copies":2}]}"#,
    );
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
