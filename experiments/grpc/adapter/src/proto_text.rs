//! The text of one `.proto` file as `content` (GRPC-D-08), read as protoc reads it.
//!
//! protox-parse 0.10.0 parses it, prost-reflect 0.16.5 finds what its names and options mean,
//! [`crate::editions_text`] takes Editions through both, and [`crate::text_check`] refuses what
//! protoc refuses and neither of them does. What comes out is the `FileDescriptorProto` that
//! protoc writes: its `edition`, features as written, visibility and option imports included.
use std::collections::{HashMap, HashSet};

use miette::Diagnostic;
use prost_reflect::{DescriptorPool, DynamicMessage, Value, prost::Message as _};
use prost_types::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorProto, source_code_info::Location,
};

use crate::{
    descriptor::BUNDLED_POOL,
    editions,
    editions_text::{Refusal, Rewritten, rewrite},
    error::{Class, ResolveError},
    text_check::{self, Fault},
    text_names,
};

/// Implementation bound.
const MAX_BYTES: usize = 1024 * 1024;
const OVER_BYTES: &str = "`.proto` text of more than 1 MiB";

/// What the text's file is called. It can import no file of that name.
const NAME: &str = "content.proto";

const DESCRIPTOR: &str = "google/protobuf/descriptor.proto";
const FILE_MESSAGE: &str = "google.protobuf.FileDescriptorProto";

/// Members of `descriptor.proto`'s messages.
mod tag {
    pub const MESSAGE_TYPE: i32 = 4;
    pub const ENUM_TYPE: i32 = 5;
    pub const NESTED_TYPE: i32 = 3;
    pub const NESTED_ENUM: i32 = 4;
    pub const FIELD: i32 = 2;
    pub const RESERVED_NAME: i32 = 10;
    pub const ENUM_RESERVED_NAME: i32 = 5;
}

