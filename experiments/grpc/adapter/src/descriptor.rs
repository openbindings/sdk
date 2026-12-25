//! Descriptor machinery with no OpenBindings types beyond the JSON it reads: build a
//! pool from object `content` or from a reflected set, resolve a selector, and check
//! the bound closure.
use std::{
    collections::{HashMap, HashSet},
    panic::resume_unwind,
    sync::LazyLock,
    thread,
};

use openbindings::{JsonKind, JsonRef};
use prost::Message as _;
use prost_reflect::{DescriptorPool, Kind, MessageDescriptor, MethodDescriptor};

use crate::{
    editions::{self, File},
    error::{Class, ResolveError},
    finished, imports,
    limits::{self, Within},
    proto_text, protojson, undeclared,
};

/// The files under `google/protobuf/` that protobuf v35.0 distributes with its compiler
/// (GRPC-D-11). `tests/oracle/README.md` says how the copy was made.
static BUNDLED: &[u8] = include_bytes!("google_protobuf.binpb");

/// The bundled files, imports first.
static BUNDLED_FILES: LazyLock<Vec<File>> = LazyLock::new(|| {
    editions::Set::decode(BUNDLED)
        .expect("the bundled files decode")
        .file
});

/// The bundled files as a pool, for reading `content`. The `descriptor.proto` inside
/// prost-reflect 0.16.5 is older and refuses members a compiler writes for edition 2024.
pub(crate) static BUNDLED_POOL: LazyLock<DescriptorPool> =
    LazyLock::new(|| DescriptorPool::decode(BUNDLED).expect("the bundled files build"));

/// Whether a member `[name]` of `message` is a custom option in `content`, which GRPC-D-09
/// ignores whatever its value: an extension of an options message or of `features`.
pub(crate) fn is_custom_option(message: &MessageDescriptor, name: &str) -> bool {
    name.starts_with('[')
        && *message.parent_pool() == *BUNDLED_POOL
        && message.extension_ranges().next().is_some()
}

/// The schema that `content` holds: as a string the text of one `.proto` file (GRPC-D-08), and
/// as an object a `google.protobuf.FileDescriptorSet` in ProtoJSON (GRPC-D-09).
pub(crate) fn pool(content: JsonRef<'_>) -> Result<DescriptorPool, ResolveError> {
    if content.kind() != JsonKind::String {
        return pool_of_set(content);
    }
    let text = content
        .as_str()
        .ok_or_else(|| ResolveError::Descriptor("the text has a lone surrogate".into()))?;
    pool_of_text(&text)
}

/// Of the thread that reads text. The libraries call themselves for each level of an option's
/// value, and 99 levels end a process whose thread has 2 MiB, as those of tokio do.
const TEXT_STACK: usize = 16 << 20;
const NO_THREAD: &str = "`.proto` text while the system gives no thread to read it in";

pub(crate) fn pool_of_text(text: &str) -> Result<DescriptorPool, ResolveError> {
    let read = || proto_text::read(text).and_then(|file| proto_text::as_file(&file));
    let file = thread::scope(|scope| {
        let reader = thread::Builder::new().stack_size(TEXT_STACK);
        let reader = reader.spawn_scoped(scope, read);
        let reader = reader.map_err(|_| ResolveError::NotCovered(NO_THREAD))?;
        reader.join().unwrap_or_else(|panic| resume_unwind(panic))
    });
    build_files(vec![file?])
}

/// Unknown members are refused by the parser's default options, but for custom options.
fn pool_of_set(content: JsonRef<'_>) -> Result<DescriptorPool, ResolveError> {
    let set_type = (BUNDLED_POOL.get_message_by_name("google.protobuf.FileDescriptorSet"))
        .expect("descriptor.proto declares it");
    let set = protojson::message_from_json(set_type, content).map_err(|error| {
        ResolveError::Descriptor(format!(
            "not a FileDescriptorSet in canonical JSON: {error}"
        ))
    })?;
    let set = set.encode_to_vec();
    limits::entries(&set, Within::Set)?;
    let set = editions::Set::decode(set.as_slice())
        .map_err(|error| ResolveError::Descriptor(error.to_string()))?;
    // The library takes a repeated file for the same one if both are equal.
    let mut names = HashSet::new();
    if let Some(file) = set.file.iter().find(|file| !names.insert(file.name())) {
        return Err(ResolveError::Descriptor(format!(
            "two files are called {:?}",
            file.name()
        )));
    }
    build_files(set.file)
}

