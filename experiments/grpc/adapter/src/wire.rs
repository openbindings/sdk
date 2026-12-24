//! What protobuf reads as an unknown field and prost-reflect does not.
//!
//! The library refuses a message in which a field arrives with a wire type its declaration
//! cannot have. A number that a closed enum does not declare it stores like any other, in
//! place of an earlier value of the field or its `oneof`. Protobuf passes over both
//! (GRPC-P-43, GRPC-P-44), so [`decode`] takes them out before the library reads the rest.
//!
//! The library also has no encoding for message sets. An item of one, a group with a number and
//! the bytes of a message, says what an ordinary field with that number says, which is how
//! [`decode`] hands it on. [`form_items`] is the way back.
use prost::{Message as _, bytes::Bytes};
use prost_reflect::{
    DynamicMessage, Kind, MessageDescriptor, ReflectMessage as _, UnknownField,
    prost_types::MessageOptions,
};

use crate::editions;

/// The library's own limit, past which it refuses the message.
const MAX_DEPTH: usize = 100;

const VARINT: u64 = 0;
const FIXED64: u64 = 1;
pub(crate) const LENGTH: u64 = 2;
pub(crate) const GROUP: u64 = 3;
pub(crate) const GROUP_END: u64 = 4;
const FIXED32: u64 = 5;

/// The fields of a message set's item, and of the set the item itself.
const ITEM: u64 = 1;
const ITEM_NUMBER: u64 = 2;
const ITEM_MESSAGE: u64 = 3;

/// The numbers of the items that pass through the library: field numbers, but for the item's own.
pub(crate) const ITEM_NUMBERS: std::ops::RangeInclusive<u32> = 2..=MAX_FIELD;
const MAX_FIELD: u32 = (1 << 29) - 1;
/// The field an item with any other number is kept in, as the group it came in. No schema
/// declares it, since protobuf reserves the number.
const OTHER_ITEM: u32 = 19_000;

/// As [`DynamicMessage::decode`], but for message sets and the fields protobuf does not know.
pub(crate) fn decode(descriptor: MessageDescriptor, wire: Bytes) -> Result<DynamicMessage, String> {
    let Some(known) = known(Some(&descriptor), &wire, None, 0) else {
        // For the library to say why. It does not look into what it takes for unknown.
        return Err(DynamicMessage::decode(descriptor, wire).map_or_else(
            |error| error.to_string(),
            |_| "an item of a message set is malformed or too deep".to_owned(),
        ));
    };
    DynamicMessage::decode(descriptor, known.rewritten.map_or(wire, Bytes::from))
        .map_err(|error| error.to_string())
}

/// Turns the extensions of `message`, if it is a message set, into the items they are sent as.
/// The library keeps those as unknown fields.
pub(crate) fn form_items(message: &mut DynamicMessage) -> Result<(), String> {
    if message.extensions().next().is_none() || !is_set(&message.descriptor()) {
        return Ok(());
    }
    // Anything else an extension can be is sent as the field it is.
    let held: Vec<_> = (message.extensions())
        .filter(|(extension, _)| !extension.is_group())
        .filter_map(|(extension, value)| Some((extension, value.as_message()?.encode_to_vec())))
        .collect();
    let mut items = Vec::new();
    for (extension, held) in held {
        message.clear_extension(&extension);
        put_varint(ITEM << 3 | GROUP, &mut items);
        put_varint(ITEM_NUMBER << 3 | VARINT, &mut items);
        put_varint(extension.number().into(), &mut items);
        put_varint(ITEM_MESSAGE << 3 | LENGTH, &mut items);
        put_varint(held.len() as u64, &mut items);
        items.extend(held);
        put_varint(ITEM << 3 | GROUP_END, &mut items);
    }
    (message.merge(items.as_slice())).map_err(|error| error.to_string())
}

fn is_set(message: &MessageDescriptor) -> bool {
    let options = message.options().encode_to_vec();
    MessageOptions::decode(options.as_slice())
        .is_ok_and(|options| options.message_set_wire_format())
}

