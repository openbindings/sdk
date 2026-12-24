//! What a schema may cost, whoever wrote it. Files that are small on the wire can ask for a
//! lot of memory and time: an empty message is two bytes there and some hundreds in a pool, and
//! each full name repeats its package. So a schema has one budget of declarations and one of
//! names, each taken before what it stands for is made. They are the implementation's own, not
//! the kind's, and meant to stop nothing honest.
//!
//! `.proto` text needs no count of its declarations: it is at most 1 MiB, and holds fewer.
use crate::{
    editions::{Enum, Field, File, Message},
    error::ResolveError,
    undeclared,
    wire::{self, LENGTH},
};

/// Everything a schema lists: files, imports, messages, fields, enums, their values, services,
/// methods, ranges, reserved names, comments. A schema of ordinary shape with 24,000 messages
/// and 280,000 fields stays below this.
pub(crate) const MAX_ENTRIES: usize = 350_000;
const OVER_ENTRIES: &str = "a schema with more than 350,000 declarations";

/// The bytes of all full names a schema declares, which reading it and the pool builder form.
/// What a compiler wrote stays below this at the bound on its own size.
pub(crate) const MAX_NAMES: usize = 64 * 1024 * 1024;
pub(crate) const OVER_NAMES: &str = "a schema whose full names are too long together";

/// What the files taken in so far have cost.
#[derive(Clone, Default)]
pub(crate) struct Spent {
    entries: usize,
    names: usize,
}

impl Spent {
    /// Take in one more file, of `entries`, before anything is made of its names.
    pub(crate) fn add(&mut self, entries: usize, file: &File) -> Result<(), ResolveError> {
        self.entries += entries;
        self.names += declared_by(file);
        within_bounds(self.entries, self.names)
    }
}

fn within_bounds(entries: usize, names: usize) -> Result<(), ResolveError> {
    if entries > MAX_ENTRIES {
        return Err(ResolveError::NotCovered(OVER_ENTRIES));
    }
    if names > MAX_NAMES {
        return Err(ResolveError::NotCovered(OVER_NAMES));
    }
    Ok(())
}

pub(crate) fn check_names(files: &[File]) -> Result<(), ResolveError> {
    within_bounds(0, files.iter().map(declared_by).sum())
}

/// A message of `descriptor.proto` that lists something, itself or further in.
#[derive(Clone, Copy)]
pub(crate) enum Within {
    Set,
    File,
    Message,
    Range,
    RangeOptions,
    Enum,
    EnumValue,
    Service,
    Method,
    /// The options of a value, a service or a method, kept whole.
    Options,
    Uninterpreted,
    Places,
    Place,
}

impl Within {
    /// Whether the field `number` is an entry of a list, and what there is to count in it.
    fn field(self, number: u64) -> (bool, Option<Self>) {
        match (self, number) {
            (Self::Set, 1) => (true, Some(Self::File)),
            (Self::File, 4) | (Self::Message, 3) => (true, Some(Self::Message)),
            (Self::File, 5) | (Self::Message, 4) => (true, Some(Self::Enum)),
            (Self::File, 6) => (true, Some(Self::Service)),
            (Self::File, PLACES) => (false, Some(Self::Places)),
            (Self::Message, 5) => (true, Some(Self::Range)),
            (Self::Range, 3) => (false, Some(Self::RangeOptions)),
            (Self::Enum, 2) => (true, Some(Self::EnumValue)),
            (Self::Service, 2) => (true, Some(Self::Method)),
            (Self::EnumValue | Self::Service, 3) | (Self::Method, 4) => {
                (false, Some(Self::Options))
            }
            (Self::Options, 999) => (true, Some(Self::Uninterpreted)),
            (Self::Places, PLACE) => (true, Some(Self::Place)),
            // Imports and extensions; fields, extensions, `oneof`s and what is reserved.
            (Self::File, 3 | 7 | 15)
            | (Self::Message, 2 | 6 | 8 | 9 | 10)
            | (Self::Enum, 4 | 5)
            | (Self::RangeOptions | Self::Uninterpreted, 2)
            | (Self::Place, DETACHED) => (true, None),
            _ => (false, None),
        }
    }
}

/// How many entries `encoded` lists, or a refusal once they are too many. Nothing is decoded
/// for it. It ends where the bytes are not protobuf, which the decoder then reports.
pub(crate) fn entries(encoded: &[u8], within: Within) -> Result<usize, ResolveError> {
    let mut entries = 0;
    let mut open = vec![(within, encoded, 0)];
    while let Some((within, wire, at)) = open.last_mut() {
        let Some((number, value)) = next_field(wire, at) else {
            open.pop();
            continue;
        };
        let (counts, inside) = within.field(number);
        let Some(value) = value else { continue };
        entries += usize::from(counts);
        within_bounds(entries, 0)?;
        open.extend(inside.map(|inside| (inside, value, 0)));
    }
    Ok(entries)
}

