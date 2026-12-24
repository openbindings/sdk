//! Types a set names and does not declare.
//!
//! prost-reflect builds no set in which one import or one type name leads nowhere. By
//! GRPC-P-15 an import that is not there is no defect by itself, and a type nothing declares
//! takes only the methods that need it. So [`set_aside`] drops such imports, and each message
//! that names such a type is marked, which [`crate::editions::uncovered`] reads.
//!
//! The name decides, not the import: a type any file of the set declares is found there, as
//! when a server registers a file under another path than its importers use, or a tool lists no
//! imports. [`crate::imports`] adds the file. A name without a leading dot is looked for first
//! in what the file declares and imports, then in the whole set, and written out in full, so
//! that the pool builder finds the same type (GRPC-D-09).
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::{
    editions::{Enum, Features, Field, File, INCOMPLETE, Message, MessageOptions},
    error::ResolveError,
};

const TYPE_BYTES: i32 = 12;
/// The type a method takes in place of an undeclared one.
const STAND_IN: &str = "Undeclared_";

/// Every message and enum of the set by its full name with a leading dot, and the place of
/// the file that declares it.
type Declared = HashMap<String, usize>;

/// Implementation bound on the steps taken for names without a leading dot: each import
/// followed to learn what a file sees, and each 16 bytes of a full name such a name can mean.
/// A long chain of public imports or a package of many parts asks for quadratic work.
const MAX_WALKED: usize = 20_000_000;
const OVER_WALKED: &str =
    "a descriptor set whose type names without a leading dot can mean too much";

/// Implementation bound on the bytes of all full names a set declares, which the pool builder
/// forms as well. Each repeats the package and whatever it stands in, so a small set can declare
/// far more than it holds. Sets a compiler wrote stay below this at the bound on their own size.
const MAX_DECLARED: usize = 64 * 1024 * 1024;
const OVER_DECLARED: &str = "a descriptor set whose full names are too long together";