/// The number of an unknown field or item, and whether it is one that [`decode`] could not hand
/// on as a field.
pub(crate) fn number(field: &UnknownField) -> (u32, bool) {
    if field.number() == OTHER_ITEM && field.wire_type() == prost::encoding::WireType::StartGroup {
        let mut wire = Vec::new();
        field.encode(&mut wire);
        let mut at = 0;
        if varint(&wire, &mut at).is_some()
            && let Some((_, Some((number, _)))) = item(&wire[at..], OTHER_ITEM.into(), 0)
        {
            return (number, true);
        }
    }
    (field.number(), false)
}

/// How long an item is, its end included, and what it holds.
type Item<'a> = (usize, Option<(u32, &'a [u8])>);

/// Reads an item up to its end. Of two numbers or two messages the first counts, and one without
/// the other is nothing, as in protobuf's C++ library.
fn item(wire: &[u8], group: u64, depth: usize) -> Option<Item<'_>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let (mut number, mut message) = (None, None);
    let mut at = 0;
    loop {
        let key = varint(wire, &mut at)?;
        match (key >> 3, key & 7) {
            (ITEM_NUMBER, VARINT) => {
                // A uint32, so of a longer number the low bits count.
                let given = varint(wire, &mut at)? as u32;
                if given == 0 {
                    return None;
                }
                number = number.or(Some(given));
            }
            (ITEM_MESSAGE, LENGTH) => message = message.or(Some(bytes(wire, &mut at)?)),
            (ended, GROUP_END) => {
                return (ended == group).then_some((at, number.zip(message)));
            }
            (inner, GROUP) => at += known(None, &wire[at..], Some(inner), depth + 1)?.end,
            (_, LENGTH) => {
                bytes(wire, &mut at)?;
            }
            (_, wire_type) => {
                scalar(wire, &mut at, wire_type)?;
            }
        }
    }
}

struct Known {
    /// Where the message ends. A group ends before its bytes do.
    end: usize,
    /// The bytes without what was taken out, if anything was.
    rewritten: Option<Vec<u8>>,
    /// Whether that was a number of a closed enum. A map entry holding one goes as a whole.
    undeclared: bool,
}

/// What of one field stays.
enum Kept {
    Whole,
    Nothing,
    /// Its key, and this in place of the bytes after it.
    Rewritten(Vec<u8>),
    /// This in place of all of it.
    Replaced(Vec<u8>),
}

/// Reads one message, or with `group` one group of that number and its end tag. With no
/// descriptor everything is unknown and stays. `None` if the bytes are no message.
fn known(
    message: Option<&MessageDescriptor>,
    wire: &[u8],
    group: Option<u64>,
    depth: usize,
) -> Option<Known> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut rewritten: Option<Vec<u8>> = None;
    let mut undeclared = false;
    let mut at = 0;
    while at < wire.len() {
        let start = at;
        let key = varint(wire, &mut at)?;
        let after_key = at;
        let (number, wire_type) = (key >> 3, key & 7);
        if wire_type == GROUP_END {
            if group != Some(number) {
                return None;
            }
            if let Some(rewritten) = &mut rewritten {
                rewritten.extend(&wire[start..at]);
            }
            return Some(Known {
                end: at,
                rewritten,
                undeclared,
            });
        }
        let field = message.and_then(|message| Field::of(message, u32::try_from(number).ok()?));
        let kept = match wire_type {
            GROUP if number == ITEM && message.is_some_and(is_set) => {
                let (length, held) = item(&wire[at..], ITEM, depth + 1)?;
                at += length;
                match held {
                    Some((number, bytes)) => item_as_field(message?, number, bytes, depth)?,
                    None => Kept::Nothing,
                }
            }
            GROUP => {
                let held = field.as_ref().and_then(|field| field.held(GROUP));
                let inner = known(held, &wire[at..], Some(number), depth + 1)?;
                at += inner.end;
                match (&field, inner.rewritten) {
                    (Some(field), _) if !field.takes(GROUP) => Kept::Nothing,
                    (_, Some(bytes)) => Kept::Rewritten(bytes),
                    (_, None) => Kept::Whole,
                }
            }
            LENGTH => {
                let bytes = bytes(wire, &mut at)?;
                match &field {
                    Some(field) => field.of_length(bytes, depth)?,
                    None => Kept::Whole,
                }
            }
            _ => {
                let value = scalar(wire, &mut at, wire_type)?;
                match &field {
                    Some(field) if !field.takes(wire_type) => Kept::Nothing,
                    Some(field) if !field.declares(value) => {
                        undeclared = true;
                        Kept::Nothing
                    }
                    _ => Kept::Whole,
                }
            }
        };
        if !matches!(kept, Kept::Whole) && rewritten.is_none() {
            rewritten = Some(wire[..start].to_vec());
        }
        if let Some(rewritten) = &mut rewritten {
            match kept {
                Kept::Whole => rewritten.extend(&wire[start..at]),
                Kept::Nothing => {}
                Kept::Rewritten(bytes) => {
                    rewritten.extend(&wire[start..after_key]);
                    if wire_type == LENGTH {
                        put_varint(bytes.len() as u64, rewritten);
                    }
                    rewritten.extend(bytes);
                }
                Kept::Replaced(bytes) => rewritten.extend(bytes),
            }
        }
    }
    group.is_none().then_some(Known {
        end: at,
        rewritten,
        undeclared,
    })
}

