//! Pre-entry selection for the private restored compiler experiment.
use super::*;
use openbindings_internal_schema::{
    Control, OriginalEnvironment,
    dialect::{Dialect, Profile},
};
use std::collections::BTreeSet;

#[derive(Clone, Default)]
pub(super) struct Features {
    pub scratch: bool,
    pub applications: usize,
    pub integer: bool,
    pub literals: bool,
    pub noninteger_bound: bool,
    pub longest_comparison_bound: usize,
    pub literal_bytes: usize,
    pub literal_nodes: usize,
    pub multiple: bool,
    pub multiplier: usize,
    pub unique: bool,
    pub advancing: bool,
    pub recursive: bool,
    pub recursive_allocation_free: bool,
    pub readings: BTreeMap<Arc<str>, pattern::Reading>,
    // The most work, per byte, of one schema's `patternProperties` names
    // together, and of any one of them.
    pub name_work: usize,
    pub name_search: usize,
}

#[derive(Default)]
struct ScalarLiterals {
    bytes: usize,
    nodes: usize,
    non_scalar: bool,
    needs_allocation: bool,
}
impl ScalarLiterals {
    fn record(&mut self, literal: JsonRef<'_>) -> bool {
        if !matches!(
            literal.kind(),
            JsonKind::Null | JsonKind::Boolean | JsonKind::String
        ) {
            self.non_scalar |= matches!(literal.kind(), JsonKind::Array | JsonKind::Object);
            self.needs_allocation = true;
            return false;
        }
        self.bytes = self.bytes.saturating_add(literal.encoded_len());
        self.nodes = self.nodes.saturating_add(1);
        true
    }
    fn restore(&self, features: &mut Features) {
        features.scratch |= self.nodes != 0;
        features.literals |= self.nodes != 0;
        features.literal_bytes = features.literal_bytes.saturating_add(self.bytes);
        features.literal_nodes = features.literal_nodes.saturating_add(self.nodes);
    }
    fn numeric_weight(
        &mut self,
        value: JsonRef<'_>,
        profile: Profile,
        features: &mut Features,
    ) -> Result<usize, &'static str> {
        let mut weight = 0usize;
        if let Some(types) = profile.get(value, "type") {
            let integer = types.as_str().as_deref() == Some("integer")
                || types.elements().is_some_and(|mut names| {
                    names.any(|n| n.as_str().as_deref() == Some("integer"))
                });
            features.scratch |= integer;
            features.integer |= integer;
            weight += usize::from(integer);
        }
        for keyword in openbindings_internal_json::numeric::KEYWORDS {
            if let Some(bound) = profile.get(value, keyword).and_then(|v| v.number_text()) {
                self.needs_allocation = true;
                features.scratch = true;
                features.literal_bytes = features.literal_bytes.saturating_add(bound.len());
                features.literal_nodes = features.literal_nodes.saturating_add(1);
                features.noninteger_bound |= bound.parse::<i64>().is_err();
                weight = weight.saturating_add(1);
                if keyword == "multipleOf" {
                    features.multiple = true;
                    if !multiple_token(bound) || !inline_multiple_token(bound) {
                        return Err("multiple-of-arithmetic-domain");
                    }
                } else {
                    features.longest_comparison_bound =
                        features.longest_comparison_bound.max(bound.len());
                }
            }
        }
        Ok(weight)
    }

    fn weights(
        &mut self,
        value: JsonRef<'_>,
        profile: Profile,
        features: &mut Features,
        mut weight: usize,
        attempt: &dyn Control,
    ) -> Result<(expansion::Own, expansion::Own), PreparationFailure> {
        let mut applications = 1usize;
        let scalar_start = self.nodes;
        if let Some(literal) = profile.get(value, "const") {
            if !self.record(literal) {
                features.literal(literal);
            }
            weight = weight.saturating_add(1);
        }
        if let Some(choices) = profile.get(value, "enum").and_then(|v| v.elements()) {
            for literal in choices {
                applications = applications.saturating_add(1);
                attempt.check().map_err(PreparationFailure::from)?;
                if !self.record(literal) {
                    features.literal(literal);
                }
                weight = weight.saturating_add(1);
            }
        }
        if profile.get(value, "uniqueItems").and_then(|v| v.as_bool()) == Some(true) {
            self.non_scalar = true;
            self.needs_allocation = true;
            features.unique = true;
            features.scratch = true;
            features.literals = true;
            weight = weight.saturating_add(1);
        }
        // Enum choices are linear alternatives even for a scalar subject.
        // Required first rejects objects shorter than its list, so its lookups
        // are bounded by value member count (small scans have a fixed cutoff).
        // Wide properties walks value members; small properties has a fixed
        // cutoff too. Neither adds schema-width work independent of value size.
        // String comparison, indexed lookup and regex cost remain outside this
        // application coefficient, as do other constant keyword factors.
        Ok((
            expansion::Own {
                scratch: weight,
                applications,
            },
            expansion::Own {
                scratch: weight.saturating_sub(self.nodes - scalar_start),
                applications,
            },
        ))
    }
}
impl Features {
    fn literal(&mut self, literal: JsonRef<'_>) {
        self.scratch = true;
        self.literals = true;
        self.literal_bytes = self.literal_bytes.saturating_add(literal.encoded_len());
        self.literal_nodes = self
            .literal_nodes
            .saturating_add(backend::node_count(literal));
    }
}

