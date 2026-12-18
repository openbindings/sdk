//! Prepare activated original schema locations under one shared allowance.
//! A local undefined predicate does not bypass admission of other activated
//! branches. Syntax admission separately covers declared schema positions.
pub(super) mod memory;
mod queries;
use super::*;
use openbindings_internal_schema::Control;
use openbindings_internal_schema::{child_shape, schema_index::SchemaSelector};
use std::collections::{BTreeSet, VecDeque};

pub(super) struct Checked {
    pub complete_scans: bool,
    pub custom: Vec<usize>,
    pub resources: Vec<usize>,
    pub formats: HashMap<usize, formats::Format>,
    pub queries: PreparedQueries,
    pub patterns: PreparedPatterns,
    pub operands: HashMap<usize, operands::Prepared>,
    pub annotations: AnnotationDemand,
    pub fields: HashMap<usize, readings::Fields>,
}

// Keep refusal coordinates within the existing 64 KiB diagnostic allowance.
// The origin identifies the original resource; no schema text is retained here.
pub(super) fn invalid_schema(construction: &Construction<'_>, node: usize) -> PreparationFailure {
    let space = construction.environment().space();
    let original = space.node(node);
    let mut failure = PreparationFailure::new(PreparationFailureKind::InvalidExternalSchema);
    let bytes = space
        .source(original.source)
        .uri
        .as_ref()
        .map_or(0, String::len);
    if let Some(remaining) = (64usize * 1024).checked_sub(bytes)
        && let Some(pointer) = backend::location_pointer_size(original.value.view(), remaining)
    {
        if let Err(failure) = construction
            .control()
            .charge_allocation(bytes + pointer + 64)
        {
            return failure.into();
        }
        let at = space.location(node);
        failure.origin = Some(SchemaOrigin::new(at.resource, at.pointer));
    }
    failure
}

/// Syntax admission traverses every declared schema position, including unused
/// definitions, content schemas and orphan conditionals. Evaluation reachability
/// below deliberately omits those positions, so it cannot certify this fact.
/// `max_depth` is the preparation's `PreparationLimits::max_schema_depth`.
pub(super) fn meta_syntax(
    construction: &Construction<'_>,
    entry: usize,
    max_depth: usize,
) -> Result<Vec<usize>, PreparationFailure> {
    let space = construction.environment().space();
    let scratch = openbindings_internal_schema::preparation::Scratch::new(construction.control());
    let control = &scratch;
    control.charge_allocation(512)?;
    let mut queue = vec![entry];
    let mut custom = BTreeSet::new();
    while let Some(node) = queue.pop() {
        control.check()?;
        let original = space.node(node);
        if original.depth > max_depth {
            return Err(limit("schema-depth-limit"));
        }
        space.check_resource(original.resource, node)?;
        if let Some(meta) = space.custom_meta(original.resource) {
            meta.map_err(super::meta::query_failure)?;
            control.charge_allocation(64)?;
            custom.insert(original.resource);
        }
        let profile = original.profile.ok_or_else(|| {
            super::meta::query_failure(QueryFailure::UnsupportedDialect(
                space.resource(original.resource).dialect.clone(),
            ))
        })?;
        if !profile.is_custom() {
            let valid = construction.check_standard(node)?;
            if !valid {
                return Err(invalid_schema(construction, node));
            }
        }
        let value = original.value.view();
        if profile.reference_object(value) {
            continue;
        }
        for field in value.members().into_iter().flatten() {
            control.charge_work(field.name.encoded_len().saturating_add(1))?;
            let Some(keyword) = field.name.as_str() else {
                continue;
            };
            let Some(selector) = profile.selector(&keyword, field.value) else {
                continue;
            };
            control.charge_allocation(64)?;
            let children: Box<dyn Iterator<Item = JsonRef<'_>>> = match selector {
                SchemaSelector::Map | SchemaSelector::MapOrStringArray => {
                    Box::new(field.value.members().into_iter().flatten().map(|m| m.value))
                }
                SchemaSelector::Array => Box::new(field.value.elements().into_iter().flatten()),
                SchemaSelector::Direct => Box::new(std::iter::once(field.value)),
            };
            for child in children {
                control.check()?;
                if let Some(&child) = space
                    .source(original.source)
                    .positions
                    .get(&backend::ref_id(child))
                {
                    memory::push(&mut queue, child, control)?;
                }
            }
            control.release_allocation(64);
        }
    }
    construction
        .control()
        .charge_allocation(custom.len().saturating_mul(8))?;
    Ok(custom.into_iter().collect())
}

