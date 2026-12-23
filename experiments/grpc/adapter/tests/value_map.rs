//! A `map<string, StockLevel>` under a descriptor the adapter resolved, in memory.
//!
//! `StockLevel` of `tests/cross/base.obi.json` gains `held` and `stock_map` by SDK edits, as
//! `value_roundtrip.rs` widens it, and is bound with [`GrpcBinding::resolve`]. Nothing is
//! dialed and no call is authorized.
//!
//! Each wire is written by hand and read by two codecs. prost's own codec reads it as
//! [`Level`], which declares every field of the widened schema by hand, is not generated and
//! never consults the descriptor. prost-reflect reads it as a [`DynamicMessage`] under the
//! resolved descriptor, `local.b1.StockLevel`, which the document carries; no server
//! reflection is involved.
//! prost-reflect is built on prost, so their agreement is not fully independent evidence; the
//! bytes and values written by hand are the stronger check.
//!
//! Map entries have no order on the wire, so encodings are never compared as bytes: each is
//! read back by both codecs and compared as a value. JSON is only rendered here, not read, and
//! not through the adapter's own call conversion.
//!
//! Not covered: keys other than strings, values other than messages, a map inside a map value,
//! an entry with its value before its key or with either one repeated, and unknown fields.
use std::collections::HashMap;

use grpc_kind_trial::GrpcBinding;
use openbindings::{Document, Edit, JsonLimits, JsonValue};
use prost::Message as _;
use prost_reflect::{DynamicMessage, Kind, MapKey, MessageDescriptor, Value};

const BASE: &str = include_str!("cross/base.obi.json");
/// `StockLevel` in `stock.proto`, the base fixture's one file.
const AT: &str = "/sources/rpc/data/content/file/0/messageType/1";

// ---------------------------------------------------------------------------
// The widened schema, twice: as descriptor JSON, and by hand for prost's own codec