pub(super) struct Admitted {
    pub features: Features,
    pub reach: openbindings_internal_schema::Reach,
}
// The outer Result preserves actual preparation failure; this inner capability
// result chooses original evaluation without a backend attempt or heap wrapper.
pub(super) type Selection = Result<Admitted, &'static str>;

pub(super) fn select(
    plan: &crate::semantic::Plan,
    limits: &crate::Limits,
    attempt: &dyn Control,
    retained: &dyn Control,
    reading: &pattern::Read<'_>,
) -> Result<Selection, PreparationFailure> {
    attempt.check().map_err(PreparationFailure::from)?;
    if let Some(reason) = plan_refusal(plan) {
        return Ok(Err(reason));
    }
    let environment = plan.compiled_environment();
    let space = environment.space();
    // Supplied roots use Original until this entry route is qualified for the
    // private compiler. Contained roots keep their existing admission path.
    if space.retrieval_uri(environment.entry()).is_some() {
        return Ok(Err("supplied-root"));
    }
    // Cover selector sets/maps and the full application graph before creating
    // them. The immutable inventory is already owned by Plan.
    attempt
        .charge_allocation(
            plan.compiled_node_count()
                .saturating_mul(256)
                .saturating_add(512),
        )
        .map_err(PreparationFailure::from)?;
    let Some(mut reach) = plan.compiled_reach(attempt)? else {
        return Ok(Err("incomplete-prepared-closure"));
    };
    let mut nodes: Vec<_> = reach.nodes.iter().copied().collect();
    nodes.sort_unstable();
    // The construction charge at the end is at least this much, and what the
    // attempt has left only shrinks until then: refuse now, before the walk,
    // when the lane cannot fit.
    let least = construction_bytes(nodes.len(), 0);
    if least > retained.allocation_available() {
        retained
            .charge_allocation(least)
            .map_err(PreparationFailure::from)?;
    }
    let mut own = HashMap::new();
    let mut scratch_own = HashMap::new();
    let mut scalar_literals = ScalarLiterals::default();
    let mut edges: HashMap<_, Vec<_>> = reach
        .edges
        .iter()
        .map(|(&from, children)| {
            (
                from,
                children
                    .iter()
                    .map(|&to| recursion::Edge {
                        to,
                        advances: false,
                        exclusive: false,
                    })
                    .collect(),
            )
        })
        .collect();
    let mut patterns = PatternBudget::default();
    let mut features = Features::default();
    let mut source_bytes = 0usize;
    let mut covered = std::collections::BTreeMap::<usize, std::ops::Range<usize>>::new();
    for &node in &nodes {
        attempt.check().map_err(PreparationFailure::from)?;
        let original = space.node(node);
        let profile = match node_profile(space, node) {
            Ok(profile) => profile,
            Err(reason) => return Ok(Err(reason)),
        };
        let value = original.value.view();
        // Count the reached authored text once. Nested schema positions share
        // their parent's source span and do not own another source-sized copy.
        let range = backend::byte_range(value);
        if !covered
            .get(&original.source)
            .is_some_and(|prior| prior.start <= range.start && range.end <= prior.end)
        {
            source_bytes = source_bytes.saturating_add(range.len());
            covered.insert(original.source, range);
        }
        if [
            "unevaluatedProperties",
            "unevaluatedItems",
            "$dynamicRef",
            "$recursiveRef",
        ]
        .iter()
        .any(|keyword| profile.get(value, keyword).is_some())
        {
            return Ok(Err("original-annotation-or-recursive-scope"));
        }
        let weight = match scalar_literals.numeric_weight(value, profile, &mut features) {
            Ok(weight) => weight,
            Err(reason) => return Ok(Err(reason)),
        };
        let (all, scratch) =
            scalar_literals.weights(value, profile, &mut features, weight, attempt)?;
        own.insert(node, all);
        scratch_own.insert(node, scratch);
        if let Err(reason) = add_children(
            space,
            node,
            profile,
            &mut reach,
            &mut edges,
            &mut features.advancing,
        ) {
            return Ok(Err(reason));
        }
        if original.depth > openbindings_internal_schema::preparation::DEFAULT_SCHEMA_DEPTH {
            // The library recurses through in-place applications; a schema
            // deeper than the default depth stays on Original.
            return Ok(Err("schema-depth-profile"));
        }
        let read = |source: &str| reading(source, retained);
        if let Some(reason) =
            patterns.record(profile, value, limits, attempt, &mut features, &read)?
        {
            return Ok(Err(reason));
        }
    }
    if let Some(weight) = expansion::fold(&nodes, &edges, &scratch_own, attempt)? {
        #[cfg(test)]
        entries::record_expansion(weight.applications);
        if weight.applications > MAXIMUM_NODES {
            return Ok(Err("acyclic-finite-expansion-profile"));
        }
        features.multiplier = weight.scratch;
        features.applications = weight.coefficient;
    } else {
        // Recursion qualification and its exact weight retain every original
        // literal charge. Restore those operands for its existing estimate too.
        // Only the acyclic fold discounts allocation-free scalar literals.
        scalar_literals.restore(&mut features);
        // Scalar exact predicates have one subject. Container equality and
        // uniqueness add internal value traversals outside this graph proof.
        if scalar_literals.non_scalar {
            return Ok(Err("recursive-exact-scratch-profile"));
        }
        let proof = match recursion::qualifies(
            space,
            environment.entry(),
            &nodes,
            &reach,
            &edges,
            &own,
            attempt,
        )? {
            Ok(proof) => proof,
            Err(reason) => return Ok(Err(reason)),
        };
        features.recursive = true;
        features.recursive_allocation_free = !scalar_literals.needs_allocation;
        // Discard the partial acyclic fold; only the complete cut-DAG proof
        // supplies this multiplier, summed across distinct productive entries.
        features.multiplier = proof.exact;
        features.applications = proof.applications;
    }
    #[cfg(test)]
    entries::record_applications(features.applications);
    features.multiplier = features.multiplier.max(1);
    // Lowering and dependency construction overlap with the retained Plan.
    // This canonical profile is qualified against incremental requested heap;
    // admission's temporary maps have their own releasing scratch scope.
    retained
        .charge_allocation(construction_bytes(nodes.len(), source_bytes))
        .map_err(PreparationFailure::from)?;
    attempt.check().map_err(PreparationFailure::from)?;
    Ok(Ok(Admitted { features, reach }))
}