#[cfg(test)]
pub(super) fn check(
    environment: &SchemaEnvironment,
    limits: &Limits,
    control: &dyn openbindings_internal_schema::Control,
) -> Result<(), PreparationFailure> {
    let construction = Construction::new(environment.clone(), limits.clone(), control)?;
    let depth = PreparationLimits::default().max_schema_depth;
    let result = check_from(&construction, environment.entry(), depth).map(|_| ());
    construction.finish()?;
    result
}

/// `max_depth` is the preparation's `PreparationLimits::max_schema_depth`.
pub(super) fn check_from(
    construction: &Construction<'_>,
    entry: usize,
    max_depth: usize,
) -> Result<Checked, PreparationFailure> {
    let space = construction.environment().space();
    let control = construction.control();
    let scratch = openbindings_internal_schema::preparation::Scratch::new(control);
    scratch.charge_allocation(512)?;
    let mut reach = Reachable::new(entry, space);
    let mut visited = HashSet::new();
    let mut readings = PreparedPatterns::new();
    let mut operands = operands::Preparation::default();
    let mut formats = HashMap::new();
    let mut annotations = AnnotationDemand::default();
    let mut fields = HashMap::new();
    while let Some(node) = reach.queue.pop_front() {
        control.check()?;
        if visited.contains(&node) {
            continue;
        }
        memory::set(&mut visited, &scratch)?;
        visited.insert(node);
        let original = space.node(node);
        if original.depth > max_depth {
            return Err(limit("schema-depth-limit"));
        }
        reach.resource(original.resource, construction, &scratch)?;
        if !space.eligible(original.resource) || space.query_inventory(original.resource).is_err() {
            continue;
        }
        let Some(profile) = original.profile else {
            continue;
        };
        if !profile.is_custom()
            && (profile.edition() != Dialect::Draft202012
                || space.resource(original.resource).origin
                    == openbindings_internal_schema::ResourceOrigin::Supplied)
        {
            let valid = construction.check_standard(node)?;
            if !valid {
                return Err(invalid_schema(construction, node));
            }
        }
        let schema = Interpreted {
            value: original.value.view(),
            profile,
            fields: readings::Fields::ORIGINAL,
        };
        operands.add(node, schema, control)?;
        annotations.properties |= schema.get("unevaluatedProperties").is_some();
        annotations.items |= schema.get("unevaluatedItems").is_some();
        prepare_readings(schema, node, construction, &mut formats, &mut readings)?;
        reach.references(node, schema, construction, &scratch)?;
        let present = scan_fields(
            schema,
            original.source,
            &mut reach.queue,
            space,
            control,
            &scratch,
        )?;
        // The existing map reservation policy includes bucket/growth slack.
        // This replaces the 128-byte leaf-set estimate and also charges every
        // non-leaf descriptor, before allocation or publication.
        control.check()?;
        memory::map(&mut fields, 0, control)?;
        fields.insert(node, present);
    }
    // Count original query occurrences, even when their immutable results are
    // shared. These saturating flags add no descriptor or second target map.
    for query in reach.queries.values() {
        control.check()?;
        if let Ok(target) = query.as_ref()
            && let Some(fields) = fields.get_mut(&target.node)
        {
            fields.note_reference_target();
        }
    }
    control.charge_allocation(reach.resources.len().saturating_mul(8))?;
    let mut resources: Vec<_> = reach.resources.into_iter().collect();
    resources.sort_unstable();
    control.check()?;
    Ok(Checked {
        complete_scans: fields.len() == visited.len(),
        custom: reach.custom,
        resources,
        formats,
        queries: reach.queries,
        patterns: readings,
        operands: operands.records,
        annotations,
        fields,
    })
}