/// What stands for an item with this `number`, which holds `bytes`. Its group counts
/// towards the depth, as it does where the item is read.
fn item_as_field(set: &MessageDescriptor, number: u32, bytes: &[u8], depth: usize) -> Option<Kept> {
    let mut field = Vec::with_capacity(bytes.len() + 16);
    if !ITEM_NUMBERS.contains(&number) {
        put_varint(u64::from(OTHER_ITEM) << 3 | GROUP, &mut field);
        put_varint(ITEM_NUMBER << 3 | VARINT, &mut field);
        put_varint(number.into(), &mut field);
        put_varint(ITEM_MESSAGE << 3 | LENGTH, &mut field);
        put_varint(bytes.len() as u64, &mut field);
        field.extend(bytes);
        put_varint(u64::from(OTHER_ITEM) << 3 | GROUP_END, &mut field);
        return Some(Kept::Replaced(field));
    }
    let held = match Field::of(set, number) {
        Some(declared) => declared.of_length(bytes, depth + 1)?,
        None => Kept::Whole,
    };
    let bytes = match &held {
        Kept::Whole => bytes,
        Kept::Rewritten(bytes) => bytes,
        Kept::Nothing | Kept::Replaced(_) => return Some(Kept::Nothing),
    };
    put_varint(u64::from(number) << 3 | LENGTH, &mut field);
    put_varint(bytes.len() as u64, &mut field);
    field.extend(bytes);
    Some(Kept::Replaced(field))
}

/// A field or extension the schema declares.
struct Field {
    kind: Kind,
    list: bool,
    group: bool,
}

impl Field {
    fn of(message: &MessageDescriptor, number: u32) -> Option<Self> {
        let (kind, list, group) = if let Some(field) = message.get_field(number) {
            (field.kind(), field.is_list(), field.is_group())
        } else {
            let field = message.get_extension(number)?;
            (field.kind(), field.is_list(), field.is_group())
        };
        Some(Self { kind, list, group })
    }

    /// The wire type of one value of the field, not packed.
    fn wire_type(&self) -> u64 {
        match self.kind {
            Kind::Message(_) if self.group => GROUP,
            Kind::Message(_) | Kind::String | Kind::Bytes => LENGTH,
            Kind::Double | Kind::Fixed64 | Kind::Sfixed64 => FIXED64,
            Kind::Float | Kind::Fixed32 | Kind::Sfixed32 => FIXED32,
            _ => VARINT,
        }
    }

    /// Whether a value can arrive so. A list can be packed or not, whatever its declaration.
    fn takes(&self, wire_type: u64) -> bool {
        let one = self.wire_type();
        one == wire_type || wire_type == LENGTH && self.list && one != GROUP
    }

    /// The type of the message the field holds, if it arrives so.
    fn held(&self, wire_type: u64) -> Option<&MessageDescriptor> {
        self.kind.as_message().filter(|_| self.takes(wire_type))
    }

    /// Whether `value` is anything but a number its closed enum does not declare.
    fn declares(&self, value: u64) -> bool {
        match &self.kind {
            // An int32, so of a longer number the low bits count. Whether the enum is closed
            // takes longer to find out, so that comes second.
            Kind::Enum(declaring) => {
                declaring.get_value(value as i32).is_some() || !editions::closed(declaring)
            }
            _ => true,
        }
    }