/// Reads `text`, or says at which line and column of it, counted from 1, protoc's language
/// is left.
pub(crate) fn read(text: &str) -> Result<DynamicMessage, ResolveError> {
    if text.len() > MAX_BYTES {
        return Err(ResolveError::NotCovered(OVER_BYTES));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    file(text).map_err(|refusal| {
        let before = &text[..refusal.at.min(text.len())];
        let line_start = before.rfind('\n').map_or(0, |end| end + 1);
        let why = format!(
            "line {}, column {}: {}",
            before.matches('\n').count() + 1,
            before[line_start..].chars().count() + 1,
            refusal.why
        );
        match refusal.class {
            Class::NotValid => ResolveError::Descriptor(why),
            class => ResolveError::SchemaRange(class, why),
        }
    })
}

fn file(text: &str) -> Result<DynamicMessage, Refusal> {
    let rewritten = rewrite(text)?;
    let mut parsed = protox_parse::parse(NAME, &rewritten.text)
        .map_err(|error| parse_refusal(&error, &rewritten))?;
    // Apart, since the library looks through all of it for every option.
    let info = parsed.source_code_info.take().unwrap_or_default();
    let places = Places::new(&rewritten, info.location);
    text_check::check_parsed(&parsed).map_err(|fault| places.refusal(fault))?;
    text_names::resolve(&mut parsed).map_err(|fault| places.refusal(fault))?;
    let json_names = prepare(&mut parsed);
    // The library refuses names in proto3 that differ in case, which protoc allows.
    let syntax = parsed.syntax.take();
    let options_only: Vec<String> = (rewritten.option_imports.iter())
        .filter_map(|&import| parsed.dependency.get(import).cloned())
        .collect();

    let mut pool = imported(&parsed);
    pool.add_file_descriptor_proto(parsed).map_err(|error| {
        let path = (error.path()).filter(|_| error.file() == Some(NAME));
        places.refusal(Fault::new(path.unwrap_or_default(), error.to_string()))
    })?;
    let mut file = resolved(&pool).map_err(|error| Refusal {
        class: Class::NotValid,
        at: 0,
        why: error.to_string().into(),
    })?;

    for (path, name) in json_names {
        set(&mut file, &path, "json_name", Value::String(name));
    }
    for &(at, visibility) in &rewritten.visibility {
        let path = places.starting(at, is_declaration).unwrap_or_default();
        set(&mut file, path, "visibility", Value::EnumNumber(visibility));
    }
    for &(at, name) in &rewritten.reserved {
        if let Some([path @ .., list, index]) = places.starting(at, is_reserved_name) {
            let names = descend(&mut file, path).get_field_by_number_mut(list.cast_unsigned());
            if let (Some(Value::List(names)), Ok(index)) = (names, usize::try_from(*index)) {
                names[index] = Value::String(name.to_owned());
            }
        }
    }
    if let Some(syntax) = syntax.filter(|syntax| syntax != "proto2") {
        set(&mut file, &[], "syntax", Value::String(syntax));
    }
    if let Some(edition) = rewritten.edition {
        set(&mut file, &[], "syntax", Value::String("editions".into()));
        set(&mut file, &[], "edition", Value::EnumNumber(edition));
    }
    if !options_only.is_empty() {
        // They come after all other imports, so no public mark moves.
        let mut imports = strings(file.take_field_by_name("dependency"));
        imports.truncate(imports.len() - options_only.len());
        set(&mut file, &[], "dependency", list(imports));
        set(&mut file, &[], "option_dependency", list(options_only));
    }
    text_check::check(&file, &pool).map_err(|fault| places.refusal(fault))?;
    places.put_back(&mut file);
    Ok(file)
}

fn parse_refusal(error: &protox_parse::ParseError, rewritten: &Rewritten<'_>) -> Refusal {
    // Of two places the second is the one too many. None is the end of the text.
    let labeled = (error.labels()).and_then(|labels| labels.last().map(|label| label.offset()));
    let at = labeled.unwrap_or(rewritten.text.len());
    let why = error.to_string();
    // The parser allows a message set no higher numbers than any other message.
    let is_limit = why == "message numbers must be between 1 and 536870911"
        && rewritten.text.contains("message_set_wire_format");
    Refusal {
        class: if is_limit {
            Class::NotSupported
        } else {
            Class::NotValid
        },
        at: rewritten.source(at),
        why: why.into(),
    }
}

/// The bundled files that `file` imports, and `descriptor.proto`, by which options are read.
/// Not the latter for a file of its own package, which may be `descriptor.proto` itself.
fn imported(file: &FileDescriptorProto) -> DescriptorPool {
    let mut needed: HashSet<&str> = file.dependency.iter().map(String::as_str).collect();
    if file.package() != "google.protobuf" {
        needed.insert(DESCRIPTOR);
    }
    let bundled: Vec<_> = BUNDLED_POOL.files().collect();
    // Imports come first, so whoever needs one is seen before it from the end.
    for file in bundled.iter().rev() {
        if needed.contains(file.name()) {
            let imports = &file.file_descriptor_proto().dependency;
            needed.extend(imports.iter().map(String::as_str));
        }
    }
    let mut pool = DescriptorPool::new();
    for file in bundled.iter().filter(|file| needed.contains(file.name())) {
        pool.decode_file_descriptor_proto(file.encode_to_vec().as_slice())
            .expect("the bundled files build");
    }
    pool
}

/// The text's file as `pool` completed it. Options the file itself declares are known too.
fn resolved(pool: &DescriptorPool) -> Result<DynamicMessage, prost_reflect::prost::DecodeError> {
    let message = (pool.get_message_by_name(FILE_MESSAGE))
        .filter(|message| message.parent_file().name() == DESCRIPTOR)
        .or_else(|| BUNDLED_POOL.get_message_by_name(FILE_MESSAGE))
        .expect("descriptor.proto declares it");
    let file = pool.get_file_by_name(NAME).expect("just added");
    DynamicMessage::decode(message, file.encode_to_vec().as_slice())
}

type JsonNames = Vec<(Vec<i32>, String)>;

/// prost-reflect refuses two fields of a message with one JSON name. protoc allows some, so
/// this is for [`text_check`], and the later field goes through under a name of its own.
/// On the way, a map field's features are copied to its entry's fields, and the oneofs that
/// stand for `optional` in proto3 get their names, both as protoc does it.
fn prepare(file: &mut FileDescriptorProto) -> JsonNames {
    fn visit(message: &mut DescriptorProto, path: &mut Vec<i32>, found: &mut JsonNames) {
        copy_features(message);
        name_synthetic_oneofs(message);
        let mut names = HashSet::new();
        for (index, field) in (0..).zip(&mut message.field) {
            let name =
                (field.json_name.clone()).unwrap_or_else(|| text_check::json_name(field.name()));
            if !names.insert(name.clone()) {
                field.json_name = Some(format!("\0{index}"));
                found.push(([path, &[tag::FIELD, index][..]].concat(), name));
            }
        }
        for (index, nested) in (0..).zip(&mut message.nested_type) {
            path.extend([tag::NESTED_TYPE, index]);
            visit(nested, path, found);
            path.truncate(path.len() - 2);
        }
    }
    let mut found = Vec::new();
    for (index, message) in (0..).zip(&mut file.message_type) {
        visit(message, &mut vec![tag::MESSAGE_TYPE, index], &mut found);
    }
    found
}

fn name_synthetic_oneofs(message: &mut DescriptorProto) {
    let place = |field: &FieldDescriptorProto| usize::try_from(field.oneof_index()).ok();
    let synthetic: Vec<_> = (message.field.iter())
        .filter(|field| field.proto3_optional())
        .filter_map(|field| Some((place(field)?, field.name().to_owned())))
        .collect();
    for (index, _) in &synthetic {
        message.oneof_decl[*index].name = None;
    }
    let mut names: HashSet<String> = (message.field.iter().map(|field| field.name()))
        .chain(message.oneof_decl.iter().map(|oneof| oneof.name()))
        .map(str::to_owned)
        .collect();
    for (index, mut name) in synthetic {
        if !name.starts_with('_') {
            name.insert(0, '_');
        }
        while !names.insert(name.clone()) {
            name.insert(0, 'X');
        }
        message.oneof_decl[index].name = Some(name);
    }
}

fn copy_features(message: &mut DescriptorProto) {
    let mut entries: HashMap<String, &mut DescriptorProto> = (message.nested_type.iter_mut())
        .filter(|nested| {
            nested
                .options
                .as_ref()
                .is_some_and(|options| options.map_entry())
        })
        .map(|nested| (nested.name().to_owned(), nested))
        .collect();
    for field in &message.field {
        let Some(options) = &field.options else {
            continue;
        };
        let name = field.type_name().rsplit('.').next().unwrap_or_default();
        let Some(entry) = entries.get_mut(name) else {
            continue;
        };
        let features: Vec<_> = (options.uninterpreted_option.iter())
            .filter(|option| {
                (option.name.first())
                    .is_some_and(|part| !part.is_extension && part.name_part == "features")
            })
            .cloned()
            .collect();
        if !features.is_empty() {
            for field in &mut entry.field {
                field.options.get_or_insert_default().uninterpreted_option = features.clone();
            }
        }
    }
}

/// What `path` leads to in `file`: pairs of a member's number and a place in its list.
fn descend<'a>(file: &'a mut DynamicMessage, path: &[i32]) -> &'a mut DynamicMessage {
    let mut message = file;
    for &[number, index] in path.as_chunks().0 {
        message = (message.get_field_by_number_mut(number.cast_unsigned()))
            .and_then(Value::as_list_mut)
            .and_then(|list| list.get_mut(usize::try_from(index).ok()?))
            .and_then(Value::as_message_mut)
            .expect("a path of the file");
    }
    message
}

