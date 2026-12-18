//! Only publication relationships which can be established from the two documents
//! and report. No traversal of opaque kind data pretends to establish fidelity.
use crate::{
    PullRequest, PullResult, PullValidationError as Failure, RelationshipErrorKind as Rule,
    budget::Attempt,
};
use openbindings::JsonRef;
use std::borrow::Cow;
use std::collections::BTreeMap;

type Map<'a> = BTreeMap<&'a str, JsonRef<'a>>;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Section {
    Operations,
    Schemas,
    Bindings,
    Sources,
}
type Labels<'a> = BTreeMap<(Section, &'a str), ()>;

// A string value can be byte-backed, so its text may be owned.
fn key(value: JsonRef<'_>) -> Result<Cow<'_, str>, Failure> {
    value.as_str().ok_or_else(|| Rule::Identifier.into())
}
// Member names have no byte backing, so a map key borrows its document.
fn map_key(name: JsonRef<'_>) -> Result<&str, Failure> {
    match key(name)? {
        Cow::Borrowed(name) => Ok(name),
        Cow::Owned(_) => unreachable!("a member name has no byte backing"),
    }
}
fn member<'a>(value: JsonRef<'a>, field: &str) -> JsonRef<'a> {
    value.get(field).expect("admitted carrier field")
}
fn index<'a>(value: Option<JsonRef<'a>>, attempt: &mut Attempt<'_>) -> Result<Map<'a>, Failure> {
    let mut map = Map::new();
    if let Some(value) = value {
        for entry in value.members().expect("admitted map") {
            let name = map_key(entry.name)?;
            attempt.map_insert::<&str, JsonRef<'_>>(map.len(), name.len())?;
            map.insert(name, entry.value);
        }
    }
    Ok(map)
}
fn lookup<'a>(
    map: &Map<'a>,
    name: &str,
    attempt: &mut Attempt<'_>,
) -> Result<Option<JsonRef<'a>>, Failure> {
    Ok(lookup_entry(map, name, attempt)?.map(|(_, value)| value))
}
// The stored key equals `name` and outlives it, so a label decoded from a
// value can be retained as that key without copying its text.
fn lookup_entry<'a>(
    map: &Map<'a>,
    name: &str,
    attempt: &mut Attempt<'_>,
) -> Result<Option<(&'a str, JsonRef<'a>)>, Failure> {
    attempt.search(map.len(), name.len())?;
    Ok(map.get_key_value(name).map(|(&key, &value)| (key, value)))
}
fn contains(
    labels: &Labels<'_>,
    section: Section,
    key: &str,
    attempt: &mut Attempt<'_>,
) -> Result<bool, Failure> {
    attempt.search(labels.len(), key.len().saturating_add(1))?;
    Ok(labels.contains_key(&(section, key)))
}
fn retain<'a>(
    labels: &mut Labels<'a>,
    section: Section,
    name: &'a str,
    attempt: &mut Attempt<'_>,
) -> Result<bool, Failure> {
    attempt.map_insert::<(Section, &str), ()>(labels.len(), name.len().saturating_add(1))?;
    Ok(labels.insert((section, name), ()).is_none())
}

// Labels that can name either a whole entry or a schema slot have
// JSON Pointer tokens. Parse the slot before decoding the single key.
// An encoded slash can never change which production the label uses.
fn target<'a>(
    map: &Map<'a>,
    token: &str,
    attempt: &mut Attempt<'_>,
) -> Result<Option<JsonRef<'a>>, Failure> {
    if token.contains('/') || token.is_empty() {
        return Ok(None);
    }
    if !token.contains('~') {
        return lookup(map, token, attempt);
    }
    if token
        .split('~')
        .skip(1)
        .any(|part| !part.starts_with(['0', '1']))
    {
        return Ok(None);
    }
    attempt.allocate(token.len().saturating_mul(2))?;
    lookup(map, &token.replace("~1", "/").replace("~0", "~"), attempt)
}

