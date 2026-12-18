//! Native object selection over one immutable set of representations.
//! A terminal is a candidate for the consumer's by-value checks. Selection
//! establishes neither conformance nor the validity of an embedded schema.

use crate::{
    Document, InputError, InputErrorKind, JsonKind, JsonRef, JsonValue, Pointer, VersionDecision,
    check_version, uri,
};
use openbindings_internal_json::backend;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

#[cfg(test)]
mod tests;

/// Evidence for a specific external URI in this snapshot. A failed fetch,
/// missing registration or access refusal does not establish absence.
pub(crate) enum Resource {
    // A bounded registration keeps the exact bytes, including malformed
    // text. Never parse an unused representation just to register it.
    Bytes(Box<[u8]>, OnceLock<Result<JsonValue, InputError>>),
    #[cfg(test)]
    Representation(Result<JsonValue, InputError>),
    Absent,
}

impl Resource {
    pub(crate) fn parsed(&self) -> Option<&Result<JsonValue, InputError>> {
        match self {
            Self::Bytes(bytes, cache) => Some(cache.get_or_init(|| JsonValue::parse(bytes))),
            #[cfg(test)]
            Self::Representation(parsed) => Some(parsed),
            Self::Absent => None,
        }
    }
}

/// An absent key is unavailable. Never infer a retrieval URI for the consumer.
pub(crate) struct Snapshot {
    pub(crate) consumer: Document,
    pub(crate) resources: BTreeMap<Arc<str>, Resource>,
    pub(crate) limited: bool,
}

#[derive(Debug, PartialEq, Eq)]
/// An invalid set of native resource registrations.
pub enum RegistrationError {
    /// The key must be absolute and have no fragment.
    InvalidKey,
    /// One exact key has more than one registration.
    RepeatedKey,
}

impl Snapshot {
    pub(crate) fn new<'a>(
        consumer: Document,
        supplied: impl IntoIterator<Item = (&'a str, Resource)>,
    ) -> Result<Self, RegistrationError> {
        let mut resources = BTreeMap::new();
        for (key, representation) in supplied {
            if !uri::absolute(key) || key.contains('#') {
                return Err(RegistrationError::InvalidKey);
            }
            // A subtree supplied as a document has its own pointer root.
            let document = match representation {
                #[cfg(test)]
                Resource::Representation(value) => {
                    Resource::Representation(value.map(backend::standalone))
                }
                other => other,
            };
            if resources.insert(Arc::<str>::from(key), document).is_some() {
                return Err(RegistrationError::RepeatedKey);
            }
        }
        Ok(Self {
            consumer,
            resources,
            limited: false,
        })
    }

    /// Enumerate only actual entries. Missing or malformed maps and version
    /// applicability are checked separately by the document validator.
    pub(crate) fn entries(&self) -> Result<impl Iterator<Item = Entry<'_>>, Violation> {
        let document = self.consumer.value();
        check_json(document)?;
        Ok(self.checked_entries())
    }
    // Only after checking the consumer's JSON prerequisite.
    pub(crate) fn checked_entries(&self) -> impl Iterator<Item = Entry<'_>> {
        let document = self.consumer.value();
        let root = Origin {
            uri: None,
            document,
            value: document.view(),
        };
        [
            ("operations", Role::Operation),
            ("sources", Role::Source),
            ("bindings", Role::Binding),
            ("dependencies", Role::Dependency),
        ]
        .into_iter()
        .flat_map(move |(name, role)| self.members(root, name, role))
    }

    fn members<'a>(
        &'a self,
        parent: Origin<'a>,
        name: &str,
        role: Role,
    ) -> impl Iterator<Item = Entry<'a>> + use<'a> {
        parent
            .value
            .get(name)
            .and_then(JsonRef::members)
            .into_iter()
            .flatten()
            .map(move |member| Entry {
                snapshot: self,
                role,
                key: member_name(member.name).expect("OBI-01 checked"),
                origin: Origin {
                    value: member.value,
                    ..parent
                },
            })
    }

    fn select<'a>(
        &'a self,
        from: Origin<'a>,
        reference: &str,
        budget: &mut Budget,
    ) -> Result<Origin<'a>, Stop> {
        let (key, pointer) = address(reference)?;

        // Admission already bounded the input. Charge only attempts to
        // follow syntactically valid references, including missing targets.
        if budget.hops == 0 {
            return Err(Stop::Incomplete(Gap::HopLimit));
        }
        if budget.reference_bytes < reference.len() {
            return Err(Stop::Incomplete(Gap::ByteLimit));
        }
        budget.hops -= 1;
        budget.reference_bytes -= reference.len();

        let (uri, document) = if key.is_empty() {
            (from.uri, from.document)
        } else {
            if self.limited {
                return Err(Stop::Incomplete(Gap::ResourceLimit));
            }
            let (key, resource) = self
                .resources
                .get_key_value(key)
                .ok_or(Stop::Incomplete(Gap::Unavailable))?;
            let parsed = resource
                .parsed()
                .ok_or(Stop::Invalid(Violation::AbsentResource))?;
            let document = parsed.as_ref().map_err(|error| match error.kind() {
                InputErrorKind::Limit => Stop::Incomplete(Gap::AdmissionLimit),
                _ => Stop::Invalid(Violation::Input(error.clone())),
            })?;
            check_json(document).map_err(Stop::Invalid)?;
            (Some(key), document)
        };
        // Physical lookup, even through objects containing a literal $ref.
        let value = document
            .at_pointer(&pointer)
            .ok_or(Stop::Invalid(Violation::Missing))?;
        Ok(Origin {
            uri,
            document,
            value,
        })
    }
}