/// The canonical construction profile for `nodes` reached schemas and their
/// `source_bytes` of authored text.
fn construction_bytes(nodes: usize, source_bytes: usize) -> usize {
    nodes
        .saturating_mul(1920)
        .saturating_add(source_bytes.saturating_mul(8))
        .saturating_add(8192)
}

fn plan_refusal(plan: &crate::semantic::Plan) -> Option<&'static str> {
    if !plan.compiled_static_queries() {
        return Some("unsettled-or-dynamic-reference");
    }
    if !plan.compiled_known_patterns() {
        return Some("local-pattern-effect-or-limit");
    }
    None
}

fn node_profile(
    space: &openbindings_internal_schema::SchemaSpace,
    node: usize,
) -> Result<Profile, &'static str> {
    let original = space.node(node);
    let Some(profile) = original.profile else {
        return Err("unknown-original-profile");
    };
    if profile != Profile::standard(Dialect::Draft202012) {
        return Err("custom-or-foreign-profile");
    }
    if !space.eligible(original.resource) || space.query_inventory(original.resource).is_err() {
        return Err("unestablished-original-identity");
    }
    if backend::has_unpaired(&original.value) || original.value.has_duplicate_names() {
        return Err("exact-schema-text-or-duplicate-names");
    }
    Ok(profile)
}

