//! The names a method needs that no file of a server's declares (GRPC-P-17).
//!
//! A server need not say what its files import, and need not send the files behind them. So
//! what a method needs is followed by name, from its two messages through every field, in
//! whatever files there are. [`Names::undeclared`] gives the next name that leads nowhere,
//! as all the full names it can stand for, for the server to be asked.
use std::collections::{HashMap, HashSet};

use prost_types::MethodDescriptorProto;

use crate::editions::{Field, File, Message};

/// A type name as written, and the full name of what it is written in. Full names begin with
/// a dot here, as descriptors write them.
type Reference = (String, String);

/// What is wanted from a schema.
#[derive(Clone)]
pub(crate) enum Root {
    /// A method, by its selector.
    Method(String),
    /// Every method of a service.
    Service(String),
    /// A message, an enum or an extension.
    Symbol(String),
    /// The extension of `message` with this number.
    Extension { message: String, number: u32 },
}

#[derive(Default)]
pub(crate) struct Names {
    /// Each message and enum, with the types its fields name.
    types: HashMap<String, Vec<Reference>>,
    /// Each service and each `<service>/<method>`, with its messages.
    calls: HashMap<String, Vec<Reference>>,
    /// Each extension with its type, by its name, and by its number with what it extends.
    extensions: HashMap<String, Reference>,
    numbered: HashMap<u32, Vec<(Reference, Reference)>>,
    /// Still to be followed.
    pending: Vec<Reference>,
    /// Followed already, by full name.
    followed: HashSet<String>,
}

impl Names {
    /// Take in what a further file declares.
    pub(crate) fn add(&mut self, file: &File) {
        let scope = match file.package() {
            "" => String::new(),
            package => format!(".{package}"),
        };
        for enumeration in &file.enum_type {
            (self.types).insert(format!("{scope}.{}", enumeration.name()), Vec::new());
        }
        for message in &file.message_type {
            self.add_message(message, &scope);
        }
        self.add_extensions(&file.extension, &scope);
        for service in &file.service {
            let name = format!("{scope}.{}", service.name());
            let mut all = Vec::new();
            for method in &service.method {
                let types = types_of(method, &scope);
                all.extend(types.iter().cloned());
                (self.calls).insert(format!("{name}/{}", method.name()), types);
            }
            self.calls.insert(name, all);
        }
    }

    /// Recursive, over a file prost has decoded within its own nesting limit.
    fn add_message(&mut self, message: &Message, outer: &str) {
        let name = format!("{outer}.{}", message.name());
        for enumeration in &message.enum_type {
            (self.types).insert(format!("{name}.{}", enumeration.name()), Vec::new());
        }
        for nested in &message.nested_type {
            self.add_message(nested, &name);
        }
        self.add_extensions(&message.extension, &name);
        let types = (message.field.iter())
            .filter_map(|field| reference(field.type_name.as_deref(), &name))
            .collect();
        self.types.insert(name, types);
    }

    fn add_extensions(&mut self, extensions: &[Field], scope: &str) {
        for extension in extensions {
            // One of a scalar type needs nothing.
            let Some(of) = reference(extension.type_name.as_deref(), scope) else {
                continue;
            };
            if let Some(extended) = reference(extension.extendee.as_deref(), scope)
                && let Some(number) = extension.number.and_then(|number| number.try_into().ok())
            {
                let numbered = self.numbered.entry(number).or_default();
                numbered.push((extended, of.clone()));
            }
            let name = extension.name.as_deref().unwrap_or_default();
            self.extensions.insert(format!("{scope}.{name}"), of);
        }
    }

    /// Follow `root` too. One that no file declares needs nothing.
    pub(crate) fn want(&mut self, root: &Root) {
        match root {
            Root::Method(name) | Root::Service(name) => {
                let types = self.calls.get(&format!(".{name}"));
                self.pending.extend(types.into_iter().flatten().cloned());
            }
            Root::Symbol(name) => {
                let name = format!(".{name}");
                self.pending.extend(self.extensions.get(&name).cloned());
                if self.types.contains_key(&name) {
                    self.pending.push((name, String::new()));
                }
            }
            Root::Extension { message, number } => {
                let message = format!(".{message}");
                let numbered = self.numbered.get(number).into_iter().flatten();
                self.pending.extend(
                    (numbered.filter(|(extended, _)| meanings(extended).any(|it| it == message)))
                        .map(|(_, of)| of.clone()),
                );
            }
        }
    }

    /// The next name that is needed and declared nowhere, once.
    pub(crate) fn undeclared(&mut self) -> Option<Undeclared> {
        while let Some(reference) = self.pending.pop() {
            if !self.follow(&reference) {
                return Some(Undeclared(reference));
            }
        }
        None
    }

    /// Whether a file added since declares it. If so, it is followed.
    pub(crate) fn declared_now(&mut self, name: &Undeclared) -> bool {
        self.follow(&name.0)
    }