/// Borrow a member name's scalar text for the parent's lifetime. Member names
/// are always parsed text, never byte-backed, so the text is borrowed.
pub(crate) fn member_name<'a>(name: JsonRef<'a>) -> Option<&'a str> {
    match name.as_str()? {
        Cow::Borrowed(text) => Some(text),
        Cow::Owned(_) => unreachable!("member names have no byte backing"),
    }
}

pub(crate) fn address(reference: &str) -> Result<(&str, Pointer), Stop> {
    // Validate the entire expression before consulting availability.
    let permitted = if reference.starts_with('#') {
        uri::valid(reference)
    } else {
        uri::absolute(reference)
    };
    if !permitted {
        return Err(Stop::Invalid(Violation::Uri));
    }
    let (key, fragment) = reference.split_once('#').unwrap_or((reference, ""));
    let pointer: Pointer = uri::decode_fragment(fragment)
        .and_then(|text| text.parse().ok())
        .ok_or(Stop::Invalid(Violation::Pointer))?;

    Ok((key, pointer))
}

fn check_json(document: &JsonValue) -> Result<(), Violation> {
    if document.has_duplicate_names() {
        Err(Violation::DuplicateMember)
    } else if backend::unpaired_strings(document).next().is_some() {
        Err(Violation::UnpairedSurrogate)
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Operation,
    Source,
    Binding,
    Dependency,
    Example,
}

/// The document and the original node also retain the source bytes and offsets.
/// Materialize pointers only on demand, especially for long chains.
#[derive(Clone, Copy)]
pub(crate) struct Origin<'a> {
    pub(crate) uri: Option<&'a Arc<str>>,
    pub(crate) document: &'a JsonValue,
    pub(crate) value: JsonRef<'a>,
}

impl<'a> Origin<'a> {
    pub(crate) fn address(self) -> Option<&'a str> {
        self.uri.map(AsRef::as_ref)
    }
    #[cfg(test)]
    pub(crate) fn pointer(self) -> Pointer {
        backend::exact_pointer(self.value)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Entry<'a> {
    snapshot: &'a Snapshot,
    pub(crate) role: Role,
    pub(crate) key: &'a str,
    pub(crate) origin: Origin<'a>,
}

/// A caller can share a budget across selections. Each attempted lookup
/// consumes one hop and its decoded JSON string length in UTF-8 bytes.
pub(crate) struct Budget {
    pub(crate) hops: usize,
    pub(crate) reference_bytes: usize,
}

#[derive(Debug, PartialEq, Eq)]
/// Why the selector could not supply an object.
pub enum Stop {
    /// A document rule is known to fail.
    Invalid(Violation),
    /// The selection alone establishes no violation.
    Incomplete(Gap),
}

#[derive(Debug, PartialEq, Eq)]
/// A proven failure along a native chain.
pub enum Violation {
    /// The representation failed JSON admission.
    Input(InputError),
    /// A member name repeats in the representation.
    DuplicateMember,
    /// A string contains an unpaired surrogate.
    UnpairedSurrogate,
    /// The terminal value is not an object.
    ExpectedObject,
    /// The reference is not closed or its value is not a string.
    ReferenceShape,
    /// The URI reference is malformed or relative.
    Uri,
    /// The fragment cannot be decoded to a JSON Pointer.
    Pointer,
    /// The caller has confirmed the resource is absent.
    AbsentResource,
    /// The supplied document lacks the selected location.
    Missing,
    /// A reference location recurs on the active path.
    Cycle,
}

#[derive(Debug, PartialEq, Eq)]
/// Missing evidence or a processing limit.
pub enum Gap {
    /// The resource has no registration.
    Unavailable,
    /// A JSON admission limit prevented parsing.
    AdmissionLimit,
    /// The selection budget has no remaining hops.
    HopLimit,
    /// The reference string exceeds the remaining byte allowance.
    ByteLimit,
    /// The whole registration set was declined for size.
    ResourceLimit,
    /// The selected physical subtree exceeds the remaining work allowance.
    WorkLimit,
}