/// `map<string, StockLevel> stock_map = 13;` as protoc describes it: a repeated field of a
/// nested `StockMapEntry` marked `mapEntry`.
const LEVEL: &str = r#"{"name":"StockLevel","field":[
  {"name":"count","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"count"},
  {"name":"held","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":0,"proto3Optional":true,"jsonName":"held"},
  {"name":"stock_map","number":13,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.b1.StockLevel.StockMapEntry","jsonName":"stockMap"}],
  "nestedType":[{"name":"StockMapEntry","field":[
    {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
    {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.b1.StockLevel","jsonName":"value"}],
    "options":{"mapEntry":true}}],
  "oneofDecl":[{"name":"_held"}]}"#;

#[derive(Clone, PartialEq, prost::Message)]
struct Level {
    #[prost(int32, tag = "1")]
    count: i32,
    #[prost(int32, optional, tag = "2")]
    held: Option<i32>,
    #[prost(map = "string, message", tag = "13")]
    stock_map: HashMap<String, Level>,
}

/// A `Level` with no entries of its own.
fn child(count: i32, held: Option<i32>) -> Level {
    Level {
        count,
        held,
        stock_map: HashMap::new(),
    }
}

/// A `Level` with only these entries.
fn holding<const N: usize>(entries: [(&str, Level); N]) -> Level {
    Level {
        stock_map: entries.map(|(key, level)| (key.to_owned(), level)).into(),
        ..Level::default()
    }
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap_or_else(|error| panic!("test JSON {text:?}: {error}"))
}

/// The response type of `Lookup`, as the adapter resolves it.
fn level() -> MessageDescriptor {
    let document = Document::parse(BASE.replace(":PORT", ":9"))
        .unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
        .edit(&[Edit::set_at(AT, json(LEVEL))])
        .unwrap_or_else(|error| panic!("edit refused: {}", error.code()));
    let proof = document
        .validate()
        .unwrap_or_else(|refusal| panic!("{refusal}"))
        .conformant()
        .expect("a conformant OBI");
    let binding = proof.binding("lookupStock.rpc").expect("binding key");
    let level = GrpcBinding::resolve(&binding)
        .unwrap_or_else(|error| panic!("{error}"))
        .method()
        .output();
    assert_eq!(level.full_name(), "local.b1.StockLevel");
    level
}

// ---------------------------------------------------------------------------
// Comparison

fn int(message: &DynamicMessage, name: &str) -> i32 {
    let value = message.get_field_by_name(name).expect("declared field");
    match &*value {
        Value::I32(int) => *int,
        other => panic!("{name} is {other:?}"),
    }
}

/// `message` field by field as a [`Level`], without encoding it. `held` keeps its presence.
fn read(message: &DynamicMessage) -> Level {
    let entries = message
        .get_field_by_name("stock_map")
        .expect("declared field");
    let mut stock_map = HashMap::new();
    for (key, value) in entries.as_map().expect("stock_map is a map") {
        let MapKey::String(key) = key else {
            panic!("key {key:?} is not a string")
        };
        let value = value.as_message().expect("a message value");
        stock_map.insert(key.clone(), read(value));
    }
    Level {
        count: int(message, "count"),
        held: message
            .has_field_by_name("held")
            .then(|| int(message, "held")),
        stock_map,
    }
}

/// `typed` built field by field under the adapter's descriptor.
fn build(level: &MessageDescriptor, typed: &Level) -> DynamicMessage {
    let mut message = DynamicMessage::new(level.clone());
    message.set_field_by_name("count", Value::I32(typed.count));
    if let Some(held) = typed.held {
        message.set_field_by_name("held", Value::I32(held));
    }
    let entries: HashMap<_, _> = (typed.stock_map.iter())
        .map(|(key, value)| {
            let value = Value::Message(build(level, value));
            (MapKey::String(key.clone()), value)
        })
        .collect();
    message.set_field_by_name("stock_map", Value::Map(entries));
    message
}

/// Both codecs read `sent` as `expected`, and each reads what the other writes for it. The
/// message decoded under the descriptor renders as `text`, whatever the member order.
#[track_caller]
fn assert_value(level: &MessageDescriptor, sent: &[u8], expected: &Level, text: &str) {
    let decode = |wire: &[u8]| {
        DynamicMessage::decode(level.clone(), wire).expect("decodes under the descriptor")
    };
    let decoded = decode(sent);
    for (label, wire) in [
        ("sent", sent.to_vec()),
        ("decoded, encoded again", decoded.encode_to_vec()),
        ("built, encoded", build(level, expected).encode_to_vec()),
        ("prost's own encoding", expected.encode_to_vec()),
    ] {
        assert_eq!(read(&decode(&wire)), *expected, "{label}: {wire:02x?}");
        let by_prost = Level::decode(wire.as_slice()).expect("decodes by prost's own codec");
        assert_eq!(by_prost, *expected, "{label}, by prost: {wire:02x?}");
    }

    let rendered = JsonValue::from_native_with_limits(&decoded, JsonLimits::default())
        .expect("the message has a JSON value");
    assert_eq!(
        rendered.semantic_eq(&json(text)),
        Some(true),
        "rendered {}, expected {text}",
        rendered.text()
    );
}

// ---------------------------------------------------------------------------
// Tests. 0x6a is `stock_map` (13 << 3 | 2). In an entry, 0x0a is the key and 0x12 the value.

/// The adapter resolves field 13 as a map, not as a repeated message.
#[test]
fn the_field_resolves_as_a_map() {
    let level = level();
    let field = level.get_field(13).expect("field 13");
    assert_eq!(field.name(), "stock_map");
    assert!(field.is_map());
    assert!(!field.is_list());
    let Kind::Message(entry) = field.kind() else {
        panic!("{:?} is not a message", field.kind())
    };
    assert_eq!(entry.map_entry_key_field().kind(), Kind::String);
    assert_eq!(
        entry.map_entry_value_field().kind(),
        Kind::Message(level.clone())
    );
}

/// Each key keeps its own child, in either order on the wire.
#[test]
fn distinct_keys_keep_their_own_values() {
    let level = level();
    let a = [0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x08, 0x04]; // count = 4
    let b = [0x6a, 0x07, 0x0a, 0x01, b'b', 0x12, 0x02, 0x10, 0x05]; // held = 5
    let expected = holding([("a", child(4, None)), ("b", child(0, Some(5)))]);
    let text = r#"{"stockMap":{"a":{"count":4},"b":{"held":5}}}"#;
    for sent in [[a, b].concat(), [b, a].concat()] {
        assert_value(&level, &sent, &expected, text);
    }
}

/// Two records of key "a" set different fields of the child. The later record is the whole
/// value: merged, as a singular message field would be, it would have both fields.
#[test]
fn a_duplicate_key_replaces_the_value_and_does_not_merge() {
    let level = level();
    let count = [0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x08, 0x04]; // count = 4
    let held = [0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x10, 0x05]; // held = 5
    assert_value(
        &level,
        &[count, held].concat(),
        &holding([("a", child(0, Some(5)))]),
        r#"{"stockMap":{"a":{"held":5}}}"#,
    );
    // Control: the other order leaves the other field.
    assert_value(
        &level,
        &[held, count].concat(),
        &holding([("a", child(4, None))]),
        r#"{"stockMap":{"a":{"count":4}}}"#,
    );
}

/// In a child, `held = 0` is present, and `count = 0`, which has no presence, is the absent
/// value. Neither removes the entry.
#[test]
fn an_explicit_default_in_a_value_keeps_its_presence() {
    let level = level();
    let sent = [
        0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x10, 0x00, // "a": held = 0
        0x6a, 0x07, 0x0a, 0x01, b'b', 0x12, 0x02, 0x08, 0x00, // "b": count = 0
    ];
    assert_value(
        &level,
        &sent,
        &holding([("a", child(0, Some(0))), ("b", child(0, None))]),
        r#"{"stockMap":{"a":{"held":0},"b":{}}}"#,
    );
}

/// An empty value is an entry, whether the record carries it with no content or omits it. A
/// record with no content at all is the entry of the empty key. No records is no entries.
#[test]
fn an_empty_record_is_an_entry() {
    let level = level();
    assert_value(&level, &[], &Level::default(), "{}");
    let empty_child = holding([("a", child(0, None))]);
    for sent in [
        &[0x6a, 0x05, 0x0a, 0x01, b'a', 0x12, 0x00][..], // the value, empty
        &[0x6a, 0x03, 0x0a, 0x01, b'a'],                 // no value
    ] {
        assert_value(&level, sent, &empty_child, r#"{"stockMap":{"a":{}}}"#);
    }
    assert_value(
        &level,
        &[0x6a, 0x00],
        &holding([("", child(0, None))]),
        r#"{"stockMap":{"":{}}}"#,
    );
}

/// An empty value sent later replaces a set one, where an empty record of a singular message
/// field would leave it as it was.
#[test]
fn a_later_empty_value_replaces_the_earlier_one() {
    let level = level();
    let set = [0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x08, 0x04]; // count = 4
    for empty in [
        &[0x6a, 0x05, 0x0a, 0x01, b'a', 0x12, 0x00][..], // the value, empty
        &[0x6a, 0x03, 0x0a, 0x01, b'a'],                 // no value
    ] {
        assert_value(
            &level,
            &[&set[..], empty].concat(),
            &holding([("a", child(0, None))]),
            r#"{"stockMap":{"a":{}}}"#,
        );
    }
}

/// Replacement with presence at stake: an empty value drops a present `held`, a value with
/// only `held = 0` drops `count` and keeps the zero, and another key's value stays.
#[test]
fn a_replacement_drops_presence_keeps_zero_and_spares_other_keys() {
    let level = level();
    let count = [0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x08, 0x04]; // "a": count = 4
    let held = [0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x10, 0x05]; // "a": held = 5
    let zero = [0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x10, 0x00]; // "a": held = 0
    let other = [0x6a, 0x07, 0x0a, 0x01, b'b', 0x12, 0x02, 0x10, 0x05]; // "b": held = 5
    let empty = [0x6a, 0x05, 0x0a, 0x01, b'a', 0x12, 0x00]; // "a": the value, empty
    assert_value(
        &level,
        &[&held[..], &empty].concat(),
        &holding([("a", child(0, None))]),
        r#"{"stockMap":{"a":{}}}"#,
    );
    assert_value(
        &level,
        &[count, zero].concat(),
        &holding([("a", child(0, Some(0)))]),
        r#"{"stockMap":{"a":{"held":0}}}"#,
    );
    assert_value(
        &level,
        &[&count[..], &other, &empty].concat(),
        &holding([("a", child(0, None)), ("b", child(0, Some(5)))]),
        r#"{"stockMap":{"a":{},"b":{"held":5}}}"#,
    );
}
