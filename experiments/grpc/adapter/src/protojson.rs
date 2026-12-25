//! The ProtoJSON correspondence (GRPC-P-03, GRPC-P-05) between the SDK's exact JSON
//! values and dynamic protobuf messages, with no JSON text in either direction.
//!
//! Input reads the SDK value tree through a serde `Deserializer` into prost-reflect's
//! ProtoJSON parser under its default options: unknown fields refused, no alternate
//! coercions. Output feeds [`Printed`] straight into the SDK's native value builder.
//! The mapping's semantics (json_name, 64-bit integers as strings, enum names, omitted
//! defaults) are the printer's and parser's, not properties of any text.
//!
//! [`settle`] holds a message to what its schema says and the library does not know:
//! required fields, closed enums, and Editions fields without presence.
//!
//! Integral fields are the exception to "the parser's semantics": a value an integral
//! field (or an enum number) would receive must be an exact integer within that
//! field's range, and it reaches the parser only as that exact integer. The field type
//! comes from the descriptor ([`Slot`]). Float and double fields (and their wrappers)
//! are the other exception: a number, quoted or not, is read once at the field's own
//! width, never through binary64 first.
//!
//! A refusal says where: `child.lines[2].amount` ([`Misfit`]).
use std::{
    borrow::Cow, cell::RefCell, collections::HashSet, fmt, ops::RangeInclusive, sync::LazyLock,
};

use openbindings::{JsonKind, JsonLimits, JsonMember, JsonRef, JsonValue};
use prost::{Message as _, bytes::Bytes};
use prost_reflect::{
    Cardinality, DeserializeOptions, DynamicMessage, EnumDescriptor, FieldDescriptor, Kind, MapKey,
    MessageDescriptor, ReflectMessage as _, SerializeOptions, Syntax, Value,
};
use serde::{
    Serialize, Serializer,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
    forward_to_deserialize_any,
    ser::{self, SerializeMap as _, SerializeSeq as _},
};

use crate::{
    descriptor, editions,
    error::{Class, ValueError},
    wire,
};

// Implementation bound, matching protobuf's default parser recursion limit.
const MAX_NESTING: usize = 100;

/// Unmarshal one JSON value against `descriptor`.
pub(crate) fn message_from_json(
    descriptor: MessageDescriptor,
    value: JsonRef<'_>,
) -> Result<DynamicMessage, ValueError> {
    let slot = Slot::single(Kind::Message(descriptor.clone()));
    check_members(&slot, value, 0).map_err(|why| ValueError::new(why.to_string()))?;
    let mut message = DynamicMessage::deserialize_with_options(
        descriptor,
        ValueDe {
            value,
            depth: 0,
            slot,
        },
        &DeserializeOptions::new(),
    )
    .map_err(|why| ValueError::new(why.to_string()))?;
    settle(&mut message, Settle::Sent).map_err(ValueError::new)?;
    Ok(message)
}

/// Unmarshal one caller input value. Repeated member names are refused, as the
/// mapping's parsers refuse duplicate keys, rather than letting one occurrence win.
pub(crate) fn input_message(
    descriptor: &MessageDescriptor,
    value: &JsonValue,
) -> Result<DynamicMessage, ValueError> {
    if value.has_duplicate_names() {
        return Err(ValueError::new("an object repeats a member name"));
    }
    message_from_json(descriptor.clone(), value.view())
}

/// GRPC-P-33: the message a unary or server-streaming method sends for no input value has no
/// field set, and is refused where such a message is not valid.
pub(crate) fn no_input(descriptor: &MessageDescriptor) -> Result<DynamicMessage, ValueError> {
    if descriptor.full_name() == VALUE {
        return Err(ValueError::new("a google.protobuf.Value needs a value"));
    }
    let mut message = DynamicMessage::new(descriptor.clone());
    settle(&mut message, Settle::Sent).map_err(ValueError::new)?;
    Ok(message)
}

/// Decode one response message and render it as a caller-facing value.
pub(crate) fn json_from_message(
    descriptor: &MessageDescriptor,
    wire: Bytes,
) -> Result<JsonValue, ValueError> {
    let mut message = wire::decode(descriptor.clone(), wire).map_err(|error| {
        ValueError::new(format!(
            "response does not decode as {}: {error}",
            descriptor.full_name()
        ))
    })?;
    settle(&mut message, Settle::Received).map_err(ValueError::new)?;
    let trouble = Trouble::default();
    let printed = Printed(&message, &trouble);
    JsonValue::from_native_with_limits(&printed, JsonLimits::default()).map_err(|error| {
        let why = trouble.explain(&error);
        ValueError::new(format!("response has no JSON value: {why}"))
    })
}

// ---------------------------------------------------------------------------
// Where a value is refused

/// Why a value does not cross, and where in it. The place is written while the refusal goes
/// back up, so a value that crosses costs nothing.
#[derive(Debug, Default, PartialEq)]
struct Misfit {
    why: String,
    /// Innermost first.
    place: Vec<String>,
}

impl Misfit {
    fn unpaired() -> Self {
        Self::from("a string contains an unpaired UTF-16 surrogate".to_owned())
    }

    fn under(mut self, name: &str) -> Self {
        self.place.push(step(name));
        self
    }

    fn at(mut self, index: usize) -> Self {
        self.place.push(format!("[{index}]"));
        self
    }
}

/// A member name as a step of a place: `.name`, or `["a name"]` where that would be unclear.
fn step(name: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_-$@/".contains(&byte);
    if !name.is_empty() && name.bytes().all(plain) {
        format!(".{name}")
    } else {
        format!("[{name:?}]")
    }
}

impl From<String> for Misfit {
    fn from(why: String) -> Self {
        Self {
            why,
            place: Vec::new(),
        }
    }
}
impl fmt::Display for Misfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.why)?;
        let place: String = self.place.iter().rev().map(String::as_str).collect();
        match place.strip_prefix('.').unwrap_or(&place) {
            "" => Ok(()),
            place => write!(f, ", at {place}"),
        }
    }
}
impl std::error::Error for Misfit {}
impl de::Error for Misfit {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::from(message.to_string())
    }
}

/// Why a message has no JSON value, and where, noted here because the SDK's conversion keeps
/// neither.
#[derive(Default)]
struct Trouble(RefCell<Misfit>);

impl Trouble {
    fn say<E: ser::Error>(&self, why: impl fmt::Display) -> E {
        self.0.borrow_mut().why = why.to_string();
        E::custom("noted")
    }

    /// Notes that what `printed` refuses is under `step`.
    fn within<T, E>(&self, printed: Result<T, E>, step: impl FnOnce() -> String) -> Result<T, E> {
        if printed.is_err() {
            self.0.borrow_mut().place.push(step());
        }
        printed
    }

    /// What was noted. Only a limit of the conversion itself is refused without a note.
    fn explain(&self, error: &impl fmt::Display) -> Misfit {
        let mut noted = self.0.take();
        if noted.why.is_empty() {
            noted.why = error.to_string();
        }
        noted
    }
}

// ---------------------------------------------------------------------------
// What the schema says and the library does not know

/// Which message [`settle`] is given.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Settle {
    Sent,
    /// The payload of an `Any` to send. Required fields are not checked in one.
    Packed,
    Received,
    /// The payload of a received `Any`.
    Unpacked,
}

/// What an `Any` with nothing in it is read as, because the library reads none without
/// `@type`. The type is one every pool has.
const NOTHING: &str = "\0/google.protobuf.SourceContext";

/// Refuses a message that misses a required field, as protobuf's parsers and serializers
/// do. Clears an Editions field without presence that holds its default, which would
/// otherwise be sent and shown. Recursion is bounded by the depth a message is read at.
fn settle(message: &mut DynamicMessage, side: Settle) -> Result<(), String> {
    let descriptor = message.descriptor();
    if matches!(side, Settle::Packed | Settle::Unpacked) {
        covered(descriptor.full_name(), editions::uncovered(&descriptor))?;
    }
    if descriptor.full_name() == ANY && matches!(side, Settle::Sent | Settle::Packed) {
        return settle_payload(message);
    }
    let mut unset: Vec<FieldDescriptor> = Vec::new();
    for (field, value) in message.fields_mut() {
        settle_value(&field.kind(), value, side)?;
        if editions::implicit(&field) && is_zero(value) {
            unset.push(field);
        }
    }
    for field in unset {
        message.clear_field(&field);
    }
    for (extension, value) in message.extensions_mut() {
        settle_value(&extension.kind(), value, side)?;
    }
    if matches!(side, Settle::Sent | Settle::Packed) {
        wire::form_items(message)?;
    } else if message.unknown_fields().any(|field| wire::number(field).1) {
        // Left out if nothing declares it, as other unknown fields are (GRPC-P-43).
        covered(descriptor.full_name(), editions::uncovered(&descriptor))?;
    }
    // No proto3 field is required, and most messages are proto3.
    if matches!(side, Settle::Sent | Settle::Received)
        && descriptor.parent_file().syntax() != Syntax::Proto3
    {
        let missing = (descriptor.fields()).find(|field| {
            field.cardinality() == Cardinality::Required && !message.has_field(field)
        });
        if let Some(field) = missing {
            return Err(format!("{} is required and not set", field.full_name()));
        }
    }
    Ok(())
}

/// The payload was encoded before anything here saw it.
fn settle_payload(any: &mut DynamicMessage) -> Result<(), String> {
    let raw: prost_types::Any = any.transcode_to().map_err(|error| error.to_string())?;
    if raw.type_url.is_empty() && raw.value.is_empty() {
        return Ok(());
    }
    if raw.type_url == NOTHING {
        any.clear_field_by_number(1);
        any.clear_field_by_number(2);
        return Ok(());
    }
    let mut payload = payload(any, &raw)?;
    settle(&mut payload, Settle::Packed)?;
    any.set_field_by_number(2, Value::Bytes(payload.encode_to_vec().into()));
    Ok(())
}

/// What an `Any` holds, read in the pool the `Any` belongs to.
fn payload(any: &DynamicMessage, raw: &prost_types::Any) -> Result<DynamicMessage, String> {
    let descriptor = (raw.type_url.rsplit_once('/'))
        .and_then(|(_, name)| any.descriptor().parent_pool().get_message_by_name(name))
        .ok_or_else(|| {
            format!(
                "an Any names {:?}, which the schema does not have",
                raw.type_url
            )
        })?;
    wire::decode(descriptor, raw.value.clone().into())
}

fn covered(name: &str, why_not: Option<(Class, &str)>) -> Result<(), String> {
    why_not.map_or(Ok(()), |(_, why)| Err(format!("{name} {why}")))
}

fn settle_value(kind: &Kind, value: &mut Value, side: Settle) -> Result<(), String> {
    if let Kind::Enum(declaring) = kind
        && matches!(side, Settle::Packed | Settle::Unpacked)
    {
        covered(
            declaring.full_name(),
            editions::withheld(&declaring.parent_file()),
        )?;
    }
    match value {
        Value::Message(message) => settle(message, side),
        Value::List(list) => (list.iter_mut().filter_map(Value::as_message_mut))
            .try_for_each(|message| settle(message, side)),
        Value::Map(map) => (map.values_mut().filter_map(Value::as_message_mut))
            .try_for_each(|message| settle(message, side)),
        _ => Ok(()),
    }
}

/// The default an absent field without presence reads as.
fn is_zero(value: &Value) -> bool {
    match value {
        Value::Bool(value) => !value,
        Value::I32(value) | Value::EnumNumber(value) => *value == 0,
        Value::I64(value) => *value == 0,
        Value::U32(value) => *value == 0,
        Value::U64(value) => *value == 0,
        Value::F32(value) => value.to_bits() == 0,
        Value::F64(value) => value.to_bits() == 0,
        Value::String(value) => value.is_empty(),
        Value::Bytes(value) => value.is_empty(),
        Value::Message(_) | Value::List(_) | Value::Map(_) => false,
    }
}

// ---------------------------------------------------------------------------
// The printer

const ANY: &str = "google.protobuf.Any";
const VALUE: &str = "google.protobuf.Value";
const NULL_VALUE: &str = "google.protobuf.NullValue";
const EMPTY: &str = "google.protobuf.Empty";
static EMPTY_VALUE: LazyLock<JsonValue> =
    LazyLock::new(|| JsonValue::parse(r#"{"value":{}}"#).expect("JSON"));

/// A settled message in its JSON form. The library's own printer is used for the types it
/// has a text form for. It is not used for the rest because it hands the SDK a wrapper's NaN
/// as a number, and prints a `Value` with nothing set as null.
struct Printed<'m>(&'m DynamicMessage, &'m Trouble);

impl Serialize for Printed<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(message, trouble) = *self;
        match message.descriptor().full_name() {
            name @ ("google.protobuf.Timestamp" | "google.protobuf.Duration") => {
                let raw: prost_types::Duration =
                    message.transcode_to().map_err(|error| trouble.say(error))?;
                // The range `timestamp.proto` and `duration.proto` give.
                let range = match name {
                    "google.protobuf.Timestamp" => -62_135_596_800..=253_402_300_799,
                    _ => -315_576_000_000..=315_576_000_000,
                };
                if !range.contains(&raw.seconds) {
                    return Err(trouble.say(format_args!(
                        "a {name} of {} seconds is outside its range",
                        raw.seconds
                    )));
                }
                // The library prints other nanoseconds as another time.
                let fits = match (name, raw.seconds.signum()) {
                    ("google.protobuf.Duration", 0) => -999_999_999..=999_999_999,
                    ("google.protobuf.Duration", -1) => -999_999_999..=0,
                    _ => 0..=999_999_999,
                };
                if !fits.contains(&raw.nanos) {
                    return Err(trouble.say(format_args!(
                        "a {name} has {} seconds and {} nanoseconds",
                        raw.seconds, raw.nanos
                    )));
                }
                message.serialize_with_options(serializer, &SerializeOptions::new())
            }
            "google.protobuf.FieldMask" => {
                let mask: prost_types::FieldMask =
                    message.transcode_to().map_err(|error| trouble.say(error))?;
                if let Some(path) = mask.paths.iter().find(|path| !comes_back(path)) {
                    return Err(
                        trouble.say(format_args!("the FieldMask path {path:?} has no JSON form"))
                    );
                }
                message.serialize_with_options(serializer, &SerializeOptions::new())
            }
            ANY => print_any(message, trouble, serializer),
            VALUE => match message.fields().next() {
                None => Err(trouble.say("a google.protobuf.Value has no kind set")),
                Some((_, Value::F64(number))) if !number.is_finite() => {
                    Err(trouble.say(format_args!(
                        "a google.protobuf.Value is {number}, which JSON has no number for"
                    )))
                }
                Some((field, value)) => {
                    PrintedValue(value, &field.kind(), trouble).serialize(serializer)
                }
            },
            name if is_bare(name) => {
                let descriptor = message.descriptor();
                let (field, value) = (descriptor.get_field(1))
                    .and_then(|field| Some((field.kind(), message.get_field_by_number(1)?)))
                    .ok_or_else(|| trouble.say(format_args!("{name} has no field 1")))?;
                PrintedValue(&value, &field, trouble).serialize(serializer)
            }
            _ => {
                let mut members = serializer.serialize_map(None)?;
                print_fields(message, trouble, &mut members)?;
                members.end()
            }
        }
    }
}

/// GRPC-P-64: whether `path` is names of ASCII letters, digits and underscores, joined by dots,
/// or `*`, which stands for every field.
fn is_path(path: &str) -> bool {
    path == "*"
        || path.split('.').all(|name| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// GRPC-P-64: whether a path has a JSON form, so that its change of case comes back: an
/// underscore goes only before a small letter, and nothing is a capital.
fn comes_back(path: &str) -> bool {
    let mut after = path.split('_').skip(1);
    is_path(path)
        && !path.bytes().any(|byte| byte.is_ascii_uppercase())
        && after.all(|rest| rest.starts_with(|first: char| first.is_ascii_lowercase()))
}

/// The types with a JSON form of their own, which an `Any` carries in a `value` member. The
/// JSON guide counts `Empty` as one without.
fn has_own_form(name: &str) -> bool {
    is_bare(name)
        || matches!(
            name,
            ANY | VALUE
                | "google.protobuf.Timestamp"
                | "google.protobuf.Duration"
                | "google.protobuf.FieldMask"
        )
}

/// The well-known types whose JSON form is that of their one field.
fn is_bare(name: &str) -> bool {
    (name.strip_prefix("google.protobuf.")).is_some_and(|name| {
        matches!(
            name,
            "Struct"
                | "ListValue"
                | "BoolValue"
                | "StringValue"
                | "BytesValue"
                | "FloatValue"
                | "DoubleValue"
                | "Int32Value"
                | "Int64Value"
                | "UInt32Value"
                | "UInt64Value"
        )
    })
}

fn print_fields<M: serde::ser::SerializeMap>(
    message: &DynamicMessage,
    trouble: &Trouble,
    members: &mut M,
) -> Result<(), M::Error> {
    for (field, value) in message.fields() {
        let (name, shared) = editions::json_name(&field);
        let namesakes =
            || (message.fields()).filter(|(other, _)| editions::json_name(other).0 == name);
        if shared && namesakes().count() > 1 {
            return Err(trouble.say(format_args!(
                "two fields of {} have the JSON name {name:?}",
                message.descriptor().full_name()
            )));
        }
        let printed = members.serialize_entry(name, &PrintedValue(value, &field.kind(), trouble));
        trouble.within(printed, || step(name))?;
    }
    // The library takes negative zero for the default. On the wire it is not (GRPC-P-45).
    for field in message.descriptor().fields() {
        let negative_zero = || match *message.get_field(&field) {
            Value::F32(value) => value.to_bits() == (-0f32).to_bits(),
            Value::F64(value) => value.to_bits() == (-0f64).to_bits(),
            _ => false,
        };
        if matches!(field.kind(), Kind::Float | Kind::Double)
            && !field.supports_presence()
            && negative_zero()
        {
            members.serialize_entry(editions::json_name(&field).0, &0)?;
        }
    }
    for (extension, value) in message.extensions() {
        let name = extension.json_name();
        let printed =
            members.serialize_entry(name, &PrintedValue(value, &extension.kind(), trouble));
        trouble.within(printed, || step(name))?;
    }
    Ok(())
}

/// The SDK's own limit on nested values bounds an `Any` within an `Any`.
fn print_any<S: Serializer>(
    any: &DynamicMessage,
    trouble: &Trouble,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let raw: prost_types::Any = any.transcode_to().map_err(|error| trouble.say(error))?;
    if raw.type_url.is_empty() && raw.value.is_empty() {
        return serializer.serialize_map(Some(0))?.end();
    }
    let mut payload = payload(any, &raw).map_err(|why| trouble.say(why))?;
    settle(&mut payload, Settle::Unpacked).map_err(|why| trouble.say(why))?;
    let mut members = serializer.serialize_map(None)?;
    members.serialize_entry("@type", &raw.type_url)?;
    let descriptor = payload.descriptor();
    if has_own_form(descriptor.full_name()) {
        let printed = members.serialize_entry("value", &Printed(&payload, trouble));
        trouble.within(printed, || step("value"))?;
    } else {
        print_fields(&payload, trouble, &mut members)?;
    }
    members.end()
}

/// One value of a field, an element or a map entry, with the kind that says how it reads.
struct PrintedValue<'v>(&'v Value, &'v Kind, &'v Trouble);

impl Serialize for PrintedValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(value, kind, trouble) = *self;
        match value {
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::I32(value) => serializer.serialize_i32(*value),
            Value::U32(value) => serializer.serialize_u32(*value),
            Value::I64(value) => serializer.collect_str(value),
            Value::U64(value) => serializer.collect_str(value),
            Value::F32(value) if value.is_finite() => serializer.serialize_f32(*value),
            Value::F64(value) if value.is_finite() => serializer.serialize_f64(*value),
            Value::F32(value) => serializer.serialize_str(not_finite(f64::from(*value))),
            Value::F64(value) => serializer.serialize_str(not_finite(*value)),
            Value::String(value) => serializer.serialize_str(value),
            // As the library prints `google.protobuf.BytesValue`: a base64 string.
            Value::Bytes(value) => (value.transcode_to_dynamic())
                .serialize_with_options(serializer, &SerializeOptions::new()),
            Value::EnumNumber(number) => match kind {
                Kind::Enum(declaring) if declaring.full_name() == NULL_VALUE => {
                    serializer.serialize_none()
                }
                Kind::Enum(declaring) => match declaring.get_value(*number) {
                    Some(value) => serializer.serialize_str(value.name()),
                    None => serializer.serialize_i32(*number),
                },
                _ => serializer.serialize_i32(*number),
            },
            Value::Message(message) => Printed(message, trouble).serialize(serializer),
            Value::List(list) => {
                let mut elements = serializer.serialize_seq(Some(list.len()))?;
                for (index, value) in list.iter().enumerate() {
                    let printed = elements.serialize_element(&PrintedValue(value, kind, trouble));
                    trouble.within(printed, || format!("[{index}]"))?;
                }
                elements.end()
            }
            Value::Map(map) => {
                let Kind::Message(entry) = kind else {
                    return Err(trouble.say("a map field without an entry type"));
                };
                let kind = entry.map_entry_value_field().kind();
                let mut members = serializer.serialize_map(Some(map.len()))?;
                for (key, value) in map {
                    let key = map_key(key);
                    let printed =
                        members.serialize_entry(&key, &PrintedValue(value, &kind, trouble));
                    trouble.within(printed, || step(&key))?;
                }
                members.end()
            }
        }
    }
}

