//! What protoc refuses in a `.proto` file and neither protox-parse 0.10.0 nor prost-reflect
//! 0.16.5 does. Held against protoc 33.4: `tests/text/judge.py` asks it.
//!
//! Only a text is checked. A finished set is what exists (GRPC-D-09): [`crate::finished`].
use std::collections::{HashMap, HashSet};

use prost_reflect::{
    Cardinality, DescriptorPool, DynamicMessage, EnumDescriptor, Kind, MessageDescriptor,
    ReflectMessage as _, Syntax, Value,
};
use prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorProto};

use crate::{
    descriptor::BUNDLED_POOL,
    editions::{
        CLOSED, DELIMITED, EDITION_2024, EDITION_PROTO2, EDITION_PROTO3, Enum, ExtensionRange,
        Features, Field, File, IMPLICIT, JSON_ALLOW, LABEL_REPEATED, LEGACY_REQUIRED, Message,
        PACKED, STYLE2024, TYPE_GROUP, TYPE_MESSAGE,
    },
    error::Class,
    proto_text::as_file,
};

/// Implementation bound on fields times number ranges, which prost-reflect compares one by one.
const MAX_RANGE_LOOKUPS: usize = 20_000_000;

/// protoc's own bounds.
const MAX_MESSAGE_DEPTH: usize = 31;
const MAX_PACKAGE_LENGTH: usize = 511;
const MAX_PACKAGE_DOTS: usize = 100;

const TYPE_STRING: i32 = 9;
const TYPE_BYTES: i32 = 12;
const TYPE_ENUM: i32 = 14;
const LITE_RUNTIME: i32 = 3;
const UNVERIFIED: i32 = 1;
const EXPORT: i32 = 2;
const STRICT: i32 = 4;
/// One more than the highest field number, as the end of a range is written.
const PAST_MAX: i32 = 536_870_912;

/// Why a text is refused, and the path in its `FileDescriptorProto` where.
#[derive(Debug, PartialEq)]
pub(crate) struct Fault {
    /// `NotValid` where protoc refuses the text too.
    pub class: Class,
    pub path: Vec<i32>,
    pub why: String,
}

impl Fault {
    pub fn new(path: &[i32], why: impl Into<String>) -> Self {
        Self {
            class: Class::NotValid,
            path: path.to_vec(),
            why: why.into(),
        }
    }

    /// Of the whole text, which protoc may take.
    pub fn over(why: &str) -> Self {
        Self {
            class: Class::NotSupported,
            ..Self::new(&[], why)
        }
    }
}

type Checked = Result<(), Fault>;

fn refuse(path: &[i32], why: impl Into<String>) -> Checked {
    Err(Fault::new(path, why))
}

fn refuse_if(refused: bool, path: &[i32], why: &str) -> Checked {
    if refused { refuse(path, why) } else { Ok(()) }
}

/// The items of a list, which is member number `member` of what `path` names, with their paths.
fn each<'a, T>(
    path: &[i32],
    member: i32,
    list: &'a [T],
) -> impl Iterator<Item = (Vec<i32>, &'a T)> {
    (0..)
        .zip(list)
        .map(move |(index, item)| ([path, &[member, index][..]].concat(), item))
}

