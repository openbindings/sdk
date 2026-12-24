//! What protobuf reads as an unknown field and prost-reflect does not.
//!
//! The library refuses a message in which a field arrives with a wire type its declaration
//! cannot have. A number that a closed enum does not declare it stores like any other, in
//! place of an earlier value of the field or its `oneof`. Protobuf passes over both
//! (GRPC-P-43, GRPC-P-44), so [`decode`] takes them out before the library reads the rest.
use prost::{DecodeError, bytes::Bytes};
use prost_reflect::{DynamicMessage, Kind, MessageDescriptor};

use crate::editions;

/// The library's own limit, past which it refuses the message.
const MAX_DEPTH: usize = 100;

const VARINT: u64 = 0;
const FIXED64: u64 = 1;
const LENGTH: u64 = 2;
const GROUP: u64 = 3;
const GROUP_END: u64 = 4;
const FIXED32: u64 = 5;

/// As [`DynamicMessage::decode`], but for the fields protobuf does not know.
pub(crate) fn decode(
    descriptor: MessageDescriptor,
    wire: Bytes,
) -> Result<DynamicMessage, DecodeError> {
    // Bytes that are no message go to the library as they are, for it to refuse.
    let known = known(Some(&descriptor), &wire, None, 0).and_then(|known| known.rewritten);
    DynamicMessage::decode(descriptor, known.map_or(wire, Bytes::from))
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
                let length = usize::try_from(varint(wire, &mut at)?).ok()?;
                let bytes = wire.get(at..at.checked_add(length)?)?;
                at += length;
                match &field {
                    Some(field) => field.of_length(bytes, depth)?,
                    None => Kept::Whole,
                }
            }
            _ => {
                let value = match wire_type {
                    VARINT => varint(wire, &mut at)?,
                    FIXED64 => skip(wire, &mut at, 8)?,
                    FIXED32 => skip(wire, &mut at, 4)?,
                    _ => return None,
                };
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
            }
        }
    }
    group.is_none().then_some(Known {
        end: at,
        rewritten,
        undeclared,
    })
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

fn varint(wire: &[u8], at: &mut usize) -> Option<u64> {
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

fn put_varint(mut value: u64, wire: &mut Vec<u8>) {
    while value >= 0x80 {
        wire.push(value as u8 | 0x80);
        value >>= 7;
    }
    wire.push(value as u8);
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
    use crate::{descriptor, protojson};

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
