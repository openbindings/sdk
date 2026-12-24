//! Editions files, written as proto2 before the pool builder sees them.
//!
//! prost-reflect 0.16.5 knows proto2 and proto3 only, and prost-types 0.14 drops the
//! members Editions added to `descriptor.proto`. [`File`] keeps the ones that matter, and
//! [`lower`] resolves each file's features as `descriptor.proto` states: the edition's
//! defaults, overridden by the file, then by each enclosing message, then the element.
//!
//! | feature | in the lowered file |
//! | --- | --- |
//! | `field_presence` | `LEGACY_REQUIRED` is the label; `IMPLICIT` is marked, see [`implicit`] |
//! | `repeated_field_encoding` | `packed`, always written |
//! | `message_encoding` | `DELIMITED` is a group |
//! | `enum_type` | kept on the enum, see [`closed`] |
//! | `json_format` | nothing: it governs what a compiler checks, not what ProtoJSON does |
//! | `utf8_validation` | nothing: text that is not UTF-8 has no JSON value either way |
//!
//! What only a compiler enforces (naming style, symbol visibility, option imports) has
//! no part in a call and is not read.
//!
//! Three more things the library refuses or misreads are settled on the way: fields that
//! share a JSON name ([`json_name`]), files whose import is missing ([`withhold`]) and
//! message sets ([`uncovered`]).
use std::collections::HashSet;

use prost_reflect::{EnumDescriptor, FieldDescriptor, FileDescriptor, MessageDescriptor, Syntax};

use crate::error::ResolveError;

const EDITION_PROTO2: i32 = 998;
const EDITION_PROTO3: i32 = 999;
const EDITION_2023: i32 = 1000;
const EDITION_2024: i32 = 1001;

const IMPLICIT: i32 = 2;
const LEGACY_REQUIRED: i32 = 3;
const CLOSED: i32 = 2;
const PACKED: i32 = 1;
const DELIMITED: i32 = 2;
const JSON_ALLOW: i32 = 1;

/// In place of `json_format`, on a file no method may reach: its edition is a later one, or
/// one of its imports is missing.
const LATER_EDITION: i32 = 0;
const INCOMPLETE: i32 = -1;

const LABEL_REQUIRED: i32 = 2;
const LABEL_REPEATED: i32 = 3;
const TYPE_GROUP: i32 = 10;
const TYPE_MESSAGE: i32 = 11;

