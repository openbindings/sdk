//! Descriptor machinery with no OpenBindings types beyond the JSON it reads: build a
//! pool from object `content` or from a reflected set, resolve a selector, and check
//! the bound closure.
use std::collections::HashSet;

use openbindings::{JsonKind, JsonRef};
use prost_reflect::{Cardinality, DescriptorPool, Kind, MethodDescriptor, ReflectMessage as _};

use crate::{error::ResolveError, imports, protojson};

/// Prototype limitation, not a defect of the set: the pinned `descriptor.proto` defines
/// `"editions"`, but prost-reflect 0.16.5 cannot hold such a file in any pool.
const EDITIONS_SET: &str = "a descriptor set carrying an Editions file (syntax \"editions\"); \
     prost-reflect 0.16.5 cannot build it, so the whole set is withheld";
/// Prototype limitation: an explicitly empty `syntax` is not decided here either way.
const EMPTY_SYNTAX_SET: &str = "a descriptor set carrying a file with an explicitly empty syntax; \
     prost-reflect 0.16.5 cannot build it, so the whole set is withheld";

/// GRPC-D-01 object carriage: a `google.protobuf.FileDescriptorSet` in canonical JSON.
/// Unknown members are refused by the parser's default options; bracket-keyed
/// extension members are refused here, before parsing.
pub(crate) fn pool(content: JsonRef<'_>) -> Result<DescriptorPool, ResolveError> {
    refuse_extension_members(content)?;
    let set_type = prost_types::FileDescriptorSet::default().descriptor();
    let set = protojson::message_from_json(set_type, content).map_err(|error| {
        ResolveError::Descriptor(format!(
            "not a FileDescriptorSet in canonical JSON: {error}"
        ))
    })?;
    // Interim conversion: dynamic message to the typed prost-types set through
    // protobuf binary (prost-reflect's transcode), because the pool builder takes
    // the typed set. No JSON text is involved.
    let set: prost_types::FileDescriptorSet = set
        .transcode_to()
        .map_err(|error| ResolveError::Descriptor(error.to_string()))?;
    build(set)
}

/// The pool builder, for embedded and reflected sets alike.
pub(crate) fn build(
    mut set: prost_types::FileDescriptorSet,
) -> Result<DescriptorPool, ResolveError> {
    check_syntax(&set)?;
    imports::make_direct(&mut set.file)?;
    DescriptorPool::from_file_descriptor_set(set)
        .map_err(|error| ResolveError::Descriptor(error.to_string()))
}

/// Every file's `syntax`, before the pool builder sees the set. prost-reflect 0.16.5
/// builds an absent, `"proto2"` or `"proto3"` syntax and panics on any other value
/// instead of returning its `UnknownSyntax` error: the error's label indexes the file
/// it has not added yet. A value `descriptor.proto` does not define is invalid content
/// and outranks a limitation found in another file of the same set.
fn check_syntax(set: &prost_types::FileDescriptorSet) -> Result<(), ResolveError> {
    let mut limitation = None;
    for file in &set.file {
        match file.syntax.as_deref() {
            None | Some("proto2" | "proto3") => {}
            Some("editions") => limitation = limitation.or(Some(EDITIONS_SET)),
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

fn refuse_extension_members(root: JsonRef<'_>) -> Result<(), ResolveError> {
    let mut pending = vec![root];
    while let Some(value) = pending.pop() {
        match value.kind() {
            JsonKind::Object => {
                for member in value.members().expect("object members") {
                    if member
                        .name
                        .as_str()
                        .is_some_and(|name| name.starts_with('['))
                    {
                        return Err(ResolveError::Descriptor(format!(
                            "extension member {} is refused; carry option-stripped descriptors",
                            member.name.text()
                        )));
                    }
                    pending.push(member.value);
                }
            }
            JsonKind::Array => pending.extend(value.elements().expect("array elements")),
            _ => {}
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
            !service.is_empty() && !method.is_empty() && !method.contains('/')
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

/// The accepted schema range, evaluated over the bound method's transitive message
/// closure only. Files outside it never refuse the binding.
pub(crate) fn check_range(method: &MethodDescriptor) -> Result<(), ResolveError> {
    let mut seen = HashSet::new();
    let mut pending = vec![method.input(), method.output()];
    while let Some(message) = pending.pop() {
        if !seen.insert(message.full_name().to_owned()) {
            continue;
        }
        if message.parent_file().file_descriptor_proto().syntax() == "editions" {
            // Prototype limitation: resolving edition features (json_format,
            // field_presence, message_encoding) is not implemented.
            return Err(ResolveError::SchemaRange(format!(
                "{} is declared in an Editions file, which this prototype does not cover",
                message.full_name()
            )));
        }
        for field in message.fields() {
            if field.is_group() {
                return Err(ResolveError::SchemaRange(format!(
                    "{} is a group",
                    field.full_name()
                )));
            }
            if field.cardinality() == Cardinality::Required {
                return Err(ResolveError::SchemaRange(format!(
                    "{} has required presence",
                    field.full_name()
                )));
            }
            if let Kind::Message(nested) = field.kind() {
                pending.push(nested);
            }
        }
    }
    Ok(())
}