/// The bytes of all full names `file` declares.
fn declared_by(file: &File) -> usize {
    let scope = scope(file).len();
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

/// The full names, each with a leading dot, that `name` can mean where it is written in
/// `scope`, the innermost first. A scope is a full name too, or empty.
pub(crate) fn meanings<'a>(name: &'a str, scope: &'a str) -> impl Iterator<Item = String> + 'a {
    let full = name.starts_with('.');
    let outward = move |within: &&str| within.rfind('.').map(|dot| &scope[..dot]);
    let scopes = std::iter::successors((!full).then_some(scope), outward);
    (full.then(|| name.to_owned()).into_iter())
        .chain(scopes.map(move |within| format!("{within}.{name}")))
}

/// Writes every type name of the set out in full. Returns, for each file, the places of the
/// files that declare what it names.
pub(crate) fn set_aside(files: &mut [File]) -> Result<Vec<BTreeSet<usize>>, ResolveError> {
    if files.iter().map(declared_by).sum::<usize>() > MAX_DECLARED {
        return Err(ResolveError::NotCovered(OVER_DECLARED));
    }
    let mut declared = Declared::new();
    for (place, file) in files.iter().enumerate() {
        let scope = scope(file);
        for enumeration in &file.enum_type {
            declared.insert(format!("{scope}.{}", enumeration.name()), place);
        }
        for message in &file.message_type {
            declare(message, &scope, place, &mut declared);
        }
    }
    let names: Vec<String> = files.iter().map(|file| file.name().to_owned()).collect();
    let places: HashMap<&str, usize> = (names.iter().enumerate())
        .map(|(place, name)| (name.as_str(), place))
        .collect();
    for file in files.iter_mut() {
        drop_imports(file, &places);
    }
    let sight = Sight::new(files, &places);
    let mut walked = 0;
    let mut used = Vec::with_capacity(files.len());
    for (place, file) in files.iter_mut().enumerate() {
        let mut references = References {
            declared: &declared,
            sight: &sight,
            place,
            seen: None,
            walked,
            used: BTreeSet::new(),
        };
        references.check_file(file);
        walked = references.walked;
        if walked > MAX_WALKED {
            return Err(ResolveError::NotCovered(OVER_WALKED));
        }
        used.push(references.used);
    }
    Ok(used)
}

/// What each file imports, and which of that it passes on.
struct Sight {
    imports: Vec<Vec<usize>>,
    public: Vec<Vec<usize>>,
}

impl Sight {
    fn new(files: &[File], places: &HashMap<&str, usize>) -> Self {
        let imports: Vec<Vec<usize>> = (files.iter())
            .map(|file| (file.dependency.iter().map(|name| places[name.as_str()])).collect())
            .collect();
        let public = (files.iter().zip(&imports))
            .map(|(file, imports)| {
                (file.public_dependency.iter())
                    .filter_map(|&mark| imports.get(usize::try_from(mark).ok()?).copied())
                    .collect()
            })
            .collect();
        Self { imports, public }
    }

    /// The file itself, its imports, and what those pass on. Adds the steps to `walked`, and
    /// ends early over the bound.
    fn of(&self, place: usize, walked: &mut usize) -> HashSet<usize> {
        let mut seen = HashSet::from([place]);
        let mut open = vec![&self.imports[place]];
        while let Some(files) = open.pop() {
            *walked += files.len() + 1;
            if *walked > MAX_WALKED {
                break;
            }
            for &file in files {
                if seen.insert(file) {
                    open.push(&self.public[file]);
                }
            }
        }
        seen
    }
}

pub(crate) fn scope(file: &File) -> String {
    match file.package() {
        "" => String::new(),
        package => format!(".{package}"),
    }
}

/// Recursive, over a file prost has decoded within its own nesting limit.
fn declare(message: &Message, scope: &str, place: usize, declared: &mut Declared) {
    let name = format!("{scope}.{}", message.name());
    for enumeration in &message.enum_type {
        declared.insert(format!("{name}.{}", enumeration.name()), place);
    }
    for nested in &message.nested_type {
        declare(nested, &name, place, declared);
    }
    declared.insert(name, place);
}

/// Drops each import that names no file. The marks on the imports after it move up. A mark on
/// no import stays one, to be refused as such.
fn drop_imports(file: &mut File, names: &HashMap<&str, usize>) {
    let mut place = 0;
    let places: Vec<Option<i32>> = (file.dependency.iter())
        .map(|import| {
            let kept = names.contains_key(import.as_str()).then_some(place);
            place += i32::from(kept.is_some());
            kept
        })
        .collect();
    let gone = i32::try_from(places.len()).unwrap_or(i32::MAX) - place;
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
    file.dependency
        .retain(|name| names.contains_key(name.as_str()));
}

struct References<'a> {
    declared: &'a Declared,
    sight: &'a Sight,
    /// The file whose names are read.
    place: usize,
    /// What that file sees, once a name without a leading dot asks for it.
    seen: Option<HashSet<usize>>,
    walked: usize,
    /// The places of the files that declare what a name found.
    used: BTreeSet<usize>,
}