    /// Follow everything declared that `reference` can mean, and say whether there is any.
    /// Which of several it does mean is not decided here: at worst too much is asked for.
    fn follow(&mut self, reference: &Reference) -> bool {
        let mut declared = false;
        for name in meanings(reference) {
            let Some(types) = self.types.get(&name) else {
                continue;
            };
            declared = true;
            if !self.followed.contains(&name) {
                self.pending.extend(types.iter().cloned());
                self.followed.insert(name);
            }
        }
        declared
    }
}

/// A name that no file declares.
pub(crate) struct Undeclared(Reference);

impl Undeclared {
    /// The full names it can mean, the innermost first, as a server is asked for them:
    /// without the leading dot.
    pub(crate) fn names(&self) -> Vec<String> {
        meanings(&self.0).map(|name| name[1..].to_owned()).collect()
    }
}

fn types_of(method: &MethodDescriptorProto, scope: &str) -> Vec<Reference> {
    [&method.input_type, &method.output_type]
        .into_iter()
        .filter_map(|name| reference(name.as_deref(), scope))
        .collect()
}

fn reference(name: Option<&str>, scope: &str) -> Option<Reference> {
    let name = name.filter(|name| !name.is_empty())?;
    Some((name.to_owned(), scope.to_owned()))
}

/// The full names a name can mean where it is written, the innermost first.
fn meanings((name, scope): &Reference) -> impl Iterator<Item = String> {
    let full = name.starts_with('.');
    let outward = |within: &&str| within.rfind('.').map(|dot| &scope[..dot]);
    std::iter::successors(Some(scope.as_str()), outward)
        .take(if full { 1 } else { usize::MAX })
        .map(move |within| {
            if full {
                name.clone()
            } else {
                format!("{within}.{name}")
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editions::Enum;

    fn message(name: &str, types: &[&str]) -> Message {
        Message {
            name: Some(name.to_owned()),
            field: (types.iter())
                .map(|of| Field {
                    type_name: Some((*of).to_owned()),
                    ..Field::default()
                })
                .collect(),
            ..Message::default()
        }
    }

    fn file(package: &str, message_type: Vec<Message>) -> File {
        File {
            package: Some(package.to_owned()),
            message_type,
            ..File::default()
        }
    }

    #[test]
    fn a_relative_name_can_mean_one_in_each_scope_around_it() {
        let written =
            |name: &str, scope: &str| Undeclared((name.to_owned(), scope.to_owned())).names();
        let all = ["t.v1.In.a.A", "t.v1.a.A", "t.a.A", "a.A"];
        assert_eq!(written("a.A", ".t.v1.In"), all);
        assert_eq!(written(".a.A", ".t.v1.In"), ["a.A"]);
        assert_eq!(written("A", ""), ["A"]);
    }

    #[test]
    fn only_what_is_needed_and_declared_nowhere_is_named_and_only_once() {
        let mut first = file(
            "t",
            vec![
                message("In", &["Near", ".far.Type", "far.Type", ".t.Kind", ".t.In"]),
                message("Near", &[".gone.Deep"]),
                message("Unused", &[".gone.Unused"]),
            ],
        );
        first.enum_type.push(Enum {
            name: Some("Kind".to_owned()),
            ..Enum::default()
        });
        first.extension.push(Field {
            name: Some("extra".to_owned()),
            number: Some(7),
            extendee: Some("In".to_owned()),
            type_name: Some(".gone.Extra".to_owned()),
            ..Field::default()
        });
        let mut names = Names::default();
        names.add(&first);
        names.want(&Root::Symbol("t.In".to_owned()));
        names.want(&Root::Symbol("t.Nowhere".to_owned()));
        let mut asked = Vec::new();
        while let Some(undeclared) = names.undeclared() {
            asked.push(undeclared.names().pop().expect("a name"));
            if asked.last().is_some_and(|name| name == "far.Type") {
                // The file that comes for it needs something in turn.
                names.add(&file("far", vec![message("Type", &["Further"])]));
                assert!(names.declared_now(&undeclared));
            } else {
                assert!(!names.declared_now(&undeclared));
            }
        }
        asked.sort();
        assert_eq!(asked, ["Further", "far.Type", "gone.Deep"]);

        let mut extension = |root| {
            names.want(&root);
            let found = names.undeclared().map(|name| name.names());
            assert!(names.undeclared().is_none());
            found
        };
        let number = |message: &str, number| Root::Extension {
            message: message.to_owned(),
            number,
        };
        let extra = Some(vec!["gone.Extra".to_owned()]);
        assert_eq!(extension(Root::Symbol("t.extra".to_owned())), extra);
        assert_eq!(extension(number("t.In", 7)), extra);
        assert_eq!(extension(number("t.In", 8)), None);
        assert_eq!(extension(number("t.Near", 7)), None);
    }
}