fn set(file: &mut DynamicMessage, path: &[i32], member: &str, value: Value) {
    descend(file, path).set_field_by_name(member, value);
}

fn list(strings: Vec<String>) -> Value {
    Value::List(strings.into_iter().map(Value::String).collect())
}

fn strings(list: Option<Value>) -> Vec<String> {
    let Some(Value::List(list)) = list else {
        return Vec::new();
    };
    (list.into_iter())
        .filter_map(|value| match value {
            Value::String(string) => Some(string),
            _ => None,
        })
        .collect()
}

/// Where the author wrote what a path in the file names.
struct Places {
    /// With places in the author's text, ordered by path.
    locations: Vec<Location>,
    /// Where the author's lines start.
    lines: Vec<usize>,
    /// Where each starts in the rewritten text, in that order, with its place in `locations`.
    starts: Vec<(usize, usize)>,
}

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(end, _)| end + 1))
        .collect()
}

/// A place as `source_code_info` has it, line and byte in it from 0, and back.
fn offset(lines: &[usize], line: i32, column: i32) -> usize {
    let number = |number: i32| usize::try_from(number).unwrap_or(0);
    lines.get(number(line)).copied().unwrap_or(0) + number(column)
}

fn line_and_column(lines: &[usize], at: usize) -> [i32; 2] {
    let line = lines.partition_point(|&start| start <= at) - 1;
    [line, at - lines[line]].map(|number| i32::try_from(number).unwrap_or(i32::MAX))
}