/// `google.protobuf.FileDescriptorSet`, and below it `descriptor.proto`'s messages with
/// what building a pool needs. Every member not listed is dropped when a file is read.
#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct Set {
    #[prost(message, repeated, tag = "1")]
    pub file: Vec<File>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct File {
    #[prost(string, optional, tag = "1")]
    pub name: Option<String>,
    #[prost(string, optional, tag = "2")]
    pub package: Option<String>,
    #[prost(string, repeated, tag = "3")]
    pub dependency: Vec<String>,
    #[prost(int32, repeated, packed = "false", tag = "10")]
    pub public_dependency: Vec<i32>,
    #[prost(int32, repeated, packed = "false", tag = "11")]
    pub weak_dependency: Vec<i32>,
    #[prost(message, repeated, tag = "4")]
    pub message_type: Vec<Message>,
    #[prost(message, repeated, tag = "5")]
    pub enum_type: Vec<Enum>,
    #[prost(message, repeated, tag = "6")]
    pub service: Vec<prost_types::ServiceDescriptorProto>,
    #[prost(message, repeated, tag = "7")]
    pub extension: Vec<Field>,
    #[prost(message, optional, tag = "8")]
    pub options: Option<FileOptions>,
    /// The comments, which a source pull describes operations with.
    #[prost(message, optional, tag = "9")]
    pub source_code_info: Option<prost_types::SourceCodeInfo>,
    #[prost(string, optional, tag = "12")]
    pub syntax: Option<String>,
    #[prost(int32, optional, tag = "14")]
    pub edition: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct FileOptions {
    #[prost(message, optional, tag = "50")]
    pub features: Option<Features>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct Message {
    #[prost(string, optional, tag = "1")]
    pub name: Option<String>,
    #[prost(message, repeated, tag = "2")]
    pub field: Vec<Field>,
    #[prost(message, repeated, tag = "6")]
    pub extension: Vec<Field>,
    #[prost(message, repeated, tag = "3")]
    pub nested_type: Vec<Message>,
    #[prost(message, repeated, tag = "4")]
    pub enum_type: Vec<Enum>,
    #[prost(message, repeated, tag = "5")]
    pub extension_range: Vec<prost_types::descriptor_proto::ExtensionRange>,
    #[prost(message, repeated, tag = "8")]
    pub oneof_decl: Vec<Oneof>,
    #[prost(message, optional, tag = "7")]
    pub options: Option<MessageOptions>,
    #[prost(message, repeated, tag = "9")]
    pub reserved_range: Vec<prost_types::descriptor_proto::ReservedRange>,
    #[prost(string, repeated, tag = "10")]
    pub reserved_name: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, prost::Message)]
pub(crate) struct MessageOptions {
    #[prost(bool, optional, tag = "1")]
    pub message_set_wire_format: Option<bool>,
    #[prost(bool, optional, tag = "7")]
    pub map_entry: Option<bool>,
    #[prost(message, optional, tag = "12")]
    pub features: Option<Features>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct Oneof {
    #[prost(string, optional, tag = "1")]
    pub name: Option<String>,
    #[prost(message, optional, tag = "2")]
    pub options: Option<OneofOptions>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct OneofOptions {
    #[prost(message, optional, tag = "1")]
    pub features: Option<Features>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct Field {
    #[prost(string, optional, tag = "1")]
    pub name: Option<String>,
    #[prost(string, optional, tag = "2")]
    pub extendee: Option<String>,
    #[prost(int32, optional, tag = "3")]
    pub number: Option<i32>,
    #[prost(int32, optional, tag = "4")]
    pub label: Option<i32>,
    #[prost(int32, optional, tag = "5")]
    pub r#type: Option<i32>,
    #[prost(string, optional, tag = "6")]
    pub type_name: Option<String>,
    #[prost(string, optional, tag = "7")]
    pub default_value: Option<String>,
    #[prost(message, optional, tag = "8")]
    pub options: Option<FieldOptions>,
    #[prost(int32, optional, tag = "9")]
    pub oneof_index: Option<i32>,
    #[prost(string, optional, tag = "10")]
    pub json_name: Option<String>,
    #[prost(bool, optional, tag = "17")]
    pub proto3_optional: Option<bool>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct FieldOptions {
    #[prost(bool, optional, tag = "2")]
    pub packed: Option<bool>,
    #[prost(message, optional, tag = "21")]
    pub features: Option<Features>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct Enum {
    #[prost(string, optional, tag = "1")]
    pub name: Option<String>,
    #[prost(message, repeated, tag = "2")]
    pub value: Vec<prost_types::EnumValueDescriptorProto>,
    #[prost(message, optional, tag = "3")]
    pub options: Option<EnumOptions>,
    #[prost(message, repeated, tag = "4")]
    pub reserved_range: Vec<prost_types::enum_descriptor_proto::EnumReservedRange>,
    #[prost(string, repeated, tag = "5")]
    pub reserved_name: Vec<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct EnumOptions {
    #[prost(bool, optional, tag = "2")]
    pub allow_alias: Option<bool>,
    #[prost(message, optional, tag = "7")]
    pub features: Option<Features>,
}

/// `google.protobuf.FeatureSet`, the features a run-time reader needs. Numbers rather
/// than enums, so that a value of a later edition survives.
#[derive(Clone, Copy, PartialEq, prost::Message)]
pub(crate) struct Features {
    #[prost(int32, optional, tag = "1")]
    pub field_presence: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    pub enum_type: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    pub repeated_field_encoding: Option<i32>,
    #[prost(int32, optional, tag = "5")]
    pub message_encoding: Option<i32>,
    #[prost(int32, optional, tag = "6")]
    pub json_format: Option<i32>,
}

impl Features {
    /// `edition_defaults` in `descriptor.proto`. An edition this adapter does not know is
    /// read by the last one it knows, so that the set builds, and marked for [`uncovered`].
    fn of_edition(edition: i32) -> Self {
        let features = |presence, open, packed, json| Self {
            field_presence: Some(presence),
            enum_type: Some(open),
            repeated_field_encoding: Some(packed),
            message_encoding: Some(1),
            json_format: Some(json),
        };
        match edition {
            EDITION_PROTO2 => features(1, CLOSED, 2, 2),
            EDITION_PROTO3 => features(IMPLICIT, 1, PACKED, JSON_ALLOW),
            _ => features(1, 1, PACKED, JSON_ALLOW),
        }
    }

    /// These features with what `own` states laid over them.
    fn with(self, own: Option<Self>) -> Result<Self, String> {
        let Some(own) = own else { return Ok(self) };
        let pick = |own: Option<i32>, inherited| match own {
            Some(0) => Err("a feature is set to its unknown value".to_owned()),
            None => Ok(inherited),
            own => Ok(own),
        };
        Ok(Self {
            field_presence: pick(own.field_presence, self.field_presence)?,
            enum_type: pick(own.enum_type, self.enum_type)?,
            repeated_field_encoding: pick(
                own.repeated_field_encoding,
                self.repeated_field_encoding,
            )?,
            message_encoding: pick(own.message_encoding, self.message_encoding)?,
            json_format: pick(own.json_format, self.json_format)?,
        })
    }
}

/// Rewrites an Editions file as proto2 with every setting explicit, and leaves the others
/// as they are but for the markers this module reads back.
pub(crate) fn lower(file: &mut File, names: &HashSet<String>) -> Result<(), ResolveError> {
    let invalid = |why: String, file: &File| {
        ResolveError::Descriptor(format!("file {:?}: {why}", file.name()))
    };
    let mut mark = None;
    let features = if file.syntax() == "editions" {
        let Some(edition) = file.edition.filter(|&edition| edition >= EDITION_PROTO2) else {
            return Err(invalid("syntax \"editions\" with no edition".into(), file));
        };
        file.syntax = Some("proto2".into());
        if ![EDITION_PROTO2, EDITION_PROTO3, EDITION_2023, EDITION_2024].contains(&edition) {
            mark = Some(LATER_EDITION);
        }
        Some(Features::of_edition(edition))
    } else {
        None
    };
    lower_elements(file, features).map_err(|why| invalid(why, file))?;
    if file.dependency.iter().any(|import| !names.contains(import)) {
        withhold(file, names);
        mark = Some(INCOMPLETE);
    }
    if mark.is_some() {
        file.options = Some(FileOptions {
            features: Some(Features {
                json_format: mark,
                ..Features::default()
            }),
        });
    }
    Ok(())
}

/// GRPC-P-15: a file with an import that is not in the set makes only the methods that need
/// the file unusable. The library builds no set with such a file, so all that can name a
/// missing type goes: imports, fields, extensions, and the types of methods, which take a
/// message of their own. The marked file keeps every reader from using what is left.
fn withhold(file: &mut File, names: &HashSet<String>) {
    fn empty(message: &mut Message) {
        message.field.clear();
        message.extension.clear();
        message.oneof_decl.clear();
        message.options = None;
        message.nested_type.iter_mut().for_each(empty);
    }
    let mut place = 0;
    let places: Vec<Option<i32>> = (file.dependency.iter())
        .map(|import| {
            let kept = names.contains(import).then_some(place);
            place += i32::from(kept.is_some());
            kept
        })
        .collect();
    let gone = i32::try_from(places.len()).unwrap_or(i32::MAX) - place;
    // A mark on no import stays one, to be refused as such.
    let moved = |marks: &mut Vec<i32>| {
        *marks = (marks.iter())
            .filter_map(|&mark| {
                match usize::try_from(mark).ok().and_then(|mark| places.get(mark)) {
                    Some(place) => *place,
                    None => Some(if mark < 0 { mark } else { mark - gone }),
                }
            })
            .collect();
    };
    moved(&mut file.public_dependency);
    moved(&mut file.weak_dependency);
    file.dependency.retain(|import| names.contains(import));
    file.message_type.iter_mut().for_each(empty);
    file.extension.clear();
    let stand_in = "MissingImport_";
    let type_name = match file.package() {
        "" => format!(".{stand_in}"),
        package => format!(".{package}.{stand_in}"),
    };
    file.message_type.push(Message {
        name: Some(stand_in.into()),
        ..Message::default()
    });
    for method in (file.service.iter_mut()).flat_map(|service| &mut service.method) {
        method.input_type = Some(type_name.clone());
        method.output_type = Some(type_name.clone());
    }
}

/// `None` stands for a file that is not an Editions file, which may state no features.
type Inherited = Option<Features>;

fn inherit(outer: Inherited, own: Option<Features>) -> Result<Inherited, String> {
    match outer {
        Some(outer) => outer.with(own).map(Some),
        None if own.is_some() => Err("features are stated outside an Editions file".into()),
        None => Ok(None),
    }
}

fn lower_elements(file: &mut File, features: Inherited) -> Result<(), String> {
    let own = file.options.take().and_then(|options| options.features);
    let features = inherit(features, own)?;
    let scope = match file.package() {
        "" => String::new(),
        package => format!(".{package}"),
    };
    let proto3 = file.syntax() == "proto3";
    for message in &mut file.message_type {
        lower_message(message, &scope, features, proto3)?;
    }
    for enumeration in &mut file.enum_type {
        lower_enum(enumeration, features)?;
    }
    for extension in &mut file.extension {
        lower_field(extension, features, &[])?;
    }
    Ok(())
}

/// Recursive, over a file prost has decoded within its own nesting limit.
fn lower_message(
    message: &mut Message,
    scope: &str,
    outer: Inherited,
    proto3: bool,
) -> Result<(), String> {
    let options = message.options.get_or_insert_default();
    let features = inherit(outer, options.features.take())?;
    let scope = format!("{scope}.{}", message.name());
    // A map field and its entry's value stay length-prefixed whatever they inherit.
    let entries: Vec<String> = (message.nested_type.iter())
        .filter(|nested| nested.options.is_some_and(|options| options.map_entry()))
        .map(|nested| format!("{scope}.{}", nested.name()))
        .collect();
    let is_entry = message.options.is_some_and(|options| options.map_entry());
    let mut oneofs = Vec::with_capacity(message.oneof_decl.len());
    for oneof in &mut message.oneof_decl {
        let own = oneof.options.take().and_then(|options| options.features);
        oneofs.push(inherit(features, own)?);
    }
    // protoc allows two fields with one JSON name in proto2 and `LEGACY_BEST_EFFORT`, with a
    // warning. The library refuses the whole set, so the later field is set apart.
    let may_share = features.map_or(!proto3, |features| features.json_format != Some(JSON_ALLOW));
    let mut json_names = HashSet::new();
    for field in &mut message.field {
        while may_share && field.json_name.is_some() && !json_names.insert(field.json_name.clone())
        {
            field.json_name = Some(format!("{SHARED}{}", field.json_name()));
        }
        let oneof = (field.oneof_index)
            .and_then(|index| oneofs.get(usize::try_from(index).ok()?))
            .copied();
        let mut features = oneof.unwrap_or(features);
        if let Some(features) = features.as_mut().filter(|_| is_entry) {
            features.message_encoding = None;
            features.field_presence = None;
        }
        lower_field(field, features, &entries)?;
    }
    for extension in &mut message.extension {
        lower_field(extension, features, &entries)?;
    }
    for nested in &mut message.nested_type {
        lower_message(nested, &scope, features, proto3)?;
    }
    for enumeration in &mut message.enum_type {
        lower_enum(enumeration, features)?;
    }
    Ok(())
}

fn lower_enum(enumeration: &mut Enum, outer: Inherited) -> Result<(), String> {
    let options = enumeration.options.get_or_insert_default();
    options.features = inherit(outer, options.features)?.map(|features| Features {
        enum_type: features.enum_type,
        ..Features::default()
    });
    Ok(())
}

fn lower_field(field: &mut Field, outer: Inherited, entries: &[String]) -> Result<(), String> {
    let options = field.options.get_or_insert_default();
    let features = inherit(outer, options.features.take())?;
    let Some(features) = features else {
        // Kept apart from the marker below. A false one says nothing in proto3.
        field.proto3_optional = field.proto3_optional.filter(|&optional| optional);
        return Ok(());
    };
    if options.packed.is_some()
        || field.label == Some(LABEL_REQUIRED)
        || field.r#type == Some(TYPE_GROUP)
    {
        return Err(format!(
            "field {:?} states what Editions replaced with a feature",
            field.name.as_deref().unwrap_or_default()
        ));
    }
    let repeated = field.label == Some(LABEL_REPEATED);
    if repeated {
        options.packed = Some(features.repeated_field_encoding == Some(PACKED));
    }
    let message = field.r#type == Some(TYPE_MESSAGE);
    if message
        && features.message_encoding == Some(DELIMITED)
        && !(repeated && names_one_of(field.type_name(), entries))
    {
        field.r#type = Some(TYPE_GROUP);
    }
    let singular = !repeated && !message && field.oneof_index.is_none();
    match features.field_presence {
        Some(LEGACY_REQUIRED) if !repeated => field.label = Some(LABEL_REQUIRED),
        Some(IMPLICIT) if singular && field.extendee.is_none() => {
            field.proto3_optional = Some(false);
        }
        _ => field.proto3_optional = None,
    }
    Ok(())
}

/// Whether a type name as a descriptor writes it, absolute or relative, is one of
/// `entries`, the map entries of the message around it.
fn names_one_of(type_name: &str, entries: &[String]) -> bool {
    entries.iter().any(|entry| {
        entry == type_name
            || !type_name.starts_with('.')
                && entry
                    .strip_suffix(type_name)
                    .is_some_and(|scope| scope.ends_with('.'))
    })
}

// ---------------------------------------------------------------------------
// Reading the lowered settings back

/// Whether `field` takes its default for absence although its file, lowered to proto2,
/// says otherwise. For proto3 the library knows.
pub(crate) fn implicit(field: &FieldDescriptor) -> bool {
    field.field_descriptor_proto().proto3_optional == Some(false)
}

/// Whether numbers `enumeration` does not declare are unknown fields. An enum in a proto2
/// file is closed and one in a proto3 file is open, unless an Editions file said which.
pub(crate) fn closed(enumeration: &EnumDescriptor) -> bool {
    match read::<EnumOptions>(enumeration.options()).features {
        Some(features) => features.enum_type == Some(CLOSED),
        None => enumeration.parent_file().file_descriptor_proto().syntax() != "proto3",
    }
}

/// Set before the JSON name of a field that shares it with an earlier one.
const SHARED: char = '\0';

/// The JSON name of `field` as its schema has it, and whether an earlier field has it too.
pub(crate) fn json_name(field: &FieldDescriptor) -> (&str, bool) {
    let lowered = field.json_name();
    let name = lowered.trim_start_matches(SHARED);
    (name, name.len() < lowered.len())
}

/// Whether `name` is the JSON name of two fields of `message`, or that of none, spelled as
/// this module writes the second.
pub(crate) fn ambiguous(message: &MessageDescriptor, name: &str) -> bool {
    name.starts_with(SHARED)
        || message.parent_file().syntax() == Syntax::Proto2
            && (message.get_field_by_json_name(&format!("{SHARED}{name}"))).is_some()
}

/// Why a message cannot be sent or read here, if it cannot.
pub(crate) fn uncovered(message: &MessageDescriptor) -> Option<&'static str> {
    if read::<MessageOptions>(message.options()).message_set_wire_format() {
        return Some("is a message set, whose encoding prost-reflect does not have");
    }
    withheld(&message.parent_file())
}

/// Why nothing `file` declares can be used, if so.
pub(crate) fn withheld(file: &FileDescriptor) -> Option<&'static str> {
    match read::<FileOptions>(file.options()).features?.json_format {
        Some(LATER_EDITION) => Some("is of an edition whose features this adapter does not know"),
        Some(INCOMPLETE) => Some("is in a file whose import the descriptor set does not have"),
        _ => None,
    }
}

/// The library keeps options as their bytes and has no name for `features`.
fn read<M: prost::Message + Default>(options: prost_reflect::DynamicMessage) -> M {
    M::decode(prost::Message::encode_to_vec(&options).as_slice()).unwrap_or_default()
}
