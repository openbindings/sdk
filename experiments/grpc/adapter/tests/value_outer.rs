//! The outer `count` and a present outer `held = 0` beside the selection of `value_choice.rs`
//! and the map of `value_map.rs`: neither changes when the case is switched or an entry
//! replaced, and neither is confused with the field of the same number inside.
//!
//! The two `StockLevel` shapes are read out of those files' own `LEVEL` constants, so this
//! file holds no copy to keep in step, and are bound with [`GrpcBinding::resolve`]. Nothing is
//! dialed and no JSON value is rendered.
//!
//! Two codecs read each wire: prost's own as [`Level`], a partial type declared here by hand,
//! and prost-reflect as a [`DynamicMessage`] under the resolved descriptor. prost-reflect is
//! built on prost, so the bytes and values written by hand are the stronger check. Encodings
//! are read back and compared as values, never as bytes.
use std::collections::HashMap;

use grpc_kind_trial::GrpcBinding;
use openbindings::{Document, Edit, JsonValue};
use prost::Message as _;
use prost_reflect::{DynamicMessage, MapKey, MessageDescriptor, ReflectMessage as _, Value};

const BASE: &str = include_str!("cross/base.obi.json");
/// `StockLevel` in the base fixture's one file.
const STOCK_LEVEL: &str = "/sources/rpc/data/content/file/0/messageType/1";
/// Source text, read only for its `LEVEL` constant.
const CHOICE: &str = include_str!("value_choice.rs");
const MAP: &str = include_str!("value_map.rs");

// A key is `number << 3 | wire type`. 0x08 is `count` and 0x10 `held`, outside and inside;
// 0x6a is `stock_map`, 0x72 `picked` and 0x7a `title`. In an entry, 0x0a is the key and 0x12
// the value.

/// The outer `count: 9`
const COUNT: &[u8] = &[0x08, 0x09];
/// The outer `held: 0`
const HELD_ZERO: &[u8] = &[0x10, 0x00];

const PICKED_COUNT: &[u8] = &[0x72, 0x02, 0x08, 0x04]; // count = 4
const PICKED_HELD: &[u8] = &[0x72, 0x02, 0x10, 0x05]; // held = 5
const PICKED_HELD_ZERO: &[u8] = &[0x72, 0x02, 0x10, 0x00];
const PICKED_EMPTY: &[u8] = &[0x72, 0x00];
const TITLE: &[u8] = &[0x7a, 0x01, b'B'];

const A_COUNT: &[u8] = &[0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x08, 0x04]; // count = 4
const A_HELD_ZERO: &[u8] = &[0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x10, 0x00];
const A_EMPTY: &[u8] = &[0x6a, 0x05, 0x0a, 0x01, b'a', 0x12, 0x00];
const B_HELD: &[u8] = &[0x6a, 0x07, 0x0a, 0x01, b'b', 0x12, 0x02, 0x10, 0x05]; // held = 5

