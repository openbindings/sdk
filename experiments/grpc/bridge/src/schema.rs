//! Method descriptors to operation schemas. Each states the JSON that ProtoJSON prints
//! for a message, which its parser also accepts: JSON field names, enum names, 64-bit
//! integers as strings. The parser takes other spellings too, such as a field's name in
//! the `.proto` file. An author who wants callers to use them edits the operation.
//!
//! Every message and enum outside `google.protobuf`'s special forms becomes one named
//! schema under its full protobuf name, so recursion needs no special case. What a
//! schema cannot state is a loss, which the report names with the methods it touches.
//!
//! Each type is written and walked once, however many methods share it.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt, iter,
};

use grpc_kind_trial::Catalog;
use prost_reflect::{Cardinality, EnumDescriptor, Kind, MessageDescriptor, MethodDescriptor};
use serde_json::{Map, Value, json};

/// How many names a list in the report gives before it says that there are others.
pub(crate) const NAMED: usize = 20;
/// How many references are followed from a method to name what it loses, the nearest first. A
/// kind of loss that lies further is still reported, with one name.
const NEAR: usize = 200;

/// Why a method has no schemas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unstated {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

/// What a descriptor constrains and its schema does not: the fields and types, by kind of loss.
type Losses = BTreeMap<&'static str, BTreeSet<String>>;

/// One method's slots.
#[derive(Clone, Debug)]
pub(crate) struct Projection {
    pub(crate) input: Value,
    pub(crate) output: Value,
    /// The named schemas both refer to, as places in [`Schemas::written`].
    pub(crate) uses: Vec<usize>,
    losses: Losses,
}

/// The named schemas of one source, written once each and shared by its methods.
pub(crate) struct Schemas<'a> {
    prefix: Cow<'a, str>,
    pub(crate) written: Vec<Named>,
    places: HashMap<String, usize>,
}

#[derive(Debug)]
pub(crate) struct Named {
    pub(crate) key: String,
    pub(crate) schema: Value,
    pub(crate) uses: Vec<usize>,
    losses: Losses,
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
    pub(crate) fn new(prefix: Cow<'a, str>) -> Self {
        Self {
            prefix,
            written: Vec::new(),
            places: HashMap::new(),
        }
    }

    pub(crate) fn project(&mut self, method: &MethodDescriptor) -> Projection {
        let prefix = self.prefix.clone();
        let mut writer = Writer::new(&prefix);
        let input = writer.message(&method.input());
        let output = writer.message(&method.output());
        let mut pending = Vec::new();
        let uses = self.places(writer.uses, &mut pending);
        while let Some((place, of)) = pending.pop() {
            let mut writer = Writer::new(&prefix);
            let schema = match &of {
                Type::Message(message) => writer.fields(message),
                Type::Enum(enumeration) => values(enumeration),
            };
            let uses = self.places(writer.uses, &mut pending);
            let named = &mut self.written[place];
            (named.schema, named.uses, named.losses) = (schema, uses, writer.losses);
        }
        Projection {
            input,
            output,
            uses,
            losses: writer.losses,
        }
    }

    /// The places of `types`, once each. New ones are left in `pending` to be written.
    fn places(&mut self, types: Vec<Type>, pending: &mut Vec<(usize, Type)>) -> Vec<usize> {
        let mut seen = HashSet::new();
        let mut uses = Vec::new();
        for of in types {
            let place = match self.places.get(of.name()) {
                Some(&place) => place,
                None => {
                    let place = self.written.len();
                    self.places.insert(of.name().to_owned(), place);
                    self.written.push(Named {
                        key: format!("{}{}", self.prefix, of.name()),
                        schema: Value::Null,
                        uses: Vec::new(),
                        losses: Losses::new(),
                    });
                    pending.push((place, of));
                    place
                }
            };
            if seen.insert(place) {
                uses.push(place);
            }
        }
        uses
    }

    /// What each schema's uses lead to among `goals`, itself included: the first goal, or none.
    fn leading(&self, users: &[Vec<usize>], goals: impl IntoIterator<Item = usize>) -> Leads {
        let mut leads = vec![None; self.written.len()];
        for goal in goals {
            let mut pending = vec![goal];
            while let Some(place) = pending.pop() {
                if leads[place].is_none() {
                    leads[place] = Some(goal);
                    pending.extend(&users[place]);
                }
            }
        }
        leads
    }

