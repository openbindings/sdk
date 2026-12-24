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
//! What only a compiler enforces (naming style, symbol visibility, option imports) has no
//! part in a call. For `.proto` text [`crate::text_check`] enforces it, and for a finished
//! set nothing does (GRPC-D-09).
//!
//! Three more things the library refuses or misreads are settled on the way: fields that
//! share a JSON name ([`json_name`]), types nothing declares ([`crate::undeclared`]) and
//! message sets ([`uncovered`]).
use std::collections::{HashMap, HashSet};

use prost_reflect::{EnumDescriptor, FieldDescriptor, FileDescriptor, MessageDescriptor, Syntax};

use crate::{
    error::{Class, ResolveError},
    text_check,
};

pub(crate) const EDITION_PROTO2: i32 = 998;
pub(crate) const EDITION_PROTO3: i32 = 999;
pub(crate) const EDITION_2023: i32 = 1000;
pub(crate) const EDITION_2024: i32 = 1001;

const EXPLICIT: i32 = 1;
pub(crate) const IMPLICIT: i32 = 2;
pub(crate) const LEGACY_REQUIRED: i32 = 3;
pub(crate) const CLOSED: i32 = 2;
pub(crate) const PACKED: i32 = 1;
const EXPANDED: i32 = 2;
pub(crate) const DELIMITED: i32 = 2;
pub(crate) const JSON_ALLOW: i32 = 1;
pub(crate) const STYLE2024: i32 = 1;
const STYLE_LEGACY: i32 = 2;

/// In place of `json_format`, on what no method may reach: a file of a later edition, a
/// message that names a type nothing declares, one that has an extension number twice, and a
/// message set with an extension whose number the library cannot carry.
const LATER_EDITION: i32 = 0;
pub(crate) const INCOMPLETE: i32 = -1;
pub(crate) const SHARED_NUMBER: i32 = -2;
pub(crate) const HIGH_NUMBER: i32 = -3;
const MARKS: [i32; 3] = [INCOMPLETE, SHARED_NUMBER, HIGH_NUMBER];

pub(crate) const LABEL_REQUIRED: i32 = 2;
pub(crate) const LABEL_REPEATED: i32 = 3;
pub(crate) const TYPE_GROUP: i32 = 10;
pub(crate) const TYPE_MESSAGE: i32 = 11;