impl Places {
    fn new(rewritten: &Rewritten<'_>, mut locations: Vec<Location>) -> Self {
        let old = line_starts(&rewritten.text);
        let lines = line_starts(rewritten.author);
        let mut starts = Vec::with_capacity(locations.len());
        for (index, location) in locations.iter_mut().enumerate() {
            let (start, end) = match location.span[..] {
                [line, from, to] => ((line, from), (line, to)),
                [from_line, from, to_line, to] => ((from_line, from), (to_line, to)),
                _ => continue,
            };
            let [start, end] = [start, end].map(|(line, column)| offset(&old, line, column));
            starts.push((start, index));
            let [from_line, from] = line_and_column(&lines, rewritten.source(start));
            let [to_line, to] = line_and_column(&lines, rewritten.source(end));
            location.span = if from_line == to_line {
                vec![from_line, from, to]
            } else {
                vec![from_line, from, to_line, to]
            };
        }
        starts.sort_unstable();
        Self {
            locations,
            lines,
            starts,
        }
    }

    /// The path of the thing `wanted` that starts at `at` in the rewritten text.
    fn starting(&self, at: usize, wanted: fn(&[i32]) -> bool) -> Option<&[i32]> {
        let first = self.starts.partition_point(|&(start, _)| start < at);
        (self.starts[first..].iter())
            .take_while(|&&(start, _)| start == at)
            .map(|&(_, index)| &self.locations[index].path[..])
            .find(|path| wanted(path))
    }

    /// Says `fault` in the place of its path, or of the nearest thing around it that has one.
    fn refusal(&self, fault: Fault) -> Refusal {
        let span = (0..=fault.path.len()).rev().find_map(|length| {
            let path = &fault.path[..length];
            let found = (self.locations).binary_search_by(|location| location.path[..].cmp(path));
            Some(&self.locations[found.ok()?].span)
        });
        let at = match span.map(Vec::as_slice) {
            Some([line, column, ..]) => offset(&self.lines, *line, *column),
            _ => 0,
        };
        Refusal {
            class: fault.class,
            at,
            why: fault.why.into(),
        }
    }

    fn put_back(self, file: &mut DynamicMessage) {
        let info = prost_types::SourceCodeInfo {
            location: self.locations,
        };
        let value = file.get_field_by_name_mut("source_code_info");
        if let Some(Value::Message(message)) = value {
            message.transcode_from(&info).expect("the same message");
        }
    }
}

/// Whether `path` names a message or an enum.
fn is_declaration(path: &[i32]) -> bool {
    match path {
        [tag::MESSAGE_TYPE | tag::ENUM_TYPE, _] => true,
        [tag::MESSAGE_TYPE, _, nested @ ..] => {
            let (steps, rest) = nested.as_chunks::<2>();
            let Some(([last, _], around)) = steps.split_last() else {
                return false;
            };
            rest.is_empty()
                && matches!(*last, tag::NESTED_TYPE | tag::NESTED_ENUM)
                && around.iter().all(|&[step, _]| step == tag::NESTED_TYPE)
        }
        _ => false,
    }
}