    /// The questions about what a method reaches, once every method is projected.
    pub(crate) fn reach(&self) -> Reach {
        let mut users = vec![Vec::new(); self.written.len()];
        let mut losing: BTreeMap<&'static str, Vec<usize>> = BTreeMap::new();
        for (place, named) in self.written.iter().enumerate() {
            for &used in &named.uses {
                users[used].push(place);
            }
            for &code in named.losses.keys() {
                losing.entry(code).or_default().push(place);
            }
        }
        let losses = (losing.into_iter())
            .map(|(code, places)| (code, self.leading(&users, places)))
            .collect();
        Reach { users, losses }
    }

    /// Which of `goals` a schema leads to: the one with the first key.
    pub(crate) fn to(&self, reach: &Reach, mut goals: Vec<usize>) -> Leads {
        goals.sort_by(|&a, &b| self.written[a].key.cmp(&self.written[b].key));
        self.leading(&reach.users, goals)
    }

    /// The goal with the first key that a method leads to.
    pub(crate) fn first(&self, leads: &Leads, method: &Projection) -> Option<usize> {
        let goals = method.uses.iter().filter_map(|&place| leads[place]);
        goals.min_by(|&a, &b| self.written[a].key.cmp(&self.written[b].key))
    }

    /// What `method` loses anywhere in what it reaches, by kind, with the nearest names.
    pub(crate) fn losses(&self, reach: &Reach, method: &Projection) -> Vec<(&'static str, Few)> {
        let mut near = Vec::new();
        let mut seen = HashSet::new();
        let mut steps = 0..NEAR;
        let (mut uses, mut next) = (&method.uses, 0);
        loop {
            for (&place, _) in uses.iter().zip(&mut steps) {
                if seen.insert(place) {
                    near.push(place);
                }
            }
            let Some(&place) = near.get(next) else { break };
            (uses, next) = (&self.written[place].uses, next + 1);
        }
        let mut lost: BTreeMap<_, _> = (method.losses.keys())
            .map(|&code| (code, Few::default()))
            .collect();
        for (&code, leads) in &reach.losses {
            if let Some(goal) = self.first(leads, method) {
                lost.insert(code, Few::default());
                if !near.contains(&goal) {
                    near.push(goal);
                }
            }
        }
        for (code, few) in &mut lost {
            let places = near.iter().map(|&place| &self.written[place].losses);
            let names = iter::once(&method.losses).chain(places);
            few.add(names.filter_map(|losses| losses.get(code)).flatten());
            few.unsure = steps.is_empty();
        }
        lost.into_iter().collect()
    }
}

/// For each schema the goal it leads to, if any.
pub(crate) type Leads = Vec<Option<usize>>;

/// What the schemas refer to, the other way round.
pub(crate) struct Reach {
    users: Vec<Vec<usize>>,
    /// For each kind of loss, a schema with it.
    losses: BTreeMap<&'static str, Leads>,
}

/// Some names of a list that may be long.
#[derive(Default)]
pub(crate) struct Few {
    pub(crate) names: Vec<String>,
    others: bool,
    /// Not everything was looked at.
    unsure: bool,
}
impl Few {
    pub(crate) fn of(names: &[String]) -> Self {
        let mut few = Self::default();
        few.add(names.iter());
        few
    }

    fn add<'n>(&mut self, names: impl Iterator<Item = &'n String>) {
        for name in names {
            if self.names.contains(name) {
                continue;
            }
            if self.names.len() == NAMED {
                self.others = true;
                return;
            }
            self.names.push(name.clone());
        }
    }
}
impl fmt::Display for Few {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.names.join(", "))?;
        match (self.others, self.unsure) {
            (true, _) => f.write_str(" and others"),
            (false, true) => f.write_str(" and perhaps others"),
            (false, false) => Ok(()),
        }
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
    losses: Losses,
}

impl<'a> Writer<'a> {
    fn new(prefix: &'a str) -> Self {
        Self {
            prefix,
            uses: Vec::new(),
            losses: Losses::new(),
        }
    }

    fn fields(&mut self, message: &MessageDescriptor) -> Value {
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
        schema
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
        (self.losses.entry(code).or_default()).insert(subject.to_owned());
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