/// The files of `content` as a compiler writes them, for a test that serves them.
#[cfg(test)]
pub(crate) fn encoded_files(content: JsonRef<'_>) -> Result<Vec<Vec<u8>>, crate::ValueError> {
    let set_type = (BUNDLED_POOL.get_message_by_name("google.protobuf.FileDescriptorSet"))
        .expect("descriptor.proto declares it");
    let set = protojson::message_from_json(set_type, content)?;
    let files = set.get_field_by_name("file").expect("the field");
    Ok((files.as_list().expect("a list").iter())
        .map(|file| file.as_message().expect("a file").encode_to_vec())
        .collect())
}

/// The pool builder, for embedded and reflected sets alike.
pub(crate) fn build_files(mut file: Vec<File>) -> Result<DescriptorPool, ResolveError> {
    check_syntax(&mut file)?;
    limits::check_names(&file)?;
    add_bundled(&mut file);
    let found = undeclared::set_aside(&mut file)?;
    let not_from_zero = finished::settle(&mut file)?;
    for (place, file) in file.iter_mut().enumerate() {
        editions::lower(file, not_from_zero.contains(&place))?;
    }
    imports::make_direct(&mut file, &found)?;
    DescriptorPool::decode(editions::Set { file }.encode_to_vec().as_slice())
        .map_err(|error| ResolveError::Descriptor(error.to_string()))
}

/// Adds the bundled files a set lacks: those it imports (GRPC-D-09), and those whose types
/// an `Any` may name without an import (GRPC-P-39). What the set declares stands, under any
/// file name, and a bundled file that would declare it again stays out with those that
/// import it. If a file of the set imports it, directly or through other bundled files, it is
/// added all the same, and the pool builder refuses the name declared twice (GRPC-D-09).
fn add_bundled(files: &mut Vec<File>) {
    let types = |file: &File| -> Vec<String> {
        let messages = file.message_type.iter().map(|message| message.name());
        let enums = file.enum_type.iter().map(|enumeration| enumeration.name());
        (messages.chain(enums))
            .map(|name| format!("{}.{name}", file.package()))
            .collect()
    };
    let mut names: HashSet<String> = files.iter().map(|file| file.name().to_owned()).collect();
    let mut declared: HashSet<String> = files.iter().flat_map(types).collect();
    let mut imported: HashSet<String> = (files.iter())
        .flat_map(|file| file.dependency.iter().cloned())
        .collect();
    // Importers first, the other way round.
    for file in BUNDLED_FILES.iter().rev() {
        if imported.contains(file.name()) && !names.contains(file.name()) {
            imported.extend(file.dependency.iter().cloned());
        }
    }
    for file in &*BUNDLED_FILES {
        if !names.contains(file.name())
            && (imported.contains(file.name())
                || file.dependency.iter().all(|import| names.contains(import))
                    && !types(file).iter().any(|name| declared.contains(name)))
        {
            names.insert(file.name().to_owned());
            declared.extend(types(file));
            files.push(file.clone());
        }
    }
}

/// Every file's `syntax`, before the pool builder sees the set. prost-reflect 0.16.5
/// builds an absent, `"proto2"` or `"proto3"` syntax and panics on any other value
/// instead of returning its `UnknownSyntax` error: the error's label indexes the file
/// it has not added yet. An empty one counts as absent, and a value `descriptor.proto` does
/// not define is invalid content (GRPC-D-09).
fn check_syntax(files: &mut [File]) -> Result<(), ResolveError> {
    for file in files {
        match file.syntax.as_deref() {
            None | Some("proto2" | "proto3" | "editions") => {}
            Some("") => file.syntax = None,
            Some(other) => {
                return Err(ResolveError::Descriptor(format!(
                    "file {:?} declares syntax {other:?}; descriptor.proto defines \"proto2\", \"proto3\" and \"editions\"",
                    file.name()
                )));
            }
        }
    }
    Ok(())
}