/// The JSON name protoc gives a field that states none.
pub(crate) fn json_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut raise = false;
    for c in name.chars() {
        if c == '_' {
            raise = true;
        } else {
            out.push(if raise { c.to_ascii_uppercase() } else { c });
            raise = false;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Before names are resolved

/// What the resolved file no longer shows, or what must be known before the library resolves.
pub(crate) fn check_parsed(file: &FileDescriptorProto) -> Checked {
    let package = file.package();
    refuse_if(
        package.len() > MAX_PACKAGE_LENGTH || package.matches('.').count() > MAX_PACKAGE_DOTS,
        &[2],
        "the package name is too long or too deep",
    )?;
    let mut names = HashSet::new();
    for (path, import) in each(&[], 3, &file.dependency) {
        if BUNDLED_POOL.get_file_by_name(import).is_none() {
            return refuse(
                &path,
                format!("{import:?} does not come with protoc, and a text imports nothing else"),
            );
        }
        if !names.insert(import) {
            return refuse(&path, format!("{import:?} is imported twice"));
        }
    }
    check_parsed_extensions(&file.extension, &[], 7)?;
    let mut lookups = 0;
    for (path, message) in each(&[], 4, &file.message_type) {
        check_parsed_message(message, &path, &mut lookups)?;
    }
    Ok(())
}

fn check_parsed_message(message: &DescriptorProto, path: &[i32], lookups: &mut usize) -> Checked {
    // A member number and an index for each message around it, and its own.
    if path.len() / 2 > MAX_MESSAGE_DEPTH {
        return refuse(path, "messages are nested too deep");
    }
    let ranges = message.reserved_range.len() + message.extension_range.len();
    *lookups = lookups.saturating_add(ranges.saturating_mul(message.field.len()));
    if *lookups > MAX_RANGE_LOOKUPS {
        return Err(Fault {
            class: Class::NotSupported,
            ..Fault::new(
                path,
                "more fields and number ranges than this adapter compares",
            )
        });
    }
    check_parsed_extensions(&message.extension, path, 6)?;
    for (path, nested) in each(path, 3, &message.nested_type) {
        check_parsed_message(nested, &path, lookups)?;
    }
    Ok(())
}

fn check_parsed_extensions(list: &[FieldDescriptorProto], path: &[i32], member: i32) -> Checked {
    match each(path, member, list).find(|(_, extension)| extension.json_name.is_some()) {
        Some((path, _)) => refuse(&path, "an extension states a json_name"),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Options, whatever they are

pub(crate) fn check(file: &DynamicMessage, pool: &DescriptorPool) -> Checked {
    let typed = as_file(file).map_err(|why| Fault::new(&[], why.to_string()))?;
    let checker = Checker::new(&typed, file, pool)?;
    check_options(file, &mut Vec::new(), &checker)?;
    checker.file()
}

/// Every `options` in `message` and below.
fn check_options(message: &DynamicMessage, path: &mut Vec<i32>, checker: &Checker<'_>) -> Checked {
    for (field, value) in message.fields() {
        path.push(field.number().cast_signed());
        match value {
            Value::Message(options) if field.name() == "options" => {
                check_option_values(options, path, checker)?;
            }
            Value::List(list) => {
                for (index, value) in (0..).zip(list) {
                    if let Value::Message(message) = value {
                        path.push(index);
                        check_options(message, path, checker)?;
                        path.pop();
                    }
                }
            }
            _ => {}
        }
        path.pop();
    }
    Ok(())
}

fn check_option_values(options: &DynamicMessage, path: &[i32], checker: &Checker<'_>) -> Checked {
    // `FieldOptions.OptionTargetType`.
    let (target, called) = match options.descriptor().name() {
        "FileOptions" => (1, "file"),
        "ExtensionRangeOptions" => (2, "extension range"),
        "MessageOptions" => (3, "message"),
        "FieldOptions" => (4, "field"),
        "OneofOptions" => (5, "oneof"),
        "EnumOptions" => (6, "enum"),
        "EnumValueOptions" => (7, "enum value"),
        "ServiceOptions" => (8, "service"),
        _ => (9, "method"),
    };
    let mut why = None;
    each_value(options, &mut |option| {
        let targets = member(&option.declared, "targets");
        let targets = targets.as_ref().and_then(Value::as_list).unwrap_or(&[]);
        if !targets.is_empty() && !targets.contains(&Value::EnumNumber(target)) {
            why.get_or_insert(format!("option {} is not one of a {called}", option.name));
        }
        if let Kind::Enum(kind) = &option.kind
            && (items(option.value).iter().filter_map(Value::as_enum_number))
                .any(|number| kind.get_value(number).is_none())
            && (checker.enum_facts(&format!(".{}", kind.full_name())))
                .is_none_or(|facts| facts.closed)
        {
            why.get_or_insert(format!("option {} has no such value", option.name));
        }
        if let Some(name) = missing_required(option.value) {
            why.get_or_insert(format!("the value of option {} lacks {name}", option.name));
        }
    });
    if let Some(features) = member(options, "features") {
        match (checker.file.edition, features.as_message()) {
            (Some(edition), Some(features)) => check_lifetimes(features, edition, &mut why),
            _ => {
                why.get_or_insert("only an Editions file has features".into());
            }
        }
    }
    why.map_or(Ok(()), |why| refuse(path, why))
}

/// Which features an edition has, and which of their values.
fn check_lifetimes(features: &DynamicMessage, edition: i32, why: &mut Option<String>) {
    let bundled = |name: &str| BUNDLED_POOL.get_extension_by_name(name).is_some();
    if let Some((own, _)) = (features.extensions()).find(|(own, _)| !bundled(own.full_name())) {
        why.get_or_insert(format!(
            "feature {} is used in the file that declares it",
            own.full_name()
        ));
    }
    let mut check = |name: &str, declared: &DynamicMessage| {
        let support = member(declared, "feature_support");
        let Some(support) = support.as_ref().and_then(Value::as_message) else {
            return;
        };
        let bound = |name| member(support, name).and_then(|value| value.as_enum_number());
        if bound("edition_introduced").is_some_and(|introduced| edition < introduced)
            || bound("edition_removed").is_some_and(|removed| edition >= removed)
        {
            why.get_or_insert(format!("feature {name} is not one of the file's edition"));
        }
    };
    each_value(features, &mut |feature| {
        check(&feature.name, &feature.declared);
        if let (Kind::Enum(kind), Value::EnumNumber(number)) = (&feature.kind, feature.value)
            && let Some(value) = kind.get_value(*number)
        {
            check(value.full_name(), &value.options());
        }
    });
}

/// An option or a member of one that is set, with the options of its own declaration.
struct Set<'a> {
    name: String,
    kind: Kind,
    declared: DynamicMessage,
    value: &'a Value,
}

/// Recursive, over a message within prost's nesting limit.
fn each_value<'a>(message: &'a DynamicMessage, visit: &mut dyn FnMut(&Set<'a>)) {
    let fields = message.fields().map(|(field, value)| Set {
        name: field.full_name().to_owned(),
        kind: field.kind(),
        declared: field.options(),
        value,
    });
    let extensions = message.extensions().map(|(extension, value)| Set {
        name: extension.full_name().to_owned(),
        kind: extension.kind(),
        declared: extension.options(),
        value,
    });
    for set in fields.chain(extensions) {
        visit(&set);
        for message in items(set.value).iter().filter_map(Value::as_message) {
            each_value(message, visit);
        }
    }
}

fn items(value: &Value) -> &[Value] {
    value.as_list().unwrap_or(std::slice::from_ref(value))
}

fn missing_required(value: &Value) -> Option<String> {
    let mut messages = items(value).iter().filter_map(Value::as_message);
    messages.find_map(|message| {
        (message.descriptor().fields())
            .find(|field| field.cardinality() == Cardinality::Required && !message.has_field(field))
            .map(|field| field.full_name().to_owned())
    })
}

/// A member by name, if it is there and set.
fn member(message: &DynamicMessage, name: &str) -> Option<Value> {
    let field = message.descriptor().get_field_by_name(name)?;
    (message.has_field(&field)).then(|| message.get_field(&field).into_owned())
}

// ---------------------------------------------------------------------------
// Declarations

struct Checker<'a> {
    file: &'a File,
    /// The same, with every option.
    raw: &'a DynamicMessage,
    pool: &'a DescriptorPool,
    features: Features,
    /// What the file declares, by full name with a dot before it.
    messages: HashMap<String, Own<'a>>,
    enums: HashMap<String, EnumFacts>,
}

#[derive(Clone, Copy)]
struct Own<'a> {
    message: &'a Message,
    around: Option<&'a Message>,
}

#[derive(Clone, Copy)]
struct EnumFacts {
    closed: bool,
    starts_at_zero: bool,
}

impl<'a> Checker<'a> {
    fn new(
        file: &'a File,
        raw: &'a DynamicMessage,
        pool: &'a DescriptorPool,
    ) -> Result<Self, Fault> {
        let edition = file.edition.unwrap_or(if file.syntax() == "proto3" {
            EDITION_PROTO3
        } else {
            EDITION_PROTO2
        });
        let own = file.options.as_ref().and_then(|options| options.features);
        let features = with(Features::of_edition(edition), own, &[8])?;
        let mut checker = Self {
            file,
            raw,
            pool,
            features,
            messages: HashMap::new(),
            enums: HashMap::new(),
        };
        let scope = checker.scope();
        checker.learn_enums(&file.enum_type, &scope, features, &[], 5)?;
        for (path, message) in each(&[], 4, &file.message_type) {
            checker.learn(message, None, &scope, features, &path)?;
        }
        Ok(checker)
    }

    fn scope(&self) -> String {
        match self.file.package() {
            "" => String::new(),
            package => format!(".{package}"),
        }
    }

    fn learn(
        &mut self,
        message: &'a Message,
        around: Option<&'a Message>,
        scope: &str,
        outer: Features,
        path: &[i32],
    ) -> Checked {
        let features = of_message(message, outer, path)?;
        let scope = format!("{scope}.{}", message.name());
        self.learn_enums(&message.enum_type, &scope, features, path, 4)?;
        for (path, nested) in each(path, 3, &message.nested_type) {
            self.learn(nested, Some(message), &scope, features, &path)?;
        }
        self.messages.insert(scope, Own { message, around });
        Ok(())
    }

    fn learn_enums(
        &mut self,
        enums: &[Enum],
        scope: &str,
        outer: Features,
        path: &[i32],
        member: i32,
    ) -> Checked {
        for (path, enumeration) in each(path, member, enums) {
            let first = enumeration.value.first();
            let facts = EnumFacts {
                closed: of_enum(enumeration, outer, &path)?.enum_type == Some(CLOSED),
                starts_at_zero: first.is_some_and(|value| value.number() == 0),
            };
            self.enums
                .insert(format!("{scope}.{}", enumeration.name()), facts);
        }
        Ok(())
    }

    fn enum_facts(&self, name: &str) -> Option<EnumFacts> {
        let of_import = |found: EnumDescriptor| EnumFacts {
            closed: found.parent_file().syntax() == Syntax::Proto2,
            starts_at_zero: found
                .values()
                .next()
                .is_some_and(|first| first.number() == 0),
        };
        (self.enums.get(name).copied()).or_else(|| self.imported_enum(name).map(of_import))
    }

    fn imported_enum(&self, name: &str) -> Option<EnumDescriptor> {
        self.pool.get_enum_by_name(name.strip_prefix('.')?)
    }

    fn imported_message(&self, name: &str) -> Option<MessageDescriptor> {
        self.pool.get_message_by_name(name.strip_prefix('.')?)
    }

    fn is_proto3(&self) -> bool {
        self.file.syntax() == "proto3"
    }

    fn is_lite(&self) -> bool {
        (self.file.options.as_ref())
            .is_some_and(|options| options.optimize_for == Some(LITE_RUNTIME))
    }

    fn file(&self) -> Checked {
        let (file, features) = (self.file, self.features);
        let options = file.options.clone().unwrap_or_default();
        let package = file.package();
        if !package.is_empty() {
            check_style(Style::Package, package, features, &[2])?;
        }
        refuse_if(
            features.field_presence == Some(LEGACY_REQUIRED),
            &[8],
            "a file cannot make LEGACY_REQUIRED the presence of all its fields",
        )?;
        refuse_if(
            file.edition.is_some() && options.java_string_check_utf8.is_some(),
            &[8],
            "Editions have a feature in place of java_string_check_utf8",
        )?;
        refuse_if(
            file.edition >= Some(EDITION_2024) && options.java_multiple_files.is_some(),
            &[8],
            "edition 2024 has a feature in place of java_multiple_files",
        )?;
        for (path, enumeration) in each(&[], 5, &file.enum_type) {
            self.enumeration(enumeration, features, &path)?;
        }
        let mut numbers = HashSet::new();
        self.extensions(
            &file.extension,
            &self.scope(),
            features,
            &[],
            7,
            &mut numbers,
        )?;
        for (path, message) in each(&[], 4, &file.message_type) {
            self.message(message, &self.scope(), features, &path, &mut numbers)?;
        }
        for (path, service) in each(&[], 6, &file.service) {
            refuse_if(
                self.is_lite()
                    && (options.cc_generic_services() || options.java_generic_services()),
                &path,
                "a file with LITE_RUNTIME has generic services",
            )?;
            let own = features_at(self.raw, &path);
            let features = with(features, own, &path)?;
            check_style(Style::Title("service"), service.name(), features, &path)?;
            for (path, method) in each(&path, 2, &service.method) {
                self.check_imported(method.input_type(), &path)?;
                self.check_imported(method.output_type(), &path)?;
                let own = features_at(self.raw, &path);
                let features = with(features, own, &path)?;
                check_style(Style::Title("method"), method.name(), features, &path)?;
            }
        }
        Ok(())
    }

    /// A type of a file that is imported for its options only is not one to use.
    fn check_imported(&self, name: &str, path: &[i32]) -> Checked {
        let options_only = &self.file.option_dependency;
        if options_only.is_empty() {
            return Ok(());
        }
        let file = (self.imported_message(name).map(|found| found.parent_file()))
            .or_else(|| self.imported_enum(name).map(|found| found.parent_file()));
        match file.filter(|file| options_only.iter().any(|name| name == file.name())) {
            Some(file) => refuse(
                path,
                format!(
                    "{name} is used, but {:?} is imported for options only",
                    file.name()
                ),
            ),
            None => Ok(()),
        }
    }

    fn message(
        &self,
        message: &Message,
        scope: &str,
        outer: Features,
        path: &[i32],
        numbers: &mut HashSet<(String, i32)>,
    ) -> Checked {
        let features = of_message(message, outer, path)?;
        let options = message.options.unwrap_or_default();
        let scope = format!("{scope}.{}", message.name());
        if !options.map_entry() {
            check_style(Style::Title("message"), message.name(), features, path)?;
        }
        if options.message_set_wire_format() {
            refuse_if(self.is_proto3(), path, "proto3 has no message sets")?;
            refuse_if(!message.field.is_empty(), path, "a message set has fields")?;
        }
        refuse_if(
            self.is_proto3() && !message.extension_range.is_empty(),
            path,
            "a proto3 message has extension ranges",
        )?;
        check_message_ranges(message, path)?;
        check_declarations(&message.extension_range, path)?;
        let used = message.field.iter().map(|field| field.name());
        check_reserved_names(&message.reserved_name, used, path)?;
        if !options.deprecated_legacy_json_field_conflicts() {
            check_json_names(message, features, path)?;
        }
        let mut oneofs = Vec::with_capacity(message.oneof_decl.len());
        for (path, oneof) in each(path, 8, &message.oneof_decl) {
            let own = oneof.options.as_ref().and_then(|options| options.features);
            let features = with(features, own, &path)?;
            check_style(Style::Snake("oneof"), oneof.name(), features, &path)?;
            oneofs.push(features);
        }
        for (path, field) in each(path, 2, &message.field) {
            let outer = (field.oneof_index)
                .and_then(|index| oneofs.get(usize::try_from(index).ok()?).copied())
                .unwrap_or(features);
            self.field(field, Some(message), outer, &path)?;
        }
        self.extensions(&message.extension, &scope, features, path, 6, numbers)?;
        for (at, enumeration) in each(path, 4, &message.enum_type) {
            // A message that serves as the namespace of its enums and as nothing else.
            let namespace = path.len() == 2
                && (message.reserved_range.iter())
                    .any(|range| range.start() == 1 && range.end() == PAST_MAX);
            self.check_export(enumeration.visibility, namespace, &at)?;
            self.enumeration(enumeration, features, &at)?;
        }
        for (path, message) in each(path, 3, &message.nested_type) {
            self.check_export(message.visibility, false, &path)?;
            self.message(message, &scope, features, &path, numbers)?;
        }
        Ok(())
    }

    fn check_export(&self, visibility: Option<i32>, allowed: bool, path: &[i32]) -> Checked {
        refuse_if(
            visibility == Some(EXPORT)
                && self.features.default_symbol_visibility == Some(STRICT)
                && !allowed,
            path,
            "a file with STRICT visibility exports what is inside a message",
        )
    }

    fn enumeration(&self, enumeration: &Enum, outer: Features, path: &[i32]) -> Checked {
        let features = of_enum(enumeration, outer, path)?;
        let options = enumeration.options.clone().unwrap_or_default();
        check_style(Style::Title("enum"), enumeration.name(), features, path)?;
        let Some(first) = enumeration.value.first() else {
            return refuse(path, "an enum has no value");
        };
        refuse_if(
            features.enum_type != Some(CLOSED) && first.number() != 0,
            &[path, &[2, 0]].concat(),
            "the first value of an open enum is not zero",
        )?;
        let mut numbers = HashSet::new();
        let aliases = !(enumeration.value.iter()).all(|value| numbers.insert(value.number()));
        refuse_if(
            (options.allow_alias).is_some_and(|allowed| !allowed || !aliases),
            path,
            "allow_alias is stated and changes nothing",
        )?;
        let ranges = (enumeration.reserved_range.iter())
            .map(|range| (i64::from(range.start()), i64::from(range.end()) + 1));
        check_ranges(ranges.collect(), path)?;
        let used = enumeration.value.iter().map(|value| value.name());
        check_reserved_names(&enumeration.reserved_name, used, path)?;

        let may_share = options.deprecated_legacy_json_field_conflicts()
            && self.file.edition.is_none()
            && !self.is_proto3();
        let mut names: HashMap<String, i32> = HashMap::new();
        for (path, value) in each(path, 2, &enumeration.value) {
            let own = features_at(self.raw, &path);
            check_style(
                Style::Upper,
                value.name(),
                with(features, own, &path)?,
                &path,
            )?;
            let name = value_name(value.name(), enumeration.name());
            let first = *names.entry(name).or_insert(value.number());
            refuse_if(
                first != value.number() && !may_share,
                &path,
                "two enum values differ only in case, underscores or the enum's name before them",
            )?;
        }
        Ok(())
    }

    /// `holder` is the message around a field, and nothing for an extension.
    fn field(
        &self,
        field: &Field,
        holder: Option<&Message>,
        outer: Features,
        path: &[i32],
    ) -> Checked {
        let options = field.options.clone().unwrap_or_default();
        let features = with(outer, options.features, path)?;
        let kind = field.r#type.unwrap_or_default();
        let repeated = field.label == Some(LABEL_REPEATED);
        let is_message = matches!(kind, TYPE_MESSAGE | TYPE_GROUP);
        let packable = !is_message && !matches!(kind, TYPE_STRING | TYPE_BYTES);
        let in_entry = holder.is_some_and(is_map_entry);
        let entry = (self.messages.get(field.type_name())).filter(|own| is_map_entry(own.message));
        let imported = self.imported_message(field.type_name());
        let foreign = imported.is_some_and(|message| message.is_map_entry());
        let refuse_if = |refused, why: &str| refuse_if(refused, path, why);

        refuse_if(
            entry.map_or(foreign, |entry| {
                let own = holder.zip(entry.around);
                own.is_none_or(|(holder, around)| !std::ptr::eq(holder, around))
                    || !repeated
                    || entry.message.name() != entry_name(field.name())
            }),
            "the entry of a map is used as a type",
        )?;

        if !in_entry {
            check_style(Style::Snake("field"), field.name(), features, path)?;
        }
        self.check_imported(field.type_name(), path)?;
        let name = field.json_name();
        refuse_if(name.contains('\0'), "a JSON name has a NUL in it")?;
        refuse_if(
            name.starts_with('[') && name.ends_with(']'),
            "a JSON name is in brackets, as only an extension's is",
        )?;
        let default = field.default_value.is_some();
        refuse_if(default && repeated, "a repeated field has a default")?;
        refuse_if(default && is_message, "a message field has a default")?;

        let editions = self.file.edition.is_some();
        refuse_if(
            editions && options.packed.is_some(),
            "Editions have the feature repeated_field_encoding in place of packed",
        )?;
        refuse_if(
            options.packed() && !(repeated && packable),
            "only a repeated field of numbers, booleans or enums is packed",
        )?;
        refuse_if(
            (options.lazy() || options.unverified_lazy())
                && (kind != TYPE_MESSAGE
                    || features.message_encoding == Some(DELIMITED) && entry.is_none()),
            "only a message field is lazy",
        )?;
        refuse_if(
            options.jstype.is_some_and(|jstype| jstype != 0)
                && !matches!(kind, 3 | 4 | 6 | 16 | 18),
            "only a 64-bit integer has a jstype",
        )?;
        refuse_if(
            options.ctype.is_some() && self.file.edition >= Some(EDITION_2024),
            "edition 2024 has a feature in place of ctype",
        )?;

        let implicit = features.field_presence == Some(IMPLICIT)
            && !repeated
            && !is_message
            && field.oneof_index.is_none()
            && holder.is_some();
        refuse_if(
            default && implicit,
            "a field with implicit presence has a default",
        )?;
        if let Some(facts) = (self.enum_facts(field.type_name())).filter(|_| kind == TYPE_ENUM) {
            refuse_if(
                facts.closed && self.is_proto3() && holder.is_some(),
                "a proto3 message has a field of a closed enum",
            )?;
            refuse_if(
                facts.closed && editions && implicit,
                "a field of a closed enum has implicit presence",
            )?;
            refuse_if(
                in_entry && !facts.starts_at_zero,
                "the first value of an enum in a map is not zero",
            )?;
        }
        // A map field's features are copied to its entry's fields, where they may say nothing.
        let own = options.features.filter(|_| !in_entry).unwrap_or_default();
        refuse_if(
            own.field_presence.is_some()
                && (repeated || holder.is_none() || field.oneof_index.is_some()),
            "only a singular field outside a oneof states its presence, and no extension does",
        )?;
        refuse_if(
            own.field_presence == Some(IMPLICIT) && is_message,
            "a message field has implicit presence",
        )?;
        refuse_if(
            own.repeated_field_encoding.is_some() && !repeated,
            "a singular field states an encoding for repeated ones",
        )?;
        refuse_if(
            own.repeated_field_encoding == Some(PACKED) && !packable,
            "only numbers, booleans and enums are packed",
        )?;
        let holds_text = entry.map_or(kind == TYPE_STRING, |entry| {
            (entry.message.field.iter()).any(|field| field.r#type == Some(TYPE_STRING))
        });
        refuse_if(
            own.utf8_validation.is_some() && !holds_text,
            "utf8_validation is stated for what is no string",
        )?;
        refuse_if(
            own.message_encoding.is_some() && (!is_message || entry.is_some()),
            "message_encoding is stated for what is no message",
        )
    }

    fn extensions(
        &self,
        list: &[Field],
        scope: &str,
        outer: Features,
        path: &[i32],
        member: i32,
        numbers: &mut HashSet<(String, i32)>,
    ) -> Checked {
        for (path, extension) in each(path, member, list) {
            let (extendee, number) = (extension.extendee(), extension.number());
            self.field(extension, None, outer, &path)?;
            refuse_if(
                !numbers.insert((extendee.to_owned(), number)),
                &path,
                "two extensions of a message have one number",
            )?;
            if !is_options(extendee) {
                self.check_imported(extendee, &path)?;
                refuse_if(
                    self.is_proto3(),
                    &path,
                    "a proto3 file extends something other than options",
                )?;
            }
            match self.messages.get(extendee) {
                Some(own) => {
                    let name = format!("{scope}.{}", extension.name());
                    check_extension(extension, &name, own.message, &path)?;
                }
                None => refuse_if(
                    self.is_lite(),
                    &path,
                    "a file with LITE_RUNTIME extends a message of a file without",
                )?,
            }
        }
        Ok(())
    }
}

/// `own` is the message that `extension`, called `name` in full, extends.
fn check_extension(extension: &Field, name: &str, own: &Message, path: &[i32]) -> Checked {
    let repeated = extension.label == Some(LABEL_REPEATED);
    refuse_if(
        own.options
            .is_some_and(|options| options.message_set_wire_format())
            && (repeated || extension.r#type != Some(TYPE_MESSAGE)),
        path,
        "a message set is extended with something other than one message",
    )?;
    let number = extension.number();
    let options = (own.extension_range.iter())
        .find(|range| (range.start()..range.end()).contains(&number))
        .and_then(|range| range.options.as_ref());
    let Some(options) = options.filter(|options| {
        !options.declaration.is_empty() || options.verification.unwrap_or(UNVERIFIED) != UNVERIFIED
    }) else {
        return Ok(());
    };
    let kind = match extension.type_name() {
        "" => scalar_name(extension.r#type.unwrap_or_default()),
        name => name,
    };
    let as_declared = options.declaration.iter().any(|declared| {
        declared.number() == number
            && !declared.reserved()
            && declared.full_name() == name
            && declared.r#type() == kind
            && declared.repeated() == repeated
    });
    refuse_if(
        !as_declared,
        path,
        "an extension is not as its range declares it",
    )
}

fn scalar_name(kind: i32) -> &'static str {
    const NAMES: [&str; 19] = [
        "", "double", "float", "int64", "uint64", "int32", "fixed64", "fixed32", "bool", "string",
        "", "", "bytes", "uint32", "", "sfixed32", "sfixed64", "sint32", "sint64",
    ];
    (usize::try_from(kind).ok())
        .and_then(|kind| NAMES.get(kind))
        .copied()
        .unwrap_or_default()
}

/// What `extensions … [declaration = { … }]` may say.
fn check_declarations(ranges: &[ExtensionRange], path: &[i32]) -> Checked {
    let mut names = HashSet::new();
    for (path, range) in each(path, 5, ranges) {
        let options = range.options.clone().unwrap_or_default();
        refuse_if(
            !options.declaration.is_empty() && options.verification == Some(UNVERIFIED),
            &path,
            "a range is UNVERIFIED and declares extensions",
        )?;
        let mut numbers = HashSet::new();
        for declared in &options.declaration {
            let number = declared.number();
            refuse_if(
                !(range.start()..range.end()).contains(&number) || !numbers.insert(number),
                &path,
                "a declared number is outside its range or declared twice",
            )?;
            let (Some(name), Some(kind)) = (&declared.full_name, &declared.r#type) else {
                refuse_if(
                    !declared.reserved()
                        || declared.full_name.is_some()
                        || declared.r#type.is_some(),
                    &path,
                    "a declaration lacks its full_name or its type",
                )?;
                continue;
            };
            let known = kind == "enum" || (1..=18).any(|number| scalar_name(number) == kind);
            refuse_if(
                !is_full_name(name) || !(known && !kind.is_empty() || is_full_name(kind)),
                &path,
                "a declared name or type is no full name with a dot before it",
            )?;
            refuse_if(
                !names.insert(name.as_str().to_owned()),
                &path,
                "one name is declared for two extensions",
            )?;
        }
    }
    Ok(())
}

/// As protoc looks at it, which lets a part start with a digit.
fn is_full_name(name: &str) -> bool {
    name.strip_prefix('.').is_some_and(|name| {
        name.split('.').all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    })
}

fn check_message_ranges(message: &Message, path: &[i32]) -> Checked {
    let reserved = (message.reserved_range.iter())
        .map(|range| (i64::from(range.start()), i64::from(range.end())));
    let extensions = (message.extension_range.iter())
        .map(|range| (i64::from(range.start()), i64::from(range.end())));
    let ranges: Vec<_> = reserved.chain(extensions).collect();
    refuse_if(
        ranges.iter().any(|&(start, _)| start <= 0),
        path,
        "a range has a number below 1",
    )?;
    let is_set = message
        .options
        .is_some_and(|options| options.message_set_wire_format());
    refuse_if(
        !is_set && (message.extension_range.iter()).any(|range| range.end() > PAST_MAX),
        path,
        "an extension range goes past the highest field number",
    )?;
    check_ranges(ranges, path)
}

/// `ranges` with their first number and the one after their last.
fn check_ranges(mut ranges: Vec<(i64, i64)>, path: &[i32]) -> Checked {
    ranges.sort_unstable();
    refuse_if(
        ranges.iter().any(|&(start, end)| end <= start),
        path,
        "a range ends before it starts",
    )?;
    refuse_if(
        ranges.windows(2).any(|pair| pair[1].0 < pair[0].1),
        path,
        "two ranges have a number in common",
    )
}

fn check_reserved_names<'a>(
    reserved: &[String],
    mut used: impl Iterator<Item = &'a str>,
    path: &[i32],
) -> Checked {
    let mut names = HashSet::new();
    refuse_if(
        !reserved.iter().all(|name| names.insert(name.as_str())),
        path,
        "a name is reserved twice",
    )?;
    refuse_if(
        used.any(|name| names.contains(name)),
        path,
        "a reserved name is used",
    )
}

/// Compared as protoc does it: once by the names it gives, for field masks, which know no
/// others, and once by those that JSON has.
fn check_json_names(message: &Message, features: Features, path: &[i32]) -> Checked {
    let best_effort = features.json_format != Some(JSON_ALLOW);
    for by_custom in [false, true] {
        let mut seen: HashMap<String, bool> = HashMap::new();
        for (path, field) in each(path, 2, &message.field) {
            let given = json_name(field.name());
            let custom = by_custom && field.json_name() != given;
            let name = if custom {
                field.json_name().to_owned()
            } else {
                given
            };
            let Some(&other) = seen.get(&name) else {
                seen.insert(name, custom);
                continue;
            };
            let reported = by_custom && !custom && !other;
            refuse_if(
                !reported && !(best_effort && !(custom && other)),
                &path,
                "two fields have one JSON name",
            )?;
        }
    }
    Ok(())
}

/// An enum value's name as protoc compares it: without the enum's name before it, whatever
/// their case and underscores, and with the words of the rest in one case.
fn value_name(value: &str, enumeration: &str) -> String {
    let mut prefix = enumeration.chars().filter(|&c| c != '_');
    let mut rest = value;
    for (at, c) in value.char_indices().filter(|&(_, c)| c != '_') {
        match prefix.next() {
            Some(expected) if expected.eq_ignore_ascii_case(&c) => {}
            Some(_) => break,
            None => {
                rest = &value[at..];
                break;
            }
        }
    }
    let mut words = String::with_capacity(rest.len());
    let mut raise = true;
    for c in rest.chars() {
        if c == '_' {
            raise = true;
        } else {
            words.push(if raise {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            });
            raise = false;
        }
    }
    words
}

/// The styles of edition 2024, with what they are called where it is not evident.
#[derive(Clone, Copy)]
enum Style {
    Package,
    Title(&'static str),
    Snake(&'static str),
    Upper,
}

fn check_style(style: Style, name: &str, features: Features, path: &[i32]) -> Checked {
    if features.enforce_naming_style != Some(STYLE2024) {
        return Ok(());
    }
    // An underscore stands between a letter or digit and a letter.
    let underscores = || {
        let mut after = name.chars().skip(1);
        (name.chars()).all(|c| {
            let next = after.next();
            c != '_' || next.is_some_and(|next| next.is_ascii_alphabetic())
        })
    };
    let consists = |fits: fn(&char) -> bool| {
        (name.chars()).all(|c| fits(&c) || c.is_ascii_digit() || c == '_')
    };
    let starts = |fits: fn(&char) -> bool| name.starts_with(|c| fits(&c));
    let lower = |c: &char| c.is_ascii_lowercase() || *c == '.';
    let (fits, called, form) = match style {
        Style::Title(called) => (
            starts(char::is_ascii_uppercase) && !name.contains('_'),
            called,
            "TitleCase",
        ),
        Style::Package => (
            starts(char::is_ascii_lowercase) && consists(lower) && underscores(),
            "package",
            "lower_snake_case",
        ),
        Style::Snake(called) => (
            starts(char::is_ascii_lowercase) && consists(char::is_ascii_lowercase) && underscores(),
            called,
            "lower_snake_case",
        ),
        Style::Upper => (
            starts(char::is_ascii_uppercase) && consists(char::is_ascii_uppercase) && underscores(),
            "enum value",
            "UPPER_SNAKE_CASE",
        ),
    };
    if fits {
        Ok(())
    } else {
        refuse(
            path,
            format!("the {called} name {name} is not in {form}, as edition 2024 has it"),
        )
    }
}

fn with(outer: Features, own: Option<Features>, path: &[i32]) -> Result<Features, Fault> {
    outer.with(own).map_err(|why| Fault::new(path, why))
}

/// The features stated on what `path` names, for what [`File`] keeps no options of.
fn features_at(message: &DynamicMessage, path: &[i32]) -> Option<Features> {
    if let [number, index, rest @ ..] = path {
        let list = message.get_field_by_number(number.cast_unsigned())?;
        let next = list.as_list()?.get(usize::try_from(*index).ok()?)?;
        return features_at(next.as_message()?, rest);
    }
    let options = member(message, "options")?;
    let features = member(options.as_message()?, "features")?;
    features.as_message()?.transcode_to().ok()
}

fn of_message(message: &Message, outer: Features, path: &[i32]) -> Result<Features, Fault> {
    let own = message.options.and_then(|options| options.features);
    with(outer, own, path)
}

fn of_enum(enumeration: &Enum, outer: Features, path: &[i32]) -> Result<Features, Fault> {
    let own = (enumeration.options.as_ref()).and_then(|options| options.features);
    with(outer, own, path)
}

/// The name protoc gives the entry of the map field `name`.
fn entry_name(name: &str) -> String {
    let mut words = json_name(&format!("_{name}"));
    words.push_str("Entry");
    words
}

fn is_map_entry(message: &Message) -> bool {
    message.options.is_some_and(|options| options.map_entry())
}

/// Whether `extendee` is what a custom option extends.
fn is_options(extendee: &str) -> bool {
    (extendee.strip_prefix(".google.protobuf.")).is_some_and(|name| {
        name.ends_with("Options") && !name.contains('.') || name == "FeatureSet"
    })
}
