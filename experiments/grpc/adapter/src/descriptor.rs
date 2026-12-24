//! Descriptor machinery with no OpenBindings types beyond the JSON it reads: build a
//! pool from object `content` or from a reflected set, resolve a selector, and check
//! the bound closure.
use std::{collections::HashSet, sync::LazyLock};

use openbindings::{JsonKind, JsonRef};
use prost::Message as _;
use prost_reflect::{DescriptorPool, Kind, MessageDescriptor, MethodDescriptor};

use crate::{
    editions::{self, File},
    error::{Class, ResolveError},
    finished, imports, proto_text, protojson, undeclared,
};

/// Prototype limitation: an explicitly empty `syntax` is not decided here either way.
const EMPTY_SYNTAX_SET: &str = "a descriptor set carrying a file with an explicitly empty syntax; \
     prost-reflect 0.16.5 cannot build it, so the whole set is withheld";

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

pub(crate) fn pool_of_text(text: &str) -> Result<DescriptorPool, ResolveError> {
    let file = proto_text::read(text).and_then(|file| proto_text::as_file(&file));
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
    let set = editions::Set::decode(set.encode_to_vec().as_slice())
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
    check_syntax(&file)?;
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
/// it has not added yet. A value `descriptor.proto` does not define is invalid content
/// and outranks a limitation found in another file of the same set.
fn check_syntax(files: &[File]) -> Result<(), ResolveError> {
    let mut limitation = None;
    for file in files {
        match file.syntax.as_deref() {
            None | Some("proto2" | "proto3" | "editions") => {}
            Some("") => limitation = limitation.or(Some(EMPTY_SYNTAX_SET)),
            Some(other) => {
                return Err(ResolveError::Descriptor(format!(
                    "file {:?} declares syntax {other:?}; descriptor.proto defines \"proto2\", \"proto3\" and \"editions\"",
                    file.name()
                )));
            }
        }
    }
    limitation.map_or(Ok(()), |form| Err(ResolveError::NotCovered(form)))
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

/// GRPC-P-16, evaluated over the bound method's closure only: every message and enum the
/// schema language has is accepted. What remains is what this adapter does not cover yet.
pub(crate) fn check_range(method: &MethodDescriptor) -> Result<(), ResolveError> {
    let refuse = |name: &str, why: Option<(Class, &str)>| match why {
        None => Ok(()),
        Some((class, why)) => Err(ResolveError::SchemaRange(class, format!("{name} {why}"))),
    };
    refuse(
        method.full_name(),
        editions::withheld(&method.parent_service().parent_file()),
    )?;
    let mut seen = HashSet::new();
    let mut pending = vec![method.input(), method.output()];
    while let Some(message) = pending.pop() {
        if !seen.insert(message.full_name().to_owned()) {
            continue;
        }
        refuse(message.full_name(), editions::uncovered(&message))?;
        for field in message.fields() {
            match field.kind() {
                Kind::Message(nested) => pending.push(nested),
                Kind::Enum(declared) => {
                    refuse(
                        declared.full_name(),
                        editions::withheld(&declared.parent_file()),
                    )?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}