impl References<'_> {
    fn check_file(&mut self, file: &mut File) {
        let scope = scope(file);
        for message in &mut file.message_type {
            self.check_message(message, &scope);
        }
        self.check_extensions(&mut file.extension, &scope);
        let mut stand_in = false;
        for method in (file.service.iter_mut()).flat_map(|service| &mut service.method) {
            for name in [&mut method.input_type, &mut method.output_type] {
                if !self.finds(name, &scope) {
                    *name = Some(format!("{scope}.{STAND_IN}"));
                    stand_in = true;
                }
            }
        }
        if stand_in {
            let mut message = Message {
                name: Some(STAND_IN.into()),
                ..Message::default()
            };
            mark(&mut message, INCOMPLETE);
            file.message_type.push(message);
        }
    }

    /// Whether `message` came to be marked.
    fn check_message(&mut self, message: &mut Message, outer: &str) -> bool {
        let scope = format!("{outer}.{}", message.name());
        let mut marked = false;
        for field in &mut message.field {
            if !self.finds(&mut field.type_name, &scope) {
                // A type that is always there. Nothing reads or writes the field.
                *field = Field {
                    name: field.name.take(),
                    number: field.number,
                    label: field.label,
                    r#type: Some(TYPE_BYTES),
                    oneof_index: field.oneof_index,
                    json_name: field.json_name.take(),
                    proto3_optional: field.proto3_optional,
                    ..Field::default()
                };
                marked = true;
            }
        }
        self.check_extensions(&mut message.extension, &scope);
        for nested in &mut message.nested_type {
            let entry = nested.options.is_some_and(|options| options.map_entry());
            // A map is a field of this message, whatever its entry is called.
            marked |= self.check_message(nested, &scope) && entry;
        }
        if marked {
            mark(message, INCOMPLETE);
        }
        marked
    }

    /// No method needs an extension until a value names it, and then the schema lacks it.
    fn check_extensions(&mut self, extensions: &mut Vec<Field>, scope: &str) {
        extensions.retain_mut(|extension| {
            self.finds(&mut extension.type_name, scope)
                && self.finds(&mut extension.extendee, scope)
        });
    }

    /// Whether `name`, written in `scope`, is declared, and then writes it out in full. No name
    /// at all is no such defect.
    fn finds(&mut self, name: &mut Option<String>, scope: &str) -> bool {
        let Some(written) = name.as_deref().filter(|name| !name.is_empty()) else {
            return true;
        };
        let walked = &mut self.walked;
        let found: Vec<(String, usize)> = meanings(written, scope)
            .take_while(|full| {
                *walked += full.len() / 16 + 1;
                *walked <= MAX_WALKED
            })
            .filter_map(|full| self.declared.get(&full).map(|&place| (full, place)))
            .collect();
        let in_sight = if found.len() < 2 {
            None
        } else {
            let seen =
                (self.seen).get_or_insert_with(|| self.sight.of(self.place, &mut self.walked));
            found.iter().position(|(_, place)| seen.contains(place))
        };
        let Some((full, place)) = found.into_iter().nth(in_sight.unwrap_or(0)) else {
            return false;
        };
        self.used.insert(place);
        *name = Some(full);
        true
    }
}

/// Marks `message` for [`crate::editions::uncovered`].
pub(crate) fn mark(message: &mut Message, why: i32) {
    message.options = Some(MessageOptions {
        features: Some(Features {
            json_format: Some(why),
            ..Features::default()
        }),
        ..message.options.unwrap_or_default()
    });
}

#[cfg(test)]
mod tests {
    use openbindings::JsonValue;
    use prost_reflect::DescriptorPool;

    use crate::{Class, ResolveError, descriptor, protojson};