// These labels use map keys, including when an offered operation was
// identified through an alias. Slot labels must name a slot actually present.
fn input_target(
    label: &str,
    operations: &Map<'_>,
    schemas: &Map<'_>,
    operation_entry: bool,
    attempt: &mut Attempt<'_>,
) -> Result<bool, Failure> {
    attempt.work(label.len().saturating_add(1))?;
    if let Some(name) = label.strip_prefix("schemas/") {
        return Ok(target(schemas, name, attempt)?.is_some());
    }
    let Some(name) = label.strip_prefix("operations/") else {
        return Ok(false);
    };
    if let Some((name, slot @ ("input" | "output"))) = name.rsplit_once('/') {
        return Ok(target(operations, name, attempt)?.is_some_and(|op| op.get(slot).is_some()));
    }
    Ok(operation_entry && target(operations, name, attempt)?.is_some())
}

struct Maps<'a> {
    operations: Map<'a>,
    schemas: Map<'a>,
    bindings: Map<'a>,
}
impl<'a> Maps<'a> {
    fn uses(
        &self,
        value: Option<JsonRef<'a>>,
        own_binding: Option<&str>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure> {
        attempt.scratch(|attempt| self.check_uses(value, own_binding, attempt))
    }
    fn check_uses(
        &self,
        value: Option<JsonRef<'a>>,
        own_binding: Option<&str>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure> {
        let mut uses = Labels::new();
        if let Some(value) = value {
            for label in value.elements().expect("admitted uses") {
                let label = key(label)?;
                attempt.work(label.len().saturating_add(1))?;
                let (map_name, name) = label.split_once('/').ok_or(Rule::Uses)?;
                let (section, map) = match map_name {
                    "operations" => (Section::Operations, &self.operations),
                    "schemas" => (Section::Schemas, &self.schemas),
                    "bindings" if Some(name) != own_binding => (Section::Bindings, &self.bindings),
                    _ => return Err(Rule::Uses.into()),
                };
                let Some((name, _)) = lookup_entry(map, name, attempt)? else {
                    return Err(Rule::Uses.into());
                };
                if !retain(&mut uses, section, name, attempt)? {
                    return Err(Rule::Uses.into());
                }
            }
        }
        Ok(())
    }
}

// Addition checks precede report checks. On failure, find the last report row
// naming the addition, without retaining another index on successful pulls.
fn addition_failure(
    kind: Rule,
    report: JsonRef<'_>,
    field: Option<&str>,
    name: &str,
    attempt: &mut Attempt<'_>,
) -> Failure {
    let error = Failure::from(kind);
    // Schema additions have no defining report row. Unknown metadata on an
    // added entry must not be mistaken for a published schema field.
    let Some(field) = field else { return error };
    let mut row = None;
    for (index, entry) in member(report, "added")
        .elements()
        .expect("admitted added")
        .enumerate()
    {
        if let Err(error) = attempt.work(name.len().saturating_add(1)) {
            return error;
        }
        if entry.get(field).and_then(|value| value.as_str()).as_deref() == Some(name) {
            row = Some(index);
        }
    }
    match row {
        Some(index) => error.at_row("added", index),
        None => error,
    }
}

pub(crate) fn check(
    request: &PullRequest,
    result: &PullResult,
    attempt: &mut Attempt<'_>,
) -> Result<(), Failure> {
    let original = Maps::index(request.interface().value(), attempt)?;
    let raw = result.value().value().view();
    let report = member(raw, "report");
    let additions = Maps::index(member(raw, "additions"), attempt)?;
    additions.check_collisions(&original, report, attempt)?;
    additions.check_sources(request, report, attempt)?;

    let mut added = BTreeMap::new();
    for (index, entry) in member(report, "added")
        .elements()
        .expect("admitted added")
        .enumerate()
    {
        additions
            .added(entry, &original.operations, &mut added, attempt)
            .map_err(|error| error.at_row("added", index))?;
    }
    if added.len() != additions.bindings.len() {
        return Err(Rule::AddedCoverage.into());
    }
    let mut existing = Labels::new();
    if let Some(entries) = report.get("existing") {
        for (index, entry) in entries.elements().expect("admitted existing").enumerate() {
            original
                .existing(entry, request, &additions, &mut existing, attempt)
                .map_err(|error| error.at_row("existing", index))?;
        }
    }
    if let Some(entries) = report.get("omitted") {
        for (index, entry) in entries.elements().expect("admitted omitted").enumerate() {
            original
                .omitted(entry, attempt)
                .map_err(|error| error.at_row("omitted", index))?;
        }
    }
    for (name, binding) in &original.bindings {
        let source = key(member(*binding, "source"))?;
        attempt.work(source.len().saturating_add(1))?;
        if source == request.source() && !contains(&existing, Section::Bindings, name, attempt)? {
            return Err(Rule::ExistingCoverage.into());
        }
    }
    attempt.check()
}

impl<'a> Maps<'a> {
    fn index(value: JsonRef<'a>, attempt: &mut Attempt<'_>) -> Result<Self, Failure> {
        Ok(Self {
            operations: index(value.get("operations"), attempt)?,
            schemas: index(value.get("schemas"), attempt)?,
            bindings: index(value.get("bindings"), attempt)?,
        })
    }

    fn check_collisions(
        &self,
        original: &Maps<'_>,
        report: JsonRef<'_>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure> {
        // Original aliases also reserve names against newly added operation keys.
        // Added aliases and their mutual collisions are checked when validating the pulled document.
        // Aliases are values, not map keys, so the set retains their decoded text.
        let mut aliases = BTreeMap::new();
        for operation in original.operations.values() {
            attempt.work(1)?;
            if let Some(values) = operation.get("aliases") {
                for alias in values.elements().expect("conformant aliases") {
                    let alias = key(alias)?;
                    attempt.map_insert::<Cow<'_, str>, ()>(
                        aliases.len(),
                        alias.len().saturating_add(1),
                    )?;
                    aliases.insert(alias, ());
                }
            }
        }
        for (new, old, field) in [
            (&self.operations, &original.operations, Some("operation")),
            (&self.schemas, &original.schemas, None),
            (&self.bindings, &original.bindings, Some("binding")),
        ] {
            for name in new.keys() {
                if lookup(old, name, attempt)?.is_some() {
                    return Err(addition_failure(
                        Rule::KeyCollision,
                        report,
                        field,
                        name,
                        attempt,
                    ));
                }
            }
        }
        for name in self.operations.keys() {
            attempt.search(aliases.len(), name.len().saturating_add(1))?;
            if aliases.contains_key(*name) {
                return Err(addition_failure(
                    Rule::KeyCollision,
                    report,
                    Some("operation"),
                    name,
                    attempt,
                ));
            }
        }
        Ok(())
    }

    fn check_sources(
        &self,
        request: &PullRequest,
        report: JsonRef<'_>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure> {
        for (name, binding) in &self.bindings {
            let source = key(member(*binding, "source")).map_err(|error| match error {
                Failure::Relationship(error) => {
                    addition_failure(error.kind(), report, Some("binding"), name, attempt)
                }
                other => other,
            })?;
            attempt.work(source.len().saturating_add(1))?;
            if source != request.source() {
                return Err(addition_failure(
                    Rule::BindingSource,
                    report,
                    Some("binding"),
                    name,
                    attempt,
                ));
            }
        }
        Ok(())
    }

    fn added(
        &self,
        entry: JsonRef<'a>,
        operations: &Map<'_>,
        added: &mut BTreeMap<&'a str, ()>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure> {
        let name = key(member(entry, "binding"))?;
        let operation = key(member(entry, "operation"))?;
        // Retain the equal binding key, which borrows the result.
        let (name, binding) =
            lookup_entry(&self.bindings, &name, attempt)?.ok_or(Rule::AddedCoverage)?;
        attempt.work(operation.len().saturating_add(1))?;
        if key(member(binding, "operation"))? != operation {
            return Err(Rule::BindingOperation.into());
        }

        let operation_map = if entry.get("reused").is_some() {
            operations
        } else {
            &self.operations
        };
        if lookup(operation_map, &operation, attempt)?.is_none() {
            return Err(Rule::Reuse.into());
        }
        self.uses(entry.get("uses"), Some(name), attempt)?;
        attempt.map_insert::<&str, ()>(added.len(), name.len())?;
        if added.insert(name, ()).is_some() {
            return Err(Rule::AddedCoverage.into());
        }
        Ok(())
    }

    fn existing<'r>(
        &self,
        entry: JsonRef<'r>,
        request: &'r PullRequest,
        additions: &Maps<'r>,
        existing: &mut Labels<'r>,
        attempt: &mut Attempt<'_>,
    ) -> Result<(), Failure>
    where
        'a: 'r,
    {
        let (section, name) = self.existing_target(entry, request, attempt)?;
        if !retain(existing, section, name, attempt)? {
            return Err(Rule::DuplicateTarget.into());
        }
        if let Some(references) = entry.get("references") {
            for label in references.elements().expect("admitted references") {
                if !input_target(
                    &key(label)?,
                    &self.operations,
                    &self.schemas,
                    false,
                    attempt,
                )? {
                    return Err(Rule::ReferenceTarget.into());
                }
            }
        }
        if section == Section::Bindings
            && let Some(proposal) = entry.get("proposal")
        {
            additions.uses(proposal.get("uses"), Some(name), attempt)?;
        }
        Ok(())
    }