struct Reachable<'s> {
    queue: VecDeque<usize>,
    resources: HashSet<usize>,
    missing: BTreeSet<String>,
    dynamic: BTreeMap<String, BTreeSet<usize>>,
    used: BTreeSet<String>,
    custom: Vec<usize>,
    queries: PreparedQueries,
    shared_queries: queries::Queries<'s>,
}

impl<'s> Reachable<'s> {
    fn new(entry: usize, space: &'s SchemaSpace) -> Self {
        Self {
            queue: VecDeque::from([entry]),
            resources: HashSet::new(),
            missing: BTreeSet::new(),
            dynamic: BTreeMap::new(),
            used: BTreeSet::new(),
            custom: Vec::new(),
            queries: PreparedQueries::new(),
            shared_queries: queries::Queries::new(space),
        }
    }

    fn resource(
        &mut self,
        resource: usize,
        construction: &Construction<'_>,
        scratch: &dyn Control,
    ) -> Result<(), PreparationFailure> {
        if !self.resources.insert(resource) {
            return Ok(());
        }
        let space = construction.environment().space();
        let control = construction.control();
        count_resources(
            self.resources.len(),
            self.missing.len(),
            construction.limits(),
        )?;
        if let Some(meta) = space.custom_meta(resource) {
            meta.map_err(super::meta::query_failure)?;
            control.charge_allocation(32)?;
            self.custom.push(resource);
        }
        for (name, anchors) in &space.resource(resource).anchors {
            control.charge_work(name.len().saturating_add(1))?;
            for &(target, is_dynamic) in anchors {
                control.check()?;
                if !is_dynamic {
                    continue;
                }
                control.charge_work(name.len().saturating_mul(8).saturating_add(1))?;
                scratch.charge_allocation(name.len().saturating_mul(2).saturating_add(256))?;
                if self.dynamic.entry(name.clone()).or_default().insert(target)
                    && self.used.contains(name)
                {
                    self.queue.push_back(target);
                }
            }
        }
        Ok(())
    }

    fn references(
        &mut self,
        node: usize,
        schema: Interpreted<'s>,
        construction: &Construction<'_>,
        scratch: &dyn Control,
    ) -> Result<(), PreparationFailure> {
        let space = construction.environment().space();
        let control = construction.control();
        if schema.profile.edition() == Dialect::Draft201909
            && schema.get("$recursiveAnchor").and_then(|v| v.as_bool()) == Some(true)
            && let Some(root) = space.resource(space.node(node).resource).root
            && self
                .dynamic
                .entry(RECURSIVE_SCOPE.into())
                .or_default()
                .insert(root)
            && self.used.contains(RECURSIVE_SCOPE)
        {
            self.queue.push_back(root);
        }
        for keyword in ["$ref", "$dynamicRef", "$recursiveRef"] {
            if let Some(reference) = schema.get(keyword).and_then(|v| v.as_str()) {
                // Each original occurrence retains its own keyword/effect
                // identity even when immutable static query results are shared.
                memory::map(&mut self.queries, 0, control)?;
                let query = self
                    .shared_queries
                    .query(node, reference.clone(), control)?;
                self.queries
                    .insert((node, ReferenceKind::for_keyword(keyword)), query.clone());
                match query.as_ref() {
                    Ok(target) => {
                        self.target(target, keyword, &reference, space, scratch)?;
                    }
                    Err(QueryFailure::ResourceUnavailable(uri)) => {
                        // A cache hit still clones/hashes the missing name and
                        // compares against this preparation's resource set.
                        control.charge_work(
                            uri.len()
                                .saturating_mul(self.missing.len().saturating_add(2))
                                .saturating_add(1),
                        )?;
                        scratch.charge_allocation(uri.len().saturating_add(32))?;
                        self.missing.insert(uri.clone());
                        count_resources(
                            self.resources.len(),
                            self.missing.len(),
                            construction.limits(),
                        )?;
                    }
                    Err(QueryFailure::IdentityConflict) => {
                        return Err(invalid_schema(construction, node));
                    }
                    // A defect has no invented target. Its per-value effect is
                    // analyzed later; other original branches are still counted.
                    Err(_) => {}
                }
            }
        }
        Ok(())
    }