    fn of_length(&self, bytes: &[u8], depth: usize) -> Option<Kept> {
        if !self.takes(LENGTH) {
            return Some(Kept::Nothing);
        }
        if let Some(message) = self.held(LENGTH) {
            let inner = known(Some(message), bytes, None, depth + 1)?;
            return Some(match inner.rewritten {
                _ if inner.undeclared && message.is_map_entry() => Kept::Nothing,
                Some(bytes) => Kept::Rewritten(bytes),
                None => Kept::Whole,
            });
        }
        if !matches!(&self.kind, Kind::Enum(declaring) if editions::closed(declaring)) {
            return Some(Kept::Whole);
        }
        let mut declared = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            let start = at;
            if self.declares(varint(bytes, &mut at)?) {
                declared.extend(&bytes[start..at]);
            }
        }
        Some(if declared.len() < bytes.len() {
            Kept::Rewritten(declared)
        } else {
            Kept::Whole
        })
    }
}

pub(crate) fn varint(wire: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0;
    for shift in (0..70).step_by(7) {
        let byte = *wire.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f).checked_shl(shift).unwrap_or(0);
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

pub(crate) fn put_varint(mut value: u64, wire: &mut Vec<u8>) {
    while value >= 0x80 {
        wire.push(value as u8 | 0x80);
        value >>= 7;
    }
    wire.push(value as u8);
}

/// The value of a field that is no group and has no length.
pub(crate) fn scalar(wire: &[u8], at: &mut usize, wire_type: u64) -> Option<u64> {
    match wire_type {
        VARINT => varint(wire, at),
        FIXED64 => skip(wire, at, 8),
        FIXED32 => skip(wire, at, 4),
        _ => None,
    }
}

pub(crate) fn bytes<'a>(wire: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let length = usize::try_from(varint(wire, at)?).ok()?;
    let bytes = wire.get(*at..at.checked_add(length)?)?;
    *at += length;
    Some(bytes)
}

/// Passes over `length` bytes, whose value no rule here asks for.
fn skip(wire: &[u8], at: &mut usize, length: usize) -> Option<u64> {
    wire.get(*at..at.checked_add(length)?)?;
    *at += length;
    Some(0)
}

#[cfg(test)]
mod tests {
    use openbindings::JsonValue;

    use super::*;
    use crate::{descriptor, lookup, protojson};