/// The next field's number, and its bytes if it has a length.
fn next_field<'a>(wire: &'a [u8], at: &mut usize) -> Option<(u64, Option<&'a [u8]>)> {
    let tag = wire::varint(wire, at)?;
    let value = match tag & 7 {
        LENGTH => Some(wire::bytes(wire, at)?),
        // What a group holds follows as fields. No known field is one.
        wire::GROUP | wire::GROUP_END => None,
        other => {
            wire::scalar(wire, at, other)?;
            None
        }
    };
    Some((tag >> 3, value))
}

/// `source_code_info` of a file, its `location`, and that one's comments.
const PLACES: u64 = 9;
const PLACE: u64 = 1;
const LEADING: u64 = 3;
const TRAILING: u64 = 4;
const DETACHED: u64 = 6;

/// The encoded `file` without what it says about its source text, which is often the larger
/// part of it. With `comments` the places that have one stay.
pub(crate) fn without_places(file: &[u8], comments: bool) -> Vec<u8> {
    let mut kept = Vec::new();
    let (mut from, mut at) = (0, 0);
    loop {
        let begin = at;
        let Some((number, value)) = next_field(file, &mut at) else {
            break;
        };
        let Some(places) = value.filter(|_| number == PLACES) else {
            continue;
        };
        kept.extend_from_slice(&file[from..begin]);
        from = at;
        let places = if comments {
            commented(places)
        } else {
            Vec::new()
        };
        if !places.is_empty() {
            wire::put_varint(PLACES << 3 | LENGTH, &mut kept);
            wire::put_varint(places.len() as u64, &mut kept);
            kept.extend(places);
        }
    }
    kept.extend_from_slice(&file[from..]);
    kept
}

fn commented(places: &[u8]) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut at = 0;
    loop {
        let begin = at;
        let Some((number, value)) = next_field(places, &mut at) else {
            return kept;
        };
        if number == PLACE && value.is_some_and(has_comment) {
            kept.extend_from_slice(&places[begin..at]);
        }
    }
}

fn has_comment(place: &[u8]) -> bool {
    let mut at = 0;
    std::iter::from_fn(|| next_field(place, &mut at))
        .any(|(number, _)| matches!(number, LEADING | TRAILING | DETACHED))
}

/// The bytes of all full names `file` declares.
fn declared_by(file: &File) -> usize {
    let scope = undeclared::scope(file).len();
    let services = (file.service.iter()).map(|service| {
        let name = scope + 1 + service.name().len();
        name + within(name, service.method.iter().map(|method| method.name()))
    });
    declared_in(&file.message_type, &file.enum_type, scope)
        + within(scope, file.extension.iter().map(Field::name))
        + services.sum::<usize>()
}

/// Recursive, over a file prost has decoded within its own nesting limit.
fn declared_in(messages: &[Message], enums: &[Enum], scope: usize) -> usize {
    let messages = messages.iter().map(|message| {
        let name = scope + 1 + message.name().len();
        let fields = message.field.iter().chain(&message.extension);
        name + within(name, fields.map(Field::name))
            + within(name, message.oneof_decl.iter().map(|oneof| oneof.name()))
            + declared_in(&message.nested_type, &message.enum_type, name)
    });
    // The values stand beside their enum.
    let enums = enums.iter().map(|one| {
        let values = one.value.iter().map(|value| value.name());
        within(scope, [one.name()]) + within(scope, values)
    });
    messages.sum::<usize>() + enums.sum::<usize>()
}

fn within<'a>(scope: usize, names: impl IntoIterator<Item = &'a str>) -> usize {
    names.into_iter().map(|name| scope + 1 + name.len()).sum()
}

#[cfg(test)]
mod tests {
    use prost::Message as _;
    use prost_types::{
        DescriptorProto, EnumDescriptorProto, EnumOptions, EnumValueDescriptorProto,
        EnumValueOptions, ExtensionRangeOptions, FieldDescriptorProto, FileDescriptorProto,
        FileDescriptorSet, MethodDescriptorProto, MethodOptions, OneofDescriptorProto,
        ServiceDescriptorProto, ServiceOptions, SourceCodeInfo, UninterpretedOption,
        descriptor_proto::{ExtensionRange, ReservedRange},
        enum_descriptor_proto::EnumReservedRange,
        source_code_info::Location,
        uninterpreted_option::NamePart,
    };

    use super::*;

    fn two<T: Default + Clone>() -> Vec<T> {
        vec![T::default(); 2]
    }

    fn place(comment: Option<&str>) -> Location {
        Location {
            path: vec![4, 0],
            span: vec![1, 2, 3],
            leading_comments: comment.map(str::to_owned),
            ..Location::default()
        }
    }