/// `StockLevel` inside `picked` or a map entry, as far as these tests set it.
#[derive(Clone, PartialEq, prost::Message)]
struct Inner {
    #[prost(int32, tag = "1")]
    count: i32,
    #[prost(int32, optional, tag = "2")]
    held: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
enum Selection {
    #[prost(message, tag = "14")]
    Picked(Inner),
    #[prost(string, tag = "15")]
    Title(String),
}

/// The outer `StockLevel` of either shape; each test sets only the fields its shape declares.
#[derive(Clone, PartialEq, prost::Message)]
struct Level {
    #[prost(int32, tag = "1")]
    count: i32,
    #[prost(int32, optional, tag = "2")]
    held: Option<i32>,
    #[prost(map = "string, message", tag = "13")]
    stock_map: HashMap<String, Inner>,
    #[prost(oneof = "Selection", tags = "14, 15")]
    selection: Option<Selection>,
}

/// `count = 9` and a present `held = 0`, with nothing beside them.
fn outer() -> Level {
    Level {
        count: 9,
        held: Some(0),
        ..Level::default()
    }
}

fn picked(count: i32, held: Option<i32>) -> Option<Selection> {
    Some(Selection::Picked(Inner { count, held }))
}

fn title() -> Option<Selection> {
    Some(Selection::Title("B".into()))
}

fn entries<const N: usize>(entries: [(&str, i32, Option<i32>); N]) -> HashMap<String, Inner> {
    entries
        .map(|(key, count, held)| (key.to_owned(), Inner { count, held }))
        .into()
}

/// The response type of `Lookup`, as the adapter resolves it with the `LEVEL` of `source`.
fn level(source: &str) -> MessageDescriptor {
    let (_, rest) = source
        .split_once("const LEVEL: &str = r#\"")
        .expect("the file declares LEVEL as a raw string");
    let (schema, _) = rest.split_once("\"#;").expect("LEVEL ends");
    let schema = JsonValue::parse(schema).unwrap_or_else(|error| panic!("LEVEL: {error}"));
    let document = Document::parse(BASE.replace(":PORT", ":9"))
        .unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
        .edit(&[Edit::set_at(STOCK_LEVEL, schema)])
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

fn decode(level: &MessageDescriptor, wire: &[u8]) -> DynamicMessage {
    DynamicMessage::decode(level.clone(), wire).expect("decodes under the descriptor")
}

/// Exactly the fields present, at every depth, such as `count=9 held=0 picked{count=4}`.
/// Map entries are sorted by key, so the text does not depend on their order.
fn show(message: &DynamicMessage) -> String {
    let descriptor = message.descriptor();
    let mut present = Vec::new();
    for field in descriptor.fields() {
        if message.has_field(&field) {
            let value = show_value(&message.get_field(&field));
            present.push(format!("{}{value}", field.name()));
        }
    }
    present.join(" ")
}

fn show_value(value: &Value) -> String {
    match value {
        Value::I32(int) => format!("={int}"),
        Value::String(text) => format!("={text}"),
        Value::Message(inner) => format!("{{{}}}", show(inner)),
        Value::Map(entries) => {
            let mut shown = Vec::new();
            for (key, value) in entries {
                let MapKey::String(key) = key else {
                    panic!("key {key:?} is not a string")
                };
                shown.push(format!("{key}{}", show_value(value)));
            }
            shown.sort();
            format!("{{{}}}", shown.join(" "))
        }
        other => panic!("no test sets {other:?}"),
    }
}

/// Both codecs read `sent`, and what each of them writes for it, as `typed` and as `shown`.
#[track_caller]
fn assert_value(level: &MessageDescriptor, sent: &[u8], typed: &Level, shown: &str) {
    for (label, wire) in [
        ("sent", sent.to_vec()),
        ("dynamic, encoded", decode(level, sent).encode_to_vec()),
        ("typed, encoded", typed.encode_to_vec()),
    ] {
        let by_prost = Level::decode(wire.as_slice()).expect("decodes by prost's own codec");
        assert_eq!(&by_prost, typed, "{label}, by prost: {wire:02x?}");
        assert_eq!(show(&decode(level, &wire)), shown, "{label}: {wire:02x?}");
    }
}

/// The outer fields before `inside`, after it, and on both sides of it.
fn placements(inside: &[u8]) -> [Vec<u8>; 3] {
    [
        [COUNT, HELD_ZERO, inside].concat(),
        [inside, COUNT, HELD_ZERO].concat(),
        [HELD_ZERO, inside, COUNT].concat(),
    ]
}

/// A `StockLevel` with only `held`, to put inside another.
fn held(level: &MessageDescriptor, held: i32) -> Value {
    let mut message = DynamicMessage::new(level.clone());
    message.set_field_by_name("held", Value::I32(held));
    Value::Message(message)
}

// ---------------------------------------------------------------------------
// Beside a selection

#[test]
fn outer_values_stand_beside_every_selection() {
    let level = level(CHOICE);
    for (inside, selection, shown) in [
        (&[][..], None, "count=9 held=0"),
        (
            PICKED_COUNT,
            picked(4, None),
            "count=9 held=0 picked{count=4}",
        ),
        (
            PICKED_HELD,
            picked(0, Some(5)),
            "count=9 held=0 picked{held=5}",
        ),
        (
            PICKED_HELD_ZERO,
            picked(0, Some(0)),
            "count=9 held=0 picked{held=0}",
        ),
        (PICKED_EMPTY, picked(0, None), "count=9 held=0 picked{}"),
        (TITLE, title(), "count=9 held=0 title=B"),
    ] {
        let typed = Level {
            selection,
            ..outer()
        };
        for sent in placements(inside) {
            assert_value(&level, &sent, &typed, shown);
        }
    }
}

/// The control: a field set only inside `picked` is not present outside it.
#[test]
fn a_selection_does_not_supply_an_outer_value() {
    let level = level(CHOICE);
    let typed = Level {
        count: 9,
        selection: picked(0, Some(0)),
        ..Level::default()
    };
    let sent = [COUNT, PICKED_HELD_ZERO].concat();
    assert_value(&level, &sent, &typed, "count=9 picked{held=0}");

    let typed = Level {
        held: Some(0),
        selection: picked(4, None),
        ..Level::default()
    };
    let sent = [HELD_ZERO, PICKED_COUNT].concat();
    assert_value(&level, &sent, &typed, "held=0 picked{count=4}");
}

/// Outer records between two of `picked` do not end the case, so those merge; `title` between
/// them does. The outer values are the same either way.
#[test]
fn switching_the_case_on_the_wire_keeps_the_outer_values() {
    let level = level(CHOICE);
    for (sent, selection, shown) in [
        (
            [PICKED_COUNT, COUNT, HELD_ZERO, PICKED_HELD].concat(),
            picked(4, Some(5)),
            "count=9 held=0 picked{count=4 held=5}",
        ),
        (
            [COUNT, PICKED_COUNT, HELD_ZERO, TITLE].concat(),
            title(),
            "count=9 held=0 title=B",
        ),
        (
            [PICKED_COUNT, COUNT, TITLE, HELD_ZERO, PICKED_HELD].concat(),
            picked(0, Some(5)),
            "count=9 held=0 picked{held=5}",
        ),
    ] {
        let typed = Level {
            selection,
            ..outer()
        };
        assert_value(&level, &sent, &typed, shown);
    }
}

/// The same switch, there and back, made on the decoded values and then encoded.
#[test]
fn switching_the_case_in_memory_keeps_the_outer_values() {
    let level = level(CHOICE);
    let sent = [COUNT, HELD_ZERO, PICKED_COUNT].concat();
    let mut typed = Level::decode(sent.as_slice()).expect("decodes by prost's own codec");
    let mut dynamic = decode(&level, &sent);
    for (name, value, selection, shown) in [
        (
            "title",
            Value::String("B".into()),
            title(),
            "count=9 held=0 title=B",
        ),
        (
            "picked",
            held(&level, 0),
            picked(0, Some(0)),
            "count=9 held=0 picked{held=0}",
        ),
    ] {
        typed.selection = selection.clone();
        dynamic.set_field_by_name(name, value);
        assert_eq!(show(&dynamic), shown, "before encoding");
        let expected = Level {
            selection,
            ..outer()
        };
        for wire in [typed.encode_to_vec(), dynamic.encode_to_vec()] {
            assert_value(&level, &wire, &expected, shown);
        }
    }
}

// ---------------------------------------------------------------------------
// Beside a map

#[test]
fn outer_values_stand_beside_map_entries() {
    let level = level(MAP);
    let both = [B_HELD, A_COUNT].concat();
    for (inside, stock_map, shown) in [
        (&[][..], entries([]), "count=9 held=0"),
        (
            both.as_slice(),
            entries([("a", 4, None), ("b", 0, Some(5))]),
            "count=9 held=0 stock_map{a{count=4} b{held=5}}",
        ),
        (
            A_HELD_ZERO,
            entries([("a", 0, Some(0))]),
            "count=9 held=0 stock_map{a{held=0}}",
        ),
        (
            A_EMPTY,
            entries([("a", 0, None)]),
            "count=9 held=0 stock_map{a{}}",
        ),
    ] {
        let typed = Level {
            stock_map,
            ..outer()
        };
        for sent in placements(inside) {
            assert_value(&level, &sent, &typed, shown);
        }
    }
}

/// The control: a field set only inside an entry is not present outside it.
#[test]
fn an_entry_does_not_supply_an_outer_value() {
    let level = level(MAP);
    let typed = Level {
        count: 9,
        stock_map: entries([("a", 0, Some(0))]),
        ..Level::default()
    };
    let sent = [COUNT, A_HELD_ZERO].concat();
    assert_value(&level, &sent, &typed, "count=9 stock_map{a{held=0}}");

    let typed = Level {
        held: Some(0),
        stock_map: entries([("a", 4, None)]),
        ..Level::default()
    };
    let sent = [HELD_ZERO, A_COUNT].concat();
    assert_value(&level, &sent, &typed, "held=0 stock_map{a{count=4}}");
}

/// Outer records between two of key "a" do not make them merge: the later is the whole value.
#[test]
fn replacing_an_entry_on_the_wire_keeps_the_outer_values() {
    let level = level(MAP);
    for (last, held, shown) in [
        (
            A_HELD_ZERO,
            Some(0),
            "count=9 held=0 stock_map{a{held=0} b{held=5}}",
        ),
        (A_EMPTY, None, "count=9 held=0 stock_map{a{} b{held=5}}"),
    ] {
        let typed = Level {
            stock_map: entries([("a", 0, held), ("b", 0, Some(5))]),
            ..outer()
        };
        let sent = [A_COUNT, COUNT, B_HELD, HELD_ZERO, last].concat();
        assert_value(&level, &sent, &typed, shown);
    }
}

/// The same replacement, made on the decoded values and then encoded.
#[test]
fn replacing_an_entry_in_memory_keeps_the_outer_values() {
    let level = level(MAP);
    let sent = [COUNT, HELD_ZERO, A_COUNT, B_HELD].concat();
    let shown = "count=9 held=0 stock_map{a{held=0} b{held=5}}";

    let mut typed = Level::decode(sent.as_slice()).expect("decodes by prost's own codec");
    let zero = Inner {
        count: 0,
        held: Some(0),
    };
    typed.stock_map.insert("a".into(), zero);

    let mut dynamic = decode(&level, &sent);
    let mut map = dynamic
        .get_field_by_name("stock_map")
        .and_then(|value| value.as_map().cloned())
        .expect("stock_map is a map");
    map.insert(MapKey::String("a".into()), held(&level, 0));
    dynamic.set_field_by_name("stock_map", Value::Map(map));
    assert_eq!(show(&dynamic), shown, "before encoding");

    let expected = Level {
        stock_map: entries([("a", 0, Some(0)), ("b", 0, Some(5))]),
        ..outer()
    };
    for wire in [typed.encode_to_vec(), dynamic.encode_to_vec()] {
        assert_value(&level, &wire, &expected, shown);
    }
}
