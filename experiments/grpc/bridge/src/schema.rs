//! Method descriptors to operation schemas. Each states the JSON that ProtoJSON prints
//! for a message, which its parser also accepts: JSON field names, enum names, 64-bit
//! integers as strings. The parser takes other spellings too, such as a field's name in
//! the `.proto` file. An author who wants callers to use them edits the operation.
//!
//! Every message and enum outside `google.protobuf`'s special forms becomes one named
//! schema under its full protobuf name, so recursion needs no special case. What a
//! schema cannot state is a [`Loss`]. What cannot be stated at all refuses the method.
use std::collections::{BTreeMap, BTreeSet};

use grpc_kind_trial::Catalog;
use prost_reflect::{Cardinality, EnumDescriptor, Kind, MessageDescriptor, MethodDescriptor};
use serde_json::{Map, Value, json};

/// Something the descriptor constrains and the schema does not.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Loss {
    pub(crate) code: &'static str,
    pub(crate) subject: String,
}

/// Why a method has no schemas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unstated {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

/// One method's slots, and the named schemas they reach, by key.
#[derive(Clone, Debug)]
pub(crate) struct Projection {
    pub(crate) input: Value,
    pub(crate) output: Value,
    pub(crate) needs: BTreeSet<String>,
    pub(crate) losses: BTreeSet<Loss>,
}

/// The named schemas of one source, written once each and shared by its methods.
pub(crate) struct Schemas<'a> {
    prefix: &'a str,
    written: BTreeMap<String, Result<Named, Unstated>>,
}

#[derive(Clone, Debug)]
struct Named {
    schema: Value,
    uses: Vec<Type>,
    losses: BTreeSet<Loss>,
}

#[derive(Clone, Debug)]
enum Type {
    Message(MessageDescriptor),
    Enum(EnumDescriptor),
}
impl Type {
    fn name(&self) -> &str {
        match self {
            Self::Message(message) => message.full_name(),
            Self::Enum(enumeration) => enumeration.full_name(),
        }
    }
}

impl<'a> Schemas<'a> {
    pub(crate) fn new(prefix: &'a str) -> Self {
        Self {
            prefix,
            written: BTreeMap::new(),
        }
    }

    pub(crate) fn project(&mut self, method: &MethodDescriptor) -> Result<Projection, Unstated> {
        let mut writer = Writer::new(self.prefix);
        let input = writer.message(&method.input());
        let output = writer.message(&method.output());
        let Writer {
            mut uses,
            mut losses,
            ..
        } = writer;
        let mut needs = BTreeSet::new();
        while let Some(used) = uses.pop() {
            if !needs.insert(format!("{}{}", self.prefix, used.name())) {
                continue;
            }
            let prefix = self.prefix;
            let named = self
                .written
                .entry(used.name().to_owned())
                .or_insert_with(|| Writer::new(prefix).named(&used));
            let named = named.as_ref().map_err(Clone::clone)?;
            uses.extend(named.uses.iter().cloned());
            losses.extend(named.losses.iter().cloned());
        }
        Ok(Projection {
            input,
            output,
            needs,
            losses,
        })
    }

    /// Every schema written so far, by key.
    pub(crate) fn all(&self) -> Map<String, Value> {
        let written = self.written.iter();
        written
            .filter_map(|(name, named)| {
                let schema = named.as_ref().ok()?.schema.clone();
                Some((format!("{}{name}", self.prefix), schema))
            })
            .collect()
    }
}

/// `#/schemas/<key>`, as a JSON Pointer in a URI fragment.
pub(crate) fn reference(key: &str) -> String {
    let mut out = String::from("#/schemas/");
    for byte in key.replace('~', "~0").replace('/', "~1").bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte.into());
        } else {
            out += &format!("%{byte:02X}");
        }
    }
    out
}

struct Writer<'a> {
    prefix: &'a str,
    uses: Vec<Type>,
    losses: BTreeSet<Loss>,
}

impl<'a> Writer<'a> {
    fn new(prefix: &'a str) -> Self {
        Self {
            prefix,
            uses: Vec::new(),
            losses: BTreeSet::new(),
        }
    }

    fn named(mut self, of: &Type) -> Result<Named, Unstated> {
        let schema = match of {
            Type::Message(message) => self.fields(message)?,
            Type::Enum(enumeration) => values(enumeration),
        };
        Ok(Named {
            schema,
            uses: self.uses,
            losses: self.losses,
        })
    }

    fn fields(&mut self, message: &MessageDescriptor) -> Result<Value, Unstated> {
        for oneof in message.oneofs() {
            if !oneof.is_synthetic() && oneof.fields().len() > 1 {
                self.lose("oneof-exclusivity", oneof.full_name());
            }
        }
        let fields = message.fields().map(|f| {
            let name = Catalog::json_name(&f).to_owned();
            (
                name,
                f.kind(),
                f.cardinality(),
                f.is_map(),
                f.full_name().to_owned(),
            )
        });
        let extensions = message.extensions().map(|f| {
            let name = f.json_name().to_owned();
            (
                name,
                f.kind(),
                f.cardinality(),
                f.is_map(),
                f.full_name().to_owned(),
            )
        });
        let mut properties = Map::new();
        let mut required = Vec::new();
        for (name, kind, cardinality, map, full_name) in fields.chain(extensions) {
            let schema = if map {
                self.map(&kind, &full_name)
            } else {
                let one = self.one(&kind, &full_name);
                match cardinality {
                    Cardinality::Repeated => json!({"type": "array", "items": one}),
                    _ => one,
                }
            };
            if cardinality == Cardinality::Required {
                required.push(name.clone());
            }
            // A message with one of them set is printed under the name they share.
            if let Some(other) = properties.insert(name.clone(), schema.clone()) {
                self.lose("json-name-shared", &full_name);
                if other != schema {
                    properties.insert(name, json!({"anyOf": [other, schema]}));
                }
            }
        }
        let mut schema = json!({
            "type": "object",
            "properties": properties,
            "additionalProperties": false,
        });
        if !required.is_empty() {
            required.sort();
            required.dedup();
            schema["required"] = json!(required);
        }
        Ok(schema)
    }

