//! What a finished schema may have although the library refuses it (GRPC-D-09).
//!
//! A descriptor set or a reflected schema is what exists, so it is refused only where it has no
//! single meaning. prost-reflect also refuses what protoc refuses an author: a number in a
//! reserved range, two enum values with one number and no `allow_alias`, a default that does not
//! fit its type, an extension outside the ranges its message states. None of that changes a
//! value, and tools write some of it, so [`settle`] takes it out before the pool builder looks.
//! `.proto` text comes here with those checks made, by [`crate::text_check`].
//!
//! The other way round, the library reads three things without a word that say too little or do
//! not fit, and [`settle`] refuses them: a field without a type, a field whose stated type is
//! not what its type name leads to, and a map entry that is none.
use std::collections::{HashMap, HashSet};

use crate::{
    editions::{Enum, ExtensionRange, Field, File, HIGH_NUMBER, Message, SHARED_NUMBER},
    error::ResolveError,
    undeclared::{mark, scope},
    wire::ITEM_NUMBERS,
};

const TYPES: std::ops::RangeInclusive<i32> = 1..=18;
const TYPE_GROUP: i32 = 10;
const TYPE_MESSAGE: i32 = 11;
const TYPE_ENUM: i32 = 14;
const LABEL_OPTIONAL: i32 = 1;
const LABELS: std::ops::RangeInclusive<i32> = 1..=3;

/// Implementation bound on the comparisons of numbers with ranges that the pool builder makes.
const MAX_COMPARED: usize = 20_000_000;
const OVER_COMPARED: &str = "a descriptor set with more fields and extension ranges in a message \
     than this adapter compares";

type Settled = Result<(), String>;

#[derive(Clone, Copy, PartialEq)]
enum Type {
    Message,
    Enum { from_zero: bool },
}

struct Set {
    /// By its full name with a leading dot, as all names here.
    types: HashMap<String, Type>,
    /// The numbers of the extensions of each message, in order.
    extensions: HashMap<String, Vec<i32>>,
}

/// Expects every type name in full, as [`crate::undeclared::set_aside`] leaves it. Returns the
/// places of the files with a field of an enum whose first value is not number 0.
pub(crate) fn settle(files: &mut [File]) -> Result<HashSet<usize>, ResolveError> {
    let mut set = Set {
        types: HashMap::new(),
        extensions: HashMap::new(),
    };
    for file in files.iter() {
        set.learn(
            &file.message_type,
            &file.enum_type,
            &file.extension,
            &scope(file),
        );
    }
    for numbers in set.extensions.values_mut() {
        numbers.sort_unstable();
    }
    let mut compared = 0;
    let mut taken = HashSet::new();
    let mut not_from_zero = HashSet::new();
    for (place, file) in files.iter_mut().enumerate() {
        let scope = scope(file);
        if file
            .message_type
            .iter()
            .any(|message| set.has_other_default(message))
        {
            not_from_zero.insert(place);
        }
        let settled = (file.message_type.iter_mut())
            .try_for_each(|message| set.settle(message, &scope, &mut taken, &mut compared))
            .and_then(|()| {
                file.enum_type.iter_mut().for_each(settle_enum);
                set.settle_fields(&mut file.extension)
            });
        settled
            .map_err(|why| ResolveError::Descriptor(format!("file {:?}: {why}", file.name())))?;
        if compared > MAX_COMPARED {
            return Err(ResolveError::NotCovered(OVER_COMPARED));
        }
    }
    if !taken.is_empty() {
        for file in files {
            drop_taken(&mut file.extension, &mut file.message_type, &taken);
        }
    }
    Ok(not_from_zero)
}

impl Set {
    fn has_other_default(&self, message: &Message) -> bool {
        let other = Type::Enum { from_zero: false };
        (message.field.iter()).any(|field| self.types.get(field.type_name()) == Some(&other))
            || (message.nested_type.iter()).any(|nested| self.has_other_default(nested))
    }

    /// Recursive, over a file prost has decoded within its own nesting limit.
    fn learn(&mut self, messages: &[Message], enums: &[Enum], extensions: &[Field], scope: &str) {
        for enumeration in enums {
            let first = enumeration.value.first().map(|value| value.number());
            let kind = Type::Enum {
                from_zero: first == Some(0),
            };
            self.types
                .insert(format!("{scope}.{}", enumeration.name()), kind);
        }
        for extension in extensions {
            let extended = extension.extendee().to_owned();
            (self.extensions.entry(extended).or_default()).push(extension.number());
        }
        for message in messages {
            let name = format!("{scope}.{}", message.name());
            self.learn(
                &message.nested_type,
                &message.enum_type,
                &message.extension,
                &name,
            );
            self.types.insert(name, Type::Message);
        }
    }