pub(crate) struct Trace<'a> {
    /// Includes the original occurrence, every selected hop (with its own
    /// extensions) and the terminal or the node where selection stopped.
    pub(crate) path: Vec<Origin<'a>>,
    pub(crate) result: Result<Target<'a>, Stop>,
}

impl<'a> Entry<'a> {
    // Storage hint only. Selection still proves each entry independently.
    pub(crate) fn may_require_path(self) -> bool {
        self.origin.value.get("$ref").is_some()
            || self.role == Role::Operation
                && self
                    .snapshot
                    .members(self.origin, "examples", Role::Example)
                    .any(|e| e.origin.value.get("$ref").is_some())
    }

    #[cfg(test)]
    pub(crate) fn resolve(self, budget: &mut Budget) -> Trace<'a> {
        let mut work = usize::MAX;
        self.resolve_bounded(budget, &mut work, Vec::new())
    }
    pub(crate) fn resolve_bounded(
        self,
        budget: &mut Budget,
        work: &mut usize,
        mut path: Vec<Origin<'a>>,
    ) -> Trace<'a> {
        path.clear();
        // This path has a single role. A completed path never marks a node
        // active for another use, even one at exactly the same position.
        let mut active = BTreeSet::new();
        let mut current = self.origin;
        let result = loop {
            path.push(current);
            let value = current.value;
            let Some(mut members) = value.members() else {
                break Err(Stop::Invalid(Violation::ExpectedObject));
            };
            let Some(reference) = value.get("$ref") else {
                break Ok(Target {
                    via_reference: path.len() > 1,
                    entry: Entry {
                        origin: current,
                        ..self
                    },
                });
            };
            // Use the stable address of the document in this borrowed snapshot,
            // not the arena alone. Two URI keys can share an arena.
            if !active.insert((std::ptr::from_ref(current.document), backend::ref_id(value))) {
                break Err(Stop::Invalid(Violation::Cycle));
            }
            let Some(text) = reference.as_str() else {
                break Err(Stop::Invalid(Violation::ReferenceShape));
            };
            if !members.all(|m| {
                m.name
                    .as_str()
                    .as_deref()
                    .is_some_and(|s| s == "$ref" || s.starts_with("x-"))
            }) {
                break Err(Stop::Invalid(Violation::ReferenceShape));
            }
            match self.snapshot.select(current, &text, budget) {
                Ok(next) => {
                    // Charge repeated expansions before walking the selected
                    // object's fields. Leave the path at the referring site
                    // when its target cannot be inspected.
                    let cost = next
                        .value
                        .encoded_len()
                        .saturating_add(next.address().map_or(0, str::len));
                    let Some(left) = work.checked_sub(cost) else {
                        break Err(Stop::Incomplete(Gap::WorkLimit));
                    };
                    *work = left;
                    current = next;
                }
                Err(stop) => break Err(stop),
            }
        };
        Trace { path, result }
    }
}

pub(crate) struct Target<'a> {
    entry: Entry<'a>,
    via_reference: bool,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum SchemaScope {
    Carrier,
    Operation,
}

impl<'a> Target<'a> {
    pub(crate) fn role(&self) -> Role {
        self.entry.role
    }

    pub(crate) fn origin(&self) -> Origin<'a> {
        self.entry.origin
    }

    /// The only nested native positions are the terminal operation's examples.
    pub(crate) fn examples(&self) -> impl Iterator<Item = Entry<'a>> + use<'a> {
        (self.role() == Role::Operation)
            .then_some(self.entry)
            .into_iter()
            .flat_map(|entry| {
                entry
                    .snapshot
                    .members(entry.origin, "examples", Role::Example)
            })
    }

    /// Identify the original embedding environment without indexing schemas
    /// or interpreting any of the carrier's other native declarations.
    pub(crate) fn schema_scope(&self) -> Option<SchemaScope> {
        if self.role() != Role::Operation {
            return None;
        }
        // The consumer always has its physical inventory (§7 item 1).
        // Only a referenced operation needs the item 2 version check.
        if !self.via_reference {
            return Some(SchemaScope::Carrier);
        }
        let origin = self.origin();
        let carrier = origin.document.get("operations").is_some_and(|map| {
            map.kind() == JsonKind::Object
                && backend::parent(origin.value)
                    .is_some_and(|parent| backend::ref_id(parent) == backend::ref_id(map))
        }) && origin
            .document
            .get("openbindings")
            .and_then(JsonRef::as_str)
            .is_some_and(|version| check_version(&version) == VersionDecision::Supported);
        Some(if carrier {
            SchemaScope::Carrier
        } else {
            SchemaScope::Operation
        })
    }
}
