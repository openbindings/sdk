//! Using a pull result as application code, the steps of the source-puller
//! interface's "Using the result". Validation checks the hypothetical document
//! with every addition. Only the author can choose a reused binding.
//!
//! The walk in [`keep_part`] sets no work limits of its own, which suits a source
//! the application trusts. `validate_for` and the final validation still check
//! the result and the edited document.
// guide:prelude:start
use openbindings::{
    ConformantDocument, Edit, JsonValue, ReferenceReport, ReferenceResolution, WorkControl,
};
use openbindings_source_pull::{
    Change, ExistingEntry, ExistingTarget, Proposal, PullLimits, PullRequest, PullResult,
};
use std::collections::{BTreeMap, BTreeSet};

/// What these application functions return on failure.
pub type Error = Box<dyn std::error::Error>;
// guide:prelude:end

// guide:proposals:start
/// One proposal as document edits: what it carries, copied onto the existing
/// entry, and what its `remove` names. Unknown proposal metadata is not copied.
pub fn proposal_edits(request: &PullRequest, entry: &ExistingEntry) -> Vec<Edit> {
    proposal_writes(request, entry)
        .into_iter()
        .map(|(path, value)| {
            let path: Vec<&str> = path.iter().map(String::as_str).collect();
            match value {
                Some(value) => Edit::set(&path, value),
                None => Edit::remove(&path),
            }
        })
        .collect()
}

fn proposal_writes(
    request: &PullRequest,
    entry: &ExistingEntry,
) -> Vec<(Vec<String>, Option<JsonValue>)> {
    let mut writes = Vec::new();
    let mut write = |path: &[&str], value| {
        writes.push((path.iter().map(|part| (*part).to_owned()).collect(), value));
    };
    match (entry.target(), entry.proposal()) {
        (ExistingTarget::Binding(key), Some(Proposal::Binding(proposal))) => {
            let key: &str = &key.as_str().unwrap();
            let binding = request.interface().binding(key).unwrap();
            let operation: &str = &binding.operation_key();
            if let Some(data) = proposal.data() {
                write(&["bindings", key, "data"], Some(data));
            }
            if let Some(input) = proposal.input() {
                write(&["operations", operation, "input"], Some(input));
            }
            if let Some(output) = proposal.output() {
                write(&["operations", operation, "output"], Some(output));
            }
            for field in proposal.remove().into_iter().flatten() {
                match field.as_str().as_deref().unwrap() {
                    "data" => write(&["bindings", key, "data"], None),
                    field => write(&["operations", operation, field], None),
                }
            }
        }
        (ExistingTarget::Schema(key), Some(Proposal::Schema(proposal))) => {
            let key: &str = &key.as_str().unwrap();
            write(&["schemas", key], Some(proposal.schema()));
        }
        (ExistingTarget::Source(key), Some(Proposal::Source(proposal))) => {
            let key: &str = &key.as_str().unwrap();
            write(&["sources", key, "data"], proposal.data());
        }
        _ => {}
    }
    writes
}
// guide:proposals:end

// guide:updates:start
/// Take all eligible additions and non-breaking updates without choosing any reuse.
pub fn take_non_breaking_updates(
    result: &PullResult,
    request: &PullRequest,
    limits: &PullLimits,
    control: &dyn WorkControl,
) -> Result<ConformantDocument, Error> {
    take_with_choices(result, request, &[], limits, control, |notice| {
        eprintln!("{notice}")
    })
}

/// Choose reused bindings by key. Report each omitted binding or dependent proposal.
pub fn take_with_choices(
    result: &PullResult,
    request: &PullRequest,
    chosen: &[&str],
    limits: &PullLimits,
    control: &dyn WorkControl,
    mut notice: impl FnMut(String),
) -> Result<ConformantDocument, Error> {
    let everything = result.validate_for(request, limits, control)?;
    let blocked = blocked_bindings(result, chosen)?;
    let mut edits = Vec::new();
    for (key, reason) in &blocked {
        notice(format!(
            "omitted binding {key:?} because reuse of {reason:?} was not chosen"
        ));
        edits.push(Edit::remove(&["bindings", key]));
    }
    let mut writes: BTreeMap<Vec<String>, Option<JsonValue>> = BTreeMap::new();
    for (path, value) in result
        .report()
        .existing()
        .into_iter()
        .flatten()
        .filter(|entry| entry.change() == Some(Change::NonBreaking))
        .filter(|entry| {
            if let (ExistingTarget::Binding(key), Some(Proposal::Binding(proposal))) =
                (entry.target(), entry.proposal())
            {
                for label in proposal.uses().into_iter().flatten() {
                    let label = label.as_str().unwrap();
                    if let Some(reason) = label
                        .strip_prefix("bindings/")
                        .and_then(|key| blocked.get(key))
                    {
                        notice(format!(
                            "omitted proposal for {:?} because reuse of {reason:?} was not chosen",
                            key.as_str().unwrap()
                        ));
                        return false;
                    }
                }
            }
            true
        })
        .flat_map(|entry| proposal_writes(request, &entry))
    {
        if let Some(previous) = writes.get(&path) {
            let agrees = match (previous, &value) {
                (None, None) => true,
                (Some(previous), Some(value)) => previous.semantic_eq(value) == Some(true),
                _ => false,
            };
            if !agrees {
                return Err(
                    "non-breaking proposals write different values to the same slot".into(),
                );
            }
        } else {
            writes.insert(path, value);
        }
    }
    edits.extend(writes.into_iter().map(|(path, value)| {
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        match value {
            Some(value) => Edit::set(&path, value),
            None => Edit::remove(&path),
        }
    }));
    let edited = everything.document().edit(&edits)?.validate()?;
    edited
        .conformant()
        .ok_or_else(|| "the edited document does not conform".into())
}
// guide:updates:end

