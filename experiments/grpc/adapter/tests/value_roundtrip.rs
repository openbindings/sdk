//! Ordinary protobuf values under a descriptor the adapter resolved, in memory.
//!
//! `StockLevel` of `tests/cross/base.obi.json` is widened by SDK edits, as `wire_drift.rs`
//! derives its descriptors, and bound with [`GrpcBinding::resolve`]. Each value is written
//! by hand four ways: wire bytes, the fields present, a [`Level`] (or a [`Nesting`] of one)
//! and JSON. Nothing is dialed and no call is authorized.
//!
//! JSON is only rendered here, not read, and not through the adapter's own call conversion.
//! No value is checked against the operation's output schema, which is not widened.
use grpc_kind_trial::GrpcBinding;
use openbindings::{Document, Edit, JsonLimits, JsonValue};
use prost::Message as _;
use prost_reflect::{DynamicMessage, MessageDescriptor, ReflectMessage as _, Value};

const BASE: &str = include_str!("cross/base.obi.json");
/// `stock.proto`, the base fixture's one file.
const STOCK: &str = "/sources/rpc/data/content/file/0";

/// 2^53 + 1, the first positive integer binary64 cannot hold.
const PAST_BINARY64: i64 = 9_007_199_254_740_993;

// ---------------------------------------------------------------------------
// The widened schema, twice: as descriptor JSON, and by hand for prost's own codec

const ENUMS: &str = r#"[{"name":"State","value":[
  {"name":"STATE_UNSPECIFIED","number":0},{"name":"READY","number":1},{"name":"HELD","number":5}]}]"#;
