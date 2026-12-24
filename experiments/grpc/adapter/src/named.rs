//! The names a method needs that no file of a server's declares (GRPC-P-17).
//!
//! A server need not say what its files import, and need not send the files behind them. So
//! what a method needs is followed by name, from its two messages through every field, in
//! whatever files there are. [`Names::undeclared`] gives the next name that leads nowhere,
//! as all the full names it can stand for, for the server to be asked.
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use prost_types::MethodDescriptorProto;

use crate::{
    editions::{Field, File, Message},
    error::ResolveError,
    undeclared::meanings,
};

/// Implementation bound on the bytes of all full names formed here. A server's files may be
/// small and still ask for far more, since each name repeats the whole package, and a name
/// without a leading dot can mean one in each part of it. Files a compiler wrote stay below
/// this at the bound on their own size.
const MAX_FULL_NAMES: usize = 64 * 1024 * 1024;
const OVER_FULL_NAMES: &str = "a schema from a server whose names are too long together";

/// A type name as written, and the full name of what it is written in. Full names begin with
/// a dot here, as descriptors write them.
type Reference = (String, Arc<str>);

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

pub(crate) struct Names {
    /// Each message and enum, with the types its fields name.
    types: HashMap<Arc<str>, Vec<Reference>>,
    /// Each service and each `<service>/<method>`, with its messages.
    calls: HashMap<String, Vec<Reference>>,
    /// Each extension with its type, by its name, and by its number with what it extends.
    extensions: HashMap<String, Reference>,
    numbered: HashMap<u32, Vec<(Reference, Reference)>>,
    /// Still to be followed.
    pending: Vec<Reference>,
    /// Followed already, by full name.
    followed: HashSet<String>,
    /// What is left of [`MAX_FULL_NAMES`].
    room: usize,
}

impl Default for Names {
    fn default() -> Self {
        Self {
            types: HashMap::new(),
            calls: HashMap::new(),
            extensions: HashMap::new(),
            numbered: HashMap::new(),
            pending: Vec::new(),
            followed: HashSet::new(),
            room: MAX_FULL_NAMES,
        }
    }
}

impl Names {
    /// Take in what a further file declares.
    pub(crate) fn add(&mut self, file: &File) -> Result<(), ResolveError> {
        let scope: Arc<str> = match file.package() {
            "" => "".into(),
            package => format!(".{package}").into(),
        };
        for enumeration in &file.enum_type {
            let name = self.full(&scope, enumeration.name())?;
            self.types.insert(name, Vec::new());
        }
        for message in &file.message_type {
            self.add_message(message, &scope)?;
        }
        self.add_extensions(&file.extension, &scope)?;
        for service in &file.service {
            let name = self.full(&scope, service.name())?;
            let mut all = Vec::new();
            for method in &service.method {
                let types = types_of(method, &scope);
                all.extend(types.iter().cloned());
                spend(&mut self.room, name.len())?;
                (self.calls).insert(format!("{name}/{}", method.name()), types);
            }
            self.calls.insert(name.to_string(), all);
        }
        Ok(())
    }

    /// The full name of what is declared as `name` in `scope`.
    fn full(&mut self, scope: &str, name: &str) -> Result<Arc<str>, ResolveError> {
        spend(&mut self.room, scope.len() + name.len())?;
        Ok(format!("{scope}.{name}").into())
    }

    /// Recursive, over a file prost has decoded within its own nesting limit.
    fn add_message(&mut self, message: &Message, outer: &str) -> Result<(), ResolveError> {
        let name = self.full(outer, message.name())?;
        for enumeration in &message.enum_type {
            let name = self.full(&name, enumeration.name())?;
            self.types.insert(name, Vec::new());
        }
        for nested in &message.nested_type {
            self.add_message(nested, &name)?;
        }
        self.add_extensions(&message.extension, &name)?;
        let types = (message.field.iter())
            .filter_map(|field| reference(field.type_name.as_deref(), &name))
            .collect();
        self.types.insert(name, types);
        Ok(())
    }