/// The file as [`crate::descriptor`] builds it.
pub(crate) fn as_file(file: &DynamicMessage) -> Result<editions::File, ResolveError> {
    editions::File::decode(file.encode_to_vec().as_slice())
        .map_err(|error| ResolveError::Descriptor(error.to_string()))
}

/// Whether `path`, of what starts with a string, is one of a message or an enum's reserved name.
fn is_reserved_name(path: &[i32]) -> bool {
    match path {
        [declaration @ .., tag::RESERVED_NAME, _] => {
            is_declaration(declaration) && !is_enum(declaration)
        }
        [declaration @ .., tag::ENUM_RESERVED_NAME, _] => is_enum(declaration),
        _ => false,
    }
}

fn is_enum(path: &[i32]) -> bool {
    matches!(path, [tag::ENUM_TYPE, _])
        || path.len() > 2 && matches!(path, [.., tag::NESTED_ENUM, _]) && is_declaration(path)
}

#[cfg(test)]
mod tests {
    use openbindings::JsonValue;

    use super::*;

    /// One case per line: a name, the text as a JSON string, and what protoc 33.4 makes of it,
    /// a `FileDescriptorSet` in hex or its complaint after `!`. A name that starts with
    /// `differs:` is that of a text protoc takes and this adapter does not.
    /// `tests/text/judge.py` asks protoc.
    const CASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/text/cases.txt");

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
            .collect()
    }

    fn known(bytes: &[u8]) -> DynamicMessage {
        let message = BUNDLED_POOL.get_message_by_name(FILE_MESSAGE);
        let mut file = DynamicMessage::decode(message.expect("declared"), bytes).expect("a file");
        file.clear_field_by_name("source_code_info");
        file
    }

    /// Line by line, but for two differences in writing that mean nothing: defaults that are
    /// the same number, and the empty options protoc gives a method with an empty body.
    fn lines(file: &DynamicMessage) -> Vec<String> {
        let options = prost_reflect::text_format::FormatOptions::new().pretty(true);
        let mut float = false;
        (file.to_text_format_with_options(&options).lines())
            .filter(|line| line.trim() != "options {}")
            .map(|line| {
                if let Some(kind) = line.trim().strip_prefix("type: ") {
                    float = kind == "TYPE_FLOAT";
                }
                let value = line.trim().strip_prefix("default_value: \"");
                match value.map(|value| value.trim_end_matches('"').parse::<f64>()) {
                    #[allow(clippy::cast_possible_truncation, reason = "a float's default")]
                    Some(Ok(number)) if float => format!("default_value: {}", number as f32),
                    Some(Ok(number)) => format!("default_value: {number}"),
                    _ => line.to_owned(),
                }
            })
            .collect()
    }

    /// Where the adapter and protoc part, if they do.
    fn difference(text: &str, protoc: &str) -> Option<String> {
        match (read(text), protoc.strip_prefix('!')) {
            (Err(_), Some(_)) => None,
            (Ok(_), Some(why)) => Some(format!("taken, protoc says {why}")),
            (Err(why), None) => Some(format!("refused, protoc takes it: {why}")),
            (Ok(ours), None) => {
                let ours = known(&ours.encode_to_vec());
                // The text's file is the last of the set, after those it imports for options.
                let set = unhex(protoc);
                let (mut rest, mut last) = (set.as_slice(), None);
                while let Some((_, after)) = rest.split_first() {
                    rest = after;
                    let length = prost::decode_length_delimiter(&mut rest).expect("a length");
                    let (file, after) = rest.split_at(length);
                    (last, rest) = (Some(file), after);
                }
                let theirs = known(last.expect("a file"));
                let (ours, theirs) = (lines(&ours), lines(&theirs));
                let end = ours.len().max(theirs.len());
                if let Some(at) = (0..end).find(|&at| ours.get(at) != theirs.get(at)) {
                    return Some(format!("{:?} for {:?}", ours.get(at), theirs.get(at)));
                }
                (crate::descriptor::pool_of_text(text).err()).map(|why| why.to_string())
            }
        }
    }

    /// More files of cases can be named in `PROTO_TEXT_CASES`, one path per line.
    #[test]
    fn a_text_is_read_as_protoc_reads_it() {
        let more = std::env::var("PROTO_TEXT_CASES").unwrap_or_default();
        let (mut failed, mut count) = (Vec::new(), 0);
        for path in std::iter::once(CASES).chain(more.lines()) {
            for line in std::fs::read_to_string(path).expect(path).lines() {
                let [name, text, protoc] = line.split('\t').collect::<Vec<_>>()[..] else {
                    panic!("not a case: {line}");
                };
                let text = JsonValue::parse(text).expect("a JSON string");
                let text = text.view().as_str().expect("a string").into_owned();
                count += 1;
                let known = name.starts_with("differs:");
                match difference(&text, protoc) {
                    Some(why) if known => assert!(why.starts_with("refused, "), "{name}: {why}"),
                    Some(why) => failed.push(format!("{name}: {why}")),
                    None if known => failed.push(format!("{name}: no longer differs")),
                    None => {}
                }
            }
        }
        println!("{count} texts");
        assert!(
            failed.is_empty(),
            "{} of {count} texts:\n{}",
            failed.len(),
            failed.join("\n")
        );
    }

    /// An error of each reader, with characters of several bytes and rewritten words before it.
    #[test]
    fn an_error_names_the_authors_line_and_column() {
        for (text, place) in [
            // The rewriting.
            (
                "edition = \"2023\";\nmessage M {\n  /* é */ optional string a = 1;\n}",
                "3, column 11",
            ),
            // The parser, after two words it never sees.
            (
                "edition = \"2024\";\nexport message M { string a = 1; string = 2; }",
                "2, column 41",
            ),
            ("edition = \"2023\"; message M {", "1, column 30"),
            ("package a;\npackage b;", "2, column 1"),
            // The names.
            (
                "edition = \"2024\";\nmessage M { string a = 1; Gone gone = 2; }",
                "2, column 27",
            ),
            (
                "edition = \"2023\";\nmessage M { string a = 1 [(gone) = 2]; }",
                "2, column 27",
            ),
            // The checks here.
            (
                "edition = \"2024\";\nmessage M { string a = 1; string bB = 2; }",
                "2, column 27",
            ),
            ("\u{feff}import \"gone.proto\";", "1, column 1"),
        ] {
            let why = read(text).expect_err(text);
            assert!(
                matches!(&why, ResolveError::Descriptor(why) if why.starts_with(&format!("line {place}: "))),
                "{text}: {why}"
            );
        }
    }

    #[test]
    fn a_comment_stays_with_what_it_is_about() {
        let text =
            "edition = \"2024\";\n\n// Of M.\nexport message M {\n  // Of a.\n  string a = 1;\n}";
        let file = as_file(&read(text).expect("a text")).expect("a file");
        let info = file.source_code_info.expect("places");
        let found: Vec<_> = (info.location.iter())
            .filter_map(|location| {
                Some((&location.path[..], location.leading_comments.as_deref()?))
            })
            .collect();
        assert_eq!(
            found,
            [(&[4, 0][..], " Of M.\n"), (&[4, 0, 2, 0], " Of a.\n")]
        );
    }

    /// Not a fault of the text (G-499).
    #[test]
    fn a_text_of_a_later_edition_is_excluded() {
        for (edition, expected) in [
            ("2026", Class::Excluded),
            ("UNSTABLE", Class::Excluded),
            ("2025", Class::NotValid),
            ("PROTO3", Class::NotValid),
        ] {
            let refused = read(&format!("edition = \"{edition}\"; message M {{ }}"));
            let refused = refused.expect_err(edition);
            assert_eq!(refused.class(), Some(expected), "{refused}");
        }
    }

    /// Only a message set can have such numbers, and the parser has none (GRPC-D-08).
    #[test]
    fn a_number_only_a_message_set_can_have_is_not_supported() {
        let class = |options: &str| {
            let text = format!("message M {{ {options} extensions 4 to 2147483646; }}");
            read(&text).expect_err(options).class()
        };
        let set = "option message_set_wire_format = true;";
        assert_eq!(class(set), Some(Class::NotSupported));
        assert_eq!(class(""), Some(Class::NotValid));
    }

    #[test]
    fn a_text_beyond_the_bound_is_not_read() {
        let text = " ".repeat(MAX_BYTES);
        read(&text).expect("an empty file");
        read(&format!("{text} ")).expect_err("one byte more");
    }

    /// Texts made to cost much, each about as large as the bound lets it be.
    #[test]
    #[ignore = "a measurement"]
    fn hostile_texts_are_bounded_in_time() {
        let fill = |head: &str, piece: &dyn Fn(usize) -> String, tail: &str| {
            let mut text = head.to_owned();
            for index in 0.. {
                let piece = piece(index);
                if text.len() + piece.len() + tail.len() > MAX_BYTES {
                    break;
                }
                text += &piece;
            }
            text + tail
        };
        // Leaves out the numbers that protobuf keeps.
        let number = |i: usize| if i < 18_999 { i + 1 } else { i + 1_001 };
        let deep = |open: &str, close: &str, depth: usize| {
            format!(
                "option (o) = {}{{ }}{};",
                open.repeat(depth),
                close.repeat(depth)
            )
        };
        let open = "import \"google/protobuf/descriptor.proto\"; message O { repeated O o = 1; \
                    repeated int32 i = 2; } extend google.protobuf.FileOptions { repeated O o = 5000; } ";
        for (name, text) in [
            (
                "messages",
                fill("", &|i| format!("message M{i} {{}}\n"), ""),
            ),
            (
                "fields",
                fill(
                    "message M {",
                    &|i| format!("optional M a{i} = {};\n", number(i)),
                    "}",
                ),
            ),
            (
                "one name",
                fill("message M {", &|_| "optional M a = 1;".into(), "}"),
            ),
            (
                "ranges",
                fill(
                    "message M {",
                    &|i| format!("reserved {};", 2 * number(i)),
                    "}",
                ),
            ),
            (
                "fields and ranges",
                fill(
                    "message M {",
                    &|i| format!("optional M a{i} = {}; reserved {};", 2 * i + 1, 2 * i + 2),
                    "}",
                ),
            ),
            (
                "enum values",
                fill("enum E {", &|i| format!("A{i} = {i};"), "}"),
            ),
            (
                "aliases",
                fill(
                    "enum E { option allow_alias = true;",
                    &|i| format!("A{i} = 0;"),
                    "}",
                ),
            ),
            (
                "options",
                fill(
                    "message M {",
                    &|i| format!("optional M a{i} = {} [deprecated = true];", number(i)),
                    "}",
                ),
            ),
            (
                "editions",
                fill(
                    "edition = \"2024\"; message M {",
                    &|i| format!("M a{i}b = {}; reserved r{i}b;", number(i)),
                    "}",
                ),
            ),
            (
                "features",
                fill(
                    "edition = \"2023\"; message M {",
                    &|i| {
                        format!(
                            "map<string, string> a{i} = {} [features.utf8_validation = NONE];",
                            number(i)
                        )
                    },
                    "}",
                ),
            ),
            (
                "extensions",
                fill(
                    "message M { extensions 1 to max; } extend M {",
                    &|i| format!("optional M a{i} = {};", number(i)),
                    "}",
                ),
            ),
            (
                "nested",
                fill(
                    "",
                    &|i| {
                        format!(
                            "message M{i} {{ {} {} }}",
                            "message N {".repeat(30),
                            "}".repeat(30)
                        )
                    },
                    "",
                ),
            ),
            (
                "option values",
                fill(
                    open,
                    &|_| "option (o) = { i: [1, 2, 3] o { o { i: 1 } } };".into(),
                    "",
                ),
            ),
            (
                "one option value",
                fill(
                    &format!("{open} option (o) = {{"),
                    &|_| "o { i: 1 }".into(),
                    "};",
                ),
            ),
            ("option depth", format!("{open} {}", deep("{ o ", "}", 99))),
            ("depth", fill("", &|_| "{".into(), "")),
            ("brackets", fill("", &|_| "[ ] ".into(), "")),
            (
                "comments",
                fill("", &|_| "/* */ // \n".into(), "message M {}"),
            ),
            ("errors", fill("", &|_| "message ".into(), "")),
            ("no tokens", fill("", &|_| "$".into(), "")),
            (
                "strings",
                fill("option java_package = ", &|_| "\"a\" ".into(), ";"),
            ),
            (
                "escapes",
                fill("option java_package = \"", &|_| "\\q".into(), "\";"),
            ),
            (
                "methods",
                fill(
                    "message M {} service S {",
                    &|i| format!("rpc A{i}(M) returns (M);"),
                    "}",
                ),
            ),
            (
                "scopes",
                fill(
                    "package a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a.a; message M {",
                    &|i| format!("optional a.a.a.M b{i} = {};", number(i)),
                    "}",
                ),
            ),
            (
                "oneofs",
                fill(
                    "message M {",
                    &|i| format!("oneof o{i} {{ int32 a{i} = {}; }}", number(i)),
                    "}",
                ),
            ),
        ] {
            let start = std::time::Instant::now();
            let read = read(&text);
            let took = start.elapsed();
            let start = std::time::Instant::now();
            let built = read.map(|_| {
                crate::descriptor::pool_of_text(&text)
                    .map(drop)
                    .map_err(|why| why.to_string())
            });
            let mut told = format!("{built:?}");
            told = told.chars().take(150).collect();
            println!(
                "{name}: {} bytes, read {took:?}, all {:?}, {told}",
                text.len(),
                start.elapsed()
            );
        }
    }

    /// Changes the cases at random for `PROTO_TEXT_SECONDS` and reads what comes out. Whatever
    /// it is, reading ends without a panic, and in time.
    #[test]
    #[ignore = "runs for as long as it is told"]
    fn changed_texts_do_no_harm() {
        let seconds =
            std::env::var("PROTO_TEXT_SECONDS").map_or(10, |text| text.parse().expect("a number"));
        let cases = std::fs::read_to_string(CASES).expect("the cases");
        let texts: Vec<String> = (cases.lines())
            .map(|line| {
                let text =
                    JsonValue::parse(line.split('\t').nth(1).expect("a text")).expect("JSON");
                text.view().as_str().expect("a string").into_owned()
            })
            .collect();
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % below.max(1) as u64).expect("below")
        };
        let words = |text: &str| -> Vec<String> {
            text.split_inclusive(|c: char| !c.is_ascii_alphanumeric())
                .map(str::to_owned)
                .collect()
        };
        let start = std::time::Instant::now();
        let (mut read_count, mut taken, mut slowest) = (0, 0, std::time::Duration::ZERO);
        while start.elapsed().as_secs() < seconds {
            let mut parts = words(&texts[random(texts.len())]);
            let other = words(&texts[random(texts.len())]);
            for _ in 0..=random(4) {
                let at = random(parts.len() + 1);
                match random(5) {
                    0 if at < parts.len() => drop(parts.remove(at)),
                    1 if at < parts.len() => parts.insert(at, parts[at].clone()),
                    2 if at < parts.len() => {
                        let with = random(parts.len());
                        parts.swap(at, with);
                    }
                    3 => {
                        let from = random(other.len() + 1);
                        let to = (from + random(12)).min(other.len());
                        parts.splice(at..at, other[from..to].iter().cloned());
                    }
                    _ => {
                        let odd = [
                            "\0",
                            "é",
                            "\"",
                            "/*",
                            "{",
                            "}",
                            "-",
                            ".",
                            "\\",
                            "99999999999",
                            "\n",
                        ];
                        parts.insert(at, odd[random(odd.len())].to_owned());
                    }
                }
            }
            let text = parts.concat();
            let began = std::time::Instant::now();
            let found = std::panic::catch_unwind(|| crate::descriptor::pool_of_text(&text).is_ok());
            slowest = slowest.max(began.elapsed());
            read_count += 1;
            taken += usize::from(found.unwrap_or_else(|_| panic!("a panic for {text:?}")));
        }
        println!("{read_count} texts, {taken} taken, the slowest {slowest:?}");
        assert!(slowest.as_secs() < 5, "{slowest:?}");
    }
}