/// `google.protobuf.FileDescriptorSet`, and below it `descriptor.proto`'s messages with
/// what building a pool needs, and what [`crate::text_check`] looks at. Every member not
/// listed is dropped when a file is read.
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
    #[prost(string, repeated, tag = "15")]
    pub option_dependency: Vec<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct FileOptions {
    #[prost(int32, optional, tag = "9")]
    pub optimize_for: Option<i32>,
    #[prost(bool, optional, tag = "10")]
    pub java_multiple_files: Option<bool>,
    #[prost(bool, optional, tag = "16")]
    pub cc_generic_services: Option<bool>,
    #[prost(bool, optional, tag = "17")]
    pub java_generic_services: Option<bool>,
    #[prost(bool, optional, tag = "27")]
    pub java_string_check_utf8: Option<bool>,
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
    pub extension_range: Vec<ExtensionRange>,
    #[prost(message, repeated, tag = "8")]
    pub oneof_decl: Vec<Oneof>,
    #[prost(message, optional, tag = "7")]
    pub options: Option<MessageOptions>,
    #[prost(message, repeated, tag = "9")]
    pub reserved_range: Vec<prost_types::descriptor_proto::ReservedRange>,
    #[prost(string, repeated, tag = "10")]
    pub reserved_name: Vec<String>,
    #[prost(int32, optional, tag = "11")]
    pub visibility: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct ExtensionRange {
    #[prost(int32, optional, tag = "1")]
    pub start: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    pub end: Option<i32>,
    #[prost(message, optional, tag = "3")]
    pub options: Option<ExtensionRangeOptions>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct ExtensionRangeOptions {
    #[prost(message, repeated, tag = "2")]
    pub declaration: Vec<Declaration>,
    /// Absent, it is `UNVERIFIED`.
    #[prost(int32, optional, tag = "3")]
    pub verification: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct Declaration {
    #[prost(int32, optional, tag = "1")]
    pub number: Option<i32>,
    #[prost(string, optional, tag = "2")]
    pub full_name: Option<String>,
    #[prost(string, optional, tag = "3")]
    pub r#type: Option<String>,
    #[prost(bool, optional, tag = "5")]
    pub reserved: Option<bool>,
    #[prost(bool, optional, tag = "6")]
    pub repeated: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, prost::Message)]
pub(crate) struct MessageOptions {
    #[prost(bool, optional, tag = "1")]
    pub message_set_wire_format: Option<bool>,
    #[prost(bool, optional, tag = "7")]
    pub map_entry: Option<bool>,
    #[prost(bool, optional, tag = "11")]
    pub deprecated_legacy_json_field_conflicts: Option<bool>,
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
    #[prost(int32, optional, tag = "1")]
    pub ctype: Option<i32>,
    #[prost(bool, optional, tag = "2")]
    pub packed: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    pub lazy: Option<bool>,
    #[prost(int32, optional, tag = "6")]
    pub jstype: Option<i32>,
    #[prost(bool, optional, tag = "15")]
    pub unverified_lazy: Option<bool>,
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
    #[prost(int32, optional, tag = "6")]
    pub visibility: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct EnumOptions {
    #[prost(bool, optional, tag = "2")]
    pub allow_alias: Option<bool>,
    #[prost(bool, optional, tag = "6")]
    pub deprecated_legacy_json_field_conflicts: Option<bool>,
    #[prost(message, optional, tag = "7")]
    pub features: Option<Features>,
}

/// `google.protobuf.FeatureSet`: the features a run-time reader needs, then those that only
/// a compiler checks. Numbers rather than enums, so that a value of a later edition survives.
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
    #[prost(int32, optional, tag = "4")]
    pub utf8_validation: Option<i32>,
    #[prost(int32, optional, tag = "7")]
    pub enforce_naming_style: Option<i32>,
    #[prost(int32, optional, tag = "8")]
    pub default_symbol_visibility: Option<i32>,
}

impl Features {
    /// `edition_defaults` in `descriptor.proto`. An edition this adapter does not know is
    /// read by the last one it knows, so that the set builds, and marked for [`uncovered`].
    pub fn of_edition(edition: i32) -> Self {
        let features = |presence, open, packed, json| Self {
            field_presence: Some(presence),
            enum_type: Some(open),
            repeated_field_encoding: Some(packed),
            message_encoding: Some(1),
            json_format: Some(json),
            enforce_naming_style: Some(if edition >= EDITION_2024 {
                STYLE2024
            } else {
                STYLE_LEGACY
            }),
            ..Self::default()
        };
        match edition {
            EDITION_PROTO2 => features(1, CLOSED, 2, 2),
            EDITION_PROTO3 => features(IMPLICIT, 1, PACKED, JSON_ALLOW),
            _ => features(1, 1, PACKED, JSON_ALLOW),
        }
    }

    /// These features with what `own` states laid over them.
    pub fn with(self, own: Option<Self>) -> Result<Self, String> {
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
            utf8_validation: pick(own.utf8_validation, self.utf8_validation)?,
            enforce_naming_style: pick(own.enforce_naming_style, self.enforce_naming_style)?,
            default_symbol_visibility: pick(
                own.default_symbol_visibility,
                self.default_symbol_visibility,
            )?,
        })
    }
}

/// Rewrites an Editions file as proto2 with every setting explicit, and leaves the others
/// as they are but for the markers this module reads back.
///
/// In proto3 the library takes an enum's first value for the default, which is number 0
/// wherever it stands (GRPC-P-05). `not_from_zero` says that `file` has a field of an enum with
/// another first value, and has it read by features as well.
pub(crate) fn lower(file: &mut File, not_from_zero: bool) -> Result<(), ResolveError> {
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
    } else if file.syntax() == "proto3"
        && (not_from_zero || file.message_type.iter().any(shares_names))
    {
        // The library refuses the names in proto3 alone.
        file.syntax = Some("proto2".into());
        file.message_type.iter_mut().for_each(state_features);
        file.extension.iter_mut().for_each(state_field_features);
        Some(Features::of_edition(EDITION_PROTO3))
    } else {
        None
    };
    lower_elements(file, features).map_err(|why| invalid(why, file))?;
    if mark.is_some() {
        file.options = Some(FileOptions {
            features: Some(Features {
                json_format: mark,
                ..Features::default()
            }),
            ..FileOptions::default()
        });
    }
    Ok(())
}

/// Whether two fields of a message or of one in it have one JSON name, or names that differ
/// only in case and underscores.
fn shares_names(message: &Message) -> bool {
    let (mut names, mut json) = (HashSet::new(), HashSet::new());
    let plain = |name: &str| name.replace('_', "").to_ascii_lowercase();
    !(message.field.iter())
        .all(|field| names.insert(plain(field.name())) && json.insert(json_name_of(field)))
        || message.nested_type.iter().any(shares_names)
}

/// The JSON name a file states, or the one protoc would have written.
fn json_name_of(field: &Field) -> String {
    (field.json_name.clone()).unwrap_or_else(|| text_check::json_name(field.name()))
}

/// Says in features what proto3 says in other ways.
fn state_features(message: &mut Message) {
    let fields = message.field.iter_mut().chain(&mut message.extension);
    fields.for_each(state_field_features);
    message.nested_type.iter_mut().for_each(state_features);
}