    /// Adds the numbers that a field and an extension of `message` both have to `taken`.
    fn settle(
        &self,
        message: &mut Message,
        scope: &str,
        taken: &mut HashSet<(String, i32)>,
        compared: &mut usize,
    ) -> Settled {
        let name = format!("{scope}.{}", message.name());
        self.settle_fields(&mut message.field)?;
        self.settle_fields(&mut message.extension)?;
        if message.options.is_some_and(|options| options.map_entry()) && !is_entry(message) {
            return Err(format!(
                "{name} is not one key and one value, as a map entry is"
            ));
        }
        message.reserved_range.clear();
        message.reserved_name.clear();
        let extensions = self.extensions.get(&name).map_or(&[][..], Vec::as_slice);
        if !(extensions.is_empty() && message.extension_range.is_empty()) {
            let mut fields: Vec<i32> = message.field.iter().map(Field::number).collect();
            fields.sort_unstable();
            if message
                .options
                .is_some_and(|options| options.message_set_wire_format())
            {
                let before = taken.len();
                taken.extend(
                    (extensions.iter())
                        .filter(|&&number| {
                            let number = u32::try_from(number).unwrap_or(0);
                            number > 0 && !ITEM_NUMBERS.contains(&number)
                        })
                        .map(|&number| (name.clone(), number)),
                );
                if taken.len() > before {
                    mark(message, HIGH_NUMBER);
                }
            }
            let before = taken.len();
            taken.extend(
                (extensions.iter())
                    .filter(|number| fields.binary_search(number).is_ok())
                    .map(|&number| (name.clone(), number)),
            );
            let twice = extensions.windows(2).any(|two| two[0] == two[1]);
            if (twice || taken.len() > before) && !holds_options(&name) {
                mark(message, SHARED_NUMBER);
            }
            message.extension_range = fit(&message.extension_range, &fields, extensions);
            *compared = compared.saturating_add(
                (fields.len() + extensions.len()).saturating_mul(message.extension_range.len()),
            );
        }
        message.enum_type.iter_mut().for_each(settle_enum);
        (message.nested_type.iter_mut())
            .try_for_each(|nested| self.settle(nested, &name, taken, compared))
    }

    fn settle_fields(&self, fields: &mut [Field]) -> Settled {
        for field in fields {
            field.default_value = None;
            let wrong = |why: &str| Err(format!("field {:?} {why}", field.name()));
            if field.label.is_some_and(|label| !LABELS.contains(&label)) {
                return wrong("has a label descriptor.proto does not name");
            }
            let stated = field.r#type;
            if stated.is_some_and(|stated| !TYPES.contains(&stated)) {
                return wrong("has a type descriptor.proto does not name");
            }
            field.r#type = match (stated, field.type_name()) {
                (None, "") => return wrong("has no type"),
                (Some(TYPE_MESSAGE | TYPE_GROUP | TYPE_ENUM), "") => {
                    return wrong("does not name its type");
                }
                (stated, "") => stated,
                (stated, name) => match (stated, self.types.get(name)) {
                    (None | Some(TYPE_ENUM), Some(Type::Enum { .. })) => Some(TYPE_ENUM),
                    (None, Some(Type::Message)) => Some(TYPE_MESSAGE),
                    (Some(TYPE_MESSAGE | TYPE_GROUP), Some(Type::Message)) => stated,
                    _ => return wrong("has another type than the one it names"),
                },
            };
        }
        Ok(())
    }
}

/// Whether `message` holds what a map field's entry holds.
fn is_entry(message: &Message) -> bool {
    let [key, value] = message.field.as_slice() else {
        return false;
    };
    let (key, value) = if key.number() == 1 {
        (key, value)
    } else {
        (value, key)
    };
    let plain = |field: &Field, number| {
        field.number() == number
            && field.label.is_none_or(|label| label == LABEL_OPTIONAL)
            && field.oneof_index.is_none()
    };
    // No float, message, bytes or enum is a key.
    let keys = [3, 4, 5, 6, 7, 8, 9, 13, 15, 16, 17, 18];
    plain(key, 1)
        && plain(value, 2)
        && key.r#type.is_some_and(|key| keys.contains(&key))
        && value.r#type != Some(TYPE_GROUP)
}