    // A target is retained as the equal text it names: an original map key or
    // the request's source, never the report's possibly owned decoded text.
    fn existing_target<'r>(
        &self,
        entry: JsonRef<'r>,
        request: &'r PullRequest,
        attempt: &mut Attempt<'_>,
    ) -> Result<(Section, &'r str), Failure>
    where
        'a: 'r,
    {
        Ok(if let Some(value) = entry.get("binding") {
            let name = key(value)?;
            let (name, binding) =
                lookup_entry(&self.bindings, &name, attempt)?.ok_or(Rule::ExistingTarget)?;
            let source = key(member(binding, "source"))?;
            attempt.work(source.len().saturating_add(1))?;
            if source != request.source() {
                return Err(Rule::ExistingTarget.into());
            }
            (Section::Bindings, name)
        } else if let Some(value) = entry.get("schema") {
            let name = key(value)?;
            let Some((name, _)) = lookup_entry(&self.schemas, &name, attempt)? else {
                return Err(Rule::ExistingTarget.into());
            };
            (Section::Schemas, name)
        } else {
            let name = key(member(entry, "source"))?;
            attempt.work(name.len().saturating_add(1))?;
            if name != request.source() {
                return Err(Rule::ExistingTarget.into());
            }
            (Section::Sources, request.source())
        })
    }

    fn omitted(&self, entry: JsonRef<'_>, attempt: &mut Attempt<'_>) -> Result<(), Failure> {
        attempt.work(1)?;
        if let Some(label) = entry.get("existing")
            && !input_target(&key(label)?, &self.operations, &self.schemas, true, attempt)?
        {
            return Err(Rule::OmittedTarget.into());
        }
        if let Some(labels) = entry.get("through") {
            for label in labels.elements().expect("admitted through") {
                if !input_target(
                    &key(label)?,
                    &self.operations,
                    &self.schemas,
                    false,
                    attempt,
                )? {
                    return Err(Rule::OmittedTarget.into());
                }
            }
        }
        if let Some(labels) = entry.get("alsoIdentifies") {
            for label in labels.elements().expect("admitted alsoIdentifies") {
                let label = key(label)?;
                attempt.work(label.len().saturating_add(1))?;
                let name = label
                    .strip_prefix("operations/")
                    .ok_or(Rule::OmittedTarget)?;
                if target(&self.operations, name, attempt)?.is_none() {
                    return Err(Rule::OmittedTarget.into());
                }
            }
        }
        Ok(())
    }
}