    fn add_extensions(
        &mut self,
        extensions: &[Field],
        scope: &Arc<str>,
    ) -> Result<(), ResolveError> {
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
            let name = self.full(scope, name)?;
            self.extensions.insert(name.to_string(), of);
        }
        Ok(())
    }

    /// Follow `root` too. One that no file declares needs nothing.
    pub(crate) fn want(&mut self, root: &Root) -> Result<(), ResolveError> {
        match root {
            Root::Method(name) | Root::Service(name) => {
                let types = self.calls.get(&format!(".{name}"));
                self.pending.extend(types.into_iter().flatten().cloned());
            }
            Root::Symbol(name) => {
                let name = format!(".{name}");
                self.pending.extend(self.extensions.get(&name).cloned());
                if self.types.contains_key(name.as_str()) {
                    self.pending.push((name, "".into()));
                }
            }
            Root::Extension { message, number } => {
                let message = format!(".{message}");
                for (extended, of) in self.numbered.get(number).into_iter().flatten() {
                    if meant(&mut self.room, extended)?.contains(&message) {
                        self.pending.push(of.clone());
                    }
                }
            }
        }
        Ok(())
    }

    /// The next name that is needed and declared nowhere, once.
    pub(crate) fn undeclared(&mut self) -> Result<Option<Undeclared>, ResolveError> {
        while let Some(reference) = self.pending.pop() {
            let undeclared = Undeclared(meant(&mut self.room, &reference)?);
            if !self.declared_now(&undeclared) {
                return Ok(Some(undeclared));
            }
        }
        Ok(None)
    }

    /// Whether a file declares anything `name` can mean, one added since too. All of that is
    /// then followed. Which of several it does mean is not decided here: at worst too much is
    /// asked for.
    pub(crate) fn declared_now(&mut self, name: &Undeclared) -> bool {
        let mut declared = false;
        for name in &name.0 {
            let Some(types) = self.types.get(name.as_str()) else {
                continue;
            };
            declared = true;
            if !self.followed.contains(name) {
                self.pending.extend(types.iter().cloned());
                self.followed.insert(name.clone());
            }
        }
        declared
    }
}

/// A name that no file declares, as all the full names it can mean, the innermost first.
pub(crate) struct Undeclared(Vec<String>);

impl Undeclared {
    /// Those names as a server is asked for them: without the leading dot.
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|name| &name[1..])
    }
}

/// What `reference` can mean, taken from `room`.
fn meant(room: &mut usize, (name, scope): &Reference) -> Result<Vec<String>, ResolveError> {
    meanings(name, scope)
        .map(|full| spend(room, full.len()).map(|()| full))
        .collect()
}

fn spend(room: &mut usize, bytes: usize) -> Result<(), ResolveError> {
    let left = room.checked_sub(bytes);
    *room = left.ok_or(ResolveError::NotCovered(OVER_FULL_NAMES))?;
    Ok(())
}

fn types_of(method: &MethodDescriptorProto, scope: &Arc<str>) -> Vec<Reference> {
    [&method.input_type, &method.output_type]
        .into_iter()
        .filter_map(|name| reference(name.as_deref(), scope))
        .collect()
}

fn reference(name: Option<&str>, scope: &Arc<str>) -> Option<Reference> {
    let name = name.filter(|name| !name.is_empty())?;
    Some((name.to_owned(), scope.clone()))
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

    /// The names a server is asked for, for a field of the type `name` in the message `t.In`.
    #[test]
    fn a_relative_name_can_mean_one_in_each_scope_around_it() {
        let asked = |name: &str| {
            let mut names = Names::default();
            names
                .add(&file("t.v1", vec![message("In", &[name])]))
                .expect("room");
            names
                .want(&Root::Symbol("t.v1.In".to_owned()))
                .expect("room");
            let undeclared = names.undeclared().expect("room").expect("a name");
            undeclared.names().map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(asked("a.A"), ["t.v1.In.a.A", "t.v1.a.A", "t.a.A", "a.A"]);
        assert_eq!(asked(".a.A"), ["a.A"]);
    }

    /// 40 kB of package cost a server little, and this side the square of it.
    #[test]
    fn names_that_are_too_long_together_are_not_covered() {
        let over = |ended: Result<(), ResolveError>| {
            assert!(
                matches!(ended, Err(ResolveError::NotCovered(_))),
                "{ended:?}"
            );
        };
        let package = "a.".repeat(20_000) + "a";
        // Each of these declares a name as long as the package.
        let many = (0..3000)
            .map(|place| message(&format!("M{place}"), &[]))
            .collect();
        over(Names::default().add(&file(&package, many)));
        // This one name can mean 20 000 of that length.
        let mut names = Names::default();
        names
            .add(&file(&package, vec![message("In", &["T"])]))
            .expect("room");
        names
            .want(&Root::Symbol(format!("{package}.In")))
            .expect("room");
        over(names.undeclared().map(|_| ()));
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
        names.add(&first).expect("room");
        names.want(&Root::Symbol("t.In".to_owned())).expect("room");
        names
            .want(&Root::Symbol("t.Nowhere".to_owned()))
            .expect("room");
        let mut asked = Vec::new();
        while let Some(undeclared) = names.undeclared().expect("room") {
            asked.push(undeclared.names().last().expect("a name").to_owned());
            if asked.last().is_some_and(|name| name == "far.Type") {
                // The file that comes for it needs something in turn.
                names
                    .add(&file("far", vec![message("Type", &["Further"])]))
                    .expect("room");
                assert!(names.declared_now(&undeclared));
            } else {
                assert!(!names.declared_now(&undeclared));
            }
        }
        asked.sort();
        assert_eq!(asked, ["Further", "far.Type", "gone.Deep"]);

        let mut extension = |root| {
            names.want(&root).expect("room");
            let found = names.undeclared().expect("room");
            assert!(names.undeclared().expect("room").is_none());
            found.map(|name| name.names().map(str::to_owned).collect::<Vec<_>>())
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
