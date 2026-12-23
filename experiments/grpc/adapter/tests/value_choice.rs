//! A message member of a real `oneof`, split across wire records: records of the same case
//! merge, and a record of another case between them discards what came before it.
//!
//! `StockLevel` of `tests/cross/base.obi.json` is widened by an SDK edit and bound with
//! [`GrpcBinding::resolve`], as in `value_roundtrip.rs`. Protobuf only: nothing is dialed, no
//! JSON value is rendered or read, and the adapter's own call conversion is not reached.
//!
//! The records are written by hand, and two codecs read the same bytes. prost's own codec
//! reads them as [`Level`] and [`Picked`], types declared here by hand, not generated, which
//! never consult the descriptor. `Level` declares every field of the widened schema; only
//! `Picked` is partial. prost-reflect reads them as a [`DynamicMessage`] under
//! the resolved descriptor, `local.b1.StockLevel`, which the document carries; no server
//! reflection is involved. prost-reflect is built on prost, so their agreement is not fully
//! independent evidence; the bytes and values written by hand are the stronger check.
//!
//! Not covered: a switch inside a nested selection, `title` sent empty, two message cases in
//! one oneof, and unknown fields.
use grpc_kind_trial::GrpcBinding;
use openbindings::{Document, Edit, JsonValue};
use prost::Message as _;
use prost_reflect::{DynamicMessage, MessageDescriptor, ReflectMessage as _, Value};

const BASE: &str = include_str!("cross/base.obi.json");
/// `StockLevel` in the base fixture's one file.
const STOCK_LEVEL: &str = "/sources/rpc/data/content/file/0/messageType/1";