    /// `near.proto` imports a file that is not there and declares `Fine`, `Holder` and `Maps`,
    /// of which the last two name `.gone.Type`, and `Found`, which names a type of a file that
    /// nothing imports, and that imports `near.proto` itself. `Asker` takes what each method is
    /// called after.
    fn pool() -> DescriptorPool {
        let field = |name: &str, number: u32, label: &str, of: &str| {
            format!(
                r#"{{"name":"{name}","number":{number},"label":"LABEL_{label}","type":"TYPE_MESSAGE","typeName":"{of}","jsonName":"{name}"}}"#
            )
        };
        let text = r#"{"name":"text","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"text"}"#;
        let key = text.replace("text", "key");
        let method = |name: &str, input: &str| {
            format!(r#"{{"name":"{name}","inputType":"{input}","outputType":".near.Fine"}}"#)
        };
        let content = format!(
            r#"{{"file":[
             {{"name":"near.proto","package":"near","syntax":"proto3","dependency":["gone.proto"],
              "messageType":[
               {{"name":"Fine","field":[{text}]}},
               {{"name":"Holder","field":[{text},{gone}]}},
               {{"name":"Around","field":[{holder}]}},
               {{"name":"Maps","field":[{map}],"nestedType":[
                 {{"name":"ByKeyEntry","field":[{key},{value}],"options":{{"mapEntry":true}}}}]}},
               {{"name":"Found","field":[{far}]}},
               {{"name":"Packed","field":[{any}]}}],
              "extension":[{{"name":"extra","number":100,"label":"LABEL_OPTIONAL","type":"TYPE_STRING",
                "extendee":".gone.Options"}}],
              "service":[{{"name":"Asker","method":[{methods}]}}]}},
             {{"name":"moved/far.proto","package":"far","syntax":"proto3","dependency":["near.proto"],
              "messageType":[{{"name":"Type","field":[{text},{back}]}}]}},
             {{"name":"none.proto","package":"none","syntax":"proto3",
              "service":[{{"name":"Asker","method":[{unimported}]}}]}}]}}"#,
            unimported = method("Found", ".far.Type"),
            gone = field("held", 2, "OPTIONAL", ".gone.Type"),
            holder = field("holder", 1, "REPEATED", ".near.Holder"),
            map = field("byKey", 1, "REPEATED", ".near.Maps.ByKeyEntry"),
            value = field("value", 2, "OPTIONAL", "gone.Type"),
            far = field("held", 1, "OPTIONAL", ".far.Type"),
            back = field("back", 2, "OPTIONAL", ".near.Fine"),
            any = field("any", 1, "OPTIONAL", ".google.protobuf.Any"),
            methods = [
                method("Fine", ".near.Fine"),
                method("Holder", ".near.Holder"),
                method("Around", ".near.Around"),
                method("Maps", ".near.Maps"),
                method("Found", ".near.Found"),
                method("Packed", ".near.Packed"),
                method("Gone", ".gone.Type"),
            ]
            .join(","),
        );
        let content = JsonValue::parse(&content).expect("test JSON");
        descriptor::pool(content.view()).expect("the set builds")
    }

    #[test]
    fn an_undeclared_type_refuses_the_methods_that_need_it_and_no_other() {
        let pool = pool();
        for (method, usable) in [
            ("Fine", true),
            ("Found", true),
            ("Packed", true),
            ("Holder", false),
            ("Around", false),
            ("Maps", false),
            ("Gone", false),
        ] {
            let method = descriptor::method(&pool, &format!("near.Asker/{method}")).expect(method);
            let range = descriptor::check_range(&method);
            assert_eq!(range.is_ok(), usable, "{}: {range:?}", method.name());
            if let Err(error) = range {
                assert!(
                    matches!(error, ResolveError::SchemaRange(Class::Unusable, _)),
                    "{error}"
                );
            }
        }
        // Of a file with no import at all.
        let method = descriptor::method(&pool, "none.Asker/Found").expect("declared");
        assert_eq!(descriptor::check_range(&method), Ok(()));
    }

    /// The method that takes an `Any` is usable, so what the `Any` holds is checked by itself.
    #[test]
    fn a_message_that_names_an_undeclared_type_is_not_packed_either() {
        let packed = pool().get_message_by_name("near.Packed").expect("declared");
        let send = |payload: &str| {
            let input = format!(r#"{{"any":{{"@type":"x/near.{payload}}}}}"#);
            let input = JsonValue::parse(&input).expect("test JSON");
            protojson::input_message(&packed, &input).map(drop)
        };
        send(r#"Fine","text":"a""#).expect("declared in full");
        for payload in [r#"Holder","text":"a""#, r#"Maps","byKey":{"a":"YQ=="}"#] {
            let error = send(payload).expect_err(payload);
            assert!(error.to_string().contains("declares"), "{error}");
        }
    }
}

/// Which declaration a name finds, through the pool the adapter calls with.
#[cfg(test)]
mod finding {
    use prost::Message as _;
    use prost_reflect::DescriptorPool;

    use crate::{
        ResolveError, descriptor,
        editions::{Field, File, Message, Set},
    };

    /// A file of package `package` whose message `Ask` has the field `it` of type `name`, and
    /// which declares the other `messages`, each with the one field `mark`.
    fn file(path: &str, package: &str, imports: &[&str], messages: &[&str], name: &str) -> File {
        let field = |called: &str, of: Option<&str>| Field {
            name: Some(called.into()),
            number: Some(1),
            label: Some(1),
            r#type: Some(if of.is_some() { 11 } else { 9 }),
            type_name: of.map(str::to_owned),
            ..Field::default()
        };
        let message = |called: &str, field: Field| Message {
            name: Some(called.into()),
            field: vec![field],
            ..Message::default()
        };
        let mut message_type: Vec<Message> = (messages.iter())
            .map(|called| message(called, field("mark", None)))
            .collect();
        if !name.is_empty() {
            message_type.push(message("Ask", field("it", Some(name))));
        }
        File {
            name: Some(path.into()),
            package: Some(package.into()),
            syntax: Some("proto3".into()),
            dependency: imports.iter().map(|&import| import.to_owned()).collect(),
            message_type,
            ..File::default()
        }
    }

    fn kind(pool: &DescriptorPool, message: &str, field: &str) -> String {
        let message = pool.get_message_by_name(message).expect(message);
        let field = message.get_field_by_name(field).expect(field);
        (field.kind().as_message().expect("a message").full_name()).to_owned()
    }

    /// What `it` of `a.b.Ask` is.
    fn found(files: Vec<File>) -> Result<String, ResolveError> {
        descriptor::build_files(files).map(|pool| kind(&pool, "a.b.Ask", "it"))
    }

    /// protobufjs lists no imports, renames files, and leaves the dot out.
    #[test]
    fn a_set_of_protobufjs_finds_its_types() {
        // Made by @grpc/proto-loader 0.8.1 with protobufjs 7.6.5: the `fileDescriptorProtos`
        // of `b.Q`, for a `b.proto` that imports `x/a.proto` and `timestamp.proto`.
        let set = include_bytes!("../tests/editions/protobufjs.binpb");
        let files = Set::decode(set.as_slice()).expect("a set").file;
        let pool = descriptor::build_files(files).expect("the set builds");
        assert_eq!(kind(&pool, "b.Q", "a"), "a.A");
        assert_eq!(kind(&pool, "b.Q", "t"), "google.protobuf.Timestamp");
    }

    #[test]
    fn a_name_means_the_innermost_type_in_sight_and_then_in_the_set() {
        let set = |imports: &[&str], own: &[&str], name: &str| {
            found(vec![
                file("inner.proto", "a.b", &[], &["T"], ""),
                file("outer.proto", "a", &[], &["T", "Only"], ""),
                file("root.proto", "", &[], &["T"], ""),
                file("ask.proto", "a.b", imports, own, name),
            ])
        };
        for (imports, name, expected) in [
            (&["inner.proto", "outer.proto"][..], "T", "a.b.T"),
            // In sight comes before further in.
            (&["outer.proto"], "T", "a.T"),
            (&["root.proto"], "T", "T"),
            // Nothing in sight has the name, so the whole set counts.
            (&[], "T", "a.b.T"),
            (&["root.proto"], "Only", "a.Only"),
            (&[], "b.T", "a.b.T"),
            // With a leading dot it is one type, imported or not.
            (&["outer.proto"], ".a.b.T", "a.b.T"),
            (&[], ".T", "T"),
        ] {
            assert_eq!(
                set(imports, &[], name).as_deref(),
                Ok(expected),
                "{name} with {imports:?}"
            );
        }
        // One name declared twice has no single meaning, wherever it is looked for.
        assert!(matches!(
            set(&[], &["T"], "T"),
            Err(ResolveError::Descriptor(_))
        ));
    }

    #[test]
    fn names_that_are_too_long_together_are_not_covered() {
        let package = "p".repeat(100_000);
        let set = |messages: usize, fields: usize| {
            let mut file = file("long.proto", &package, &[], &[], "");
            file.message_type = (0..messages)
                .map(|at| Message {
                    name: Some(format!("M{at}")),
                    field: (0..fields)
                        .map(|at| Field {
                            name: Some(format!("f{at}")),
                            number: Some(1 + at as i32),
                            label: Some(1),
                            r#type: Some(9),
                            ..Field::default()
                        })
                        .collect(),
                    ..Message::default()
                })
                .collect();
            descriptor::build_files(vec![file])
        };
        assert!(set(100, 1).is_ok());
        for (messages, fields) in [(700, 0), (1, 700)] {
            assert!(
                matches!(set(messages, fields), Err(ResolveError::NotCovered(_))),
                "{messages} {fields}"
            );
        }
    }

    /// A public import is in sight, at any distance.
    #[test]
    fn a_name_is_seen_through_public_imports() {
        let mut first = file("first.proto", "x", &["second.proto"], &[], "");
        let mut second = file("second.proto", "x", &["outer.proto"], &[], "");
        for passed in [&mut first, &mut second] {
            passed.public_dependency = vec![0];
        }
        let mut files = vec![
            file("inner.proto", "a.b", &[], &["T"], ""),
            file("outer.proto", "a", &[], &["T"], ""),
            second,
            first,
            file("ask.proto", "a.b", &["first.proto"], &[], "T"),
        ];
        assert_eq!(found(files.clone()).as_deref(), Ok("a.T"));
        files[3].public_dependency.clear();
        assert_eq!(found(files).as_deref(), Ok("a.b.T"));
    }

    #[test]
    fn a_bundled_file_a_set_imports_may_not_declare_a_name_of_the_set_again() {
        let set = |import: &[&str], declared: &str| {
            let own = file("own.proto", "google.protobuf", &[], &[declared], "");
            let ask = file("ask.proto", "a.b", import, &["T"], "T");
            found(vec![own, ask])
        };
        let timestamp = "google/protobuf/timestamp.proto";
        assert_eq!(set(&[], "Timestamp").as_deref(), Ok("a.b.T"));
        assert_eq!(set(&[timestamp], "Mine").as_deref(), Ok("a.b.T"));
        // `type.proto` imports `any.proto`.
        for (import, declared) in [
            (timestamp, "Timestamp"),
            ("google/protobuf/type.proto", "Any"),
        ] {
            assert!(
                matches!(set(&[import], declared), Err(ResolveError::Descriptor(_))),
                "{import}"
            );
        }
        // The set's own file of that name stands for the bundled one.
        let own = file(timestamp, "google.protobuf", &[], &["Timestamp"], "");
        let ask = file("ask.proto", "a.b", &[timestamp], &["T"], "T");
        assert_eq!(found(vec![own, ask]).as_deref(), Ok("a.b.T"));
    }

    /// protoc refuses these two in text. A set that has them has one meaning all the same.
    #[test]
    fn json_names_alike_do_not_refuse_a_set() {
        let mut both = file("both.proto", "x", &[], &["M"], "");
        let mut second = both.message_type[0].field[0].clone();
        both.message_type[0].field[0].name = Some("foo_bar".into());
        second.name = Some("fooBar".into());
        second.number = Some(2);
        both.message_type[0].field.push(second);
        let ask = file("ask.proto", "a.b", &[], &["T"], "T");
        assert_eq!(found(vec![both, ask]).as_deref(), Ok("a.b.T"));
    }

    #[test]
    fn names_that_can_mean_too_much_are_not_covered() {
        let package = "a.".repeat(50_000) + "a";
        let mut files: Vec<File> = (0..20)
            .map(|place| file(&format!("{place}.proto"), &package, &[], &[], "T"))
            .collect();
        for (place, file) in files.iter_mut().enumerate() {
            file.message_type[0].name = Some(format!("Ask{place}"));
        }
        assert!(matches!(
            descriptor::build_files(files),
            Err(ResolveError::NotCovered(_))
        ));
    }
}