fn add_children(
    space: &openbindings_internal_schema::SchemaSpace,
    node: usize,
    profile: Profile,
    reach: &mut openbindings_internal_schema::Reach,
    edges: &mut HashMap<usize, Vec<recursion::Edge>>,
    advancing: &mut bool,
) -> Result<(), &'static str> {
    let original = space.node(node);
    let value = original.value.view();
    // Reuse resolved reference targets, and add original active child
    // applications. Keep same-instance edges for projection and every edge
    // for the cumulative scratch bound, including repeated child paths.
    for keyword in [
        "allOf",
        "anyOf",
        "oneOf",
        "not",
        "if",
        "then",
        "else",
        "dependentSchemas",
        "properties",
        "patternProperties",
        "additionalProperties",
        "propertyNames",
        "items",
        "prefixItems",
        "contains",
    ] {
        if matches!(keyword, "then" | "else") && profile.get(value, "if").is_none() {
            continue;
        }
        let Some(operand) = profile.get(value, keyword) else {
            continue;
        };
        let in_place = matches!(
            keyword,
            "allOf" | "anyOf" | "oneOf" | "not" | "if" | "then" | "else" | "dependentSchemas"
        );
        let children: Vec<_> = match keyword {
            "properties" | "patternProperties" | "dependentSchemas" => operand
                .members()
                .into_iter()
                .flatten()
                .map(|m| m.value)
                .collect(),
            "prefixItems" | "allOf" | "anyOf" | "oneOf" => {
                operand.elements().into_iter().flatten().collect()
            }
            _ => vec![operand],
        };
        for child in children {
            if let Some(&target) = space
                .source(original.source)
                .positions
                .get(&backend::ref_id(child))
            {
                if !reach.nodes.contains(&target) {
                    return Err("incomplete-prepared-closure");
                }
                if in_place {
                    reach.edges.entry(node).or_default().push(target);
                } else {
                    *advancing = true;
                }
                edges.entry(node).or_default().push(recursion::Edge {
                    to: target,
                    advances: !in_place,
                    // Distinct names or indices within this one applicator
                    // select disjoint subtrees. Different applicator sites,
                    // patterns, contains and references still add.
                    exclusive: matches!(keyword, "properties" | "prefixItems"),
                });
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct PatternBudget<'a> {
    forms: BTreeSet<Arc<str>>,
    accounted_sources: BTreeSet<std::borrow::Cow<'a, str>>,
    pattern_bytes: usize,
    compiled_patterns: usize,
    matched_bytes: usize,
}
impl<'a> PatternBudget<'a> {
    fn record(
        &mut self,
        profile: Profile,
        value: JsonRef<'a>,
        limits: &crate::Limits,
        attempt: &dyn Control,
        features: &mut Features,
        reading: &dyn Fn(&str) -> Result<Option<pattern::Reading>, PreparationFailure>,
    ) -> Result<Option<&'static str>, PreparationFailure> {
        let readings = &mut features.readings;
        if let Some(pattern) = profile.get(value, "pattern").and_then(|v| v.as_str()) {
            if !read_pattern(&pattern, attempt, readings, reading, false)? {
                return Ok(Some("pattern-reader-capability"));
            }
            let linear = &readings[&*pattern];
            if self.accounted_sources.insert(pattern) {
                attempt
                    .charge_work(linear.form.len().saturating_mul(2).saturating_add(1))
                    .map_err(PreparationFailure::from)?;
                if !self.forms.contains(&linear.form) {
                    attempt
                        .charge_allocation(linear.form.len().saturating_add(128))
                        .map_err(PreparationFailure::from)?;
                    self.forms.insert(linear.form.clone());
                    self.pattern_bytes = self.pattern_bytes.saturating_add(linear.form.len());
                    if let Some(simple) = &linear.simple {
                        self.matched_bytes = self
                            .matched_bytes
                            .saturating_add(operands::run_matcher_bytes(simple));
                    } else {
                        self.compiled_patterns += 1;
                    }
                }
            }
        }
        if let Some(patterns) = profile
            .get(value, "patternProperties")
            .and_then(|v| v.members())
        {
            let mut names = BTreeSet::new();
            // The library matches each name of an object against each of
            // these patterns, outside the SDK's work charges.
            let mut work = 0usize;
            for pattern in patterns {
                let Some(pattern) = pattern.name.as_str() else {
                    return Ok(Some("exact-pattern-name"));
                };
                let pattern = &*pattern;
                if !read_pattern(pattern, attempt, readings, reading, true)? {
                    return Ok(Some("pattern-name-reader-capability"));
                }
                let linear = &readings[pattern];
                attempt
                    .charge_work(linear.form.len().saturating_add(1))
                    .map_err(PreparationFailure::from)?;
                let height = names.len().checked_ilog2().unwrap_or(0) as usize + 1;
                attempt
                    .charge_work(
                        linear
                            .form
                            .len()
                            .saturating_add(1)
                            .saturating_mul(12 * height),
                    )
                    .map_err(PreparationFailure::from)?;
                if !names.insert(linear.form.clone()) {
                    return Ok(Some("normalized-property-name-alias"));
                }
                work = work.saturating_add(linear.charge.work);
                features.name_search = features.name_search.max(linear.charge.work);
                self.pattern_bytes = self.pattern_bytes.saturating_add(linear.form.len());
                self.compiled_patterns += 1;
            }
            features.name_work = features.name_work.max(work);
        }
        let memory = limits.total_pattern_memory.min(SUPPORTED_PATTERN_MEMORY);
        if self.pattern_bytes > limits.total_pattern_bytes
            || pattern::Memory::most_patterns(memory, self.matched_bytes)
                .is_none_or(|most| self.compiled_patterns > most)
        {
            return Ok(Some("restored-private-pattern-profile"));
        }
        Ok(None)
    }
}

fn read_pattern(
    source: &str,
    attempt: &dyn Control,
    readings: &mut BTreeMap<Arc<str>, pattern::Reading>,
    reading: &dyn Fn(&str) -> Result<Option<pattern::Reading>, PreparationFailure>,
    property_name: bool,
) -> Result<bool, PreparationFailure> {
    attempt
        .charge_work(source.len().saturating_add(1))
        .map_err(PreparationFailure::from)?;
    // Property names always enter the vendor Regex matcher, even when the
    // current Plan can represent that source with its Simple run matcher.
    if property_name && source.contains('{') {
        return Ok(false);
    }
    if readings.contains_key(source) {
        return Ok(true);
    }
    attempt
        .charge_allocation(source.len().saturating_add(512))
        .map_err(PreparationFailure::from)?;
    let Some(linear) = reading(source)? else {
        return Ok(false);
    };
    // Current PikeVM representation admission does not establish the retired
    // Regex allocator/slot policy for counted expansions. Keep that class on
    // Plan before trying the backend; its supported answers and limits remain.
    if linear.simple.is_none() && source.contains('{') {
        return Ok(false);
    }
    let source = if source == linear.form.as_ref() {
        linear.form.clone()
    } else {
        Arc::from(source)
    };
    readings.insert(source, linear);
    attempt.check().map_err(PreparationFailure::from)?;
    Ok(true)
}

pub(super) fn inline_multiple_token(token: &str) -> bool {
    token
        .split_once(['e', 'E'])
        .map_or(token, |(coefficient, _)| coefficient)
        .bytes()
        .filter(u8::is_ascii_digit)
        .count()
        <= 19
}

pub(super) fn multiple_token(token: &str) -> bool {
    let (coefficient, exponent) = token.split_once(['e', 'E']).unwrap_or((token, "0"));
    let digits = coefficient.bytes().filter(u8::is_ascii_digit).count();
    let Some(exponent) = exponent.parse::<i64>().ok().and_then(i64::checked_abs) else {
        return false;
    };
    digits <= 4096 && (exponent as u64).saturating_add(digits as u64) <= 20_000
}