fn state_field_features(field: &mut Field) {
    let options = field.options.get_or_insert_default();
    let packed = options.packed.take();
    let own = options.features.get_or_insert_default();
    own.repeated_field_encoding = packed.map(|packed| if packed { PACKED } else { EXPANDED });
    own.field_presence = None;
    if field.proto3_optional.take() == Some(true) {
        // Out of the oneof that stood for it.
        field.oneof_index = None;
        own.field_presence = Some(EXPLICIT);
    }
}

/// `None` stands for a file that is not an Editions file, where features mean nothing.
type Inherited = Option<Features>;

fn inherit(outer: Inherited, own: Option<Features>) -> Result<Inherited, String> {
    match outer {
        Some(outer) => outer.with(own).map(Some),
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
    for message in &mut file.message_type {
        lower_message(message, &scope, features)?;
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
fn lower_message(message: &mut Message, scope: &str, outer: Inherited) -> Result<(), String> {
    let options = message.options.get_or_insert_default();
    let (mark, own) = match options.features.take() {
        Some(mark) if (mark.json_format).is_some_and(|mark| MARKS.contains(&mark)) => {
            (Some(mark), None)
        }
        own => (None, own),
    };
    options.features = mark;
    let features = inherit(outer, own)?;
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
    // Two fields may have one JSON name (GRPC-D-09; in text [`crate::text_check`] refuses what
    // protoc does). The library refuses the whole set, so the later field is set apart.
    let mut json_names: HashMap<String, usize> = HashMap::new();
    for field in &mut message.field {
        let name = json_name_of(field);
        let earlier = json_names.entry(name.clone()).or_default();
        field.json_name = Some(match *earlier {
            0 => name,
            earlier => apart(earlier, &name),
        });
        *earlier += 1;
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
        lower_message(nested, &scope, features)?;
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
    // A tool may state the older way what Editions says in features, and then that holds.
    let repeated = field.label == Some(LABEL_REPEATED);
    if repeated {
        let packed = features.repeated_field_encoding == Some(PACKED);
        options.packed.get_or_insert(packed);
    }
    let message = [Some(TYPE_MESSAGE), Some(TYPE_GROUP)].contains(&field.r#type);
    if message
        && features.message_encoding == Some(DELIMITED)
        && !(repeated && names_one_of(field.type_name(), entries))
    {
        field.r#type = Some(TYPE_GROUP);
    }
    let singular = field.label != Some(LABEL_REPEATED)
        && field.label != Some(LABEL_REQUIRED)
        && !message
        && field.oneof_index.is_none();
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

const SHARED: char = '\0';

/// The JSON name written for a field that shares `name` with `earlier` fields.
fn apart(earlier: usize, name: &str) -> String {
    format!("{SHARED}{earlier}{SHARED}{name}")
}

/// The JSON name of `field` as its schema has it, and whether an earlier field has it too.
pub(crate) fn json_name(field: &FieldDescriptor) -> (&str, bool) {
    let lowered = field.json_name();
    let shared = (lowered.strip_prefix(SHARED)).and_then(|rest| rest.split_once(SHARED));
    shared.map_or((lowered, false), |(_, name)| (name, true))
}

/// Whether `name` is the JSON name of two fields of `message`, or that of none, spelled as
/// this module writes the second.
pub(crate) fn ambiguous(message: &MessageDescriptor, name: &str) -> bool {
    name.starts_with(SHARED)
        || message.parent_file().syntax() == Syntax::Proto2
            && (message.get_field_by_json_name(&apart(1, name))).is_some()
}

/// Why a message cannot be sent or read here, if it cannot.
pub(crate) fn uncovered(message: &MessageDescriptor) -> Option<(Class, &'static str)> {
    let features = read::<MessageOptions>(message.options()).features;
    let (class, why) = match features.and_then(|features| features.json_format) {
        Some(INCOMPLETE) => (
            Class::Unusable,
            "needs a type that nothing in the source's schema declares",
        ),
        Some(SHARED_NUMBER) => (
            Class::Unusable,
            "has one number for two extensions, or for an extension and a field",
        ),
        Some(HIGH_NUMBER) => (
            Class::NotSupported,
            "is a message set with an extension whose number is 1 or above 536870911, which \
             prost-reflect cannot carry",
        ),
        _ => return withheld(&message.parent_file()),
    };
    Some((class, why))
}

/// Why nothing `file` declares can be used, if so.
pub(crate) fn withheld(file: &FileDescriptor) -> Option<(Class, &'static str)> {
    let features = read::<FileOptions>(file.options()).features?;
    (features.json_format == Some(LATER_EDITION)).then_some((
        Class::Excluded,
        "is of an edition whose features this adapter does not know",
    ))
}

/// The library keeps options as their bytes and has no name for `features`.
fn read<M: prost::Message + Default>(options: prost_reflect::DynamicMessage) -> M {
    M::decode(prost::Message::encode_to_vec(&options).as_slice()).unwrap_or_default()
}