/// GRPC-D-03 grammar: `<fully-qualified-service>/<method>`, split at its one `/`.
/// Checked before anything is matched or, on the reflecting path, dialed.
pub(crate) fn split(selector: &str) -> Result<(&str, &str), ResolveError> {
    selector
        .split_once('/')
        .filter(|(service, method)| {
            // Descriptors write a full name with a dot before it. The selector does not.
            !service.is_empty()
                && !service.starts_with('.')
                && !method.is_empty()
                && !method.contains('/')
        })
        .ok_or_else(|| {
            ResolveError::Selector(format!(
                "{selector:?} is not <fully-qualified-service>/<method>"
            ))
        })
}

/// The selector matched byte-exactly against the declared services. No lookup that
/// might normalize a leading dot or case is used.
pub(crate) fn method(
    pool: &DescriptorPool,
    selector: &str,
) -> Result<MethodDescriptor, ResolveError> {
    let (service, method) = split(selector)?;
    pool.services()
        .find(|candidate| candidate.full_name() == service)
        .and_then(|service| {
            service
                .methods()
                .find(|candidate| candidate.name() == method)
        })
        .ok_or_else(|| ResolveError::UnknownSelector(selector.to_owned()))
}

/// GRPC-P-16, for the bound method alone.
pub(crate) fn check_range(method: &MethodDescriptor) -> Result<(), ResolveError> {
    Closures::of([method]).check(method)
}

/// GRPC-P-16, evaluated over the closure of each method: every message and enum the schema
/// language has is accepted. What remains is what this adapter does not cover yet. A type is
/// looked at once, however many methods reach it.
pub(crate) struct Closures {
    places: HashMap<String, usize>,
    /// For each message, the refusal it leads to.
    leads: Vec<Option<usize>>,
    refusals: Vec<(Class, String)>,
}

impl Closures {
    pub(crate) fn of<'m>(methods: impl IntoIterator<Item = &'m MethodDescriptor>) -> Self {
        let mut places = HashMap::new();
        // Who holds a field of each message, and where each refusal was found.
        let mut users: Vec<Vec<usize>> = Vec::new();
        let (mut refusals, mut found_at) = (Vec::new(), Vec::new());
        let mut pending: Vec<(Option<usize>, MessageDescriptor)> = (methods.into_iter())
            .flat_map(|method| [(None, method.output()), (None, method.input())])
            .collect();
        while let Some((user, message)) = pending.pop() {
            if let Some(&place) = places.get(message.full_name()) {
                let users: &mut Vec<usize> = &mut users[place];
                users.extend(user);
                continue;
            }
            let place = users.len();
            places.insert(message.full_name().to_owned(), place);
            users.push(user.into_iter().collect());
            let mut refuse = |name: &str, why: Option<(Class, &str)>| {
                if let Some((class, why)) = why {
                    refusals.push((class, format!("{name} {why}")));
                    found_at.push(place);
                }
            };
            refuse(message.full_name(), editions::uncovered(&message));
            // GRPC-P-11: the extensions the schema declares for a message belong to it.
            let extensions = message.extensions().map(|extension| extension.kind());
            for kind in message.fields().map(|field| field.kind()).chain(extensions) {
                match kind {
                    Kind::Message(held) => pending.push((Some(place), held)),
                    Kind::Enum(held) => {
                        refuse(held.full_name(), editions::withheld(&held.parent_file()));
                    }
                    _ => {}
                }
            }
        }
        let mut leads = vec![None; users.len()];
        for (refusal, place) in found_at.into_iter().enumerate() {
            let mut pending = vec![place];
            while let Some(place) = pending.pop() {
                if leads[place].is_none() {
                    leads[place] = Some(refusal);
                    pending.extend(&users[place]);
                }
            }
        }
        Self {
            places,
            leads,
            refusals,
        }
    }

    /// Of a method that [`Self::of`] was given.
    pub(crate) fn check(&self, method: &MethodDescriptor) -> Result<(), ResolveError> {
        if let Some((class, why)) = editions::withheld(&method.parent_service().parent_file()) {
            let why = format!("{} {why}", method.full_name());
            return Err(ResolveError::SchemaRange(class, why));
        }
        let lead = [method.input(), method.output()]
            .iter()
            .find_map(|message| self.leads[self.places[message.full_name()]]);
        lead.map_or(Ok(()), |refusal| {
            let (class, why) = self.refusals[refusal].clone();
            Err(ResolveError::SchemaRange(class, why))
        })
    }
}