fn map_key(key: &MapKey) -> Cow<'_, str> {
    match key {
        MapKey::Bool(key) => key.to_string().into(),
        MapKey::I32(key) => key.to_string().into(),
        MapKey::I64(key) => key.to_string().into(),
        MapKey::U32(key) => key.to_string().into(),
        MapKey::U64(key) => key.to_string().into(),
        MapKey::String(key) => key.into(),
    }
}

fn not_finite(value: f64) -> &'static str {
    if value.is_nan() {
        "NaN"
    } else if value > 0.0 {
        "Infinity"
    } else {
        "-Infinity"
    }
}

// ---------------------------------------------------------------------------
// Integral fields

/// The integral protobuf types, by the range of their values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Integral {
    I32,
    U32,
    I64,
    U64,
}

impl Integral {
    fn of(kind: &Kind) -> Option<Self> {
        Some(match kind {
            Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => Self::I32,
            Kind::Uint32 | Kind::Fixed32 => Self::U32,
            Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => Self::I64,
            Kind::Uint64 | Kind::Fixed64 => Self::U64,
            _ => return None,
        })
    }
    /// The integral wrappers, whose ProtoJSON form is the bare wrapped value.
    fn wrapped_by(message: &MessageDescriptor) -> Option<Self> {
        Some(match message.full_name() {
            "google.protobuf.Int32Value" => Self::I32,
            "google.protobuf.UInt32Value" => Self::U32,
            "google.protobuf.Int64Value" => Self::I64,
            "google.protobuf.UInt64Value" => Self::U64,
            _ => return None,
        })
    }
    fn range(self) -> RangeInclusive<i128> {
        match self {
            Self::I32 => i128::from(i32::MIN)..=i128::from(i32::MAX),
            Self::U32 => 0..=i128::from(u32::MAX),
            Self::I64 => i128::from(i64::MIN)..=i128::from(i64::MAX),
            Self::U64 => 0..=i128::from(u64::MAX),
        }
    }
    fn admits(self, n: i128) -> Result<i128, Inexact> {
        if self.range().contains(&n) {
            Ok(n)
        } else {
            Err(Inexact::Range)
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::I32 => "int32",
            Self::U32 => "uint32",
            Self::I64 => "int64",
            Self::U64 => "uint64",
        }
    }
}

/// The floating-point protobuf types, by width: binary32 (`float`) and binary64
/// (`double`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Width {
    F32,
    F64,
}

impl Width {
    /// The floating-point wrappers, whose ProtoJSON form is the bare wrapped value.
    fn wrapped_by(message: &MessageDescriptor) -> Option<Self> {
        Some(match message.full_name() {
            "google.protobuf.FloatValue" => Self::F32,
            "google.protobuf.DoubleValue" => Self::F64,
            _ => return None,
        })
    }
}

/// What the descriptor says a JSON value at one position is read as. Derived the way
/// the parser resolves members (json_name, then proto name, then `[extension]`), so
/// that both walks below agree with it. `Opaque` claims nothing and is always safe.
#[derive(Clone)]
enum Slot {
    Opaque,
    Integer(Integral),
    /// An enum: a JSON number is its int32 number; a string is a name, not read here.
    Enum(EnumDescriptor),
    /// A float or double: a number, quoted or not, is read at this width.
    Real(Width),
    Message(MessageDescriptor),
    List(Box<Slot>),
    /// An integral key type, if any, and the value slot.
    Map(Option<Integral>, Box<Slot>),
    /// An object whose `value` member is read in the boxed slot: an `Any` carrying a type with
    /// a JSON form of its own. Its other members claim nothing.
    Carrier(Box<Slot>),
}

impl Slot {
    fn field(kind: Kind, list: bool, map: bool) -> Self {
        if map && let Kind::Message(entry) = &kind {
            let key = Integral::of(&entry.map_entry_key_field().kind());
            let value = Self::single(entry.map_entry_value_field().kind());
            return Self::Map(key, Box::new(value));
        }
        let single = Self::single(kind);
        if list {
            Self::List(Box::new(single))
        } else {
            single
        }
    }

    fn single(kind: Kind) -> Self {
        match kind {
            // Free-form JSON: numbers there are doubles, and member names are data.
            Kind::Message(message)
                if matches!(
                    message.full_name(),
                    "google.protobuf.Struct"
                        | "google.protobuf.Value"
                        | "google.protobuf.ListValue"
                ) =>
            {
                Self::Opaque
            }
            Kind::Message(message) => Self::Message(message),
            Kind::Enum(declaring) => Self::Enum(declaring),
            Kind::Float => Self::Real(Width::F32),
            Kind::Double => Self::Real(Width::F64),
            other => Integral::of(&other).map_or(Self::Opaque, Self::Integer),
        }
    }

    /// The slot the members of `object`, an object read in this slot, resolve in. An
    /// `Any` resolves in the message its `@type` names in the descriptor's own pool,
    /// whatever the members' order: its fields inline, or what `value`
    /// carries, read as it is outside an `Any`. Unresolved, the parser refuses it.
    fn object(&self, object: JsonRef<'_>) -> Self {
        let Self::Message(message) = self else {
            return self.clone();
        };
        if message.full_name() != ANY {
            return self.clone();
        }
        let embedded = (object.get("@type").and_then(JsonRef::as_str)).and_then(|url| {
            message
                .parent_pool()
                .get_message_by_name(url.rsplit_once('/')?.1)
        });
        match embedded {
            Some(inner) if has_own_form(inner.full_name()) => {
                Self::Carrier(Box::new(Self::single(Kind::Message(inner))))
            }
            // `@type` is no field name.
            Some(inner) => Self::Message(inner),
            None => Self::Opaque,
        }
    }

    /// The slot of member `name` of an object whose members resolve in this slot.
    fn member(&self, name: &str) -> Self {
        match self {
            Self::Message(message) => {
                if let Some(field) = declared_field(message, name) {
                    Self::field(field.kind(), field.is_list(), field.is_map())
                } else if let Some(extension) = message.get_extension_by_json_name(name) {
                    Self::field(extension.kind(), extension.is_list(), extension.is_map())
                } else {
                    Self::Opaque
                }
            }
            Self::Map(_, value) => (**value).clone(),
            Self::Carrier(carried) if name == "value" => (**carried).clone(),
            _ => Self::Opaque,
        }
    }

    fn element(&self) -> Self {
        match self {
            Self::List(element) => (**element).clone(),
            _ => Self::Opaque,
        }
    }

    fn key(&self) -> Option<Integral> {
        match self {
            Self::Map(key, _) => *key,
            _ => None,
        }
    }

    /// The integral type a number or string in this slot is read as.
    fn scalar(&self) -> Option<Integral> {
        match self {
            Self::Integer(integral) => Some(*integral),
            Self::Message(message) => Integral::wrapped_by(message),
            _ => None,
        }
    }

    /// The width a number token in this slot is read at.
    fn width(&self) -> Option<Width> {
        match self {
            Self::Real(width) => Some(*width),
            Self::Message(message) => Width::wrapped_by(message),
            _ => None,
        }
    }
}

/// The field a member name stands for: its JSON name, then its name in the schema.
fn declared_field(message: &MessageDescriptor, name: &str) -> Option<FieldDescriptor> {
    (message.get_field_by_json_name(name)).or_else(|| message.get_field_by_name(name))
}

/// Whether null is a value of the field rather than its absence (GRPC-P-34).
fn takes_null(field: &FieldDescriptor) -> bool {
    match field.kind() {
        _ if field.is_list() => false,
        Kind::Message(message) => message.full_name() == VALUE,
        Kind::Enum(declaring) => declaring.full_name() == NULL_VALUE,
        _ => false,
    }
}

/// Why a value has no exact image in an integral field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inexact {
    /// A string that is not a JSON number numeral.
    Malformed,
    Fraction,
    Range,
}

fn refusal(subject: impl fmt::Display, why: Inexact) -> String {
    let reason = match why {
        Inexact::Malformed => "the string is not a JSON integer numeral",
        Inexact::Fraction => "the value is not an integer",
        Inexact::Range => "the value is outside its range",
    };
    format!("{subject}: {reason}")
}

/// The exact integer a number token or quoted numeral denotes; `None` for other
/// values, which the parser reads (or refuses) on its own. Tokens use the SDK's
/// exact decimal accessors, so `7.0`, `7e0` and `-0` are integers and `1e400` is
/// out of range without being expanded.
fn exact_value(value: JsonRef<'_>) -> Option<Result<i128, Inexact>> {
    match value.kind() {
        JsonKind::Number => {
            let number = value.as_number().expect("number token");
            Some(if number.is_integer() {
                (number.to_u64().map(i128::from))
                    .or_else(|| number.to_i64().map(i128::from))
                    .ok_or(Inexact::Range)
            } else {
                Err(Inexact::Fraction)
            })
        }
        // An unpaired surrogate is refused when the string is read.
        JsonKind::String => value.as_str().map(|text| exact_numeral(&text)),
        _ => None,
    }
}

/// GRPC-P-35: the integer a map key spells: decimal digits, and before them a sign if the type
/// has one.
fn map_key_number(integral: Integral, text: &str) -> Result<i128, Inexact> {
    let signed = *integral.range().start() < 0;
    let sign = |first: char| signed && matches!(first, '-' | '+');
    let digits = text.strip_prefix(sign).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Inexact::Malformed);
    }
    (text.parse().map_err(|_| Inexact::Range)).and_then(|n| integral.admits(n))
}

fn exact_in(integral: Integral, value: JsonRef<'_>) -> Option<Result<i128, Inexact>> {
    exact_value(value).map(|exact| exact.and_then(|n| integral.admits(n)))
}

/// Past this, an exponent decides the same way however large it is: a nonzero value
/// is out of range (positive) or fractional (negative) for any string length.
const EXPONENT_CAP: i128 = 1 << 64;