fn settle_enum(enumeration: &mut Enum) {
    enumeration.reserved_range.clear();
    enumeration.reserved_name.clear();
    enumeration.options.get_or_insert_default().allow_alias = Some(true);
}

/// The ranges of `ranges` with the numbers in `extensions` and without those in `fields`, which
/// are in order. What the ranges say about their extensions is no part of a call.
fn fit(ranges: &[ExtensionRange], fields: &[i32], extensions: &[i32]) -> Vec<ExtensionRange> {
    let stated = ranges.iter().map(|range| (range.start(), range.end()));
    let used = (extensions.iter()).map(|&number| (number, number.saturating_add(1)));
    let mut spans: Vec<(i32, i32)> = (stated.chain(used))
        .filter(|(start, end)| start < end)
        .collect();
    spans.sort_unstable();
    spans.dedup_by(|next, last| {
        let joined = next.0 <= last.1;
        if joined {
            last.1 = last.1.max(next.1);
        }
        joined
    });
    let mut fitted = Vec::with_capacity(spans.len());
    for (mut start, end) in spans {
        let inside = fields.partition_point(|&field| field < start);
        for &field in fields[inside..].iter().take_while(|&&field| field < end) {
            fitted.push((start, field));
            start = field.saturating_add(1);
        }
        fitted.push((start, end));
    }
    (fitted.into_iter())
        .filter(|(start, end)| start < end)
        .map(|(start, end)| ExtensionRange {
            start: Some(start),
            end: Some(end),
            options: None,
        })
        .collect()
}

/// Whether the message is one whose extensions are custom options, which concern no method.
fn holds_options(name: &str) -> bool {
    (name.strip_prefix(".google.protobuf."))
        .is_some_and(|name| name == "FeatureSet" || name.ends_with("Options"))
}

/// Drops each extension in `taken`, by what it extends and its number.
fn drop_taken(
    extensions: &mut Vec<Field>,
    messages: &mut [Message],
    taken: &HashSet<(String, i32)>,
) {
    if !extensions.is_empty() {
        extensions.retain(|one| !taken.contains(&(one.extendee().to_owned(), one.number())));
    }
    for message in messages {
        drop_taken(&mut message.extension, &mut message.nested_type, taken);
    }
}

#[cfg(test)]
mod tests {
    use prost::Message as _;
    use prost_reflect::{DescriptorPool, DynamicMessage};

    use super::*;
    use crate::{
        Class, descriptor,
        editions::{self, Set as FileSet},
    };

    /// A set in protobuf's text format: `text` in the file `case.proto` of package `t`, beside
    /// a service `S` whose method `Plain` needs none of it, and `U` the message `.t.M`.
    fn build(text: &str) -> Result<DescriptorPool, ResolveError> {
        let plain = r#"file { name: "plain.proto" package: "t" syntax: "proto3"
            message_type { name: "P" }
            service { name: "S"
              method { name: "Plain" input_type: ".t.P" output_type: ".t.P" }
              method { name: "U" input_type: ".t.M" output_type: ".t.P" } } }"#;
        let text = format!(r#"{plain} file {{ name: "case.proto" package: "t" {text} }}"#);
        let kind = (descriptor::BUNDLED_POOL)
            .get_message_by_name("google.protobuf.FileDescriptorSet")
            .expect("declared");
        let set = DynamicMessage::parse_text_format(kind, &text).expect(&text);
        let set = FileSet::decode(set.encode_to_vec().as_slice()).expect("a set");
        descriptor::build_files(set.file)
    }

    fn class(text: &str, method: &str) -> Option<Class> {
        let pool = match build(text) {
            Ok(pool) => pool,
            Err(error) => return error.class(),
        };
        let method = descriptor::method(&pool, &format!("t.S/{method}")).expect("declared");
        (descriptor::check_range(&method).err()).and_then(|error| error.class())
    }

    const FIELD: &str = r#"name: "a" number: 5 label: LABEL_OPTIONAL type: TYPE_INT32"#;

