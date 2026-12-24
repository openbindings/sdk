//! Types a set names and does not declare.
//!
//! prost-reflect builds no set in which one import or one type name leads nowhere. By
//! GRPC-P-15 an import that is not there is no defect by itself, and a type nothing declares
//! takes only the methods that need it. So [`set_aside`] drops such imports, and each message
//! that names such a type is marked, which [`crate::editions::uncovered`] reads.
//!
//! The name decides, not the import: a type any file of the set declares is found there, as
//! when a server registers a file under another path than its importers use. For a full name,
//! as compilers write it, the import is added. What a relative one means rests on the imports.
use std::collections::{BTreeSet, HashMap};

use crate::editions::{Features, Field, File, INCOMPLETE, Message, MessageOptions};

const TYPE_BYTES: i32 = 12;
/// The type a method takes in place of an undeclared one.
const STAND_IN: &str = "Undeclared_";

/// Every message and enum of the set by its full name with a leading dot, and the place of
/// the file that declares it.
type Declared = HashMap<String, usize>;

pub(crate) fn set_aside(files: &mut [File]) {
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
    let places: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    for (place, file) in files.iter_mut().enumerate() {
        drop_imports(file, &places);
        let mut references = References {
            declared: &declared,
            used: BTreeSet::new(),
        };
        references.check_file(file);
        let imported: BTreeSet<&str> = file.dependency.iter().map(String::as_str).collect();
        let added: Vec<String> = (references.used.into_iter())
            .filter(|&used| used != place && !imported.contains(names[used].as_str()))
            .map(|used| names[used].clone())
            .collect();
        file.dependency.extend(added);
    }
}

fn scope(file: &File) -> String {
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
fn drop_imports(file: &mut File, names: &BTreeSet<&str>) {
    let mut place = 0;
    let places: Vec<Option<i32>> = (file.dependency.iter())
        .map(|import| {
            let kept = names.contains(import.as_str()).then_some(place);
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
    file.dependency.retain(|name| names.contains(name.as_str()));
}

struct References<'a> {
    declared: &'a Declared,
    /// The places of the files that declare what a full name found.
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
                if !self.finds(name.as_deref(), &scope) {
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
            mark(&mut message);
            file.message_type.push(message);
        }
    }

    /// Whether `message` came to be marked.
    fn check_message(&mut self, message: &mut Message, outer: &str) -> bool {
        let scope = format!("{outer}.{}", message.name());
        let mut marked = false;
        for field in &mut message.field {
            if !self.finds(field.type_name.as_deref(), &scope) {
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
            mark(message);
        }
        marked
    }

    /// No method needs an extension until a value names it, and then the schema lacks it.
    fn check_extensions(&mut self, extensions: &mut Vec<Field>, scope: &str) {
        extensions.retain(|extension| {
            self.finds(extension.type_name.as_deref(), scope)
                && self.finds(extension.extendee.as_deref(), scope)
        });
    }

    /// Whether `name`, written in `scope`, is declared. No name at all is no such defect.
    fn finds(&mut self, name: Option<&str>, scope: &str) -> bool {
        let Some(name) = name.filter(|name| !name.is_empty()) else {
            return true;
        };
        if name.starts_with('.') {
            let found = self.declared.get(name);
            self.used.extend(found);
            return found.is_some();
        }
        let outward = |within: &&str| within.rfind('.').map(|dot| &scope[..dot]);
        std::iter::successors(Some(scope), outward)
            .any(|within| self.declared.contains_key(&format!("{within}.{name}")))
    }
}

fn mark(message: &mut Message) {
    message.options = Some(MessageOptions {
        features: Some(Features {
            json_format: Some(INCOMPLETE),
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
    /// nothing imports. `Asker` takes what each method is called after.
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
             {{"name":"moved/far.proto","package":"far","syntax":"proto3",
              "messageType":[{{"name":"Type","field":[{text}]}}]}},
             {{"name":"none.proto","package":"none","syntax":"proto3",
              "service":[{{"name":"Asker","method":[{unimported}]}}]}}]}}"#,
            unimported = method("Found", ".far.Type"),
            gone = field("held", 2, "OPTIONAL", ".gone.Type"),
            holder = field("holder", 1, "REPEATED", ".near.Holder"),
            map = field("byKey", 1, "REPEATED", ".near.Maps.ByKeyEntry"),
            value = field("value", 2, "OPTIONAL", "gone.Type"),
            far = field("held", 1, "OPTIONAL", ".far.Type"),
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