    /// Two of whatever can be listed, once for each list there is.
    #[test]
    fn every_list_in_a_schema_is_counted() {
        let option = || {
            vec![UninterpretedOption {
                name: two::<NamePart>(),
                ..UninterpretedOption::default()
            }]
        };
        let options = 3;
        let enumeration = EnumDescriptorProto {
            value: vec![EnumValueDescriptorProto {
                options: Some(EnumValueOptions {
                    uninterpreted_option: option(),
                    ..EnumValueOptions::default()
                }),
                ..EnumValueDescriptorProto::default()
            }],
            options: Some(EnumOptions::default()),
            reserved_range: two::<EnumReservedRange>(),
            reserved_name: two(),
            ..EnumDescriptorProto::default()
        };
        let in_enum = 1 + options + 4;
        let range = ExtensionRange {
            // `declaration`, which this library does not know, is tried below.
            options: Some(ExtensionRangeOptions::default()),
            ..ExtensionRange::default()
        };
        let message = DescriptorProto {
            field: two::<FieldDescriptorProto>(),
            extension: two(),
            nested_type: two(),
            enum_type: vec![enumeration.clone()],
            extension_range: vec![range.clone(), range],
            oneof_decl: two::<OneofDescriptorProto>(),
            reserved_range: two::<ReservedRange>(),
            reserved_name: two(),
            ..DescriptorProto::default()
        };
        let in_message = 7 * 2 + 1 + in_enum;
        let service = ServiceDescriptorProto {
            method: vec![MethodDescriptorProto {
                options: Some(MethodOptions {
                    uninterpreted_option: option(),
                    ..MethodOptions::default()
                }),
                ..MethodDescriptorProto::default()
            }],
            options: Some(ServiceOptions {
                uninterpreted_option: option(),
                ..ServiceOptions::default()
            }),
            ..ServiceDescriptorProto::default()
        };
        let in_service = 1 + options + options;
        let mut detached = place(None);
        detached.leading_detached_comments = two();
        let file = FileDescriptorProto {
            dependency: two(),
            message_type: vec![message],
            enum_type: vec![enumeration],
            service: vec![service],
            extension: two(),
            source_code_info: Some(SourceCodeInfo {
                location: vec![detached],
            }),
            ..FileDescriptorProto::default()
        };
        let in_file = 2 + (1 + in_message) + (1 + in_enum) + (1 + in_service) + 2 + (1 + 2);
        let set = FileDescriptorSet { file: vec![file] }.encode_to_vec();
        assert_eq!(entries(&set, Within::Set), Ok(1 + in_file));

        let declaration = crate::editions::ExtensionRange {
            options: Some(crate::editions::ExtensionRangeOptions {
                declaration: two(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let range = declaration.encode_to_vec();
        assert_eq!(entries(&range, Within::Range), Ok(2));
    }

    #[test]
    fn the_bound_holds_for_one_file_and_for_all_of_them() {
        let file = |entries: usize| [0x22, 0].repeat(entries);
        assert_eq!(entries(&file(MAX_ENTRIES), Within::File), Ok(MAX_ENTRIES));
        let over = Err(ResolveError::NotCovered(OVER_ENTRIES));
        assert_eq!(entries(&file(MAX_ENTRIES + 1), Within::File), over);
        let mut spent = Spent::default();
        assert_eq!(spent.add(MAX_ENTRIES, &File::default()), Ok(()));
        assert_eq!(
            spent.add(1, &File::default()),
            Err(ResolveError::NotCovered(OVER_ENTRIES))
        );
    }

    /// As few characters as JSON has for it, far below the limit on JSON itself.
    #[test]
    fn content_has_the_same_bound() {
        let names = vec![r#""a""#; MAX_ENTRIES].join(",");
        let content = format!(
            r#"{{"file":[{{"name":"a.proto","messageType":[{{"name":"M","reservedName":[{names}]}}]}}]}}"#
        );
        let content = openbindings::JsonValue::parse(&content).expect("JSON");
        let error = crate::descriptor::pool(content.view()).expect_err("too many");
        assert_eq!(error, ResolveError::NotCovered(OVER_ENTRIES));
    }

    #[test]
    fn of_the_places_only_the_comments_stay_and_only_where_they_are_read() {
        let mut file = FileDescriptorProto {
            name: Some("a.proto".into()),
            syntax: Some("proto3".into()),
            source_code_info: Some(SourceCodeInfo {
                location: vec![place(None), place(Some("What it does.")), place(None)],
            }),
            ..FileDescriptorProto::default()
        };
        let encoded = file.encode_to_vec();
        let kept = |comments| {
            let kept = without_places(&encoded, comments);
            FileDescriptorProto::decode(kept.as_slice()).expect("a file")
        };
        file.source_code_info = Some(SourceCodeInfo {
            location: vec![place(Some("What it does."))],
        });
        assert_eq!(kept(true), file);
        file.source_code_info = None;
        assert_eq!(kept(false), file);
        // What does not decode still does not.
        let broken = [encoded.as_slice(), &[0x0a, 9]].concat();
        assert!(File::decode(without_places(&broken, false).as_slice()).is_err());
    }
}