    /// `Kind` is closed and has 1. The map entry and the group hold one too.
    fn message() -> MessageDescriptor {
        let content = r#"{"file":[{"name":"w.proto","package":"w","syntax":"proto2",
          "enumType":[{"name":"Kind","value":[{"name":"ONE","number":1}]}],
          "messageType":[{"name":"W","oneofDecl":[{"name":"pick"}],"field":[
            {"name":"text","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"text"},
            {"name":"n","number":2,"label":"LABEL_REPEATED","type":"TYPE_INT32","jsonName":"n"},
            {"name":"kind","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".w.Kind","jsonName":"kind"},
            {"name":"kinds","number":4,"label":"LABEL_REPEATED","type":"TYPE_ENUM","typeName":".w.Kind","jsonName":"kinds"},
            {"name":"named","number":5,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".w.W.NamedEntry","jsonName":"named"},
            {"name":"inner","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".w.W","jsonName":"inner"},
            {"name":"part","number":7,"label":"LABEL_OPTIONAL","type":"TYPE_GROUP","typeName":".w.W","jsonName":"part"},
            {"name":"a","number":8,"label":"LABEL_OPTIONAL","type":"TYPE_FIXED32","oneofIndex":0,"jsonName":"a"},
            {"name":"b","number":9,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".w.Kind","oneofIndex":0,"jsonName":"b"}],
           "nestedType":[{"name":"NamedEntry","options":{"mapEntry":true},"field":[
            {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
            {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".w.Kind","jsonName":"value"}]}]}]}]}"#;
        let content = JsonValue::parse(content).expect("test JSON");
        (descriptor::pool(content.view()).expect("the set builds"))
            .get_message_by_name("w.W")
            .expect("declared")
    }

    /// Both by protobuf's encoding guide: a mismatched wire type is an unknown field, and so is
    /// a closed enum's undeclared number.
    #[test]
    fn what_protobuf_does_not_know_is_passed_over() {
        let message = message();
        for (wire, value) in [
            // A string as a varint, then as itself.
            (&[0x08, 5, 0x0a, 1, b'x'][..], r#"{"text":"x"}"#),
            // An int32 as a fixed32, a fixed64 and a group, then packed and not.
            (
                &[
                    0x15, 1, 0, 0, 0, 0x11, 1, 0, 0, 0, 0, 0, 0, 0, 0x13, 0x08, 1, 0x14, 0x12, 1,
                    7, 0x10, 8,
                ],
                r#"{"n":[7,8]}"#,
            ),
            // The declared number stands though an undeclared one follows.
            (&[0x18, 1, 0x18, 2], r#"{"kind":"ONE"}"#),
            // So does the other member of the oneof.
            (&[0x45, 3, 0, 0, 0, 0x48, 2], r#"{"a":3}"#),
            (
                &[0x20, 1, 0x20, 2, 0x22, 3, 2, 1, 2],
                r#"{"kinds":["ONE","ONE"]}"#,
            ),
            (&[0x22, 1, 2], "{}"),
            // Of a map the whole entry goes.
            (
                &[
                    0x2a, 5, 0x0a, 1, b'k', 0x10, 1, 0x2a, 5, 0x0a, 1, b'l', 0x10, 2,
                ],
                r#"{"named":{"k":"ONE"}}"#,
            ),
            // The same inside a message and a group, whose lengths change.
            (&[0x32, 4, 0x08, 5, 0x18, 1], r#"{"inner":{"kind":"ONE"}}"#),
            (&[0x3b, 0x18, 2, 0x10, 4, 0x3c], r#"{"part":{"n":[4]}}"#),
            // A message as a group, and a group as a message.
            (&[0x33, 0x18, 1, 0x34, 0x3a, 2, 0x18, 1], "{}"),
        ] {
            let shown = protojson::json_from_message(&message, wire.to_vec().into());
            let shown = shown.map(|value| value.text().into_owned());
            assert_eq!(shown.as_deref(), Ok(value), "{wire:02x?}");
        }
    }

    /// A set `S` with the extension `item` of type `I`, which holds a text, a set and a closed
    /// enum, and the extension `text`, which no set should have. `far` makes a third.
    fn set(far: &str) -> MessageDescriptor {
        let content = format!(
            r#"{{"file":[{{"name":"s.proto","package":"s","syntax":"proto2",
          "enumType":[{{"name":"Kind","value":[{{"name":"ONE","number":1}}]}}],
          "extension":[
            {{"name":"item","number":1000,"extendee":".s.S","label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".s.I"}},
            {{"name":"text","number":1001,"extendee":".s.S","label":"LABEL_OPTIONAL","type":"TYPE_STRING"}}{far}],
          "messageType":[
            {{"name":"S","options":{{"messageSetWireFormat":true}},"extensionRange":[{{"start":4,"end":2147483647}}]}},
            {{"name":"I","field":[
              {{"name":"s","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING"}},
              {{"name":"inner","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".s.S"}},
              {{"name":"kind","number":4,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".s.Kind"}}]}}]}}]}}"#
        );
        let content = JsonValue::parse(content).expect("test JSON");
        (descriptor::pool(content.view()).expect("the set builds"))
            .get_message_by_name("s.S")
            .expect("declared")
    }

    fn item_of(number: u32, bytes: &[u8]) -> Vec<u8> {
        let mut wire = vec![0x0b, 0x10];
        put_varint(number.into(), &mut wire);
        wire.push(0x1a);
        put_varint(bytes.len() as u64, &mut wire);
        [&wire, bytes, &[0x0c]].concat()
    }

    /// What protobuf's C++ library reads and writes is in `tests/oracle`. This is the rest.
    #[test]
    fn an_item_of_a_message_set_is_an_extension() {
        let set = set("");
        for (json, wire) in [
            (r#"{"[s.item]":{"s":"a"}}"#, item_of(1000, b"\x0a\x01a")),
            (r#"{"[s.text]":"a"}"#, vec![0xca, 0x3e, 1, b'a']),
        ] {
            let value = JsonValue::parse(json).expect("test JSON");
            let sent = protojson::input_message(&set, &value).expect(json);
            assert_eq!(sent.encode_to_vec(), wire, "{json}");
            assert_eq!(sent.encoded_len(), wire.len(), "{json}");
            let shown = protojson::json_from_message(&set, wire.into()).expect(json);
            assert_eq!(shown.text(), json);
        }
        // What a closed enum does not declare is unknown in an item too.
        let shown = protojson::json_from_message(&set, item_of(1000, &[0x20, 2]).into());
        assert_eq!(shown.expect("read").text(), r#"{"[s.item]":{}}"#);
    }

    /// Protobuf's C++ library ends at the same depth, counting each item and what it holds.
    #[test]
    fn items_in_one_another_count_towards_the_depth() {
        let nested = |sets: usize| {
            (1..sets).fold(item_of(1000, b"\x0a\x01a"), |held, _| {
                let mut inner = vec![0x1a];
                put_varint(held.len() as u64, &mut inner);
                inner.extend(held);
                item_of(1000, &inner)
            })
        };
        let set = set("");
        let read = |wire: Vec<u8>| protojson::json_from_message(&set, wire.into());
        assert!(read(nested(33)).is_ok());
        let error = read(nested(34)).expect_err("too deep").to_string();
        assert!(error.contains("message set"), "{error}");
        // A length past the end of the item, in one the schema declares.
        assert!(read(item_of(1000, b"\x0a\x09a")).is_err());
    }

    /// An item whose number no field can have is left out where nothing declares it, as any
    /// unknown field (GRPC-P-43). It is kept for a server to be asked, and an answer holding one
    /// that is declared and cannot be read here fails.
    #[test]
    fn an_item_above_the_field_numbers_is_unknown_and_not_lost() {
        for number in [1, MAX_FIELD + 1, 2_147_483_646, u32::MAX] {
            let wire = [item_of(number, b"\0c"), item_of(1000, b"\x0a\x01a")].concat();
            let read = |set| protojson::json_from_message(&set, wire.clone().into());
            let shown = read(set("")).expect("read");
            assert_eq!(shown.text(), r#"{"[s.item]":{"s":"a"}}"#, "{number}");

            let kept = decode(set(""), wire.clone().into()).expect("read");
            let kept: Vec<_> = kept.unknown_fields().map(super::number).collect();
            assert_eq!(kept, [(number, true)]);
            // A server that describes itself is asked, for any number the set has room for.
            let needs = lookup::needed_by_response(&set(""), &wire.clone().into());
            assert_eq!(
                needs.len(),
                usize::from(number == MAX_FIELD + 1 || number == 2_147_483_646)
            );

            let far = r#",{"name":"far","number":536870912,"extendee":".s.S","label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".s.I"}"#;
            let error = read(set(far)).expect_err("declared").to_string();
            assert!(error.contains("536870911"), "{error}");
        }
        // An unknown number a field can have is one, and what it holds is not looked at.
        let kept = decode(set(""), item_of(1005, b"\0c").into()).expect("read");
        let kept: Vec<_> = kept.unknown_fields().map(super::number).collect();
        assert_eq!(kept, [(1005, false)]);
    }

    #[test]
    fn bytes_that_are_no_message_stay_refused() {
        let message = message();
        for wire in [
            // A wrong wire type before the end is missed, a length past the end, an end tag of
            // another group, a group without one, and a wire type there is not.
            &[0x08, 0x80][..],
            &[0x08, 5, 0x0a, 9, b'x'],
            &[0x08, 5, 0x3b, 0x34],
            &[0x08, 5, 0x3b],
            &[0x08, 5, 0x0e],
        ] {
            assert!(
                decode(message.clone(), wire.to_vec().into()).is_err(),
                "{wire:02x?}"
            );
        }
        // Deeper than the library reads.
        let mut wire = vec![0x08, 5];
        wire.extend([0x3b; 200]);
        wire.extend([0x3c; 200]);
        assert!(decode(message, wire.into()).is_err());
    }
}