/// `held` and `prior` are proto3 `optional`, each in its synthetic oneof. `lot_code` has the
/// JSON name protoc derives and `top_note` one it would not; the rest use their own names.
const LEVEL: &str = r#"{"name":"StockLevel","field":[
  {"name":"count","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"count"},
  {"name":"held","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":0,"proto3Optional":true,"jsonName":"held"},
  {"name":"state","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.b1.State","jsonName":"state"},
  {"name":"batches","number":4,"label":"LABEL_REPEATED","type":"TYPE_INT64","jsonName":"batches"},
  {"name":"notes","number":5,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.b1.Note","jsonName":"notes"},
  {"name":"total","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"total"},
  {"name":"capacity","number":7,"label":"LABEL_OPTIONAL","type":"TYPE_UINT64","jsonName":"capacity"},
  {"name":"prior","number":8,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.b1.State","oneofIndex":1,"proto3Optional":true,"jsonName":"prior"},
  {"name":"lot_code","number":9,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"lotCode"},
  {"name":"top_note","number":10,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.b1.Note","jsonName":"remark"}],
  "oneofDecl":[{"name":"_held"},{"name":"_prior"}]}"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
enum State {
    Unspecified = 0,
    Ready = 1,
    Held = 5,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Note {
    #[prost(string, tag = "1")]
    text: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Level {
    #[prost(int32, tag = "1")]
    count: i32,
    #[prost(int32, optional, tag = "2")]
    held: Option<i32>,
    #[prost(enumeration = "State", tag = "3")]
    state: i32,
    #[prost(int64, repeated, tag = "4")]
    batches: Vec<i64>,
    #[prost(message, repeated, tag = "5")]
    notes: Vec<Note>,
    #[prost(int64, tag = "6")]
    total: i64,
    #[prost(uint64, tag = "7")]
    capacity: u64,
    #[prost(enumeration = "State", optional, tag = "8")]
    prior: Option<i32>,
    #[prost(string, tag = "9")]
    lot_code: String,
    #[prost(message, optional, tag = "10")]
    top_note: Option<Note>,
}

/// `StockLevel` with the field [`nesting`] adds, as far as its test sets it.
#[derive(Clone, PartialEq, prost::Message)]
struct Nesting {
    #[prost(int32, tag = "1")]
    count: i32,
    #[prost(message, optional, tag = "11")]
    nested: Option<Level>,
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap_or_else(|error| panic!("test JSON {text:?}: {error}"))
}

/// The response type of `Lookup`, as the adapter resolves it.
fn level() -> MessageDescriptor {
    level_from(LEVEL)
}

/// The same, with a singular `nested` field of its own type, so that an embedded message
/// has scalar, repeated and message fields to merge.
fn nesting() -> MessageDescriptor {
    let last = r#""jsonName":"remark"}]"#;
    assert!(LEVEL.contains(last));
    let extended = r#""jsonName":"remark"},
      {"name":"nested","number":11,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.b1.StockLevel","jsonName":"nested"}]"#;
    level_from(&LEVEL.replace(last, extended))
}

/// The same, with `schema` as the descriptor JSON of `StockLevel`.
fn level_from(schema: &str) -> MessageDescriptor {
    let mut document = Document::parse(BASE.replace(":PORT", ":9"))
        .unwrap_or_else(|error| panic!("fixture is not JSON: {error}"));
    for (at, value) in [("enumType", ENUMS), ("messageType/1", schema)] {
        let pointer = format!("{STOCK}/{at}");
        document = document
            .edit(&[Edit::set_at(pointer.as_str(), json(value))])
            .unwrap_or_else(|error| panic!("edit refused: {}", error.code()));
    }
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

/// `local.b1.Note` with nothing set, in the pool `level` belongs to.
fn empty_note(level: &MessageDescriptor) -> DynamicMessage {
    let descriptor = level
        .parent_pool()
        .get_message_by_name("local.b1.Note")
        .expect("Note");
    DynamicMessage::new(descriptor)
}

/// `local.b1.Note { text }`.
fn note(level: &MessageDescriptor, text: &str) -> Value {
    let mut note = empty_note(level);
    note.set_field_by_name("text", Value::String(text.into()));
    Value::Message(note)
}

fn decode(level: &MessageDescriptor, wire: &[u8]) -> DynamicMessage {
    DynamicMessage::decode(level.clone(), wire).expect("decodes under the descriptor")
}

/// Every field present, with its value, in field-number order.
fn content(message: &DynamicMessage) -> Vec<(String, Value)> {
    let descriptor = message.descriptor();
    let mut present = Vec::new();
    for field in descriptor.fields() {
        if message.has_field(&field) {
            let value = message.get_field(&field).into_owned();
            present.push((field.name().to_owned(), value));
        }
    }
    present
}

/// One value, written by hand four ways.
struct Expected<'a, M = Level> {
    wire: &'a [u8],
    fields: Vec<(&'a str, Value)>,
    typed: M,
    json: &'a str,
}

/// Each form against the others. `fields` lists exactly the fields present.
#[track_caller]
fn assert_value<M>(level: &MessageDescriptor, expected: Expected<'_, M>)
where
    M: prost::Message + Default + PartialEq + std::fmt::Debug,
{
    let Expected {
        wire,
        fields,
        typed,
        json: text,
    } = expected;
    let mut built = DynamicMessage::new(level.clone());
    for (name, value) in &fields {
        built.set_field_by_name(name, value.clone());
    }
    let decoded = decode(level, wire);
    let fields: Vec<_> = (fields.into_iter())
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
    assert_eq!(content(&built), fields, "built");
    assert_eq!(content(&decoded), fields, "decoded");
    assert_eq!(built.encode_to_vec(), wire, "built, encoded");
    assert_eq!(decoded.encode_to_vec(), wire, "decoded, encoded again");
    assert_eq!(typed.encode_to_vec(), wire, "prost's own encoding");
    let by_prost = M::decode(wire).expect("decodes by prost's own codec");
    assert_eq!(by_prost, typed, "prost's own decoding");

    let rendered = JsonValue::from_native_with_limits(&decoded, JsonLimits::default())
        .expect("the message has a JSON value");
    assert_eq!(
        rendered.semantic_eq(&json(text)),
        Some(true),
        "rendered {}, expected {text}",
        rendered.text()
    );
}

/// `sent` repeats a singular message field. Both codecs read it as the `expected` value,
/// whose own wire has that field once, and write it back as that wire.
#[track_caller]
fn assert_merges<M>(level: &MessageDescriptor, sent: &[u8], expected: Expected<'_, M>)
where
    M: prost::Message + Default + PartialEq + std::fmt::Debug,
{
    let merged = decode(level, sent);
    let once = decode(level, expected.wire);
    assert_eq!(content(&merged), content(&once), "merged");
    assert_eq!(merged.encode_to_vec(), expected.wire, "merged, encoded");
    let by_prost = M::decode(sent).expect("decodes by prost's own codec");
    assert_eq!(by_prost, expected.typed, "prost's own merging");
    // `once` against the values written by hand.
    assert_value(level, expected);
}

// ---------------------------------------------------------------------------
// Tests. A key is `number << 3 | wire type`: 0 is a varint, 2 is length-delimited.

#[test]
fn every_field_crosses_with_its_value() {
    let level = level();
    let wire = [
        // count = -3, sign-extended to 64 bits
        &[
            0x08, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
        ][..],
        // held = 5, state = READY
        &[0x10, 0x05, 0x18, 0x01],
        // batches = [3, 1], packed
        &[0x22, 0x02, 0x03, 0x01],
        // notes = [{ text: "b" }]
        &[0x2a, 0x03, 0x0a, 0x01, b'b'],
        // total = 7, capacity = 8, prior = HELD
        &[0x30, 0x07, 0x38, 0x08, 0x40, 0x05],
        // lot_code = "A7", top_note = { text: "c" }
        &[0x4a, 0x02, b'A', b'7', 0x52, 0x03, 0x0a, 0x01, b'c'],
    ]
    .concat();
    let fields = vec![
        ("count", Value::I32(-3)),
        ("held", Value::I32(5)),
        ("state", Value::EnumNumber(1)),
        ("batches", Value::List(vec![Value::I64(3), Value::I64(1)])),
        ("notes", Value::List(vec![note(&level, "b")])),
        ("total", Value::I64(7)),
        ("capacity", Value::U64(8)),
        ("prior", Value::EnumNumber(5)),
        ("lot_code", Value::String("A7".into())),
        ("top_note", note(&level, "c")),
    ];
    let expected = Expected {
        wire: &wire,
        fields,
        typed: Level {
            count: -3,
            held: Some(5),
            state: State::Ready as i32,
            batches: vec![3, 1],
            notes: vec![Note { text: "b".into() }],
            total: 7,
            capacity: 8,
            prior: Some(State::Held as i32),
            lot_code: "A7".into(),
            top_note: Some(Note { text: "c".into() }),
        },
        json: r#"{"count":-3,"held":5,"state":"READY","batches":["3","1"],
            "notes":[{"text":"b"}],"total":"7","capacity":"8","prior":"HELD",
            "lotCode":"A7","remark":{"text":"c"}}"#,
    };
    assert_value(&level, expected);
}

/// The control gives `lot_code` and `top_note` their own names as JSON names. The JSON
/// members follow; the wire and the fields do not change. `count` is the same in both.
#[test]
fn a_differing_json_name_changes_only_the_json() {
    let control = LEVEL
        .replace(r#""jsonName":"lotCode""#, r#""jsonName":"lot_code""#)
        .replace(r#""jsonName":"remark""#, r#""jsonName":"top_note""#);
    let differing = r#"{"count":4,"lotCode":"A7","remark":{"text":"b"}}"#;
    let same = r#"{"count":4,"lot_code":"A7","top_note":{"text":"b"}}"#;
    for (schema, json) in [(LEVEL, differing), (control.as_str(), same)] {
        let level = level_from(schema);
        let expected = Expected {
            wire: &[
                0x08, 0x04, // count
                0x4a, 0x02, b'A', b'7', // lot_code
                0x52, 0x03, 0x0a, 0x01, b'b', // top_note
            ],
            fields: vec![
                ("count", Value::I32(4)),
                ("lot_code", Value::String("A7".into())),
                ("top_note", note(&level, "b")),
            ],
            typed: Level {
                count: 4,
                lot_code: "A7".into(),
                top_note: Some(Note { text: "b".into() }),
                ..Level::default()
            },
            json,
        };
        assert_value(&level, expected);
    }
}

#[test]
fn an_explicit_default_is_present_and_an_absent_field_is_not() {
    let level = level();
    let absent = Expected {
        wire: &[],
        fields: vec![],
        typed: Level::default(),
        json: "{}",
    };
    assert_value(&level, absent);
    let explicit = Expected {
        wire: &[0x10, 0x00, 0x40, 0x00],
        fields: vec![("held", Value::I32(0)), ("prior", Value::EnumNumber(0))],
        typed: Level {
            held: Some(0),
            prior: Some(State::Unspecified as i32),
            ..Level::default()
        },
        json: r#"{"held":0,"prior":"STATE_UNSPECIFIED"}"#,
    };
    assert_value(&level, explicit);

    // Absent or not, both read as the default; only presence tells them apart.
    for (wire, present) in [(&[][..], false), (&[0x10, 0x00][..], true)] {
        let message = decode(&level, wire);
        assert_eq!(message.has_field_by_name("held"), present, "{wire:02x?}");
        let held = message.get_field_by_name("held");
        assert_eq!(held.as_deref(), Some(&Value::I32(0)), "{wire:02x?}");
    }
}

/// A singular message field has presence without `optional`: empty is not absent.
#[test]
fn an_empty_message_is_present() {
    let level = level();
    let expected = Expected {
        wire: &[0x52, 0x00],
        fields: vec![("top_note", Value::Message(empty_note(&level)))],
        typed: Level {
            top_note: Some(Note::default()),
            ..Level::default()
        },
        json: r#"{"remark":{}}"#,
    };
    assert_value(&level, expected);
    assert!(!decode(&level, &[]).has_field_by_name("top_note"));
}

/// `count`, `state`, `total` and `lot_code` have no presence: a default set by the caller,
/// or sent by a peer, is the same value as an absent field.
#[test]
fn a_default_without_presence_is_the_absent_value() {
    let level = level();
    let mut built = DynamicMessage::new(level.clone());
    built.set_field_by_name("count", Value::I32(0));
    built.set_field_by_name("state", Value::EnumNumber(0));
    built.set_field_by_name("total", Value::I64(0));
    built.set_field_by_name("lot_code", Value::String(String::new()));
    assert!(content(&built).is_empty(), "{built:?}");
    assert!(built.encode_to_vec().is_empty(), "{built:?}");

    let sent = [0x08, 0x00, 0x18, 0x00, 0x30, 0x00, 0x4a, 0x00];
    let decoded = decode(&level, &sent);
    assert!(content(&decoded).is_empty(), "{decoded:?}");
    assert!(decoded.encode_to_vec().is_empty(), "{decoded:?}");
    let by_prost = Level::decode(&sent[..]).expect("decodes as Level");
    assert_eq!(by_prost, Level::default());
}

/// Unsorted, with repeats, so neither sorting nor deduplication passes.
#[test]
fn repeated_fields_keep_their_order_and_duplicates() {
    let level = level();
    let batches = Value::List([3, 1, 2, 1].map(Value::I64).to_vec());
    let notes = Value::List(["b", "a", "b"].map(|text| note(&level, text)).to_vec());
    let expected = Expected {
        wire: &[
            0x22, 0x04, 0x03, 0x01, 0x02, 0x01, // batches, packed
            0x2a, 0x03, 0x0a, 0x01, b'b', // notes, one record each: "b"
            0x2a, 0x03, 0x0a, 0x01, b'a', // "a"
            0x2a, 0x03, 0x0a, 0x01, b'b', // "b"
        ],
        fields: vec![("batches", batches.clone()), ("notes", notes)],
        typed: Level {
            batches: vec![3, 1, 2, 1],
            notes: ["b", "a", "b"]
                .map(|text| Note { text: text.into() })
                .to_vec(),
            ..Level::default()
        },
        json: r#"{"batches":["3","1","2","1"],"notes":[{"text":"b"},{"text":"a"},{"text":"b"}]}"#,
    };
    assert_value(&level, expected);

    // The same `batches` from a peer that does not pack: one varint record per element.
    let unpacked = [0x20, 0x03, 0x20, 0x01, 0x20, 0x02, 0x20, 0x01];
    let decoded = decode(&level, &unpacked);
    assert_eq!(content(&decoded), [("batches".to_owned(), batches)]);
}

/// A peer may send fields in any order, and other fields between the elements of a repeated
/// one. The value is the one the ordered wire gives, with `notes` in the order sent.
#[test]
fn field_order_on_the_wire_does_not_change_the_value() {
    let level = level();
    let ordered = [
        0x08, 0x04, // count
        0x10, 0x00, // held
        0x2a, 0x03, 0x0a, 0x01, b'b', // notes: "b"
        0x2a, 0x03, 0x0a, 0x01, b'a', // "a"
        0x30, 0x07, // total
    ];
    let sent = [
        0x30, 0x07, // total
        0x2a, 0x03, 0x0a, 0x01, b'b', // notes: "b"
        0x10, 0x00, // held
        0x2a, 0x03, 0x0a, 0x01, b'a', // "a"
        0x08, 0x04, // count
    ];
    let fields = vec![
        ("count", Value::I32(4)),
        ("held", Value::I32(0)),
        (
            "notes",
            Value::List(vec![note(&level, "b"), note(&level, "a")]),
        ),
        ("total", Value::I64(7)),
    ];
    let typed = Level {
        count: 4,
        held: Some(0),
        notes: vec![Note { text: "b".into() }, Note { text: "a".into() }],
        total: 7,
        ..Level::default()
    };
    let expected = Expected {
        wire: &ordered,
        fields: fields.clone(),
        typed: typed.clone(),
        json: r#"{"count":4,"held":0,"notes":[{"text":"b"},{"text":"a"}],"total":"7"}"#,
    };
    assert_value(&level, expected);

    let fields: Vec<_> = (fields.into_iter())
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
    assert_eq!(content(&decode(&level, &sent)), fields);
    let by_prost = Level::decode(&sent[..]).expect("decodes as Level");
    assert_eq!(by_prost, typed);
}

/// Two records of the singular `nested`, with `count` between them, are one merged message:
/// a scalar sent again takes the later value, one not sent again stays, repeated fields
/// append in wire order, and the embedded `top_note` merges by the same rules.
#[test]
fn a_repeated_singular_message_merges_field_by_field() {
    let level = nesting();
    let sent = [
        // nested, 22 bytes: count = 4, held = 5, batches = [3, 1]
        &[0x5a, 0x16][..],
        &[0x08, 0x04, 0x10, 0x05],
        &[0x22, 0x02, 0x03, 0x01],
        // notes = [{ text: "b" }], lot_code = "A7", top_note = { text: "c" }
        &[0x2a, 0x03, 0x0a, 0x01, b'b'],
        &[0x4a, 0x02, b'A', b'7'],
        &[0x52, 0x03, 0x0a, 0x01, b'c'],
        // the outer count = 9
        &[0x08, 0x09],
        // nested again, 23 bytes: held = 0, which is present, and batches = [2, 1]
        &[0x5a, 0x17],
        &[0x10, 0x00],
        &[0x22, 0x02, 0x02, 0x01],
        // notes = [{ text: "a" }, { text: "b" }]
        &[0x2a, 0x03, 0x0a, 0x01, b'a'],
        &[0x2a, 0x03, 0x0a, 0x01, b'b'],
        // total = 7, lot_code = "B", top_note = {}
        &[0x30, 0x07],
        &[0x4a, 0x01, b'B'],
        &[0x52, 0x00],
    ]
    .concat();
    let wire = [
        // the outer count, then nested once, 35 bytes: count, held, batches
        &[0x08, 0x09][..],
        &[0x5a, 0x23],
        &[0x08, 0x04, 0x10, 0x00],
        &[0x22, 0x04, 0x03, 0x01, 0x02, 0x01],
        // notes: "b", "a", "b"
        &[0x2a, 0x03, 0x0a, 0x01, b'b'],
        &[0x2a, 0x03, 0x0a, 0x01, b'a'],
        &[0x2a, 0x03, 0x0a, 0x01, b'b'],
        // total, lot_code, top_note
        &[0x30, 0x07],
        &[0x4a, 0x01, b'B'],
        &[0x52, 0x03, 0x0a, 0x01, b'c'],
    ]
    .concat();

    let notes = ["b", "a", "b"];
    let mut nested = DynamicMessage::new(level.clone());
    for (name, value) in [
        ("count", Value::I32(4)),
        ("held", Value::I32(0)),
        (
            "batches",
            Value::List([3, 1, 2, 1].map(Value::I64).to_vec()),
        ),
        (
            "notes",
            Value::List(notes.map(|text| note(&level, text)).to_vec()),
        ),
        ("total", Value::I64(7)),
        ("lot_code", Value::String("B".into())),
        ("top_note", note(&level, "c")),
    ] {
        nested.set_field_by_name(name, value);
    }
    let expected = Expected {
        wire: &wire,
        fields: vec![("count", Value::I32(9)), ("nested", Value::Message(nested))],
        typed: Nesting {
            count: 9,
            nested: Some(Level {
                count: 4,
                held: Some(0),
                batches: vec![3, 1, 2, 1],
                notes: notes.map(|text| Note { text: text.into() }).to_vec(),
                total: 7,
                lot_code: "B".into(),
                top_note: Some(Note { text: "c".into() }),
                ..Level::default()
            }),
        },
        json: r#"{"count":9,"nested":{"count":4,"held":0,"batches":["3","1","2","1"],
            "notes":[{"text":"b"},{"text":"a"},{"text":"b"}],"total":"7","lotCode":"B",
            "remark":{"text":"c"}}}"#,
    };
    assert_merges(&level, &sent, expected);
}

/// An empty record of a singular message field adds nothing: it neither clears nor replaces
/// what another record gave, before it or after it.
#[test]
fn an_empty_record_does_not_clear_a_singular_message() {
    let level = level();
    let after = [0x52, 0x03, 0x0a, 0x01, b'b', 0x52, 0x00];
    let before = [0x52, 0x00, 0x52, 0x03, 0x0a, 0x01, b'b'];
    // "a", empty, "b": the later text wins across the empty record.
    let between = [
        0x52, 0x03, 0x0a, 0x01, b'a', 0x52, 0x00, 0x52, 0x03, 0x0a, 0x01, b'b',
    ];
    for sent in [&after[..], &before, &between] {
        let expected = Expected {
            wire: &[0x52, 0x03, 0x0a, 0x01, b'b'],
            fields: vec![("top_note", note(&level, "b"))],
            typed: Level {
                top_note: Some(Note { text: "b".into() }),
                ..Level::default()
            },
            json: r#"{"remark":{"text":"b"}}"#,
        };
        assert_merges(&level, sent, expected);
    }
}

/// Through binary64, 2^53 + 1 would become 2^53 and both maxima would round up.
#[test]
fn sixty_four_bit_integers_cross_exactly() {
    let level = level();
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
    let batches = [i64::MIN, PAST_BINARY64, i64::MAX, -1];
    let expected = Expected {
        wire: &wire,
        fields: vec![
            ("batches", Value::List(batches.map(Value::I64).to_vec())),
            ("total", Value::I64(PAST_BINARY64)),
            ("capacity", Value::U64(u64::MAX)),
        ],
        typed: Level {
            batches: batches.to_vec(),
            total: PAST_BINARY64,
            capacity: u64::MAX,
            ..Level::default()
        },
        json: r#"{"batches":["-9223372036854775808","9007199254740993","9223372036854775807","-1"],
            "total":"9007199254740993","capacity":"18446744073709551615"}"#,
    };
    assert_value(&level, expected);
}