/// The exact integer a quoted numeral spells, under the JSON number grammar
/// (`"7"`, `"-7"`, `"7.0"`, `"7e0"`, `"0.7E+1"`), in one bounded pass. Nothing is
/// expanded: more than 20 integral places is outside every integral range.
fn exact_numeral(text: &str) -> Result<i128, Inexact> {
    let bytes = text.as_bytes();
    let digits_from = |at: usize| {
        at + bytes[at..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    };
    let negative = bytes.first() == Some(&b'-');
    let start = usize::from(negative);
    let mut at = digits_from(start);
    let whole = &bytes[start..at];
    if whole.is_empty() || (whole.len() > 1 && whole[0] == b'0') {
        return Err(Inexact::Malformed);
    }
    let mut fraction: &[u8] = &[];
    if bytes.get(at) == Some(&b'.') {
        let end = digits_from(at + 1);
        fraction = &bytes[at + 1..end];
        if fraction.is_empty() {
            return Err(Inexact::Malformed);
        }
        at = end;
    }
    let mut exponent: i128 = 0;
    if let Some(b'e' | b'E') = bytes.get(at) {
        at += 1;
        let negative_exponent = bytes.get(at) == Some(&b'-');
        if let Some(b'-' | b'+') = bytes.get(at) {
            at += 1;
        }
        let end = digits_from(at);
        if end == at {
            return Err(Inexact::Malformed);
        }
        for &digit in &bytes[at..end] {
            exponent = (exponent * 10 + i128::from(digit - b'0')).min(EXPONENT_CAP);
        }
        if negative_exponent {
            exponent = -exponent;
        }
        at = end;
    }
    if at != bytes.len() {
        return Err(Inexact::Malformed);
    }
    let digits = || whole.iter().chain(fraction);
    let total = whole.len() + fraction.len();
    let leading = digits().take_while(|digit| **digit == b'0').count();
    if leading == total {
        return Ok(0);
    }
    let trailing = digits().rev().take_while(|digit| **digit == b'0').count();
    let significant = total - leading - trailing;
    // The value is the significant digits scaled by 10^scale; they end in nonzero.
    let scale = exponent - fraction.len() as i128 + trailing as i128;
    if scale < 0 {
        return Err(Inexact::Fraction);
    }
    if significant as i128 + scale > 20 {
        return Err(Inexact::Range);
    }
    let magnitude = (digits().skip(leading).take(significant))
        .fold(0i128, |n, digit| n * 10 + i128::from(digit - b'0'))
        * 10i128.pow(scale as u32);
    Ok(if negative { -magnitude } else { magnitude })
}

/// Refuse, before anything is read into a message, every value an integral position
/// would receive inexactly: fractional, out of range, or a malformed quoted numeral,
/// in singular, repeated, map-value and map-key positions, integral wrappers, enum
/// numbers, and messages embedded in `Any` ([`Slot::object`]). Integral map keys that
/// name the same integer twice are refused as well, since one would silently replace
/// the other. For the same reason a field given under both its names is refused; a null
/// that leaves it unset does not count (GRPC-P-35). So is a number a closed enum does not
/// declare (GRPC-P-36). `depth` counts the containers around `value`: one too deep is refused
/// when it is read, and not looked into here.
fn check_members(slot: &Slot, value: JsonRef<'_>, depth: usize) -> Result<(), Misfit> {
    if let Some(integral) = slot.scalar()
        && let Some(Err(why)) = exact_in(integral, value)
    {
        return Err(refusal(format_args!("{} field", integral.name()), why).into());
    }
    match (slot, value.kind()) {
        (Slot::Enum(declaring), JsonKind::Number) => match exact_in(Integral::I32, value) {
            Some(Err(why)) => return Err(refusal("enum field", why).into()),
            Some(Ok(number)) => {
                let declared =
                    i32::try_from(number).is_ok_and(|number| declaring.get_value(number).is_some());
                if !declared && editions::closed(declaring) {
                    return Err(format!(
                        "{} is closed and does not declare {number}",
                        declaring.full_name()
                    )
                    .into());
                }
            }
            None => {}
        },
        (Slot::Message(_) | Slot::Map(..), JsonKind::Object) if depth < MAX_NESTING => {
            let object = slot.object(value);
            let mut keys = HashSet::new();
            let mut fields = HashSet::new();
            for JsonMember { name, value } in value.members().expect("object members") {
                let Some(name) = name.as_str() else { continue };
                if let Some(integral) = object.key() {
                    let key = map_key_number(integral, &name).map_err(|why| {
                        let what = format_args!("{} map key", integral.name());
                        Misfit::from(refusal(what, why)).under(&name)
                    })?;
                    if !keys.insert(key) {
                        return Err(format!("two {} map keys name {key}", integral.name()).into());
                    }
                }
                if let Slot::Message(message) = &object
                    && editions::ambiguous(message, &name)
                {
                    return Err(
                        format!("{name:?} names no one field of {}", message.full_name()).into(),
                    );
                }
                if let Slot::Message(message) = &object
                    && let Some(field) = declared_field(message, &name)
                    && (value.kind() != JsonKind::Null || takes_null(&field))
                    && !fields.insert(field.number())
                {
                    return Err(format!("{} is given twice", field.full_name()).into());
                }
                match object.member(&name) {
                    Slot::Opaque => {}
                    member => {
                        check_members(&member, value, depth + 1).map_err(|why| why.under(&name))?
                    }
                }
            }
        }
        (Slot::Message(message), JsonKind::String) => {
            if let Some(text) = value.as_str() {
                check_text(message.full_name(), &text)?;
            }
        }
        (Slot::List(element), JsonKind::Array)
            if depth < MAX_NESTING && !matches!(**element, Slot::Opaque) =>
        {
            let elements = value.elements().expect("array elements");
            for (index, value) in elements.enumerate() {
                check_members(element, value, depth + 1).map_err(|why| why.at(index))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// What the library changes on the way instead of refusing it: digits below a nanosecond, a leap
/// second, which a `Timestamp` cannot hold, and `FieldMask` paths that are empty or in the wrong
/// case (GRPC-P-64).
fn check_text(name: &str, text: &str) -> Result<(), String> {
    match name {
        "google.protobuf.Timestamp" | "google.protobuf.Duration" => {
            let fraction = text.split_once('.').map_or("", |(_, fraction)| fraction);
            if fraction.bytes().take_while(u8::is_ascii_digit).count() > 9 {
                return Err(format!("{text:?} is finer than a nanosecond"));
            }
            // `1972-06-30T23:59:60Z`
            if name == "google.protobuf.Timestamp" && text.get(16..19) == Some(":60") {
                return Err(format!("{text:?} is a leap second"));
            }
        }
        "google.protobuf.FieldMask" if !text.is_empty() && !text.split(',').all(is_path) => {
            return Err(format!("{text:?} is no list of FieldMask paths"));
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The deserializer

#[derive(Clone)]
struct ValueDe<'a> {
    value: JsonRef<'a>,
    depth: usize,
    slot: Slot,
}

impl ValueDe<'_> {
    /// GRPC-P-39: an object without members is an `Any` with nothing in it.
    fn is_empty_any(&self) -> bool {
        matches!(&self.slot, Slot::Message(message) if message.full_name() == ANY)
            && (self.value.members()).is_some_and(|mut members| members.next().is_none())
    }

    /// An `Any` with `@type` first, since the library sets aside what comes before it, and with
    /// it the place of a refusal in it. The library wants a `value` for `Empty`, which has none.
    fn any<'de, V: Visitor<'de>>(self, slot: Slot, visitor: V) -> Result<V::Value, Misfit> {
        let members = || self.value.members().expect("object members");
        let is_type =
            |member: &JsonMember<'_>| member.name.as_str().is_some_and(|name| name == "@type");
        let empty = matches!(&slot, Slot::Message(of) if of.full_name() == EMPTY);
        if empty && let Some(other) = members().find(|member| !is_type(member)) {
            return Err(format!("{EMPTY} has no field {}", other.name.text()).into());
        }
        let absent = empty.then(|| EMPTY_VALUE.view().members().expect("an object"));
        visitor.visit_map(Members {
            members: (members().filter(is_type))
                .chain(members().filter(|member| !is_type(member)))
                .chain(absent.into_iter().flatten()),
            value: None,
            depth: self.nested()?,
            slot,
        })
    }

    fn nested(&self) -> Result<usize, Misfit> {
        let depth = self.depth + 1;
        if depth > MAX_NESTING {
            return Err(Misfit::from(format!(
                "value nests more than {MAX_NESTING} containers"
            )));
        }
        Ok(depth)
    }
}

impl<'de> de::Deserializer<'de> for ValueDe<'_> {
    type Error = Misfit;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Misfit> {
        let value = self.value;
        // In an integral position a number or quoted numeral crosses as its exact
        // integer, never as binary64 or as text the parser would read again. So does
        // an enum number (`-0` as 0); an enum string is a name.
        let integral = match (&self.slot, value.kind()) {
            (Slot::Enum(_), JsonKind::Number) => Some(Integral::I32),
            _ => self.slot.scalar(),
        };
        if let Some(integral) = integral {
            match exact_in(integral, value) {
                // The library reads the one name of `NullValue` and null, and no number.
                Some(Ok(0)) if matches!(&self.slot, Slot::Enum(of) if of.full_name() == NULL_VALUE) =>
                {
                    return visitor.visit_unit();
                }
                Some(Ok(n)) => return visit_exact(n, visitor),
                Some(Err(why)) => {
                    return Err(Misfit::from(refusal(
                        format_args!("{} field", integral.name()),
                        why,
                    )));
                }
                None => {}
            }
        }
        // In a float or double position a number, quoted or not, crosses at the field's
        // width. A string is otherwise one of the three names JSON has no number for.
        if let Some(width) = self.slot.width() {
            if let Some(token) = value.number_text() {
                // Negative zero is zero (GRPC-P-31).
                let zero = value.as_number().and_then(|number| number.to_i64()) == Some(0);
                return visit_width(width, if zero { "0" } else { token }, visitor);
            }
            if value.kind() == JsonKind::String {
                let text = value.as_str().ok_or_else(Misfit::unpaired)?;
                return match &*text {
                    "NaN" | "Infinity" | "-Infinity" => visitor.visit_str(&text),
                    _ => match exact_numeral(&text) {
                        Err(Inexact::Malformed) => Err(Misfit::from(format!(
                            "{text:?} is no JSON number, nor NaN, Infinity or -Infinity"
                        ))),
                        Ok(0) => visit_width(width, "0", visitor),
                        _ => visit_width(width, &text, visitor),
                    },
                };
            }
        }
        match value.kind() {
            JsonKind::Null => visitor.visit_unit(),
            JsonKind::Boolean => visitor.visit_bool(value.as_bool().expect("boolean token")),
            JsonKind::Number => visit_number(value, visitor),
            JsonKind::String => {
                let text = value.as_str().ok_or_else(Misfit::unpaired)?;
                visitor.visit_str(&text)
            }
            JsonKind::Array => visitor.visit_seq(Elements {
                elements: value.elements().expect("array elements").enumerate(),
                depth: self.nested()?,
                slot: self.slot.element(),
            }),
            JsonKind::Object if self.is_empty_any() => visitor.visit_map(
                de::value::MapDeserializer::new(std::iter::once(("@type", NOTHING))),
            ),
            JsonKind::Object => match (self.slot.object(value), &self.slot) {
                (slot, Slot::Message(message)) if message.full_name() == ANY => {
                    self.any(slot, visitor)
                }
                (slot, _) => visitor.visit_map(Members {
                    members: value.members().expect("object members"),
                    value: None,
                    depth: self.nested()?,
                    slot,
                }),
            },
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Misfit> {
        if self.value.kind() == JsonKind::Null {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Misfit> {
        visitor.visit_newtype_struct(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf unit unit_struct seq tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

fn visit_exact<'de, V: Visitor<'de>>(n: i128, visitor: V) -> Result<V::Value, Misfit> {
    match u64::try_from(n) {
        Ok(n) => visitor.visit_u64(n),
        Err(_) => visitor.visit_i64(
            i64::try_from(n)
                .map_err(|_| Misfit::from(format!("{n} is outside every integral range")))?,
        ),
    }
}

/// In a float or double position (or its wrapper): the token, whether it spells an
/// integer, a fraction or `-0`, rounded once to nearest at the field's width, ties to
/// even. Rust's parser is correctly rounded and reads the token itself, so no binary64
/// value stands in between for `float`. A token that rounds past the width's finite
/// range is refused: `3.4028235e38` is `f32::MAX`, `3.4028236e38` is refused.
fn visit_width<'de, V: Visitor<'de>>(
    width: Width,
    token: &str,
    visitor: V,
) -> Result<V::Value, Misfit> {
    let outside = |name: &str| Misfit::from(format!("{token} is outside the {name} range"));
    match width {
        Width::F32 => match token.parse::<f32>() {
            Ok(x) if x.is_finite() => visitor.visit_f32(x),
            _ => Err(outside("binary32")),
        },
        Width::F64 => match token.parse::<f64>() {
            Ok(x) if x.is_finite() => visitor.visit_f64(x),
            _ => Err(outside("binary64")),
        },
    }
}

/// Outside integral, enum, float and double positions (free-form `Struct` numbers, or
/// a field the parser refuses a number for): integers within u64/i64 cross exactly
/// through the SDK's decimal accessors, however spelled (`7`, `7.0`, `7e0`, and `-0` as 0).
/// Anything else is the token read as binary64, which is how the mapping reads a free-form
/// JSON number; a token beyond binary64 is refused.
fn visit_number<'de, V: Visitor<'de>>(value: JsonRef<'_>, visitor: V) -> Result<V::Value, Misfit> {
    let number = value.as_number().expect("number token");
    let token = value.number_text().expect("number token");
    if number.is_integer() {
        if let Some(n) = number.to_u64() {
            return visitor.visit_u64(n);
        }
        if let Some(n) = number.to_i64() {
            return visitor.visit_i64(n);
        }
    }
    let float: f64 = token
        .parse()
        .map_err(|_| Misfit::from(format!("{token} is not a binary64 literal")))?;
    if !float.is_finite() {
        return Err(Misfit::from(format!(
            "{token} is outside the binary64 range"
        )));
    }
    visitor.visit_f64(float)
}

struct Elements<I> {
    elements: I,
    depth: usize,
    slot: Slot,
}

impl<'de, 'a, I: ExactSizeIterator<Item = (usize, JsonRef<'a>)>> SeqAccess<'de> for Elements<I> {
    type Error = Misfit;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Misfit> {
        let depth = self.depth;
        self.elements
            .next()
            .map(|(index, value)| {
                seed.deserialize(ValueDe {
                    value,
                    depth,
                    slot: self.slot.clone(),
                })
                .map_err(|why| why.at(index))
            })
            .transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.elements.len())
    }
}

struct Members<'a, I> {
    members: I,
    /// The member whose name was read last.
    value: Option<(JsonMember<'a>, Slot)>,
    depth: usize,
    /// The slot members resolve in ([`Slot::object`]).
    slot: Slot,
}

impl<'de, 'a, I: Iterator<Item = JsonMember<'a>>> MapAccess<'de> for Members<'a, I> {
    type Error = Misfit;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Misfit> {
        let (name, member) = loop {
            let Some(member) = self.members.next() else {
                return Ok(None);
            };
            let JsonMember { name, value } = member;
            let name = name.as_str().ok_or_else(Misfit::unpaired)?;
            if let Slot::Message(message) = &self.slot
                && descriptor::is_custom_option(message, &name)
            {
                continue;
            }
            // The library would set a repeated `Value` to its one null.
            if value.kind() == JsonKind::Null && matches!(self.slot.member(&name), Slot::List(_)) {
                continue;
            }
            break (name, member);
        };
        self.value = Some((member, self.slot.member(&name)));
        // An integral map key crosses as its plain numeral (`01` as `1`).
        let name = match self.slot.key() {
            Some(integral) => Cow::Owned(
                map_key_number(integral, &name)
                    .map_err(|why| {
                        let what = format_args!("{} map key", integral.name());
                        Misfit::from(refusal(what, why)).under(&name)
                    })?
                    .to_string(),
            ),
            None => name,
        };
        seed.deserialize(de::value::CowStrDeserializer::<Misfit>::new(name))
            .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Misfit> {
        let (JsonMember { name, value }, slot) = (self.value.take()).ok_or_else(|| {
            Misfit::from("a member value was requested before its name".to_owned())
        })?;
        seed.deserialize(ValueDe {
            value,
            depth: self.depth,
            slot,
        })
        .map_err(|why| why.under(&name.as_str().unwrap_or_default()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use prost_reflect::{MapKey, Value};

    use super::*;

    /// Synthetic proto3 schema with local copies of the well-known types it uses.
    const CONTENT: &str = r#"{"file":[
      {"name":"google/protobuf/wrappers.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Int64Value","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"value"}]},
        {"name":"UInt32Value","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_UINT32","jsonName":"value"}]}]},
      {"name":"google/protobuf/any.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Any","field":[
          {"name":"type_url","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"typeUrl"},
          {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"value"}]}]},
      {"name":"google/protobuf/struct.proto","package":"google.protobuf","syntax":"proto3",
       "messageType":[
        {"name":"Struct","field":[{"name":"fields","number":1,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".google.protobuf.Struct.FieldsEntry","jsonName":"fields"}],
         "nestedType":[{"name":"FieldsEntry","field":[
           {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
           {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Value","jsonName":"value"}],
           "options":{"mapEntry":true}}]},
        {"name":"Value","field":[
          {"name":"null_value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".google.protobuf.NullValue","oneofIndex":0,"jsonName":"nullValue"},
          {"name":"number_value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_DOUBLE","oneofIndex":0,"jsonName":"numberValue"},
          {"name":"string_value","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","oneofIndex":0,"jsonName":"stringValue"},
          {"name":"bool_value","number":4,"label":"LABEL_OPTIONAL","type":"TYPE_BOOL","oneofIndex":0,"jsonName":"boolValue"},
          {"name":"struct_value","number":5,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Struct","oneofIndex":0,"jsonName":"structValue"},
          {"name":"list_value","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.ListValue","oneofIndex":0,"jsonName":"listValue"}],
         "oneofDecl":[{"name":"kind"}]},
        {"name":"ListValue","field":[{"name":"values","number":1,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".google.protobuf.Value","jsonName":"values"}]}],
       "enumType":[{"name":"NullValue","value":[{"name":"NULL_VALUE","number":0}]}]},
      {"name":"numbers.proto","package":"local.numbers","syntax":"proto3",
       "dependency":["google/protobuf/wrappers.proto","google/protobuf/any.proto","google/protobuf/struct.proto"],
       "messageType":[{"name":"Numbers","field":[
          {"name":"small","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"small"},
          {"name":"big","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"big"},
          {"name":"wide","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_UINT64","jsonName":"wide"},
          {"name":"real","number":4,"label":"LABEL_OPTIONAL","type":"TYPE_DOUBLE","jsonName":"real"},
          {"name":"narrow","number":5,"label":"LABEL_OPTIONAL","type":"TYPE_UINT32","jsonName":"narrow"},
          {"name":"zig","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_SINT32","jsonName":"zig"},
          {"name":"fixed","number":7,"label":"LABEL_OPTIONAL","type":"TYPE_FIXED64","jsonName":"fixed"},
          {"name":"sfixed","number":8,"label":"LABEL_OPTIONAL","type":"TYPE_SFIXED64","jsonName":"sfixed"},
          {"name":"single","number":9,"label":"LABEL_OPTIONAL","type":"TYPE_FLOAT","jsonName":"single"},
          {"name":"color","number":10,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.numbers.Color","jsonName":"color"},
          {"name":"list","number":11,"label":"LABEL_REPEATED","type":"TYPE_INT32","jsonName":"list"},
          {"name":"table","number":12,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.numbers.Numbers.TableEntry","jsonName":"table"},
          {"name":"child","number":13,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.numbers.Numbers","jsonName":"child"},
          {"name":"children","number":14,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.numbers.Numbers","jsonName":"children"},
          {"name":"boxed","number":15,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Int64Value","jsonName":"boxed"},
          {"name":"any","number":16,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Any","jsonName":"any"},
          {"name":"named","number":17,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.numbers.Numbers.NamedEntry","jsonName":"named"},
          {"name":"reals","number":18,"label":"LABEL_REPEATED","type":"TYPE_DOUBLE","jsonName":"reals"},
          {"name":"free","number":19,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Struct","jsonName":"free"},
          {"name":"counts","number":20,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".google.protobuf.UInt32Value","jsonName":"counts"},
          {"name":"snake_case","number":21,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"snakeCase"}],
        "nestedType":[
          {"name":"TableEntry","field":[
            {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"key"},
            {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_UINT32","jsonName":"value"}],
           "options":{"mapEntry":true}},
          {"name":"NamedEntry","field":[
            {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
            {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.numbers.Numbers","jsonName":"value"}],
           "options":{"mapEntry":true}}]}],
       "enumType":[{"name":"Color","value":[{"name":"COLOR_UNSPECIFIED","number":0},{"name":"RED","number":1}]}]}]}"#;

    fn numbers() -> MessageDescriptor {
        let content = JsonValue::parse(CONTENT).expect("test descriptor JSON");
        crate::descriptor::pool(content.view())
            .expect("test descriptor set")
            .get_message_by_name("local.numbers.Numbers")
            .expect("Numbers")
    }
    fn decode(input: &str) -> Result<DynamicMessage, ValueError> {
        input_message(&numbers(), &JsonValue::parse(input).expect("test JSON"))
    }
    fn checked(input: &str) -> Result<(), Misfit> {
        let input = JsonValue::parse(input).expect("test JSON");
        check_members(&Slot::single(Kind::Message(numbers())), input.view(), 0)
    }
    fn field(message: &DynamicMessage, name: &str) -> Value {
        message
            .get_field_by_name(name)
            .expect("declared field")
            .into_owned()
    }
    fn nested(value: &Value) -> &DynamicMessage {
        value.as_message().expect("a message value")
    }
    /// The payload of the `Any` message `any`, decoded as `name`.
    fn payload(any: &Value, name: &str) -> DynamicMessage {
        let Value::Bytes(bytes) = field(nested(any), "value") else {
            panic!("Any.value is bytes")
        };
        let descriptor = numbers()
            .parent_pool()
            .get_message_by_name(name)
            .expect(name);
        DynamicMessage::decode(descriptor, bytes).expect("payload decodes")
    }

    /// Five inexact or out-of-range tokens, the same values quoted, other integral kinds
    /// and boundaries, and every position.
    #[test]
    fn inexact_numbers_never_reach_integer_fields() {
        for input in [
            r#"{"small": 1.0000000000000001}"#,
            r#"{"small": 1e-400}"#,
            r#"{"big": 9223372036854775807.5}"#,
            r#"{"big": -9223372036854775809}"#,
            r#"{"wide": 18446744073709551616}"#,
            r#"{"small": "1.0000000000000001"}"#,
            r#"{"small": "1e-400"}"#,
            r#"{"big": "9223372036854775807.5"}"#,
            r#"{"big": "-9223372036854775809"}"#,
            r#"{"wide": "18446744073709551616"}"#,
            r#"{"small": 2147483648}"#,
            r#"{"small": -2147483649}"#,
            r#"{"small": 1e-99999999999999999999999}"#,
            r#"{"narrow": 4294967296}"#,
            r#"{"narrow": -1}"#,
            r#"{"wide": -1}"#,
            r#"{"wide": "-1"}"#,
            r#"{"zig": 0.5}"#,
            r#"{"fixed": 1e20}"#,
            r#"{"sfixed": -9.223372036854775809e18}"#,
            r#"{"big": 1e400}"#,
            r#"{"big": -1e400}"#,
            r#"{"color": 1.5}"#,
            r#"{"color": 2147483648}"#,
            r#"{"snake_case": 1.5}"#,
            r#"{"snakeCase": 1.5}"#,
            r#"{"child": {"small": 1.0000000000000001}}"#,
            r#"{"child": {"child": {"wide": 18446744073709551616}}}"#,
            r#"{"children": [{}, {"big": 1e-400}]}"#,
            r#"{"list": [1, 2.5]}"#,
            r#"{"list": [1, "2147483648"]}"#,
            r#"{"table": {"1": 1.5}}"#,
            r#"{"table": {"1": 4294967296}}"#,
            r#"{"table": {"1.5": 1}}"#,
            r#"{"table": {"9223372036854775808": 1}}"#,
            r#"{"table": {"1": 1, "01": 2}}"#,
            r#"{"table": {"1": 1, "1.0": 2}}"#,
            r#"{"table": {"1e2": 1}}"#,
            r#"{"table": {"0": 1, "-0": 2}}"#,
            r#"{"named": {"a": {"small": 1e-400}}}"#,
            r#"{"boxed": 9223372036854775807.5}"#,
            r#"{"boxed": "1e-400"}"#,
            r#"{"counts": [1, 4294967296]}"#,
            r#"{"any": {"@type": "type.googleapis.com/local.numbers.Numbers", "small": 1.5}}"#,
            r#"{"any": {"@type": "type.googleapis.com/google.protobuf.Int64Value", "value": "1e-400"}}"#,
            r#"{"any": {"@type": "type.googleapis.com/google.protobuf.Any", "value":
                {"@type": "type.googleapis.com/local.numbers.Numbers", "big": -9223372036854775809}}}"#,
        ] {
            assert!(checked(input).is_err(), "{input}: passed the integer check");
            assert!(decode(input).is_err(), "{input}: was read into the message");
        }
    }

    #[test]
    fn malformed_quoted_integers_are_refused() {
        for text in [
            "", " 1", "1 ", "+1", "01", "-01", "-", "1.", ".5", "1e", "1e+", "0x10", "1_000",
            "--1", "Infinity", "NaN", "١",
        ] {
            assert_eq!(exact_numeral(text), Err(Inexact::Malformed), "{text:?}");
            let input = format!(r#"{{"small": "{text}"}}"#);
            assert!(
                decode(&input).is_err(),
                "{input}: was read into the message"
            );
            // A map key may have a sign and leading zeros (GRPC-P-35).
            let input = format!(r#"{{"table": {{"{text}": 1}}}}"#);
            assert_eq!(
                decode(&input).is_ok(),
                ["+1", "01", "-01"].contains(&text),
                "{input}"
            );
        }
    }

    #[test]
    fn quoted_numerals_read_exactly_and_bounded() {
        use Inexact::{Fraction, Range};
        for (text, expected) in [
            ("0", Ok(0)),
            ("-0", Ok(0)),
            ("-0.0e-5", Ok(0)),
            ("0e99999999999999999999999", Ok(0)),
            ("7", Ok(7)),
            ("-7", Ok(-7)),
            ("7.0", Ok(7)),
            ("7e0", Ok(7)),
            ("70e-1", Ok(7)),
            ("0.7E+1", Ok(7)),
            ("100e-2", Ok(1)),
            ("18446744073709551615", Ok(i128::from(u64::MAX))),
            ("1.8446744073709551615e19", Ok(i128::from(u64::MAX))),
            ("-9223372036854775808", Ok(i128::from(i64::MIN))),
            ("99999999999999999999", Ok(99_999_999_999_999_999_999)),
            ("1e20", Err(Range)),
            ("100000000000000000000", Err(Range)),
            ("1e99999999999999999999999", Err(Range)),
            ("-1e400", Err(Range)),
            ("1.5", Err(Fraction)),
            ("1.0000000000000001", Err(Fraction)),
            ("9223372036854775807.5", Err(Fraction)),
            ("1e-400", Err(Fraction)),
            ("1e-99999999999999999999999", Err(Fraction)),
        ] {
            assert_eq!(exact_numeral(text), expected, "{text:?}");
        }
    }

    #[test]
    fn exact_integer_forms_cross_unchanged() {
        for (input, name, expected) in [
            (r#"{"small": 7}"#, "small", Value::I32(7)),
            (r#"{"small": 7.0}"#, "small", Value::I32(7)),
            (r#"{"small": 70e-1}"#, "small", Value::I32(7)),
            (r#"{"small": "7"}"#, "small", Value::I32(7)),
            (r#"{"small": "7.0"}"#, "small", Value::I32(7)),
            (r#"{"small": "7e0"}"#, "small", Value::I32(7)),
            (r#"{"small": "-7"}"#, "small", Value::I32(-7)),
            (r#"{"small": -0}"#, "small", Value::I32(0)),
            (r#"{"small": 2147483647}"#, "small", Value::I32(i32::MAX)),
            (
                r#"{"small": -2.147483648e9}"#,
                "small",
                Value::I32(i32::MIN),
            ),
            (r#"{"small": "-2147483648"}"#, "small", Value::I32(i32::MIN)),
            (r#"{"snake_case": 3}"#, "snake_case", Value::I32(3)),
            (r#"{"snakeCase": "3"}"#, "snake_case", Value::I32(3)),
            (r#"{"narrow": 4294967295}"#, "narrow", Value::U32(u32::MAX)),
            (r#"{"narrow": "-0"}"#, "narrow", Value::U32(0)),
            (r#"{"zig": -1}"#, "zig", Value::I32(-1)),
            (
                r#"{"big": 9007199254740993}"#,
                "big",
                Value::I64(9_007_199_254_740_993),
            ),
            (
                r#"{"big": "9007199254740993e0"}"#,
                "big",
                Value::I64(9_007_199_254_740_993),
            ),
            (
                r#"{"big": 9223372036854775807}"#,
                "big",
                Value::I64(i64::MAX),
            ),
            (
                r#"{"big": -9.223372036854775808e18}"#,
                "big",
                Value::I64(i64::MIN),
            ),
            (
                r#"{"big": "-9223372036854775808"}"#,
                "big",
                Value::I64(i64::MIN),
            ),
            (
                r#"{"wide": 18446744073709551615}"#,
                "wide",
                Value::U64(u64::MAX),
            ),
            (
                r#"{"wide": "1.8446744073709551615e19"}"#,
                "wide",
                Value::U64(u64::MAX),
            ),
            (
                r#"{"fixed": 18446744073709551615}"#,
                "fixed",
                Value::U64(u64::MAX),
            ),
            (
                r#"{"sfixed": "-9223372036854775808"}"#,
                "sfixed",
                Value::I64(i64::MIN),
            ),
            (r#"{"color": 1.0}"#, "color", Value::EnumNumber(1)),
            (r#"{"color": "RED"}"#, "color", Value::EnumNumber(1)),
            // Equal to 0, so read as 0, not as binary64 -0.0.
            (r#"{"color": -0}"#, "color", Value::EnumNumber(0)),
            (r#"{"color": -0.0}"#, "color", Value::EnumNumber(0)),
        ] {
            let message = decode(input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
            assert_eq!(field(&message, name), expected, "{input}");
        }
    }

    #[test]
    fn nested_repeated_map_and_wrapper_integers_cross_exactly() {
        let message = decode(
            r#"{"child": {"big": "9007199254740993e0", "children": [{"wide": 1.8446744073709551615e19}]},
                "list": [1, "2", 3e0, "-4.0"],
                "table": {"1": 2, "-3": "4e0", "0100": 4294967295, "9223372036854775807": 0},
                "named": {"a": {"small": 70e-1}},
                "boxed": "9007199254740993.0",
                "counts": [1, "2e0"]}"#,
        )
        .unwrap_or_else(|error| panic!("refused: {error}"));
        let child = field(&message, "child");
        assert_eq!(
            field(nested(&child), "big"),
            Value::I64(9_007_199_254_740_993)
        );
        let grandchild = field(nested(&child), "children");
        let grandchild = nested(&grandchild.as_list().expect("list")[0]);
        assert_eq!(field(grandchild, "wide"), Value::U64(u64::MAX));
        assert_eq!(
            field(&message, "list"),
            Value::List(vec![
                Value::I32(1),
                Value::I32(2),
                Value::I32(3),
                Value::I32(-4)
            ])
        );
        assert_eq!(
            field(&message, "table"),
            Value::Map(HashMap::from([
                (MapKey::I64(1), Value::U32(2)),
                (MapKey::I64(-3), Value::U32(4)),
                (MapKey::I64(100), Value::U32(u32::MAX)),
                (MapKey::I64(i64::MAX), Value::U32(0)),
            ]))
        );
        let named = field(&message, "named");
        let entry = &named.as_map().expect("map")[&MapKey::String("a".into())];
        assert_eq!(field(nested(entry), "small"), Value::I32(7));
        // prost-reflect's wrapper reading takes the exact u64/i64 it is given.
        assert_eq!(
            field(nested(&field(&message, "boxed")), "value"),
            Value::I64(9_007_199_254_740_993)
        );
        let counts = field(&message, "counts");
        let counts: Vec<_> = (counts.as_list().expect("list").iter())
            .map(|count| field(nested(count), "value"))
            .collect();
        assert_eq!(counts, [Value::U32(1), Value::U32(2)]);
    }

    /// A resolved `Any` payload reads its integers as the same position outside `Any`
    /// does, with `@type` first or last, and through an `Any` carried in an `Any`.
    #[test]
    fn any_payload_integers_cross_exactly() {
        let exact = Value::I64(9_007_199_254_740_993);
        for input in [
            r#"{"any": {"@type": "type.googleapis.com/local.numbers.Numbers",
                "big": "9007199254740993e0", "table": {"0100": 1}, "color": -0}}"#,
            r#"{"any": {"big": "9007199254740993e0", "table": {"0100": 1}, "color": -0,
                "@type": "type.googleapis.com/local.numbers.Numbers"}}"#,
        ] {
            let message = decode(input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
            let carried = payload(&field(&message, "any"), "local.numbers.Numbers");
            assert_eq!(field(&carried, "big"), exact, "{input}");
            assert_eq!(
                field(&carried, "table"),
                Value::Map(HashMap::from([(MapKey::I64(100), Value::U32(1))])),
                "{input}"
            );
        }
        let input = r#"{"any": {"@type": "type.googleapis.com/google.protobuf.Any", "value":
            {"@type": "type.googleapis.com/google.protobuf.Int64Value", "value": "9007199254740993e0"}}}"#;
        let message = decode(input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
        let inner = Value::Message(payload(&field(&message, "any"), "google.protobuf.Any"));
        assert_eq!(
            field(&payload(&inner, "google.protobuf.Int64Value"), "value"),
            exact
        );
    }

    /// Float and double fields round once to nearest at their own width, with only
    /// non-finite results refused; on these rows that is also what the binary64
    /// reading gave.
    #[test]
    fn float_and_double_rounding_is_unchanged() {
        for (input, name, expected) in [
            (r#"{"real": 0.1}"#, "real", Value::F64(0.1)),
            (r#"{"real": 1.0000000000000001}"#, "real", Value::F64(1.0)),
            (r#"{"real": 1e-400}"#, "real", Value::F64(0.0)),
            (
                r#"{"real": 9007199254740993}"#,
                "real",
                Value::F64(9_007_199_254_740_992.0),
            ),
            (
                r#"{"real": 18446744073709551616}"#,
                "real",
                Value::F64(18_446_744_073_709_551_616.0),
            ),
            (r#"{"single": 0.1}"#, "single", Value::F32(0.1)),
            (
                r#"{"reals": [1.0000000000000001, 1e-400, 0.1]}"#,
                "reals",
                Value::List(vec![Value::F64(1.0), Value::F64(0.0), Value::F64(0.1)]),
            ),
        ] {
            let message = decode(input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
            assert_eq!(field(&message, name), expected, "{input}");
        }
        assert!(decode(r#"{"real": 1e400}"#).is_err());
    }

    /// The check claims only integral positions; everything else is left to the parser.
    #[test]
    fn the_integer_check_restricts_nothing_else() {
        for input in [
            r#"{"free": {"fields": {"nullValue": 1.5}, "x": 1e-400}}"#,
            r#"{"reals": [1.5, 1e-400]}"#,
            r#"{"any": {"@type": "type.googleapis.com/local.numbers.Numbers", "small": "7e0", "real": 1.5}}"#,
            r#"{"any": {"@type": "type.googleapis.com/google.protobuf.Int64Value", "value": "9223372036854775807"}}"#,
            // Unresolved and non-numeric values: the parser decides.
            r#"{"any": {"@type": "type.googleapis.com/local.numbers.Unknown", "small": 1.5}}"#,
            r#"{"small": true}"#,
            r#"{"small": null}"#,
            r#"{"list": null}"#,
            r#"{"color": "RED"}"#,
            r#"{"table": {"1": null}}"#,
        ] {
            assert_eq!(checked(input), Ok(()), "{input}");
        }
    }
}

/// Supplementary cases over their own schema: `Any` payloads, enum zeros, one float
/// rounding and proto2 extensions.
#[cfg(test)]
mod more {
    use std::collections::HashMap;

    use prost_reflect::{MapKey, Value};

    use super::*;

    const PROBE: &str = "local.probe.Probe";
    const INT64: &str = "google.protobuf.Int64Value";
    const HOST: &str = "local.host.Host";

    /// Proto3 `Probe` (int64, float, enum, int64-keyed map, Any) and a proto2 `Host`
    /// with two integral extensions.
    const CONTENT: &str = r#"{"file":[
      {"name":"google/protobuf/wrappers.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Int64Value","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"value"}]}]},
      {"name":"google/protobuf/any.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Any","field":[
          {"name":"type_url","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"typeUrl"},
          {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"value"}]}]},
      {"name":"probe.proto","package":"local.probe","syntax":"proto3",
       "dependency":["google/protobuf/wrappers.proto","google/protobuf/any.proto"],
       "messageType":[{"name":"Probe","field":[
          {"name":"big","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"big"},
          {"name":"single","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_FLOAT","jsonName":"single"},
          {"name":"color","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.probe.Color","jsonName":"color"},
          {"name":"table","number":4,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.probe.Probe.TableEntry","jsonName":"table"},
          {"name":"any","number":5,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Any","jsonName":"any"}],
        "nestedType":[{"name":"TableEntry","field":[
            {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"key"},
            {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_UINT32","jsonName":"value"}],
           "options":{"mapEntry":true}}]}],
       "enumType":[{"name":"Color","value":[{"name":"COLOR_UNSPECIFIED","number":0},{"name":"RED","number":1}]}]},
      {"name":"host.proto","package":"local.host","syntax":"proto2",
       "messageType":[{"name":"Host",
         "field":[{"name":"plain","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"plain"}],
         "extensionRange":[{"start":100,"end":200}]}],
       "extension":[
         {"name":"big","number":100,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","extendee":".local.host.Host","jsonName":"big"},
         {"name":"many","number":101,"label":"LABEL_REPEATED","type":"TYPE_UINT32","extendee":".local.host.Host","jsonName":"many"}]}]}"#;

    fn descriptor(name: &str) -> MessageDescriptor {
        let content = JsonValue::parse(CONTENT).expect("test descriptor JSON");
        crate::descriptor::pool(content.view())
            .expect("test descriptor set")
            .get_message_by_name(name)
            .expect(name)
    }
    fn decode(name: &str, input: &str) -> Result<DynamicMessage, ValueError> {
        input_message(
            &descriptor(name),
            &JsonValue::parse(input).expect("test JSON"),
        )
    }
    fn field(message: &DynamicMessage, name: &str) -> Value {
        message
            .get_field_by_name(name)
            .expect("declared field")
            .into_owned()
    }
    /// The payload of `message.any`, decoded as `name`.
    fn carried(message: &DynamicMessage, name: &str) -> DynamicMessage {
        let any = field(message, "any");
        let any = any.as_message().expect("an Any");
        let Value::Bytes(bytes) = field(any, "value") else {
            panic!("Any.value is bytes")
        };
        DynamicMessage::decode(descriptor(name), bytes).expect("carried payload decodes")
    }

    /// The spellings `exact_integer_forms_cross_unchanged` accepts outside `Any` cross at
    /// the same exact value inside it, with members after `@type` or before it. Read
    /// through binary64, 2^53 + 1 would become 2^53.
    #[test]
    fn any_carried_integers_cross_exactly() {
        let exact = Value::I64(9_007_199_254_740_993);
        for (input, payload, name, expected) in [
            // Control: outside Any.
            (
                r#"{"big": "9007199254740993e0"}"#,
                None,
                "big",
                exact.clone(),
            ),
            (
                r#"{"any": {"@type": "type.googleapis.com/local.probe.Probe", "big": "9007199254740993e0"}}"#,
                Some(PROBE),
                "big",
                exact.clone(),
            ),
            (
                r#"{"any": {"big": "9007199254740993e0", "@type": "type.googleapis.com/local.probe.Probe"}}"#,
                Some(PROBE),
                "big",
                exact.clone(),
            ),
            (
                r#"{"any": {"@type": "type.googleapis.com/google.protobuf.Int64Value", "value": "9007199254740993e0"}}"#,
                Some(INT64),
                "value",
                exact.clone(),
            ),
            // The integral-key rewrite (`0100` as `100`) applies inside Any as well.
            (
                r#"{"any": {"@type": "type.googleapis.com/local.probe.Probe", "table": {"0100": 1}}}"#,
                Some(PROBE),
                "table",
                Value::Map(HashMap::from([(MapKey::I64(100), Value::U32(1))])),
            ),
        ] {
            let message =
                decode(PROBE, input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
            let message = match payload {
                Some(payload) => carried(&message, payload),
                None => message,
            };
            assert_eq!(field(&message, name), expected, "{input}");
        }
    }

    /// `-0` is the integer 0 at an enum position, never binary64 `-0.0`. Equal values must
    /// have one outcome.
    #[test]
    fn enum_numbers_equal_by_value_have_one_outcome() {
        for input in [
            r#"{"color": 0}"#,
            r#"{"color": -0}"#,
            r#"{"color": -0.0}"#,
            r#"{"color": -0e5}"#,
        ] {
            let message =
                decode(PROBE, input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
            assert_eq!(field(&message, "color"), Value::EnumNumber(0), "{input}");
        }
    }

    /// The token is just above the midpoint 1 + 2^-24, so its nearest binary32 is
    /// 1 + 2^-23. Its nearest binary64 is the midpoint itself, which narrowed again would
    /// tie to even at 1.0.
    #[test]
    fn float_fields_round_once_to_nearest() {
        let input = r#"{"single": 1.000000059604644775390625001}"#;
        let message =
            decode(PROBE, input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
        assert_eq!(
            field(&message, "single"),
            Value::F32(1.0 + f32::EPSILON),
            "{input}"
        );
        // Finite as binary64, not as binary32: refused, not stored as an infinity.
        assert!(decode(PROBE, r#"{"single": 1e39}"#).is_err());
    }

    /// `Slot::member` resolves `[extension]` members via `get_extension_by_json_name`;
    /// nothing in `mod tests` reaches that branch.
    #[test]
    fn extension_integers_are_checked_and_exact() {
        for input in [
            r#"{"[local.host.big]": 1.0000000000000001}"#,
            r#"{"[local.host.big]": "1e-400"}"#,
            r#"{"[local.host.many]": [1, 4294967296]}"#,
        ] {
            assert!(
                decode(HOST, input).is_err(),
                "{input}: was read into the message"
            );
        }
        let input =
            r#"{"[local.host.big]": "9007199254740993e0", "[local.host.many]": [1, "2e0"]}"#;
        let message =
            decode(HOST, input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
        let host = descriptor(HOST);
        let extension = |name: &str| host.parent_pool().get_extension_by_name(name).expect(name);
        assert_eq!(
            message
                .get_extension(&extension("local.host.big"))
                .into_owned(),
            Value::I64(9_007_199_254_740_993)
        );
        assert_eq!(
            message
                .get_extension(&extension("local.host.many"))
                .into_owned(),
            Value::List(vec![Value::U32(1), Value::U32(2)])
        );
    }
}

/// Field-width float and double readings, over their own schema. The tables set them
/// beside the old reading, which rounded to binary64 and then narrowed. Expected bits are
/// written out by hand: `hand_values_hold_by_exact_arithmetic` checks the hand decimals
/// and bits by integer and power-of-two arithmetic, and
/// `expected_bits_match_direct_parsing` checks them against Rust's correctly rounded
/// parser. So no expected column is derived from the code under test.
#[cfg(test)]
mod width {
    use std::collections::BTreeMap;

    use prost_reflect::{MapKey, Value};

    use super::*;

    use Field::{Double, Float};
    use Seen::{Bits, Nan, Refused};

    const REALS: &str = "local.width.Reals";
    const FLOAT: &str = "google.protobuf.FloatValue";
    const DOUBLE: &str = "google.protobuf.DoubleValue";
    /// Just above the binary32 midpoint 1 + 2^-24: binary32 nearest 1 + 2^-23, binary64
    /// nearest the midpoint itself.
    const ABOVE: &str = "1.000000059604644775390625001";
    /// Just above the binary64 midpoint 1 + 2^-53: binary64 nearest 1 + 2^-52.
    const ABOVE_64: &str = "1.000000000000000111022302462515654042363166809082031251";

    /// Proto3 `Reals`: every float and double position (singular, both spellings,
    /// repeated, map value, wrappers, `Any`, nested), plus a free-form `Struct`.
    const CONTENT: &str = r#"{"file":[
      {"name":"google/protobuf/wrappers.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"FloatValue","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_FLOAT","jsonName":"value"}]},
        {"name":"DoubleValue","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_DOUBLE","jsonName":"value"}]}]},
      {"name":"google/protobuf/any.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Any","field":[
          {"name":"type_url","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"typeUrl"},
          {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"value"}]}]},
      {"name":"google/protobuf/struct.proto","package":"google.protobuf","syntax":"proto3",
       "messageType":[
        {"name":"Struct","field":[{"name":"fields","number":1,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".google.protobuf.Struct.FieldsEntry","jsonName":"fields"}],
         "nestedType":[{"name":"FieldsEntry","field":[
           {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
           {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Value","jsonName":"value"}],
           "options":{"mapEntry":true}}]},
        {"name":"Value","field":[
          {"name":"null_value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".google.protobuf.NullValue","oneofIndex":0,"jsonName":"nullValue"},
          {"name":"number_value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_DOUBLE","oneofIndex":0,"jsonName":"numberValue"},
          {"name":"string_value","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","oneofIndex":0,"jsonName":"stringValue"},
          {"name":"bool_value","number":4,"label":"LABEL_OPTIONAL","type":"TYPE_BOOL","oneofIndex":0,"jsonName":"boolValue"},
          {"name":"struct_value","number":5,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Struct","oneofIndex":0,"jsonName":"structValue"},
          {"name":"list_value","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.ListValue","oneofIndex":0,"jsonName":"listValue"}],
         "oneofDecl":[{"name":"kind"}]},
        {"name":"ListValue","field":[{"name":"values","number":1,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".google.protobuf.Value","jsonName":"values"}]}],
       "enumType":[{"name":"NullValue","value":[{"name":"NULL_VALUE","number":0}]}]},
      {"name":"width.proto","package":"local.width","syntax":"proto3",
       "dependency":["google/protobuf/wrappers.proto","google/protobuf/any.proto","google/protobuf/struct.proto"],
       "messageType":[{"name":"Reals","field":[
          {"name":"single","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_FLOAT","jsonName":"single"},
          {"name":"real","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_DOUBLE","jsonName":"real"},
          {"name":"singles","number":3,"label":"LABEL_REPEATED","type":"TYPE_FLOAT","jsonName":"singles"},
          {"name":"reals","number":4,"label":"LABEL_REPEATED","type":"TYPE_DOUBLE","jsonName":"reals"},
          {"name":"snake_single","number":5,"label":"LABEL_OPTIONAL","type":"TYPE_FLOAT","jsonName":"snakeSingle"},
          {"name":"table","number":6,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.width.Reals.TableEntry","jsonName":"table"},
          {"name":"boxed","number":7,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.FloatValue","jsonName":"boxed"},
          {"name":"boxed_real","number":8,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.DoubleValue","jsonName":"boxedReal"},
          {"name":"any","number":9,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Any","jsonName":"any"},
          {"name":"free","number":10,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Struct","jsonName":"free"},
          {"name":"child","number":11,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.width.Reals","jsonName":"child"}],
        "nestedType":[{"name":"TableEntry","field":[
            {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
            {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_FLOAT","jsonName":"value"}],
           "options":{"mapEntry":true}}]}]}]}"#;

    /// Proto3 `Crossed`: the float `x` takes the JSON name `y`, the proto name of the
    /// double `y`, which takes the JSON name `z`. Its own pool, so that a refusal of
    /// the crossed names cannot take `CONTENT` down with it.
    const CROSSED: &str = r#"{"file":[{"name":"crossed.proto","package":"local.crossed","syntax":"proto3",
       "messageType":[{"name":"Crossed","field":[
          {"name":"x","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_FLOAT","jsonName":"y"},
          {"name":"y","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_DOUBLE","jsonName":"z"}]}]}]}"#;

    fn descriptor(name: &str) -> MessageDescriptor {
        let content = JsonValue::parse(CONTENT).expect("test descriptor JSON");
        crate::descriptor::pool(content.view())
            .expect("test descriptor set")
            .get_message_by_name(name)
            .expect(name)
    }
    fn decode(input: &str) -> Result<DynamicMessage, ValueError> {
        input_message(
            &descriptor(REALS),
            &JsonValue::parse(input).expect("test JSON"),
        )
    }
    fn field(message: &DynamicMessage, name: &str) -> Value {
        message
            .get_field_by_name(name)
            .expect("declared field")
            .into_owned()
    }
    fn nested(value: &Value) -> &DynamicMessage {
        value.as_message().expect("a message value")
    }
    fn item(list: &Value, at: usize) -> Value {
        list.as_list().expect("a list")[at].clone()
    }
    fn entry(map: &Value, key: &str) -> Value {
        map.as_map().expect("a map")[&MapKey::String(key.into())].clone()
    }
    /// The `value` of a wrapper message.
    fn unboxed(wrapper: &Value) -> Value {
        field(nested(wrapper), "value")
    }
    /// `any`, a `google.protobuf.Any`, unpacked as `name`.
    fn unpack(any: &DynamicMessage, name: &str) -> DynamicMessage {
        let Value::Bytes(bytes) = field(any, "value") else {
            panic!("Any.value is bytes")
        };
        DynamicMessage::decode(descriptor(name), bytes).expect("payload decodes")
    }
    /// The message `message.any` carries, unpacked as `name`.
    fn carried(message: &DynamicMessage, name: &str) -> DynamicMessage {
        unpack(nested(&field(message, "any")), name)
    }

    /// One outcome: the stored IEEE bits, a stored `NaN` (its payload is not
    /// asserted), or a refusal.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Seen {
        Bits(u64),
        Nan,
        Refused,
    }
    impl fmt::Debug for Seen {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Bits(bits) => write!(f, "{bits:#x}"),
                Self::Nan => f.write_str("NaN"),
                Self::Refused => f.write_str("refused"),
            }
        }
    }
    fn outcome(value: &Value) -> Seen {
        match value {
            Value::F32(x) if !x.is_nan() => Bits(u64::from(x.to_bits())),
            Value::F64(x) if !x.is_nan() => Bits(x.to_bits()),
            Value::F32(_) | Value::F64(_) => Nan,
            other => panic!("not a float or double: {other:?}"),
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Field {
        Float,
        Double,
    }
    impl Field {
        fn name(self) -> &'static str {
            match self {
                Float => "single",
                Double => "real",
            }
        }
        /// The token converted once at this width by Rust's correctly rounded parser;
        /// a non-finite result is refused. No adapter involved.
        fn parsed(self, token: &str) -> Seen {
            let (bits, finite) = match self {
                Float => {
                    let x: f32 = token.parse().expect("a decimal literal");
                    (u64::from(x.to_bits()), x.is_finite())
                }
                Double => {
                    let x: f64 = token.parse().expect("a decimal literal");
                    (x.to_bits(), x.is_finite())
                }
            };
            if finite { Bits(bits) } else { Refused }
        }
    }

    /// What the adapter stores for `{"<field>": <token>}`.
    fn observe(at: Field, token: &str) -> Seen {
        let input = format!(r#"{{"{}": {token}}}"#, at.name());
        decode(&input).map_or(Refused, |message| outcome(&field(&message, at.name())))
    }

    struct Case {
        label: &'static str,
        field: Field,
        /// Number-token spellings of one decimal value.
        tokens: &'static [&'static str],
        /// The old reading, kept for comparison and not run here: the token as u64, i64 or
        /// binary64, then prost-reflect's `FloatVisitor`, which narrows u64 directly and
        /// range-checks the binary64.
        old: Seen,
        /// The decimal rounded once to nearest-even at the field's width, refused if
        /// that overflows. What the adapter should store.
        width: Seen,
    }

    const CASES: &[Case] = &[
        // Everyday fractions.
        Case {
            label: "f32 0.1",
            field: Float,
            tokens: &["0.1", "0.10", "1e-1", "1.0E-1", "0.01e1", "100e-3"],
            old: Bits(0x3DCC_CCCD),
            width: Bits(0x3DCC_CCCD),
        },
        Case {
            label: "f32 0.2",
            field: Float,
            tokens: &["0.2"],
            old: Bits(0x3E4C_CCCD),
            width: Bits(0x3E4C_CCCD),
        },
        Case {
            label: "f32 0.3",
            field: Float,
            tokens: &["0.3"],
            old: Bits(0x3E99_999A),
            width: Bits(0x3E99_999A),
        },
        // Exact finite values.
        Case {
            label: "f32 1.5",
            field: Float,
            tokens: &["1.5", "1.50", "15e-1"],
            old: Bits(0x3FC0_0000),
            width: Bits(0x3FC0_0000),
        },
        Case {
            label: "f32 2^-40",
            field: Float,
            tokens: &["9.094947017729282379150390625e-13"],
            old: Bits(0x2B80_0000),
            width: Bits(0x2B80_0000),
        },
        Case {
            label: "f32 MAX exact",
            field: Float,
            tokens: &[
                "340282346638528859811704183484516925440",
                "3.40282346638528859811704183484516925440e38",
            ],
            old: Bits(0x7F7F_FFFF),
            width: Bits(0x7F7F_FFFF),
        },
        // The top of the range. f32::MAX = 2^128 - 2^104; values from there up to (not
        // including) 2^128 - 2^103 round to it. The midpoint itself ties to the even
        // 2^128, which overflows. As binary64 every token here exceeds f32::MAX, which
        // `FloatVisitor::visit_f64` refuses.
        Case {
            label: "f32 MAX shortest",
            field: Float,
            tokens: &["3.4028235e38", "3.4028235e+38", "3.4028235E38"],
            old: Refused,
            width: Bits(0x7F7F_FFFF),
        },
        Case {
            label: "f32 MIN shortest",
            field: Float,
            tokens: &["-3.4028235e38", "-3.4028235e+38"],
            old: Refused,
            width: Bits(0xFF7F_FFFF),
        },
        Case {
            label: "f32 below overflow midpoint",
            field: Float,
            tokens: &["340282356779733661637539395458142568447"],
            old: Refused,
            width: Bits(0x7F7F_FFFF),
        },
        Case {
            label: "f32 overflow midpoint",
            field: Float,
            tokens: &["340282356779733661637539395458142568448"],
            old: Refused,
            width: Refused,
        },
        Case {
            label: "f32 above MAX shortest",
            field: Float,
            tokens: &["3.4028236e38"],
            old: Refused,
            width: Refused,
        },
        Case {
            label: "f32 overflow",
            field: Float,
            tokens: &["1e39"],
            old: Refused,
            width: Refused,
        },
        Case {
            label: "f32 negative overflow",
            field: Float,
            tokens: &["-1e39"],
            old: Refused,
            width: Refused,
        },
        // Integers. Within u64 the old reading narrowed the integer directly (`u64 as f32`);
        // beyond it, through binary64: 2^100 + 2^76 + 1 became the binary32 midpoint
        // 2^100 + 2^76, which ties to the even 2^100.
        Case {
            label: "f32 2^24+1",
            field: Float,
            tokens: &["16777217", "16777217.0", "1.6777217e7"],
            old: Bits(0x4B80_0000),
            width: Bits(0x4B80_0000),
        },
        Case {
            label: "f32 2^60+2^36+1",
            field: Float,
            tokens: &["1152921573326323713"],
            old: Bits(0x5D80_0001),
            width: Bits(0x5D80_0001),
        },
        Case {
            label: "f32 2^100+2^76+1",
            field: Float,
            tokens: &["1267650675786093127411026624513"],
            old: Bits(0x7180_0000),
            width: Bits(0x7180_0001),
        },
        // Midpoints. 1 + 2^-24 lies between 1 (even) and 1 + 2^-23 (odd); 1 + 3*2^-24
        // between 1 + 2^-23 (odd) and 1 + 2^-22 (even).
        Case {
            label: "f32 midpoint 1+2^-24",
            field: Float,
            tokens: &["1.000000059604644775390625"],
            old: Bits(0x3F80_0000),
            width: Bits(0x3F80_0000),
        },
        Case {
            label: "f32 above midpoint 1+2^-24",
            field: Float,
            tokens: &[ABOVE, "1000000059604644775390625001e-27"],
            old: Bits(0x3F80_0000),
            width: Bits(0x3F80_0001),
        },
        Case {
            label: "f32 midpoint 1+3*2^-24",
            field: Float,
            tokens: &["1.000000178813934326171875"],
            old: Bits(0x3F80_0002),
            width: Bits(0x3F80_0002),
        },
        Case {
            label: "f32 below midpoint 1+3*2^-24",
            field: Float,
            tokens: &["1.000000178813934326171874999"],
            old: Bits(0x3F80_0002),
            width: Bits(0x3F80_0001),
        },
        // Underflow and zeros.
        Case {
            label: "f32 to least subnormal",
            field: Float,
            tokens: &["1e-45"],
            old: Bits(0x1),
            width: Bits(0x1),
        },
        Case {
            label: "f32 underflow",
            field: Float,
            tokens: &["1e-50", "1e-400"],
            old: Bits(0x0),
            width: Bits(0x0),
        },
        Case {
            label: "f32 negative underflow",
            field: Float,
            tokens: &["-1e-50", "-1e-400"],
            old: Bits(0x8000_0000),
            width: Bits(0x8000_0000),
        },
        Case {
            label: "f32 zero",
            field: Float,
            tokens: &["0", "0.0", "0e5"],
            old: Bits(0x0),
            width: Bits(0x0),
        },
        Case {
            label: "f32 negative zero",
            field: Float,
            tokens: &["-0", "-0.0", "-0e5"],
            old: Bits(0x8000_0000),
            width: Bits(0x0),
        },
        // Double: one binary64 reading either way, so `old` is `width` throughout.
        Case {
            label: "f64 0.1",
            field: Double,
            tokens: &["0.1", "0.10", "1e-1", "1.0E-1", "0.01e1", "100e-3"],
            old: Bits(0x3FB9_9999_9999_999A),
            width: Bits(0x3FB9_9999_9999_999A),
        },
        Case {
            label: "f64 0.2",
            field: Double,
            tokens: &["0.2"],
            old: Bits(0x3FC9_9999_9999_999A),
            width: Bits(0x3FC9_9999_9999_999A),
        },
        Case {
            label: "f64 0.3",
            field: Double,
            tokens: &["0.3"],
            old: Bits(0x3FD3_3333_3333_3333),
            width: Bits(0x3FD3_3333_3333_3333),
        },
        Case {
            label: "f64 1.5",
            field: Double,
            tokens: &["1.5", "1.50", "15e-1"],
            old: Bits(0x3FF8_0000_0000_0000),
            width: Bits(0x3FF8_0000_0000_0000),
        },
        Case {
            label: "f64 2^-40",
            field: Double,
            tokens: &["9.094947017729282379150390625e-13"],
            old: Bits(0x3D70_0000_0000_0000),
            width: Bits(0x3D70_0000_0000_0000),
        },
        Case {
            label: "f64 2^53+1",
            field: Double,
            tokens: &["9007199254740993", "9.007199254740993e15"],
            old: Bits(0x4340_0000_0000_0000),
            width: Bits(0x4340_0000_0000_0000),
        },
        Case {
            label: "f64 midpoint 1+2^-53",
            field: Double,
            tokens: &["1.00000000000000011102230246251565404236316680908203125"],
            old: Bits(0x3FF0_0000_0000_0000),
            width: Bits(0x3FF0_0000_0000_0000),
        },
        Case {
            label: "f64 above midpoint 1+2^-53",
            field: Double,
            tokens: &[ABOVE_64],
            old: Bits(0x3FF0_0000_0000_0001),
            width: Bits(0x3FF0_0000_0000_0001),
        },
        // f64::MAX + half an ulp is 2^1024 - 2^970, about 1.79769313486231580794e308.
        Case {
            label: "f64 MAX shortest",
            field: Double,
            tokens: &[
                "1.7976931348623157e308",
                "1.7976931348623157e+308",
                "1.7976931348623158e308",
            ],
            old: Bits(0x7FEF_FFFF_FFFF_FFFF),
            width: Bits(0x7FEF_FFFF_FFFF_FFFF),
        },
        Case {
            label: "f64 above MAX",
            field: Double,
            tokens: &["1.7976931348623159e308"],
            old: Refused,
            width: Refused,
        },
        Case {
            label: "f64 overflow",
            field: Double,
            tokens: &["1e309", "-1e309"],
            old: Refused,
            width: Refused,
        },
        Case {
            label: "f64 to least subnormal",
            field: Double,
            tokens: &["5e-324"],
            old: Bits(0x1),
            width: Bits(0x1),
        },
        Case {
            label: "f64 underflow",
            field: Double,
            tokens: &["1e-400"],
            old: Bits(0x0),
            width: Bits(0x0),
        },
        Case {
            label: "f64 negative underflow",
            field: Double,
            tokens: &["-1e-400"],
            old: Bits(0x8000_0000_0000_0000),
            width: Bits(0x8000_0000_0000_0000),
        },
        Case {
            label: "f64 zero",
            field: Double,
            tokens: &["0", "0.0", "0e5"],
            old: Bits(0x0),
            width: Bits(0x0),
        },
        Case {
            label: "f64 negative zero",
            field: Double,
            tokens: &["-0", "-0.0", "-0e5"],
            old: Bits(0x8000_0000_0000_0000),
            width: Bits(0x0),
        },
    ];

    /// Rows refused by the old reading and accepted at field width.
    const NEWLY_ACCEPTED: &[&str] = &[
        "f32 MAX shortest",
        "f32 MIN shortest",
        "f32 below overflow midpoint",
    ];
    /// Rows accepted by both, at different bits.
    const NEWLY_ROUNDED: &[&str] = &[
        "f32 2^100+2^76+1",
        "f32 above midpoint 1+2^-24",
        "f32 below midpoint 1+3*2^-24",
        "f32 negative zero",
        "f64 negative zero",
    ];

    /// The hand decimals and bits, checked by integer and power-of-two arithmetic
    /// alone: no decimal-to-binary parser is involved.
    #[test]
    fn hand_values_hold_by_exact_arithmetic() {
        let top = |low: u32| u128::MAX - (1u128 << low) + 1; // 2^128 - 2^low
        for (token, value) in [
            ("340282346638528859811704183484516925440", top(104)),
            ("340282356779733661637539395458142568448", top(103)),
            ("340282356779733661637539395458142568447", top(103) - 1),
            (
                "1267650675786093127411026624513",
                (1 << 100) + (1 << 76) + 1,
            ),
            ("1152921573326323713", (1 << 60) + (1 << 36) + 1),
            ("16777217", (1 << 24) + 1),
            ("9007199254740993", (1 << 53) + 1),
        ] {
            assert_eq!(token.parse::<u128>(), Ok(value), "{token}");
        }
        // 2^-n = 5^n / 10^n: the fraction digits of 1 + 2^-24, 1 + 3*2^-24, 1 + 2^-53.
        assert_eq!(5u128.pow(24), 59_604_644_775_390_625);
        assert_eq!(3 * 5u128.pow(24), 178_813_934_326_171_875);
        assert_eq!(
            5u128.pow(53),
            11_102_230_246_251_565_404_236_316_680_908_203_125
        );
        for (bits, value) in [
            (0x3F80_0001_u32, 1.0 + f32::EPSILON),
            (0x3F80_0002, 1.0 + 2.0 * f32::EPSILON),
            (0x7F7F_FFFF, f32::MAX),
            (0xFF7F_FFFF, f32::MIN),
            (0x0000_0001, f32::MIN_POSITIVE * f32::EPSILON),
            (0x2B80_0000, 2f32.powi(-40)),
            (0x4B80_0000, 2f32.powi(24)),
            (0x5D80_0001, 2f32.powi(60) + 2f32.powi(37)),
            (0x7180_0000, 2f32.powi(100)),
            (0x7180_0001, 2f32.powi(100) + 2f32.powi(77)),
            (0x3FC0_0000, 1.5),
            (0x8000_0000, -0.0),
        ] {
            assert_eq!(value.to_bits(), bits, "{value:e}");
        }
        for (bits, value) in [
            (0x3FF0_0000_0000_0001_u64, 1.0 + f64::EPSILON),
            (0x3FF0_0000_1000_0000, 1.0 + 2f64.powi(-24)),
            (0x7FEF_FFFF_FFFF_FFFF, f64::MAX),
            (0x0000_0000_0000_0001, f64::MIN_POSITIVE * f64::EPSILON),
            (0x3D70_0000_0000_0000, 2f64.powi(-40)),
            (0x4340_0000_0000_0000, 2f64.powi(53)),
            (0x8000_0000_0000_0000, -0.0),
        ] {
            assert_eq!(value.to_bits(), bits, "{value:e}");
        }
    }

    /// The hand-written field-width column agrees with a direct conversion. No adapter
    /// involved.
    #[test]
    fn expected_bits_match_direct_parsing() {
        for case in CASES {
            for token in case.tokens {
                // Negative zero is zero (GRPC-P-31), which no conversion knows.
                let token = &token.strip_prefix("-0").map_or(*token, |rest| match rest {
                    "" | ".0" | "e5" => "0",
                    _ => token,
                });
                assert_eq!(
                    case.field.parsed(token),
                    case.width,
                    "{}: {token}",
                    case.label
                );
            }
        }
    }

    /// Every number-token spelling stores the field-width value, and the quoted spelling
    /// the same, refusals included.
    #[test]
    fn number_tokens_read_once_at_field_width() {
        let mut wrong = Vec::new();
        for case in CASES {
            for token in case.tokens {
                let seen = observe(case.field, token);
                if seen != case.width {
                    wrong.push(format!(
                        "{}: {token} -> {seen:?}, expected {:?}",
                        case.label, case.width
                    ));
                }
                let quoted = observe(case.field, &format!("\"{token}\""));
                let expected = case.width;
                if quoted != expected {
                    wrong.push(format!(
                        "{}: \"{token}\" -> {quoted:?}, expected {expected:?}",
                        case.label
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Where field width parts from the old reading, by the table alone: three rows
    /// newly accepted, three rounded differently, negative zero without its sign, none newly
    /// refused.
    #[test]
    fn where_field_width_parts_from_the_old_reading() {
        let (mut accepted, mut rounded, mut refused) = (Vec::new(), Vec::new(), Vec::new());
        for case in CASES {
            match (case.old, case.width) {
                (old, width) if old == width => {}
                (Refused, _) => accepted.push(case.label),
                (_, Refused) => refused.push(case.label),
                _ => rounded.push(case.label),
            }
        }
        assert_eq!(accepted, NEWLY_ACCEPTED);
        assert_eq!(rounded, NEWLY_ROUNDED);
        assert!(refused.is_empty(), "{refused:?}");
    }

    /// `{"<list>": [x]}` as a typed caller serializes it.
    fn typed<T: Serialize>(list: &str, x: T) -> JsonValue {
        JsonValue::from_native_with_limits(&BTreeMap::from([(list, [x])]), JsonLimits::default())
            .expect("a typed value converts")
    }

    /// Values a typed caller serializes, and the ProtoJSON printer's own output, read
    /// back as the value they came from, boundaries included: the old reading refused
    /// typed and printed `f32::MAX` and `f32::MIN`.
    #[test]
    fn typed_and_printed_values_read_back_unchanged() {
        let singles = [
            0.1,
            0.2,
            0.3,
            1.0 + f32::EPSILON,
            1.0 / 3.0,
            -2.5,
            16_777_216.0,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::MAX,
            f32::MIN,
        ];
        let reals = [
            0.1,
            0.2,
            0.3,
            1.0 + f64::EPSILON,
            1.0 / 3.0,
            -2.5,
            9_007_199_254_740_992.0,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::MAX,
            f64::MIN,
        ];
        let values = (singles
            .iter()
            .map(|x| ("singles", Value::F32(*x), typed("singles", *x))))
        .chain(
            reals
                .iter()
                .map(|x| ("reals", Value::F64(*x), typed("reals", *x))),
        );
        let mut wrong = Vec::new();
        for (list, value, sent) in values {
            let expected = outcome(&value);
            let mut message = DynamicMessage::new(descriptor(REALS));
            message.set_field_by_name(list, Value::List(vec![value.clone()]));
            let printed = json_from_message(&descriptor(REALS), message.encode_to_vec().into())
                .expect("printer output");
            for (route, input) in [("typed", &sent), ("printed", &printed)] {
                let token = (input.view().get(list))
                    .and_then(|items| items.element(0))
                    .and_then(JsonRef::number_text)
                    .unwrap_or("<not a number>");
                let seen = input_message(&descriptor(REALS), input)
                    .map_or(Refused, |message| outcome(&item(&field(&message, list), 0)));
                if seen != expected {
                    wrong.push(format!(
                        "{route} {value:?} as {token}: {seen:?}, expected {expected:?}"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    type Read = fn(&DynamicMessage) -> Value;

    /// Each value in each position; `$` in a position's input stands for the value.
    fn across(positions: &[(&str, Read)], values: &[(&str, Seen)]) -> Vec<String> {
        let mut wrong = Vec::new();
        for (token, expected) in values {
            for (template, read) in positions {
                let input = template.replace('$', token);
                let seen = decode(&input).map_or(Refused, |message| outcome(&read(&message)));
                if seen != *expected {
                    wrong.push(format!("{input}: {seen:?}, expected {expected:?}"));
                }
            }
        }
        wrong
    }

    /// Every `float` position (singular under both names, repeated, map value,
    /// `FloatValue`, nested, and `Any` payloads with `@type` first or last, a wrapper
    /// payload, and an `Any` in an `Any`) reads a number token at binary32, quoted or not,
    /// and the special values.
    #[test]
    fn every_float_position_reads_at_binary32() {
        let positions: &[(&str, Read)] = &[
            (r#"{"single": $}"#, |m| field(m, "single")),
            (r#"{"snakeSingle": $}"#, |m| field(m, "snake_single")),
            (r#"{"snake_single": $}"#, |m| field(m, "snake_single")),
            (r#"{"singles": [0, $]}"#, |m| item(&field(m, "singles"), 1)),
            (r#"{"table": {"k": $}}"#, |m| entry(&field(m, "table"), "k")),
            (r#"{"boxed": $}"#, |m| unboxed(&field(m, "boxed"))),
            (r#"{"child": {"child": {"boxed": $}}}"#, |m| {
                unboxed(&field(
                    nested(&field(nested(&field(m, "child")), "child")),
                    "boxed",
                ))
            }),
            (
                r#"{"any": {"@type": "type.googleapis.com/local.width.Reals", "single": $}}"#,
                |m| field(&carried(m, REALS), "single"),
            ),
            (
                r#"{"any": {"table": {"k": $}, "@type": "type.googleapis.com/local.width.Reals"}}"#,
                |m| entry(&field(&carried(m, REALS), "table"), "k"),
            ),
            (
                r#"{"any": {"@type": "type.googleapis.com/google.protobuf.FloatValue", "value": $}}"#,
                |m| field(&carried(m, FLOAT), "value"),
            ),
            (
                r#"{"any": {"value": $, "@type": "type.googleapis.com/google.protobuf.FloatValue"}}"#,
                |m| field(&carried(m, FLOAT), "value"),
            ),
            (
                r#"{"any": {"@type": "type.googleapis.com/google.protobuf.Any", "value":
                    {"@type": "type.googleapis.com/local.width.Reals", "boxed": $}}}"#,
                |m| unboxed(&field(&unpack(&carried(m, ANY), REALS), "boxed")),
            ),
        ];
        let values = [
            (ABOVE, Bits(0x3F80_0001)),
            ("3.4028235e+38", Bits(0x7F7F_FFFF)),
            ("-3.4028235e+38", Bits(0xFF7F_FFFF)),
            ("1e39", Refused),
            ("-1e39", Refused),
            (r#""1.000000059604644775390625001""#, Bits(0x3F80_0001)),
            (r#""Infinity""#, Bits(0x7F80_0000)),
            (r#""-Infinity""#, Bits(0xFF80_0000)),
            (r#""NaN""#, Nan),
            (r#""1e39""#, Refused),
        ];
        let wrong = across(positions, &values);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The same for `double`, where the old reading already rounded once: a control.
    #[test]
    fn every_double_position_reads_at_binary64() {
        let positions: &[(&str, Read)] = &[
            (r#"{"real": $}"#, |m| field(m, "real")),
            (r#"{"reals": [0, $]}"#, |m| item(&field(m, "reals"), 1)),
            (r#"{"boxedReal": $}"#, |m| unboxed(&field(m, "boxed_real"))),
            (r#"{"boxed_real": $}"#, |m| unboxed(&field(m, "boxed_real"))),
            (r#"{"child": {"real": $}}"#, |m| {
                field(nested(&field(m, "child")), "real")
            }),
            (
                r#"{"any": {"real": $, "@type": "type.googleapis.com/local.width.Reals"}}"#,
                |m| field(&carried(m, REALS), "real"),
            ),
            (
                r#"{"any": {"@type": "type.googleapis.com/google.protobuf.DoubleValue", "value": $}}"#,
                |m| field(&carried(m, DOUBLE), "value"),
            ),
        ];
        let values = [
            (ABOVE_64, Bits(0x3FF0_0000_0000_0001)),
            (ABOVE, Bits(0x3FF0_0000_1000_0000)),
            ("1.7976931348623157e+308", Bits(0x7FEF_FFFF_FFFF_FFFF)),
            ("1e309", Refused),
            (
                r#""1.000000000000000111022302462515654042363166809082031251""#,
                Bits(0x3FF0_0000_0000_0001),
            ),
            (r#""-Infinity""#, Bits(0xFFF0_0000_0000_0000)),
            (r#""NaN""#, Nan),
            (r#""1e309""#, Refused),
        ];
        let wrong = across(positions, &values);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Free-form `Struct` numbers are doubles and keep the binary64 reading: the
    /// binary32 midpoint token stays the binary64 midpoint 1 + 2^-24.
    #[test]
    fn struct_numbers_keep_the_binary64_reading() {
        let input = r#"{"free": {"x": 1.000000059604644775390625001, "n": 7}}"#;
        let message = decode(input).unwrap_or_else(|error| panic!("{input}: refused: {error}"));
        let fields = field(nested(&field(&message, "free")), "fields");
        let number = |key: &str| outcome(&field(nested(&entry(&fields, key)), "number_value"));
        assert_eq!(number("x"), Bits(0x3FF0_0000_1000_0000));
        assert_eq!(number("n"), Bits(0x401C_0000_0000_0000));
    }

    /// A JSON name equal to another field's proto name resolves as the parser resolves
    /// it, JSON name first, so the width follows the field the parser fills. Read as
    /// the double `y`, `{"y": ABOVE}` would narrow to 1.0 in `x`.
    #[test]
    fn crossed_json_names_read_at_the_resolved_width() {
        let content = JsonValue::parse(CROSSED).expect("test descriptor JSON");
        let Ok(pool) = crate::descriptor::pool(content.view()) else {
            eprintln!("[skipped] the pool refuses crossed json_names; the case cannot arise");
            return;
        };
        let crossed = pool
            .get_message_by_name("local.crossed.Crossed")
            .expect("Crossed");
        for (member, name, expected) in [
            ("y", "x", Bits(0x3F80_0001)),
            ("x", "x", Bits(0x3F80_0001)),
            ("z", "y", Bits(0x3FF0_0000_1000_0000)),
        ] {
            let input = format!(r#"{{"{member}": {ABOVE}}}"#);
            let message = input_message(&crossed, &JsonValue::parse(&input).expect("test JSON"))
                .unwrap_or_else(|error| panic!("{input}: refused: {error}"));
            assert_eq!(outcome(&field(&message, name)), expected, "{input}");
        }
    }
}

/// Messages in a map and in a real `oneof`, with ordinary, absent and empty values, through
/// the adapter's own [`input_message`] and [`json_from_message`]. Expected values and wires
/// are written by hand. Map entries and members are compared by value, never by order.
///
/// `picked` and `title` exclude each other: the descriptor says so, and a wire that sends
/// both in turn is answered with the last. Split `picked` records, repeated map keys and
/// outer values beside inner ones are valid wires too, and are answered by their protobuf
/// meaning. Only declared fields are looked at. JSON that names both choices is not tried
/// here, nor is a malformed wire or a limit, and no OBI, `resolve` or RPC is involved.
#[cfg(test)]
mod map_choice {
    use std::collections::BTreeMap;

    use prost_reflect::{MapKey, Value};

    use super::*;

    /// A `StockLevel` with `count`, an `optional` `held`, a map, and a real `oneof` of `picked`
    /// and `title`. Map values and `picked` are themselves `StockLevel`s.
    const CONTENT: &str = r#"{"file":[{"name":"map_choice.proto","package":"local.b1","syntax":"proto3",
      "messageType":[{"name":"StockLevel","field":[
        {"name":"count","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"count"},
        {"name":"held","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":1,"proto3Optional":true,"jsonName":"held"},
        {"name":"stock_map","number":13,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.b1.StockLevel.StockMapEntry","jsonName":"stockMap"},
        {"name":"picked","number":14,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.b1.StockLevel","oneofIndex":0,"jsonName":"picked"},
        {"name":"title","number":15,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","oneofIndex":0,"jsonName":"title"}],
        "nestedType":[{"name":"StockMapEntry","field":[
          {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
          {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.b1.StockLevel","jsonName":"value"}],
          "options":{"mapEntry":true}}],
        "oneofDecl":[{"name":"selection"},{"name":"_held"}]}]}]}"#;

    /// A `StockLevel` as plain data; `held` and `choice` keep their presence.
    #[derive(Debug, Default, PartialEq)]
    struct Level {
        count: i32,
        held: Option<i32>,
        stock_map: BTreeMap<String, Level>,
        choice: Option<Choice>,
    }

    #[derive(Debug, PartialEq)]
    enum Choice {
        Picked(Box<Level>),
        Title(String),
    }

    fn child(count: i32, held: Option<i32>) -> Level {
        Level {
            count,
            held,
            ..Level::default()
        }
    }
    fn holding<const N: usize>(entries: [(&str, Level); N]) -> Level {
        Level {
            stock_map: entries.map(|(key, value)| (key.to_owned(), value)).into(),
            ..Level::default()
        }
    }
    fn choosing(choice: Choice) -> Level {
        Level {
            choice: Some(choice),
            ..Level::default()
        }
    }

    fn json(text: &str) -> JsonValue {
        JsonValue::parse(text).expect("test JSON")
    }
    fn descriptor() -> MessageDescriptor {
        crate::descriptor::pool(json(CONTENT).view())
            .expect("test descriptor set")
            .get_message_by_name("local.b1.StockLevel")
            .expect("StockLevel")
    }

    /// Every declared field present in `message`, by the message's own presence.
    fn read(message: &DynamicMessage) -> Level {
        let descriptor = message.descriptor();
        let mut level = Level::default();
        for field in descriptor.fields() {
            if !message.has_field(&field) {
                continue;
            }
            match (field.name(), message.get_field(&field).into_owned()) {
                ("count", Value::I32(count)) => level.count = count,
                ("held", Value::I32(held)) => level.held = Some(held),
                ("stock_map", Value::Map(entries)) => {
                    for (key, value) in entries {
                        let (MapKey::String(key), Value::Message(value)) = (key, value) else {
                            panic!("stock_map holds strings to messages")
                        };
                        level.stock_map.insert(key, read(&value));
                    }
                }
                ("picked", Value::Message(inner)) => {
                    let choice = Choice::Picked(Box::new(read(&inner)));
                    assert_eq!(level.choice.replace(choice), None, "two choices");
                }
                ("title", Value::String(title)) => {
                    let choice = Choice::Title(title);
                    assert_eq!(level.choice.replace(choice), None, "two choices");
                }
                (name, value) => panic!("{name} is {value:?}"),
            }
        }
        level
    }

    /// `text` is read as `expected`. What that message encodes to, and each hand-written
    /// wire, is answered as `text`, and the answer itself is read as `expected` again.
    #[track_caller]
    fn assert_crosses(text: &str, wires: &[&[u8]], expected: &Level) {
        let descriptor = descriptor();
        let message = input_message(&descriptor, &json(text))
            .unwrap_or_else(|error| panic!("{text}: refused: {error}"));
        assert_eq!(&read(&message), expected, "{text}: input");

        let encoded = message.encode_to_vec();
        for wire in wires.iter().copied().chain([encoded.as_slice()]) {
            let answer = json_from_message(&descriptor, wire.to_vec().into())
                .unwrap_or_else(|error| panic!("{text}: {wire:02x?}: {error}"));
            assert_eq!(
                answer.semantic_eq(&json(text)),
                Some(true),
                "{wire:02x?}: answered {}, expected {text}",
                answer.text()
            );
            let again = input_message(&descriptor, &answer)
                .unwrap_or_else(|error| panic!("{}: refused: {error}", answer.text()));
            assert_eq!(&read(&again), expected, "{text}: {wire:02x?}: read again");
        }
    }

    // Keys: 0x10 `held`, 0x6a `stock_map`, 0x72 `picked`, 0x7a `title`; inside a map
    // entry, 0x0a is the key and 0x12 the value.

    #[test]
    fn held_zero_is_present_and_absent_held_is_not() {
        assert_crosses(r#"{"held":0}"#, &[&[0x10, 0x00]], &child(0, Some(0)));
        assert_crosses("{}", &[&[]], &Level::default());
    }

    #[test]
    fn picked_and_title_stay_distinct_choices() {
        assert_crosses(
            r#"{"picked":{"count":4,"held":0}}"#,
            &[
                &[0x72, 0x04, 0x08, 0x04, 0x10, 0x00],
                &[0x72, 0x04, 0x10, 0x00, 0x08, 0x04],
            ],
            &choosing(Choice::Picked(Box::new(child(4, Some(0))))),
        );
        // Without `held`, the same choice has no `held` member.
        assert_crosses(
            r#"{"picked":{"count":4}}"#,
            &[&[0x72, 0x02, 0x08, 0x04]],
            &choosing(Choice::Picked(Box::new(child(4, None)))),
        );
        assert_crosses(
            r#"{"title":"B"}"#,
            &[&[0x7a, 0x01, b'B']],
            &choosing(Choice::Title("B".to_owned())),
        );
    }

    /// `picked` and `title` share the one real `oneof`. `held` is alone in the synthetic
    /// one that carries its presence, and the other fields are in none.
    #[test]
    fn only_picked_and_title_exclude_each_other() {
        let descriptor = descriptor();
        for (name, expected) in [
            ("count", None),
            ("held", Some(("_held", true))),
            ("stock_map", None),
            ("picked", Some(("selection", false))),
            ("title", Some(("selection", false))),
        ] {
            let field = descriptor.get_field_by_name(name).expect(name);
            let group = field.containing_oneof();
            let group = group.as_ref().map(|g| (g.name(), g.is_synthetic()));
            assert_eq!(group, expected, "{name}");
        }
    }

    /// Unlike a string without presence, `title` is kept at its default.
    #[test]
    fn an_empty_title_is_still_the_choice() {
        assert_crosses(
            r#"{"title":""}"#,
            &[&[0x7a, 0x00]],
            &choosing(Choice::Title(String::new())),
        );
    }

    /// The control: both choices in one valid wire, one after the other. Were they ordinary
    /// fields, both would be answered. Switching back starts from an empty `picked`, so
    /// `count` does not return.
    #[test]
    fn a_later_choice_on_the_wire_replaces_the_earlier_one() {
        let count: &[u8] = &[0x72, 0x02, 0x08, 0x04]; // picked { count: 4 }
        let held: &[u8] = &[0x72, 0x02, 0x10, 0x00]; // picked { held: 0 }
        let title: &[u8] = &[0x7a, 0x01, b'B']; // title: "B"
        let untitled: &[u8] = &[0x7a, 0x00]; // title: ""
        assert_crosses(
            r#"{"title":"B"}"#,
            &[&[count, title].concat()],
            &choosing(Choice::Title("B".to_owned())),
        );
        assert_crosses(
            r#"{"title":""}"#,
            &[&[count, untitled].concat()],
            &choosing(Choice::Title(String::new())),
        );
        assert_crosses(
            r#"{"picked":{"count":4}}"#,
            &[&[title, count].concat()],
            &choosing(Choice::Picked(Box::new(child(4, None)))),
        );
        assert_crosses(
            r#"{"picked":{"held":0}}"#,
            &[&[count, title, held].concat()],
            &choosing(Choice::Picked(Box::new(child(0, Some(0))))),
        );
    }

    #[test]
    fn an_empty_child_is_present() {
        assert_crosses(
            r#"{"stockMap":{"a":{}}}"#,
            &[&[0x6a, 0x05, 0x0a, 0x01, b'a', 0x12, 0x00]],
            &holding([("a", Level::default())]),
        );
        assert_crosses(
            r#"{"picked":{}}"#,
            &[&[0x72, 0x00]],
            &choosing(Choice::Picked(Box::default())),
        );
    }

    #[test]
    fn two_map_entries_keep_their_own_values_in_either_order() {
        let a = [0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x08, 0x04]; // count = 4
        let b = [0x6a, 0x07, 0x0a, 0x01, b'b', 0x12, 0x02, 0x10, 0x00]; // held = 0
        assert_crosses(
            r#"{"stockMap":{"a":{"count":4},"b":{"held":0}}}"#,
            &[&[a, b].concat(), &[b, a].concat()],
            &holding([("a", child(4, None)), ("b", child(0, Some(0)))]),
        );
    }

    // Valid wires that are not the ones an encoder writes. The records and what they mean are
    // those of `tests/value_choice.rs`, `value_map.rs` and `value_outer.rs`, which stop at
    // the protobuf value or its plain rendering.

    const COUNT: &[u8] = &[0x08, 0x09]; // the outer count = 9
    const HELD_ZERO: &[u8] = &[0x10, 0x00]; // the outer held = 0

    const PICKED_COUNT: &[u8] = &[0x72, 0x02, 0x08, 0x04]; // count = 4
    const PICKED_HELD: &[u8] = &[0x72, 0x02, 0x10, 0x05]; // held = 5
    const PICKED_HELD_ZERO: &[u8] = &[0x72, 0x02, 0x10, 0x00];
    const PICKED_EMPTY: &[u8] = &[0x72, 0x00];

    const A_COUNT: &[u8] = &[0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x08, 0x04]; // count = 4
    const A_HELD: &[u8] = &[0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x10, 0x05]; // held = 5
    const A_HELD_ZERO: &[u8] = &[0x6a, 0x07, 0x0a, 0x01, b'a', 0x12, 0x02, 0x10, 0x00];
    const A_EMPTY: &[u8] = &[0x6a, 0x05, 0x0a, 0x01, b'a', 0x12, 0x00];
    const B_HELD: &[u8] = &[0x6a, 0x07, 0x0a, 0x01, b'b', 0x12, 0x02, 0x10, 0x05]; // held = 5

    fn picked(count: i32, held: Option<i32>) -> Level {
        choosing(Choice::Picked(Box::new(child(count, held))))
    }
    /// `inside` with the outer `count = 9` and `held = 0` beside it.
    fn beside(inside: Level) -> Level {
        Level {
            count: 9,
            held: Some(0),
            ..inside
        }
    }

    /// Records of `picked` with no other choice between them are one `picked`: each adds or
    /// replaces only the fields it carries, and an empty one clears nothing.
    #[test]
    fn split_picked_records_are_answered_as_one() {
        assert_crosses(
            r#"{"picked":{"count":4,"held":5}}"#,
            &[
                &[PICKED_COUNT, PICKED_HELD].concat(),
                &[PICKED_HELD, PICKED_COUNT].concat(),
                &[PICKED_COUNT, PICKED_HELD, PICKED_EMPTY].concat(),
            ],
            &picked(4, Some(5)),
        );
        // A later zero replaces `held` and is still present; `count` stays.
        assert_crosses(
            r#"{"picked":{"count":4,"held":0}}"#,
            &[
                &[PICKED_COUNT, PICKED_HELD_ZERO].concat(),
                &[PICKED_COUNT, PICKED_HELD, PICKED_HELD_ZERO].concat(),
            ],
            &picked(4, Some(0)),
        );
    }

    /// Unlike `picked`, a repeated key does not merge: its last value is the whole value, even
    /// when empty. The answer has one member for the key, and other keys keep theirs.
    #[test]
    fn a_repeated_map_key_is_answered_with_its_last_value() {
        assert_crosses(
            r#"{"stockMap":{"a":{"held":5}}}"#,
            &[&[A_COUNT, A_HELD].concat()],
            &holding([("a", child(0, Some(5)))]),
        );
        assert_crosses(
            r#"{"stockMap":{"a":{"count":4}}}"#,
            &[&[A_HELD, A_COUNT].concat()],
            &holding([("a", child(4, None))]),
        );
        assert_crosses(
            r#"{"stockMap":{"a":{"held":0}}}"#,
            &[&[A_COUNT, A_HELD_ZERO].concat()],
            &holding([("a", child(0, Some(0)))]),
        );
        assert_crosses(
            r#"{"stockMap":{"a":{},"b":{"held":5}}}"#,
            &[&[A_COUNT, B_HELD, A_EMPTY].concat()],
            &holding([("a", Level::default()), ("b", child(0, Some(5)))]),
        );
    }

    /// The outer `count` and `held = 0` are answered beside the fields of the same names
    /// inside, in three record orders beside `picked` and one beside the map, and do not
    /// change how the inner ones combine.
    #[test]
    fn outer_values_are_answered_beside_inner_ones() {
        assert_crosses(
            r#"{"count":9,"held":0,"picked":{"count":4,"held":5}}"#,
            &[
                &[COUNT, HELD_ZERO, PICKED_COUNT, PICKED_HELD].concat(),
                &[PICKED_COUNT, COUNT, HELD_ZERO, PICKED_HELD].concat(),
                &[PICKED_COUNT, PICKED_HELD, HELD_ZERO, COUNT].concat(),
            ],
            &beside(picked(4, Some(5))),
        );
        assert_crosses(
            r#"{"count":9,"held":0,"stockMap":{"a":{"held":0},"b":{"held":5}}}"#,
            &[&[A_COUNT, COUNT, B_HELD, HELD_ZERO, A_HELD_ZERO].concat()],
            &beside(holding([
                ("a", child(0, Some(0))),
                ("b", child(0, Some(5))),
            ])),
        );
        // The control: neither level supplies a field that only the other has.
        assert_crosses(
            r#"{"count":9,"picked":{"held":0}}"#,
            &[&[COUNT, PICKED_HELD_ZERO].concat()],
            &Level {
                count: 9,
                ..picked(0, Some(0))
            },
        );
        assert_crosses(
            r#"{"held":0,"stockMap":{"a":{"count":4}}}"#,
            &[&[HELD_ZERO, A_COUNT].concat()],
            &Level {
                held: Some(0),
                ..holding([("a", child(4, None))])
            },
        );
    }

    /// The names of `StockLevel` inside a map value or a `oneof` are single words, spelled
    /// alike in Protobuf and JSON. Here, under a descriptor of its own, every field has a
    /// lowerCamelCase JSON name that differs from its proto name.
    #[test]
    fn map_values_and_choices_use_lower_camel_case_names() {
        const STOCK: &str = r#"{"file":[{"name":"names.proto","package":"local.names","syntax":"proto3",
          "messageType":[{"name":"Stock","field":[
            {"name":"items_by_code","number":1,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.names.Stock.ItemsByCodeEntry","jsonName":"itemsByCode"}],
            "nestedType":[{"name":"ItemsByCodeEntry","field":[
              {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
              {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.names.Item","jsonName":"value"}],
              "options":{"mapEntry":true}}]},
           {"name":"Item","field":[
            {"name":"item_count","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"itemCount"},
            {"name":"reserved_count","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":1,"proto3Optional":true,"jsonName":"reservedCount"},
            {"name":"short_name","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","oneofIndex":0,"jsonName":"shortName"},
            {"name":"size_code","number":4,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":0,"jsonName":"sizeCode"}],
            "oneofDecl":[{"name":"label"},{"name":"_reserved_count"}]}]}]}"#;
        let text = r#"{"itemsByCode":{
            "a":{"itemCount":4,"reservedCount":0,"shortName":""},
            "b":{"sizeCode":0}}}"#;
        let wire: &[u8] = &[
            0x0a, 0x0b, 0x0a, 0x01, b'a', 0x12, 0x06, // "a", a value of 6 bytes
            0x08, 0x04, 0x10, 0x00, 0x1a, 0x00, // item_count, reserved_count, short_name
            0x0a, 0x07, 0x0a, 0x01, b'b', 0x12, 0x02, // "b", a value of 2 bytes
            0x20, 0x00, // size_code
        ];
        let descriptor = crate::descriptor::pool(json(STOCK).view())
            .expect("test descriptor set")
            .get_message_by_name("local.names.Stock")
            .expect("Stock");

        let answer = json_from_message(&descriptor, wire.to_vec().into()).expect("a JSON value");
        assert_eq!(
            answer.semantic_eq(&json(text)),
            Some(true),
            "answered {}, expected {text}",
            answer.text()
        );

        // The emitted spelling is read back as the message that was sent.
        let again = input_message(&descriptor, &answer).expect("the answer is read");
        let sent = DynamicMessage::decode(descriptor, wire).expect("decodes");
        assert_eq!(again, sent);
        let entries = again.get_field_by_name("items_by_code").expect("the map");
        let entries = entries.as_map().expect("a map");
        assert_eq!(entries.len(), 2);
        for (key, expected) in [
            ("a", &["item_count", "reserved_count", "short_name"][..]),
            ("b", &["size_code"][..]),
        ] {
            let item = entries[&MapKey::String(key.to_owned())]
                .as_message()
                .expect("a message");
            for name in ["item_count", "reserved_count", "short_name", "size_code"] {
                let present = item.has_field_by_name(name);
                assert_eq!(present, expected.contains(&name), "{key}: {name}");
            }
        }
    }
}

/// `BLUE` through [`input_message`] and [`json_from_message`], against a typed peer that holds
/// the correct schema, when `Shade` is two public imports away. The import graph and `Ask` are
/// those of `tests/enum_values.rs`, which has the scoping rule and shows which enum is bound.
///
/// Only the relative name `Shade` is used here. prost-reflect 0.16.5 alone binds it to the wrong
/// enum with no error; `src/imports.rs` prevents that.
#[cfg(test)]
mod enum_imports {
    use std::collections::BTreeMap;

    use super::*;

    /// `case.proto` with its imports left open. Here `Shade` means `demo.cart.Shade`.
    const CONTENT: &str = r#"{"file":[
      {"name":"near.proto","package":"demo.cart","syntax":"proto3",
       "enumType":[{"name":"Shade","value":[{"name":"UNKNOWN","number":0},{"name":"BLUE","number":1}]}]},
      {"name":"outer.proto","package":"demo","syntax":"proto3",
       "enumType":[{"name":"Shade","value":[{"name":"UNKNOWN","number":0},{"name":"BLUE","number":2}]}]},
      {"name":"mid.proto","package":"demo.cart","syntax":"proto3","dependency":["near.proto"],"publicDependency":[0]},
      {"name":"dep.proto","package":"demo.cart","syntax":"proto3","dependency":["mid.proto"],"publicDependency":[0]},
      {"name":"case.proto","package":"demo.cart","syntax":"proto3","dependency":[$IMPORTS],
       "messageType":[{"name":"Ask","field":[
          {"name":"tone","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":"Shade","jsonName":"tone"},
          {"name":"tones","number":2,"label":"LABEL_REPEATED","type":"TYPE_ENUM","typeName":"Shade","jsonName":"tones"},
          {"name":"named","number":3,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".demo.cart.Ask.NamedEntry","jsonName":"named"}],
        "nestedType":[{"name":"NamedEntry","field":[
            {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
            {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":"Shade","jsonName":"value"}],
           "options":{"mapEntry":true}}]}]}]}"#;

    const TWO_HOPS: &str = r#""dep.proto","outer.proto""#;
    /// [`TWO_HOPS`] and a direct import, which adds nothing new to what is visible.
    const DIRECT: &str = r#""dep.proto","outer.proto","near.proto""#;

    /// `demo.cart.Shade` and its `Ask`, by hand for prost's own codec.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, prost::Enumeration)]
    #[repr(i32)]
    enum PeerShade {
        Unknown = 0,
        Blue = 1,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    struct PeerAsk {
        #[prost(enumeration = "PeerShade", tag = "1")]
        tone: i32,
        #[prost(enumeration = "PeerShade", repeated, tag = "2")]
        tones: Vec<i32>,
        #[prost(btree_map = "string, enumeration(PeerShade)", tag = "3")]
        named: BTreeMap<String, i32>,
    }

    /// One `Ask`: the caller's JSON, the peer's value and the bytes the peer writes.
    struct Case {
        json: &'static str,
        peer: PeerAsk,
        wire: &'static [u8],
    }

    const BLUE: i32 = PeerShade::Blue as i32;
    const UNKNOWN: i32 = PeerShade::Unknown as i32;

    fn singular() -> Case {
        Case {
            json: r#"{"tone":"BLUE"}"#,
            peer: PeerAsk {
                tone: BLUE,
                ..PeerAsk::default()
            },
            wire: b"\x08\x01",
        }
    }
    fn repeated() -> Case {
        Case {
            json: r#"{"tones":["BLUE","UNKNOWN","BLUE"]}"#,
            peer: PeerAsk {
                tones: vec![BLUE, UNKNOWN, BLUE],
                ..PeerAsk::default()
            },
            wire: b"\x12\x03\x01\x00\x01",
        }
    }
    /// One entry, because the order of a map's entries on the wire is not defined.
    fn map() -> Case {
        Case {
            json: r#"{"named":{"sky":"BLUE"}}"#,
            peer: PeerAsk {
                named: BTreeMap::from([("sky".to_owned(), BLUE)]),
                ..PeerAsk::default()
            },
            wire: b"\x1a\x07\x0a\x03sky\x10\x01",
        }
    }

    /// The caller's JSON is what the peer receives, and the peer's bytes are answered as that
    /// JSON. One assertion over both directions, so a failure shows both.
    #[track_caller]
    fn assert_crosses(imports: &str, case: &Case) {
        let content = CONTENT.replace("$IMPORTS", imports);
        let content = JsonValue::parse(&content).expect("test descriptor JSON");
        let ask = crate::descriptor::pool(content.view())
            .expect("a valid descriptor set")
            .get_message_by_name("demo.cart.Ask")
            .expect("Ask");

        let input = JsonValue::parse(case.json).expect("test JSON");
        let sent = input_message(&ask, &input)
            .unwrap_or_else(|error| panic!("{}: refused: {error}", case.json))
            .encode_to_vec();
        let received = PeerAsk::decode(sent.as_slice()).expect("the peer decodes the request");
        let answer = json_from_message(&ask, case.wire.to_vec().into())
            .unwrap_or_else(|error| panic!("{:02x?}: {error}", case.wire));
        let answer = answer.text().replace(char::is_whitespace, "");
        assert_eq!(
            (&received, answer.as_str()),
            (&case.peer, case.json),
            "sent {sent:02x?}, the peer writes {:02x?}",
            case.wire
        );
    }

    /// The hand-written wires are the ones prost's own codec writes, with no adapter or
    /// descriptor involved. prost-reflect is built on prost, so this is not fully independent.
    #[test]
    fn control_the_typed_peer_writes_the_expected_wires() {
        for case in [singular(), repeated(), map()] {
            assert_eq!(case.peer.encode_to_vec(), case.wire, "{}", case.json);
        }
    }

    #[test]
    fn control_a_direct_import_crosses_blue() {
        for case in [singular(), repeated(), map()] {
            assert_crosses(DIRECT, &case);
        }
    }

    #[test]
    fn two_public_hops_cross_blue() {
        for case in [singular(), repeated(), map()] {
            assert_crosses(TWO_HOPS, &case);
        }
    }
}

/// The set `protoc` wrote for the graph of [`enum_imports`], through [`input_message`] and
/// [`json_from_message`]. `tests/enum_compiled.rs` shows which enum that set binds, but encodes
/// with prost-reflect alone; `enum_imports` crosses JSON, but over a handwritten relative name.
///
/// The number 2 has no name in the correct `demo.cart.Shade`, so it stays a number both ways. It
/// is `BLUE` in the wrong `demo.Shade`, so a set bound to that enum fails every case here.
///
/// prost-reflect 0.16.5 alone refuses the set; `src/imports.rs` makes it buildable.
#[cfg(test)]
mod enum_compiled_json {
    use prost_types::FileDescriptorSet;

    use super::*;

    const COMPILED: &str = include_str!("../tests/fixtures/public_enum/compiled.hex");

    /// The canonical JSON of an `Ask` and its wire, both written by hand from `case.proto`.
    const CASES: [(&str, &[u8]); 6] = [
        (r#"{"tone":"BLUE"}"#, b"\x08\x01"),
        (r#"{"tone":2}"#, b"\x08\x02"),
        (
            r#"{"tones":["BLUE","UNKNOWN","BLUE"]}"#,
            b"\x12\x03\x01\x00\x01",
        ),
        (r#"{"tones":[2,"UNKNOWN","BLUE"]}"#, b"\x12\x03\x02\x00\x01"),
        (
            r#"{"named":{"sky":"BLUE"}}"#,
            b"\x1a\x07\x0a\x03sky\x10\x01",
        ),
        (r#"{"named":{"sky":2}}"#, b"\x1a\x07\x0a\x03sky\x10\x02"),
    ];

    /// What the adapter sends for a case's JSON and answers for its wire. `Err` is a refusal.
    #[derive(Debug, PartialEq)]
    struct Crossing {
        json: &'static str,
        sent: Result<Vec<u8>, String>,
        answered: Result<String, String>,
    }

    fn compiled() -> Vec<u8> {
        COMPILED
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).expect("a hex byte"))
            .collect()
    }

    /// `Ask` in the pool the adapter builds from `set`, carried as object `content`.
    fn ask(set: Vec<u8>) -> Result<MessageDescriptor, String> {
        let set_type = FileDescriptorSet::default().descriptor();
        let content = json_from_message(&set_type, set.into()).expect("the set has a JSON value");
        let pool = crate::descriptor::pool(content.view()).map_err(|error| error.to_string())?;
        Ok(pool.get_message_by_name("demo.cart.Ask").expect("Ask"))
    }

    /// Both directions of every case in one comparison, so a failure shows them all.
    #[track_caller]
    fn assert_every_case_crosses(ask: &MessageDescriptor) {
        let seen = CASES.map(|(json, wire)| {
            let input = JsonValue::parse(json).expect("test JSON");
            Crossing {
                json,
                sent: input_message(ask, &input)
                    .map(|message| message.encode_to_vec())
                    .map_err(|error| error.to_string()),
                answered: json_from_message(ask, wire.to_vec().into())
                    .map(|answer| answer.text().replace(char::is_whitespace, ""))
                    .map_err(|error| error.to_string()),
            }
        });
        let expected = CASES.map(|(json, wire)| Crossing {
            json,
            sent: Ok(wire.to_vec()),
            answered: Ok(json.to_owned()),
        });
        assert_eq!(seen, expected, "the set was bound, but a value is wrong");
    }

    /// The same set, edited here so that `case.proto` also imports `near.proto` directly. That
    /// changes no meaning and needs no second public import, so this checks the cases themselves.
    #[test]
    fn control_with_a_direct_import_added_every_shape_crosses() {
        let mut set = FileDescriptorSet::decode(compiled().as_slice()).expect("a descriptor set");
        let mut files = set.file.iter_mut();
        let case = files.find(|file| file.name() == "case.proto");
        let case = case.expect("case.proto");
        case.dependency.push("near.proto".to_owned());
        let ask = ask(set.encode_to_vec()).unwrap_or_else(|why| panic!("REFUSED: {why}"));
        assert_every_case_crosses(&ask);
    }

    /// The bytes `protoc` wrote, unedited. A refusal fails; it is never skipped.
    #[test]
    fn the_compiled_set_crosses_every_shape() {
        let ask = ask(compiled()).unwrap_or_else(|why| panic!("REFUSED: {why}"));
        assert_every_case_crosses(&ask);
    }
}

/// `Duration` and `Timestamp` strings, `int64` map keys and a `FieldMask` path in both
/// directions, non-finite floats in output, and URL-safe or unpadded base64 in input, through
/// [`input_message`] and [`json_from_message`]. The wires and the JSON strings are written by
/// hand.
///
/// Only accepted values are covered, in singular fields or, for the keys, a map of one entry.
/// Not tried here: `Duration` or `Timestamp` range limits, malformed strings or other fraction
/// lengths; a `Timestamp` before 1970, or an offset that is negative or changes the date; a
/// `double` `NaN` or `Infinity`, or a `float` `-Infinity`; malformed base64; map keys of other
/// integral types or `bool`; a `FieldMask` with no path, several paths, a dotted path, or a name
/// that does not survive the change of case; the string and `bytes` forms in a list, map,
/// `oneof` or `Any`. No OBI, `resolve` or RPC is involved.
#[cfg(test)]
mod value_gaps {

    use super::*;

    /// Proto3 `Waits`, `Reals`, `Order`, `Levels`, `Update` and `Listing`, with local copies of
    /// `Duration`, `FieldMask` and `Timestamp`.
    const CONTENT: &str = r#"{"file":[
      {"name":"google/protobuf/duration.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Duration","field":[
          {"name":"seconds","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"seconds"},
          {"name":"nanos","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"nanos"}]}]},
      {"name":"google/protobuf/field_mask.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"FieldMask","field":[
          {"name":"paths","number":1,"label":"LABEL_REPEATED","type":"TYPE_STRING","jsonName":"paths"}]}]},
      {"name":"google/protobuf/timestamp.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Timestamp","field":[
          {"name":"seconds","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"seconds"},
          {"name":"nanos","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"nanos"}]}]},
      {"name":"value_gaps.proto","package":"local.gaps","syntax":"proto3",
       "dependency":["google/protobuf/duration.proto","google/protobuf/field_mask.proto","google/protobuf/timestamp.proto"],
       "messageType":[
        {"name":"Listing","field":[
          {"name":"updated_at","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Timestamp","jsonName":"updatedAt"}]},
        {"name":"Levels","field":[
          {"name":"levels","number":1,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".local.gaps.Levels.LevelsEntry","jsonName":"levels"}],
         "nestedType":[{"name":"LevelsEntry","field":[
           {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"key"},
           {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_UINT32","jsonName":"value"}],
           "options":{"mapEntry":true}}]},
        {"name":"Update","field":[
          {"name":"mask","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.FieldMask","jsonName":"mask"}]},
        {"name":"Waits","field":[
          {"name":"wait","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Duration","jsonName":"wait"}]},
        {"name":"Reals","field":[
          {"name":"single","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_FLOAT","jsonName":"single"},
          {"name":"real","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_DOUBLE","jsonName":"real"}]},
        {"name":"Order","field":[
          {"name":"payload","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"payload"}]}]}]}"#;

    fn descriptor(name: &str) -> MessageDescriptor {
        let content = JsonValue::parse(CONTENT).expect("test descriptor JSON");
        crate::descriptor::pool(content.view())
            .expect("test descriptor set")
            .get_message_by_name(name)
            .expect(name)
    }

    /// `input` is accepted and encoded as exactly `wire`.
    #[track_caller]
    fn assert_sent(descriptor: &MessageDescriptor, input: &str, wire: &[u8]) {
        let value = JsonValue::parse(input).expect("test JSON");
        let message = input_message(descriptor, &value)
            .unwrap_or_else(|error| panic!("{input}: refused: {error}"));
        assert_eq!(message.encode_to_vec(), wire, "{input}");
    }

    /// `wire` is answered as an object whose one member is `name`, the JSON string `expected`.
    #[track_caller]
    fn assert_answered(descriptor: &MessageDescriptor, wire: &[u8], name: &str, expected: &str) {
        let answer = json_from_message(descriptor, wire.to_vec().into())
            .unwrap_or_else(|error| panic!("{wire:02x?}: {error}"));
        let shown = answer.text();
        let view = answer.view();
        assert_eq!(view.members().expect("an object").count(), 1, "{shown}");
        let member = (view.get(name)).unwrap_or_else(|| panic!("{shown}: no member {name}"));
        assert!(member.kind() == JsonKind::String, "{shown}: not a string");
        assert_eq!(member.as_str().as_deref(), Some(expected), "{shown}");
    }

    /// 1.5 s, and -0.5 s, whose sign is in `nanos` alone because its `seconds` is 0. The
    /// answer has three fraction digits, and is itself read as the same wire.
    #[test]
    fn durations_cross_both_ways_and_keep_their_sign() {
        let waits = descriptor("local.gaps.Waits");
        // Field 1 (0x0a) holds the `Duration`: 0x08 is `seconds`, 0x10 is `nanos`, and a
        // negative `nanos` is a ten-byte varint.
        let cases: [(&str, &str, &[u8]); 2] = [
            (
                "1.5s",
                "1.500s",
                &[0x0a, 0x08, 0x08, 0x01, 0x10, 0x80, 0xca, 0xb5, 0xee, 0x01],
            ),
            (
                "-0.5s",
                "-0.500s",
                &[
                    0x0a, 0x0b, 0x10, 0x80, 0xb6, 0xca, 0x91, 0xfe, 0xff, 0xff, 0xff, 0xff, 0x01,
                ],
            ),
        ];
        for (given, answered, wire) in cases {
            for text in [given, answered] {
                assert_sent(&waits, &format!(r#"{{"wait":"{text}"}}"#), wire);
            }
            assert_answered(&waits, wire, "wait", answered);
        }
    }

    /// One instant whole, with half a second, and that half second again at offset `+01:00`,
    /// which is read as the same wire. The wire keeps no offset, so the answer is always in `Z`,
    /// with no fraction or three digits.
    #[test]
    fn timestamps_cross_both_ways_and_normalize_their_offset() {
        let listing = descriptor("local.gaps.Listing");
        // Field 1 (0x0a) holds the `Timestamp`: 0x08 is `seconds`, 0x10 is `nanos`.
        let whole: &[u8] = &[0x0a, 0x06, 0x08, 0x80, 0x81, 0xc8, 0xac, 0x06];
        let half: &[u8] = &[
            0x0a, 0x0c, 0x08, 0x80, 0x81, 0xc8, 0xac, 0x06, 0x10, 0x80, 0xca, 0xb5, 0xee, 0x01,
        ];
        // The hand-written payloads against the typed message, with no adapter involved.
        // 2024-01-01 is 54 years of 365 days and 13 leap days after 1970-01-01.
        for (wire, nanos) in [(whole, 0), (half, 500_000_000)] {
            let instant = prost_types::Timestamp {
                seconds: (54 * 365 + 13) * 86_400,
                nanos,
            };
            assert_eq!(instant.encode_to_vec(), &wire[2..], "{wire:02x?}");
        }

        let cases: [(&str, &str, &[u8]); 3] = [
            ("2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", whole),
            ("2024-01-01T00:00:00.500Z", "2024-01-01T00:00:00.500Z", half),
            (
                "2024-01-01T01:00:00.500+01:00",
                "2024-01-01T00:00:00.500Z",
                half,
            ),
        ];
        for (given, answered, wire) in cases {
            assert_sent(&listing, &format!(r#"{{"updatedAt":"{given}"}}"#), wire);
            assert_answered(&listing, wire, "updatedAt", answered);
        }
    }

    /// JSON has no such numbers, so each is answered as a string, never `null` or a refusal.
    /// The wires are little-endian IEEE 754, after the key of `single` (0x0d) or `real` (0x11).
    #[test]
    fn non_finite_floats_are_answered_as_strings() {
        let reals = descriptor("local.gaps.Reals");
        let cases: [(&[u8], &str, &str); 3] = [
            (&[0x0d, 0x00, 0x00, 0xc0, 0x7f], "single", "NaN"),
            (&[0x0d, 0x00, 0x00, 0x80, 0x7f], "single", "Infinity"),
            (
                &[0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf0, 0xff],
                "real",
                "-Infinity",
            ),
        ];
        for (wire, name, expected) in cases {
            assert_answered(&reals, wire, name, expected);
        }
    }

    /// Either alphabet, padded or not, is read as the bytes `fb ff 00 80`, which are answered
    /// in the padded standard form only. The value needs both characters the alphabets differ in.
    #[test]
    fn url_safe_and_unpadded_base64_are_read_as_the_same_bytes() {
        let order = descriptor("local.gaps.Order");
        let wire = [0x32, 0x04, 0xfb, 0xff, 0x00, 0x80];
        for payload in ["-_8AgA==", "-_8AgA", "+/8AgA"] {
            assert_sent(&order, &format!(r#"{{"payload":"{payload}"}}"#), &wire);
        }
        assert_answered(&order, &wire, "payload", "+/8AgA==");
    }

    /// 2^53 + 1 and its negative, the integers nearest zero that binary64 cannot hold. Each is
    /// a member name with every digit, and its `uint32` value is a JSON number. One entry per
    /// message, because the order of a map's entries is not defined.
    #[test]
    fn int64_map_keys_beyond_binary64_cross_both_ways() {
        let levels = descriptor("local.gaps.Levels");
        // Field 1 (0x0a) holds the entry: 0x08 is the key, 0x10 is the value, 4. The key is a
        // varint of eight bytes, or ten when negative.
        let cases: [(&str, &[u8]); 2] = [
            (
                "9007199254740993",
                &[
                    0x0a, 0x0b, 0x08, 0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x10, 0x10, 0x04,
                ],
            ),
            (
                "-9007199254740993",
                &[
                    0x0a, 0x0d, 0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xef, 0xff, 0x01,
                    0x10, 0x04,
                ],
            ),
        ];
        for (key, wire) in cases {
            assert_sent(&levels, &format!(r#"{{"levels":{{"{key}":4}}}}"#), wire);

            let answer = json_from_message(&levels, wire.to_vec().into())
                .unwrap_or_else(|error| panic!("{wire:02x?}: {error}"));
            let shown = answer.text();
            let view = answer.view();
            assert_eq!(view.members().expect("an object").count(), 1, "{shown}");
            let map = (view.get("levels")).unwrap_or_else(|| panic!("{shown}: no member levels"));
            assert_eq!(map.members().expect("an object").count(), 1, "{shown}");
            let level = (map.get(key)).unwrap_or_else(|| panic!("{shown}: no member {key}"));
            assert!(level.kind() == JsonKind::Number, "{shown}: not a number");
            let level = level.as_number().and_then(|number| number.to_u64());
            assert_eq!(level, Some(4), "{shown}");
        }
    }

    /// The path is a proto field name on the wire and its lowerCamelCase form in JSON, where the
    /// mask is one string. The names inside the mask are data: `Update` declares no `unit_cost`.
    #[test]
    fn a_field_mask_path_changes_case_both_ways() {
        let update = descriptor("local.gaps.Update");
        // Field 1 (0x0a) holds the `FieldMask`, whose field 1 (0x0a) is a path of nine bytes.
        let wire = b"\x0a\x0b\x0a\x09unit_cost";
        assert_sent(&update, r#"{"mask":"unitCost"}"#, wire);
        assert_answered(&update, wire, "mask", "unitCost");
        for lost in [
            "",
            "unit_cost_",
            "unit_.cost",
            "unit..cost",
            "unit-cost",
            "unit.*",
        ] {
            assert!(!comes_back(lost), "{lost:?}");
        }
    }
}

/// JSON `null` is a present value in a `google.protobuf.Value` field and the absent one in an
/// ordinary `optional` field, through [`input_message`] and [`json_from_message`]. The wires
/// are written by hand and checked against a typed peer on prost's own codec.
///
/// Only a singular `Value` holding `null` or a string is covered, beside an `optional int32`.
/// Not tried here: a `Value` with no kind set, the other kinds, or `null` inside a `Struct`,
/// list, map, `oneof`, wrapper or `Any`. No OBI, `resolve` or RPC is involved.
#[cfg(test)]
mod value_presence {
    use std::collections::BTreeMap;

    use prost_types::value::Kind as Held;

    use super::*;

    use Member::{Missing, Null, Present};

    /// Proto3 `Preference { google.protobuf.Value setting = 1; optional int32 limit = 2; }`,
    /// with a local copy of `struct.proto`.
    const CONTENT: &str = r#"{"file":[
      {"name":"google/protobuf/struct.proto","package":"google.protobuf","syntax":"proto3",
       "messageType":[
        {"name":"Struct","field":[{"name":"fields","number":1,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".google.protobuf.Struct.FieldsEntry","jsonName":"fields"}],
         "nestedType":[{"name":"FieldsEntry","field":[
           {"name":"key","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"key"},
           {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Value","jsonName":"value"}],
           "options":{"mapEntry":true}}]},
        {"name":"Value","field":[
          {"name":"null_value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".google.protobuf.NullValue","oneofIndex":0,"jsonName":"nullValue"},
          {"name":"number_value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_DOUBLE","oneofIndex":0,"jsonName":"numberValue"},
          {"name":"string_value","number":3,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","oneofIndex":0,"jsonName":"stringValue"},
          {"name":"bool_value","number":4,"label":"LABEL_OPTIONAL","type":"TYPE_BOOL","oneofIndex":0,"jsonName":"boolValue"},
          {"name":"struct_value","number":5,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Struct","oneofIndex":0,"jsonName":"structValue"},
          {"name":"list_value","number":6,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.ListValue","oneofIndex":0,"jsonName":"listValue"}],
         "oneofDecl":[{"name":"kind"}]},
        {"name":"ListValue","field":[{"name":"values","number":1,"label":"LABEL_REPEATED","type":"TYPE_MESSAGE","typeName":".google.protobuf.Value","jsonName":"values"}]}],
       "enumType":[{"name":"NullValue","value":[{"name":"NULL_VALUE","number":0}]}]},
      {"name":"presence.proto","package":"local.presence","syntax":"proto3",
       "dependency":["google/protobuf/struct.proto"],
       "messageType":[{"name":"Preference","field":[
          {"name":"setting","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Value","jsonName":"setting"},
          {"name":"limit","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","oneofIndex":0,"proto3Optional":true,"jsonName":"limit"}],
        "oneofDecl":[{"name":"_limit"}]}]}]}"#;

    /// `Preference`, by hand for prost's own codec.
    #[derive(Clone, PartialEq, prost::Message)]
    struct Peer {
        #[prost(message, optional, tag = "1")]
        setting: Option<prost_types::Value>,
        #[prost(int32, optional, tag = "2")]
        limit: Option<i32>,
    }

    /// How a JSON object carries one name. A missing member and a `null` one are different.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Member {
        Missing,
        Null,
        Present,
    }

    struct Case {
        input: &'static str,
        /// `setting` and `limit` as `input` carries them.
        given: [Member; 2],
        peer: Peer,
        wire: &'static [u8],
        answer: &'static str,
        /// `setting` and `limit` as `answer` carries them.
        answered: [Member; 2],
    }

    // Field 1 (0x0a) holds the `Value`: 0x08 is `null_value`, 0x1a is `string_value`. Field 2
    // (0x10) is `limit`.
    const EMPTY: &[u8] = &[];
    const SETTING_NULL: &[u8] = &[0x0a, 0x02, 0x08, 0x00];

    fn cases() -> [Case; 7] {
        let null = || Some(Held::NullValue(0));
        let text = || Some(Held::StringValue("x".to_owned()));
        [
            Case {
                input: "{}",
                given: [Missing, Missing],
                peer: peer(None, None),
                wire: EMPTY,
                answer: "{}",
                answered: [Missing, Missing],
            },
            Case {
                input: r#"{"limit":null}"#,
                given: [Missing, Null],
                peer: peer(None, None),
                wire: EMPTY,
                answer: "{}",
                answered: [Missing, Missing],
            },
            Case {
                input: r#"{"setting":null}"#,
                given: [Null, Missing],
                peer: peer(null(), None),
                wire: SETTING_NULL,
                answer: r#"{"setting":null}"#,
                answered: [Null, Missing],
            },
            Case {
                input: r#"{"setting":null,"limit":null}"#,
                given: [Null, Null],
                peer: peer(null(), None),
                wire: SETTING_NULL,
                answer: r#"{"setting":null}"#,
                answered: [Null, Missing],
            },
            // The positives: neither field null, each alone and then both.
            Case {
                input: r#"{"setting":"x"}"#,
                given: [Present, Missing],
                peer: peer(text(), None),
                wire: &[0x0a, 0x03, 0x1a, 0x01, b'x'],
                answer: r#"{"setting":"x"}"#,
                answered: [Present, Missing],
            },
            Case {
                input: r#"{"limit":7}"#,
                given: [Missing, Present],
                peer: peer(None, Some(7)),
                wire: &[0x10, 0x07],
                answer: r#"{"limit":7}"#,
                answered: [Missing, Present],
            },
            Case {
                input: r#"{"setting":"x","limit":7}"#,
                given: [Present, Present],
                peer: peer(text(), Some(7)),
                wire: &[0x0a, 0x03, 0x1a, 0x01, b'x', 0x10, 0x07],
                answer: r#"{"setting":"x","limit":7}"#,
                answered: [Present, Present],
            },
        ]
    }

    fn peer(setting: Option<Held>, limit: Option<i32>) -> Peer {
        Peer {
            setting: setting.map(|kind| prost_types::Value { kind: Some(kind) }),
            limit,
        }
    }
    fn json(text: &str) -> JsonValue {
        JsonValue::parse(text).expect("test JSON")
    }
    fn preference() -> MessageDescriptor {
        crate::descriptor::pool(json(CONTENT).view())
            .expect("test descriptor set")
            .get_message_by_name("local.presence.Preference")
            .expect("Preference")
    }
    fn member(value: &JsonValue, name: &str) -> Member {
        match value.view().get(name).map(|member| member.kind()) {
            None => Missing,
            Some(JsonKind::Null) => Null,
            Some(_) => Present,
        }
    }
    /// `setting` and `limit` as `value` carries them.
    fn members(value: &JsonValue) -> [Member; 2] {
        ["setting", "limit"].map(|name| member(value, name))
    }

    /// The hand-written expectations alone, with no adapter or descriptor involved: the typed
    /// peer writes and reads each wire, and each JSON text has the members its case claims.
    #[test]
    fn control_the_typed_peer_and_the_json_keys_are_as_written() {
        for case in cases() {
            let input = case.input;
            assert_eq!(case.peer.encode_to_vec(), case.wire, "{input}");
            let read = Peer::decode(case.wire).expect("the peer decodes");
            assert_eq!(read, case.peer, "{input}");
            assert_eq!(members(&json(input)), case.given, "{input}");
            assert_eq!(members(&json(case.answer)), case.answered, "{input}");
        }
    }

    #[test]
    fn null_is_sent_as_present_only_in_the_value_field() {
        let preference = preference();
        for case in cases() {
            let input = case.input;
            let message = input_message(&preference, &json(input))
                .unwrap_or_else(|error| panic!("{input}: refused: {error}"));
            assert_eq!(
                ["setting", "limit"].map(|name| message.has_field_by_name(name)),
                [case.peer.setting.is_some(), case.peer.limit.is_some()],
                "{input}"
            );
            let sent = message.encode_to_vec();
            assert_eq!(sent, case.wire, "{input}");
            let received = Peer::decode(sent.as_slice()).expect("the peer decodes");
            assert_eq!(received, case.peer, "{input}");
        }
    }

    /// The bytes are the typed peer's own. An absent field has no member, never a `null` one.
    #[test]
    fn a_null_member_is_answered_only_for_a_present_null_value() {
        let preference = preference();
        for case in cases() {
            let wire = case.peer.encode_to_vec();
            let answer = json_from_message(&preference, wire.clone().into())
                .unwrap_or_else(|error| panic!("{wire:02x?}: {error}"));
            let shown = answer.text();
            assert_eq!(members(&answer), case.answered, "{wire:02x?}: {shown}");
            assert_eq!(
                answer.semantic_eq(&json(case.answer)),
                Some(true),
                "{wire:02x?}: answered {shown}, expected {}",
                case.answer
            );
        }
    }

    /// One unbroken path for each state: the adapter's own answer, not a copy of its text, is
    /// what goes back in, and the bytes that come out are the bytes that went in.
    #[test]
    fn explicit_null_and_absence_return_as_the_same_bytes_through_their_own_answer() {
        let preference = preference();
        for (state, wire, expected) in [
            ("explicit null", SETTING_NULL, r#"{"setting":null}"#),
            ("absent", EMPTY, "{}"),
        ] {
            let answer = json_from_message(&preference, wire.to_vec().into())
                .unwrap_or_else(|error| panic!("{state}: not answered: {error}"));
            assert_eq!(
                answer.semantic_eq(&json(expected)),
                Some(true),
                "{state}: answered {}, expected {expected}",
                answer.text()
            );
            let returned = input_message(&preference, &answer)
                .unwrap_or_else(|error| panic!("{state}: refused: {error}"));
            assert_eq!(returned.encode_to_vec(), wire, "{state}");
        }
    }

    /// A typed caller's `None`, serialized as `null` and not omitted, is a present null in
    /// `setting` and nothing in `limit`. To leave `setting` alone, the member must be omitted.
    #[test]
    fn a_none_written_as_null_is_present_only_in_the_value_field() {
        let preference = preference();
        for (name, wire) in [("setting", SETTING_NULL), ("limit", EMPTY)] {
            let given = JsonValue::from_native_with_limits(
                &BTreeMap::from([(name, None::<i32>)]),
                JsonLimits::default(),
            )
            .expect("a typed value converts");
            assert_eq!(member(&given, name), Null, "{name}: {}", given.text());
            let message = input_message(&preference, &given)
                .unwrap_or_else(|error| panic!("{name}: refused: {error}"));
            assert_eq!(message.encode_to_vec(), wire, "{name}");
        }
    }
}