    fn target(
        &mut self,
        target: &openbindings_internal_schema::Target,
        keyword: &str,
        reference: &str,
        space: &SchemaSpace,
        scratch: &dyn Control,
    ) -> Result<(), PreparationFailure> {
        self.queue.push_back(target.node);
        if keyword == "$recursiveRef"
            && reference == "#"
            && space.node(target.node).profile == Some(Profile::standard(Dialect::Draft201909))
            && space
                .node(target.node)
                .value
                .get("$recursiveAnchor")
                .and_then(|v| v.as_bool())
                == Some(true)
            && use_name(&mut self.used, RECURSIVE_SCOPE, scratch)?
        {
            enqueue_dynamic(&mut self.queue, &self.dynamic, RECURSIVE_SCOPE, scratch)?;
        }
        if keyword == "$dynamicRef"
            && let Some(name) = &target.dynamic_name
            && use_name(&mut self.used, name, scratch)?
        {
            enqueue_dynamic(&mut self.queue, &self.dynamic, name, scratch)?;
        }
        Ok(())
    }
}

fn scan_fields(
    schema: Interpreted<'_>,
    source: usize,
    queue: &mut VecDeque<usize>,
    space: &SchemaSpace,
    control: &dyn Control,
    scratch: &dyn Control,
) -> Result<readings::Fields, PreparationFailure> {
    // All preparation reads retain Original fallback until the complete
    // member scan and post-check publish this separate accumulator.
    let mut present = readings::Fields::EMPTY;
    let mut leaf = true;
    if let Some(fields) = schema.value.members() {
        for field in fields {
            control.charge_work(field.name.encoded_len().saturating_add(1))?;
            let Some(keyword) = field.name.as_str() else {
                continue;
            };
            let keyword = &*keyword;
            // Presence disqualifies even empty or malformed applicators.
            // A permissive custom meta-schema can admit those operands;
            // finding no child positions does not make their behavior inert.
            if schema.get(keyword).is_none() {
                continue;
            }
            present.include(keyword);
            if matches!(keyword, "$ref" | "$dynamicRef" | "$recursiveRef") {
                leaf = false;
                continue;
            }
            if child_shape(keyword).is_none()
                && !matches!(keyword, "dependencies" | "additionalItems")
            {
                continue;
            }
            leaf = false;
            if (matches!(keyword, "then" | "else") && schema.get("if").is_none())
                || (keyword == "additionalItems"
                    && !schema
                        .get("items")
                        .is_some_and(|v| v.kind() == JsonKind::Array))
            {
                continue;
            }
            let Some(selector) = schema.profile.selector(keyword, field.value) else {
                continue;
            };
            scratch.charge_allocation(64)?;
            let children: Box<dyn Iterator<Item = JsonRef<'_>>> = match selector {
                SchemaSelector::Map | SchemaSelector::MapOrStringArray => {
                    Box::new(field.value.members().into_iter().flatten().map(|m| m.value))
                }
                SchemaSelector::Array => Box::new(field.value.elements().into_iter().flatten()),
                SchemaSelector::Direct => Box::new(std::iter::once(field.value)),
            };
            for child in
                children.filter(|v| matches!(v.kind(), JsonKind::Object | JsonKind::Boolean))
            {
                control.check()?;
                if let Some(&child) = space.source(source).positions.get(&backend::ref_id(child)) {
                    memory::enqueue(queue, child, scratch)?;
                }
            }
            scratch.release_allocation(64);
        }
    }
    if leaf {
        present.certify_leaf();
    }
    Ok(present)
}