// guide:partial:start
// After validate_for, every uses label names an addition. Only bindings can
// need other bindings. Propagate each missing choice back through those edges.
fn blocked_bindings(
    result: &PullResult,
    chosen: &[&str],
) -> Result<BTreeMap<String, String>, Error> {
    let mut unknown: BTreeSet<_> = chosen.iter().copied().collect();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut pending = Vec::new();
    for added in result.report().added() {
        let key = added.binding().as_str().unwrap().into_owned();
        if !unknown.remove(key.as_str()) && added.reused() {
            pending.push((key.clone(), key.clone()));
        }
        for label in added.uses().into_iter().flatten() {
            if let Some(needed) = label.as_str().unwrap().strip_prefix("bindings/") {
                dependents
                    .entry(needed.to_owned())
                    .or_default()
                    .push(key.clone());
            }
        }
    }
    if !unknown.is_empty() {
        return Err("a selected binding is not an addition".into());
    }
    let mut blocked = BTreeMap::new();
    while let Some((key, reason)) = pending.pop() {
        if blocked.contains_key(&key) {
            continue;
        }
        for dependent in dependents.remove(&key).into_iter().flatten() {
            pending.push((dependent, reason.clone()));
        }
        blocked.insert(key, reason);
    }
    Ok(blocked)
}

// Keys in uses are literal after the first slash. Escape each key once when
// making a pointer. Reference locations already contain escaped tokens.
fn at(map: &str, key: &str) -> String {
    let token = key.replace('~', "~0").replace('/', "~1");
    format!("/{map}/{token}")
}

/// Keep chosen added bindings and what they reach.
pub fn keep_part(
    result: &PullResult,
    request: &PullRequest,
    bindings: &[&str],
    limits: &PullLimits,
    control: &dyn WorkControl,
) -> Result<ConformantDocument, Error> {
    keep_with_notice(result, request, bindings, limits, control, |notice| {
        eprintln!("{notice}")
    })
}

/// Exclude dependent roots before collecting their operations and other needs.
pub fn keep_with_notice(
    result: &PullResult,
    request: &PullRequest,
    bindings: &[&str],
    limits: &PullLimits,
    control: &dyn WorkControl,
    mut notice: impl FnMut(String),
) -> Result<ConformantDocument, Error> {
    // References resolve in the document holding every addition.
    let everything = result.validate_for(request, limits, control)?;
    let ReferenceReport::Complete { references } = everything.document().references() else {
        return Err("reference inspection stopped early".into());
    };

    let additions = result.additions();
    let is_addition = |pointer: &str| additions.value().value().at(pointer).is_some();
    let blocked = blocked_bindings(result, bindings)?;
    let mut wanted = Vec::new();
    for &key in bindings {
        if let Some(reason) = blocked.get(key) {
            notice(format!(
                "omitted binding {key:?} because reuse of {reason:?} was not chosen"
            ));
        } else {
            wanted.push(at("bindings", key));
        }
    }

    let mut seen = BTreeSet::new();
    while let Some(pointer) = wanted.pop() {
        // A reference into an addition keeps the whole entry.
        let entry = pointer.split('/').take(3).collect::<Vec<_>>().join("/");
        let root = if is_addition(&entry) { entry } else { pointer };
        if !seen.insert(root.clone()) {
            continue;
        }
        // An added binding needs its added operation and what its `uses` names.
        if root.starts_with("/bindings/")
            && let Some(added) = result
                .report()
                .added()
                .find(|added| at("bindings", &added.binding().as_str().unwrap()) == root)
        {
            if !added.reused() {
                wanted.push(at("operations", &added.operation().as_str().unwrap()));
            }
            for label in added.uses().into_iter().flatten() {
                let label = label.as_str().unwrap();
                let (map, key) = label.split_once('/').unwrap();
                wanted.push(at(map, key));
            }
        }
        // Everything this entry refers to, through additions and existing entries.
        let inside = format!("{root}/");
        for reference in &references {
            let from = reference.location.pointer.as_str().unwrap_or_default();
            if let (true, ReferenceResolution::Located { target, .. }) =
                (from.starts_with(&inside), &reference.resolution)
                && target.retrieval_uri.is_none()
            {
                wanted.push(target.pointer.as_str().unwrap().to_owned());
            }
        }
    }

    // `Edit::set` needs its parent, and one batch cannot create a map and fill it.
    let mut document = request.interface().document().clone();
    for map in ["schemas", "bindings"] {
        let prefix = format!("/{map}/");
        let needed = seen
            .iter()
            .any(|pointer| pointer.starts_with(&prefix) && is_addition(pointer));
        if needed && document.value().get(map).is_none() {
            document = document.edit(&[Edit::set(&[map], JsonValue::parse("{}")?)])?;
        }
    }
    let edits: Vec<Edit> = seen
        .iter()
        .filter_map(|pointer| Some((pointer, additions.value().value().at(pointer)?)))
        .map(|(pointer, value)| Edit::set_at(pointer.as_str(), value.to_owned()))
        .collect();
    if edits.is_empty() {
        return Ok(request.interface().clone());
    }
    let edited = document.edit(&edits)?.validate()?;
    edited
        .conformant()
        .ok_or_else(|| "the kept document does not conform".into())
}
// guide:partial:end