    fn map(&mut self, entry: &Kind, name: &str) -> Value {
        let entry = entry
            .as_message()
            .expect("a map field holds its entry type");
        if entry.map_entry_key_field().kind() != Kind::String {
            self.lose("map-key-form", name);
        }
        let value = self.one(&entry.map_entry_value_field().kind(), name);
        json!({"type": "object", "additionalProperties": value})
    }

    fn one(&mut self, kind: &Kind, name: &str) -> Value {
        match kind {
            Kind::Bool => json!({"type": "boolean"}),
            Kind::String => json!({"type": "string"}),
            Kind::Bytes => {
                // `contentEncoding` annotates. It refuses no other text.
                self.lose("base64-text", name);
                json!({"type": "string", "contentEncoding": "base64"})
            }
            Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => {
                json!({"type": "integer", "minimum": i32::MIN, "maximum": i32::MAX})
            }
            Kind::Uint32 | Kind::Fixed32 => {
                json!({"type": "integer", "minimum": 0, "maximum": u32::MAX})
            }
            Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => {
                self.lose("integer-text", name);
                json!({"type": "string", "format": "int64"})
            }
            Kind::Uint64 | Kind::Fixed64 => {
                self.lose("integer-text", name);
                json!({"type": "string", "format": "uint64"})
            }
            Kind::Float | Kind::Double => json!({"anyOf": [
                {"type": "number"},
                {"type": "string", "enum": ["NaN", "Infinity", "-Infinity"]},
            ]}),
            Kind::Message(message) => self.message(message),
            Kind::Enum(enumeration) if enumeration.full_name() == "google.protobuf.NullValue" => {
                json!({"type": "null"})
            }
            Kind::Enum(enumeration) => self.refer(Type::Enum(enumeration.clone())),
        }
    }

    /// A message where it is used: the special form of a well-known type, else a
    /// reference to its named schema.
    fn message(&mut self, message: &MessageDescriptor) -> Value {
        let name = message.full_name();
        match name.strip_prefix("google.protobuf.").unwrap_or_default() {
            "Any" => {
                self.lose("any-payload", name);
                json!({"type": "object", "properties": {"@type": {"type": "string"}}})
            }
            "Timestamp" => {
                self.lose("well-known-text", name);
                json!({"type": "string", "format": "date-time"})
            }
            "Duration" | "FieldMask" => {
                self.lose("well-known-text", name);
                json!({"type": "string"})
            }
            "Struct" => json!({"type": "object"}),
            "ListValue" => json!({"type": "array"}),
            "Value" => json!({}),
            "Empty" => json!({"type": "object", "additionalProperties": false}),
            "DoubleValue" | "FloatValue" | "Int64Value" | "UInt64Value" | "Int32Value"
            | "UInt32Value" | "BoolValue" | "StringValue" | "BytesValue" => {
                match message.get_field(1) {
                    Some(value) => self.one(&value.kind(), name),
                    None => self.refer(Type::Message(message.clone())),
                }
            }
            _ => self.refer(Type::Message(message.clone())),
        }
    }

    fn refer(&mut self, to: Type) -> Value {
        let target = reference(&format!("{}{}", self.prefix, to.name()));
        self.uses.push(to);
        json!({"$ref": target})
    }

    fn lose(&mut self, code: &'static str, subject: &str) {
        self.losses.insert(Loss {
            code,
            subject: subject.to_owned(),
        });
    }
}

/// A closed enum prints a declared name. An open one also prints a number it does not
/// declare.
fn values(enumeration: &EnumDescriptor) -> Value {
    let names: Vec<_> = enumeration.values().map(|v| v.name().to_owned()).collect();
    let names = json!({"type": "string", "enum": names});
    if Catalog::is_closed(enumeration) {
        return names;
    }
    json!({"anyOf": [
        names,
        {"type": "integer", "minimum": i32::MIN, "maximum": i32::MAX},
    ]})
}

/// The comment written directly above the method in its `.proto` file, if the
/// descriptors still carry it. Compilers strip comments unless asked to keep them.
pub(crate) fn comment(method: &MethodDescriptor) -> Option<String> {
    let file = method.parent_file();
    let info = file.file_descriptor_proto().source_code_info.as_ref()?;
    let at = info.location.iter().find(|at| at.path == method.path())?;
    let lines = at.leading_comments().lines().map(str::trim);
    let text = lines.collect::<Vec<_>>().join("\n");
    Some(text.trim().to_owned()).filter(|text| !text.is_empty())
}

/// The members of a method's response that are left out at their default.
pub(crate) fn absent(method: &MethodDescriptor) -> Vec<String> {
    let output = method.output();
    // A special form has no members of its own, whatever its fields are.
    if output.full_name().starts_with("google.protobuf.") {
        return Vec::new();
    }
    let fields = output.fields().filter(Catalog::is_absent_at_default);
    fields
        .map(|field| Catalog::json_name(&field).to_owned())
        .collect()
}

pub(crate) fn deprecated(method: &MethodDescriptor) -> bool {
    let options = method.method_descriptor_proto().options.as_ref();
    options.is_some_and(|options| options.deprecated())
}