fn prepare_readings(
    schema: Interpreted<'_>,
    node: usize,
    construction: &Construction<'_>,
    formats: &mut HashMap<usize, formats::Format>,
    readings: &mut PreparedPatterns,
) -> Result<(), PreparationFailure> {
    let control = construction.control();
    if schema.profile.asserts_format()
        && let Some(format) = schema.get("format")
    {
        let format = formats::Format::prepare(format, control)?;
        memory::map(formats, 0, control)?;
        formats.insert(node, format);
    }
    let mut prepare_pattern = |pattern: JsonRef<'_>| -> Result<(), PreparationFailure> {
        if let Some(source) = pattern.as_str() {
            let reading = construction.pattern(&source)?;
            memory::map(readings, 0, control)?;
            readings.insert(backend::occurrence(pattern), reading);
        }
        Ok(())
    };
    if let Some(pattern) = schema.get("pattern") {
        prepare_pattern(pattern)?;
    }
    if let Some(entries) = schema.get("patternProperties").and_then(|v| v.members()) {
        for entry in entries {
            control.check()?;
            prepare_pattern(entry.name)?;
        }
    }
    Ok(())
}

fn limit(resource: &str) -> PreparationFailure {
    PreparationFailure::new(PreparationFailureKind::LimitExceeded {
        resource: resource.into(),
    })
}
fn enqueue_dynamic(
    queue: &mut VecDeque<usize>,
    dynamic: &BTreeMap<String, BTreeSet<usize>>,
    name: &str,
    control: &dyn openbindings_internal_schema::Control,
) -> Result<(), PreparationFailure> {
    // Bound every possible key comparison before looking up candidates. This
    // work is separate from the used-name set and the static query cache.
    control.charge_work(name.len().saturating_mul(dynamic.len().saturating_add(1)))?;
    let candidates = dynamic.get(name);
    let count = candidates.map_or(0, BTreeSet::len);
    control.charge_work(count)?;
    control.charge_allocation(count.saturating_mul(16))?;
    queue.extend(candidates.into_iter().flatten().copied());
    Ok(())
}
// Reserve owned names and an upper bound on set comparisons on every use,
// including query-cache hits. Duplicate names still perform the lookup.
fn use_name(
    used: &mut BTreeSet<String>,
    name: &str,
    control: &dyn openbindings_internal_schema::Control,
) -> Result<bool, PreparationFailure> {
    control.charge_work(
        name.len()
            .saturating_mul(used.len().saturating_add(2))
            .saturating_add(1),
    )?;
    let bytes = name.len().saturating_add(256);
    control.charge_allocation(bytes)?;
    let inserted = used.insert(name.into());
    if !inserted {
        control.release_allocation(bytes);
    }
    Ok(inserted)
}
fn count_resources(
    known: usize,
    missing: usize,
    limits: &Limits,
) -> Result<(), PreparationFailure> {
    if limits
        .schema_resources
        .is_some_and(|cap| known.saturating_add(missing) > cap)
    {
        Err(limit("schema-resource-limit"))
    } else {
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use openbindings_internal_schema::preparation::Attempt;
    #[test]
    fn unresolved_reference_names_are_reserved_before_query_and_retention() {
        let uri = format!("https://example.test/{}", "n".repeat(100_000));
        let document = Document::parse(format!(r#"{{"openbindings":"0.2.0","operations":{{}},"schemas":{{"entry":{{"$ref":"{uri}"}}}}}}"#)).unwrap().validate().unwrap().conformant().unwrap();
        let schema = document.schema("entry").unwrap();
        let environment = schema
            .environment(
                &ExternalSchemas::default(),
                &PreparationLimits::default(),
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap();
        let failed = Attempt::run(10_000_000, 2048, &|| false, |a| {
            check(&environment, &Limits::default(), a)
        })
        .unwrap_err();
        assert_eq!(failed.code, "preparation-sdk-reservation-bytes");
        assert!(
            Attempt::run(10_000_000, 8 * 1024 * 1024, &|| false, |a| {
                check(&environment, &Limits::default(), a)
            })
            .unwrap()
            .is_ok()
        );
    }
}