/// `held` is proto3 `optional`, so its synthetic oneof follows the real `selection`.
const LEVEL: &str = r#"{"name":"StockLevel","field":[
  {"name":"count","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"count"},
  {"name":"held","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":1,"proto3Optional":true,"jsonName":"held"},
  {"name":"picked","number":14,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.b1.StockLevel","oneofIndex":0,"jsonName":"picked"},
  {"name":"title","number":15,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","oneofIndex":0,"jsonName":"title"}],
  "oneofDecl":[{"name":"selection"},{"name":"_held"}]}"#;

// A key is `number << 3 | wire type`: 0x72 is `picked` and 0x7a `title`, both
// length-delimited; inside `picked`, 0x08 is `count` and 0x10 `held`, both varints.

/// `picked { count: 4 }`
const PICKED_COUNT: &[u8] = &[0x72, 0x02, 0x08, 0x04];
/// `picked { held: 5 }`
const PICKED_HELD: &[u8] = &[0x72, 0x02, 0x10, 0x05];
/// `picked {}`
const PICKED_EMPTY: &[u8] = &[0x72, 0x00];
/// `picked { held: 0 }`
const PICKED_HELD_ZERO: &[u8] = &[0x72, 0x02, 0x10, 0x00];
/// `title: "B"`
const TITLE: &[u8] = &[0x7a, 0x01, b'B'];

/// `StockLevel` inside `picked`. It leaves out the selection, which no test sets there.
#[derive(Clone, PartialEq, prost::Message)]
struct Picked {
    #[prost(int32, tag = "1")]
    count: i32,
    #[prost(int32, optional, tag = "2")]
    held: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
enum Selection {
    #[prost(message, tag = "14")]
    Picked(Picked),
    #[prost(string, tag = "15")]
    Title(String),
}

/// The outer `StockLevel`.
#[derive(Clone, PartialEq, prost::Message)]
struct Level {
    #[prost(int32, tag = "1")]
    count: i32,
    #[prost(int32, optional, tag = "2")]
    held: Option<i32>,
    #[prost(oneof = "Selection", tags = "14, 15")]
    selection: Option<Selection>,
}

fn picked(count: i32, held: Option<i32>) -> Level {
    Level {
        selection: Some(Selection::Picked(Picked { count, held })),
        ..Level::default()
    }
}

fn title(text: &str) -> Level {
    Level {
        selection: Some(Selection::Title(text.into())),
        ..Level::default()
    }
}

/// The widened response type of `Lookup`, as the adapter resolves it.
fn level() -> MessageDescriptor {
    let schema = JsonValue::parse(LEVEL).unwrap_or_else(|error| panic!("test JSON: {error}"));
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

/// Every declared field present, with its value, in field-number order.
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

/// Both codecs read `sent` as one value and write it back as `wire`: prost as `typed`, and
/// the dynamic message, which is returned, under the resolved descriptor.
#[track_caller]
fn read(sent: &[u8], wire: &[u8], typed: &Level) -> DynamicMessage {
    let by_prost = Level::decode(sent).expect("decodes by prost's own codec");
    assert_eq!(&by_prost, typed, "prost's own decoding");
    assert_eq!(by_prost.encode_to_vec(), wire, "prost's own encoding");
    let message = DynamicMessage::decode(level(), sent).expect("decodes under the descriptor");
    assert_eq!(message.encode_to_vec(), wire, "encoded again");
    message
}

/// As [`read`], for a `picked` with two fields, whose order on the wire is not guaranteed:
/// both codecs read back what each writes, and the values are compared, not the bytes.
#[track_caller]
fn read_by_value(sent: &[u8], typed: &Level) -> DynamicMessage {
    let level = level();
    let decode = |wire: &[u8]| {
        DynamicMessage::decode(level.clone(), wire).expect("decodes under the descriptor")
    };
    let message = decode(sent);
    for (label, wire) in [
        ("sent", sent.to_vec()),
        ("decoded, encoded again", message.encode_to_vec()),
        ("prost's own encoding", typed.encode_to_vec()),
    ] {
        let by_prost = Level::decode(wire.as_slice()).expect("decodes by prost's own codec");
        assert_eq!(&by_prost, typed, "{label}, by prost: {wire:02x?}");
        let again = decode(&wire);
        assert_eq!(content(&again), content(&message), "{label}: {wire:02x?}");
    }
    message
}

/// `picked` is the only field present, and `fields` are exactly the ones present in it.
#[track_caller]
fn assert_only_picked(message: &DynamicMessage, fields: &[(&str, i32)]) {
    let present = content(message);
    let [(name, Value::Message(inner))] = present.as_slice() else {
        panic!("not one message field: {present:?}");
    };
    assert_eq!(name, "picked");
    let expected: Vec<_> = (fields.iter())
        .map(|(name, value)| ((*name).to_owned(), Value::I32(*value)))
        .collect();
    assert_eq!(content(inner), expected, "inside picked");
}

/// `title` is the only field present.
#[track_caller]
fn assert_only_title(message: &DynamicMessage, text: &str) {
    let expected = [("title".to_owned(), Value::String(text.into()))];
    assert_eq!(content(message), expected);
}

/// The premises of the other tests: one real oneof, and each record on its own.
#[test]
fn each_case_crosses_alone() {
    let level = level();
    for (name, oneof, synthetic) in [
        ("picked", "selection", false),
        ("title", "selection", false),
        ("held", "_held", true),
    ] {
        let field = level.get_field_by_name(name).expect(name);
        let containing = field.containing_oneof().expect("a oneof member");
        assert_eq!(containing.name(), oneof, "{name}");
        assert_eq!(containing.is_synthetic(), synthetic, "{name}");
    }

    let message = read(PICKED_COUNT, PICKED_COUNT, &picked(4, None));
    assert_only_picked(&message, &[("count", 4)]);
    let message = read(PICKED_HELD, PICKED_HELD, &picked(0, Some(5)));
    assert_only_picked(&message, &[("held", 5)]);
    let message = read(TITLE, TITLE, &title("B"));
    assert_only_title(&message, "B");
}

/// The second record adds `held` and leaves `count` from the first. The split records and the
/// one merged record, written by hand, are each decoded on their own and hold the same value.
///
/// Neither codec has to write the two fields in the order of `merged`, so only the length of
/// what it writes is compared. Six bytes are the fewest that hold this value, in either order,
/// so an encoding that reads back as it and is no longer has no extra or repeated field.
#[test]
fn records_of_the_same_message_case_merge() {
    let split = [PICKED_COUNT, PICKED_HELD].concat();
    let merged: &[u8] = &[0x72, 0x04, 0x08, 0x04, 0x10, 0x05];
    let typed = picked(4, Some(5));
    for sent in [split.as_slice(), merged] {
        let message = read_by_value(sent, &typed);
        assert_only_picked(&message, &[("count", 4), ("held", 5)]);
        let again = message.encode_to_vec();
        assert_eq!(again.len(), merged.len(), "encoded again: {again:02x?}");
    }
    let by_prost = typed.encode_to_vec();
    assert_eq!(by_prost.len(), merged.len(), "by prost: {by_prost:02x?}");
}

/// The control: the same two records with `title` between them. `title` replaces the first,
/// and switching back starts from an empty `picked`, so `count` does not return.
#[test]
fn switching_cases_and_back_does_not_restore_the_first() {
    let switched = [PICKED_COUNT, TITLE].concat();
    let message = read(&switched, TITLE, &title("B"));
    assert_only_title(&message, "B");

    let back = [PICKED_COUNT, TITLE, PICKED_HELD].concat();
    let message = read(&back, PICKED_HELD, &picked(0, Some(5)));
    assert_only_picked(&message, &[("held", 5)]);
}

/// An empty `picked` still selects its case, and `held = 0` in it is present.
#[test]
fn an_empty_case_and_an_explicit_zero_are_present() {
    let message = read(PICKED_EMPTY, PICKED_EMPTY, &picked(0, None));
    assert_only_picked(&message, &[]);
    let message = read(PICKED_HELD_ZERO, PICKED_HELD_ZERO, &picked(0, Some(0)));
    assert_only_picked(&message, &[("held", 0)]);
}

/// The merge does not depend on the order. A later empty record clears nothing, and a later
/// `held = 0` replaces `held = 5` but leaves `count`.
#[test]
fn a_later_record_of_the_same_case_changes_only_what_it_carries() {
    let sent = [PICKED_HELD, PICKED_COUNT].concat();
    let message = read_by_value(&sent, &picked(4, Some(5)));
    assert_only_picked(&message, &[("count", 4), ("held", 5)]);

    let sent = [PICKED_COUNT, PICKED_HELD, PICKED_EMPTY].concat();
    let message = read_by_value(&sent, &picked(4, Some(5)));
    assert_only_picked(&message, &[("count", 4), ("held", 5)]);

    let sent = [PICKED_HELD, PICKED_HELD_ZERO].concat();
    let message = read(&sent, PICKED_HELD_ZERO, &picked(0, Some(0)));
    assert_only_picked(&message, &[("held", 0)]);

    let sent = [PICKED_COUNT, PICKED_HELD_ZERO].concat();
    let message = read_by_value(&sent, &picked(4, Some(0)));
    assert_only_picked(&message, &[("count", 4), ("held", 0)]);
}

/// With `title` before it, the last `picked` is all that is left, even when it is empty or
/// holds only a zero.
#[test]
fn switching_to_picked_leaves_only_its_last_record() {
    let sent = [TITLE, PICKED_COUNT].concat();
    let message = read(&sent, PICKED_COUNT, &picked(4, None));
    assert_only_picked(&message, &[("count", 4)]);

    let sent = [PICKED_COUNT, PICKED_HELD, TITLE, PICKED_EMPTY].concat();
    let message = read(&sent, PICKED_EMPTY, &picked(0, None));
    assert_only_picked(&message, &[]);

    let sent = [PICKED_COUNT, TITLE, PICKED_HELD_ZERO].concat();
    let message = read(&sent, PICKED_HELD_ZERO, &picked(0, Some(0)));
    assert_only_picked(&message, &[("held", 0)]);
}