    /// So a field of the file has presence, as protobuf's C++ and Go libraries read it (G-502).
    #[test]
    fn a_file_with_an_empty_syntax_is_proto2() {
        let message = format!(r#"message_type {{ name: "M" field {{ {FIELD} }} }}"#);
        for (syntax, presence) in [("", true), ("proto2", true), ("proto3", false)] {
            let pool = build(&format!(r#"syntax: "{syntax}" {message}"#)).expect("the set builds");
            let message = pool.get_message_by_name("t.M").expect("declared");
            let field = message.get_field(5).expect("declared");
            assert_eq!(field.supports_presence(), presence, "{syntax:?}");
        }
        assert_eq!(
            class(&format!(r#"syntax: "proto4" {message}"#), "U"),
            Some(Class::NotValid)
        );
    }

    /// protoc refuses each of these to an author, and none leaves two meanings.
    #[test]
    fn what_only_a_compiler_checks_does_not_refuse_a_set() {
        for text in [
            format!(r#"message_type {{ name: "M" field {{ {FIELD} }} reserved_range {{ start: 1 end: 9 }} reserved_name: "a" }}"#),
            format!(r#"message_type {{ name: "M" field {{ {FIELD} }} extension_range {{ start: 1 end: 9 }} }}"#),
            format!(r#"message_type {{ name: "M" field {{ {FIELD} default_value: "no number" }} }}"#),
            r#"message_type { name: "M" extension_range { start: 1 end: 9 } }
               extension { name: "e" extendee: ".t.M" number: 9 label: LABEL_OPTIONAL type: TYPE_INT32 }"#.into(),
            r#"message_type { name: "M" }
               enum_type { name: "E" value { name: "A" number: 0 } value { name: "B" number: 0 }
                 reserved_range { start: 0 end: 0 } }"#.into(),
            format!(r#"syntax: "proto3" message_type {{ name: "M" field {{ {FIELD} options {{ features {{ field_presence: EXPLICIT }} }} }} }}"#),
        ] {
            assert_eq!(class(&text, "U"), None, "{text}\n{:?}", build(&text).err());
        }
    }

    #[test]
    fn a_declaration_that_says_too_little_or_does_not_fit_refuses_the_set() {
        let entry = |fields: &str| {
            format!(
                r#"message_type {{ name: "M" nested_type {{ name: "E" options {{ map_entry: true }} {fields} }} }}"#
            )
        };
        let key = r#"field { name: "key" number: 1 label: LABEL_OPTIONAL type: TYPE_STRING }"#;
        let value = r#"field { name: "value" number: 2 label: LABEL_OPTIONAL type: TYPE_BYTES }"#;
        let of = |kind: &str| {
            format!(
                r#"message_type {{ name: "M" field {{ name: "a" number: 1 label: LABEL_OPTIONAL {kind} }} }}
                   enum_type {{ name: "E" value {{ name: "A" number: 0 }} }}"#
            )
        };
        for (text, valid) in [
            (of("type: TYPE_INT32"), true),
            (of(""), false),
            (of(r#"type_name: ".t.E""#), true),
            (of(r#"type: TYPE_ENUM type_name: ".t.E""#), true),
            (of(r#"type: TYPE_MESSAGE type_name: ".t.E""#), false),
            (of(r#"type: TYPE_ENUM type_name: ".t.M""#), false),
            (of(r#"type: TYPE_INT32 type_name: ".t.E""#), false),
            (of("type: TYPE_ENUM"), false),
            (of("type: TYPE_INT32 oneof_index: 0"), false),
            (entry(&format!("{key} {value}")), true),
            (entry(&format!("{value} {key}")), true),
            (entry(key), false),
            (entry(&format!("{key} {key}")), false),
            (
                entry(&format!("{key} {value} {}", value.replace("2", "3"))),
                false,
            ),
            (
                entry(&format!("{} {value}", key.replace("STRING", "BYTES"))),
                false,
            ),
            (
                entry(&format!("{key} {}", value.replace("OPTIONAL", "REPEATED"))),
                false,
            ),
        ] {
            let expected = (!valid).then_some(Class::NotValid);
            assert_eq!(
                class(&text, "Plain"),
                expected,
                "{text}\n{:?}",
                build(&text).err()
            );
        }
    }

    /// One number for two extensions, or an extension and a field: G-480, G-495, G-496.
    #[test]
    fn a_number_extended_twice_refuses_the_methods_that_need_the_message() {
        let extension = |name: &str, of: &str, number: i32| {
            format!(
                r#"extension {{ name: "{name}" extendee: "{of}" number: {number} label: LABEL_OPTIONAL type: TYPE_INT32 }}"#
            )
        };
        let message = format!(
            r#"message_type {{ name: "M" field {{ {FIELD} }} extension_range {{ start: 1 end: 20 }} }}"#
        );
        let options = ".google.protobuf.MethodOptions";
        for (extensions, expected) in [
            ([extension("e", ".t.M", 7), extension("f", ".t.M", 8)], None),
            (
                [extension("e", ".t.M", 7), extension("f", ".t.M", 7)],
                Some(Class::Unusable),
            ),
            (
                [extension("e", ".t.M", 7), extension("f", ".t.M", 5)],
                Some(Class::Unusable),
            ),
            (
                [
                    extension("e", options, 50_001),
                    extension("f", options, 50_001),
                ],
                None,
            ),
        ] {
            let text = format!("{message} {}", extensions.concat());
            assert_eq!(
                class(&text, "U"),
                expected,
                "{text}\n{:?}",
                build(&text).err()
            );
            assert_eq!(class(&text, "Plain"), None, "{text}");
        }
        // Also where a method takes the options themselves.
        let text = format!(
            r#"message_type {{ name: "M" field {{ name: "o" number: 1 type_name: "{options}" }} }} {} {}"#,
            extension("e", options, 50_001),
            extension("f", options, 50_001)
        );
        assert_eq!(class(&text, "U"), None, "{text}");
    }

    /// What is left of the ranges is what a server is asked about.
    #[test]
    fn the_ranges_hold_what_was_stated_and_what_is_used() {
        let ranges = |spans: &[(i32, i32)]| -> Vec<ExtensionRange> {
            (spans.iter())
                .map(|&(start, end)| ExtensionRange {
                    start: Some(start),
                    end: Some(end),
                    options: None,
                })
                .collect()
        };
        for (stated, fields, extensions, expected) in [
            (&[(10, 20)][..], &[][..], &[12][..], &[(10, 20)][..]),
            (&[(15, 30), (10, 20)], &[], &[], &[(10, 30)]),
            (
                &[(10, 20)],
                &[1, 10, 13, 14, 19, 20],
                &[],
                &[(11, 13), (15, 19)],
            ),
            (&[], &[1], &[1, 5], &[(5, 6)]),
            (&[(20, 10)], &[], &[], &[]),
        ] {
            assert_eq!(
                fit(&ranges(stated), fields, extensions),
                ranges(expected),
                "{stated:?} {fields:?} {extensions:?}"
            );
        }
    }

    /// An enum's default is number 0 in a field without presence (G-501), and what is not such
    /// a field keeps its presence.
    #[test]
    fn a_proto3_file_reads_an_enum_from_zero_wherever_zero_stands() {
        let pool = build(
            r#"syntax: "proto3"
               message_type { name: "M" oneof_decl { name: "_b" }
                 field { name: "a" number: 1 label: LABEL_OPTIONAL type: TYPE_ENUM type_name: ".t.E" }
                 field { name: "b" number: 2 label: LABEL_OPTIONAL type: TYPE_ENUM type_name: ".t.E" oneof_index: 0 proto3_optional: true }
                 field { name: "c" number: 3 label: LABEL_REPEATED type: TYPE_ENUM type_name: ".t.E" }
                 field { name: "d" number: 4 label: LABEL_REPEATED type: TYPE_ENUM type_name: ".t.E" options { packed: false } } }
               enum_type { name: "E" value { name: "ONE" number: 1 } value { name: "ZERO" number: 0 } }"#,
        )
        .expect("the set builds");
        let message = pool.get_message_by_name("t.M").expect("declared");
        let field = |name: &str| message.get_field_by_name(name).expect(name);
        let decoded = DynamicMessage::decode(message.clone(), &[8_u8, 1][..]).expect("a value");
        assert!(decoded.has_field(&field("a")), "1 is not the default");
        assert!(editions::implicit(&field("a")));
        assert!(!editions::implicit(&field("b")));
        assert!(field("b").supports_presence() && field("b").containing_oneof().is_none());
        assert!(field("c").is_packed() && !field("d").is_packed());
        assert!(!editions::closed(
            field("a").kind().as_enum().expect("an enum")
        ));
    }

    #[test]
    fn numbers_and_ranges_that_would_take_too_long_are_not_covered() {
        let mut text = r#"message_type { name: "M""#.to_owned();
        for place in 0..5_000 {
            let start = 20_000 + 2 * place;
            text += &format!(
                r#" field {{ name: "f{place}" number: {} label: LABEL_OPTIONAL type: TYPE_INT32 }}
                    extension_range {{ start: {start} end: {} }}"#,
                place + 1,
                start + 1
            );
        }
        let refused = build(&(text + " }")).expect_err("refused");
        assert_eq!(refused, ResolveError::NotCovered(OVER_COMPARED));
    }
}
