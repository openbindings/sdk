//! Per-value dependence analysis over original schema locations.
//! Local effects and applicator annotations preserve the meaning and identity
//! of the authored schema. Undefined is never inferred from failed bounds.
#![expect(
    clippy::disallowed_types,
    reason = "Fingerprints select sorted candidates and every exact comparison is charged"
)]
mod construction;
mod counts;
mod cycles;
mod decision;
mod execution;
mod explain;
mod formats;
mod membership;
mod meta;
mod operands;
mod patterns;
mod preparation;
mod primitive;
mod readings;
mod refinement;
mod regex_format;
#[path = "../retained.rs"]
mod retained;
mod stack;
mod storage;
mod value_predicates;
mod values;
use self::construction::Construction;
use self::decision::{Class, FALSE, Formula, Graph, TRUE};
use super::{Limits, no_verdict};
use openbindings::*;
use openbindings_internal_json::{backend, decimal::Decimal};
use openbindings_internal_schema::{
    OriginalEnvironment, QueryFailure, SchemaSpace,
    dialect::{Dialect, Profile},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

const FAILURE_MESSAGE: &str = "value does not satisfy the schema";
fn verdict_only_failure() -> ValueOutcome {
    ValueOutcome::Fails {
        message: FAILURE_MESSAGE.into(),
        problems: Vec::new(),
        problems_complete: false,
    }
}

/// The no-verdict detail for a spent evaluation work allowance, the same on
/// every lane.
pub(super) fn evaluation_work_limit() -> NoVerdict {
    decision::limit("evaluation-work-limit")
}

fn query_no_verdict(cause: &QueryFailure) -> NoVerdict {
    let (_, code, message) = SchemaSpace::query_diagnostic(cause);
    no_verdict(NoVerdictReason::UnsupportedCapability, code, message)
}

// A logical bound on ordered Boolean reasoning, not a schema/instance depth
// or portable physical-stack byte guarantee. Meta and Explain use the same path.
const MAXIMUM_EFFECTS: usize = 64;
const SAMPLED_STACK_BYTES: usize = 256 * 1024;
const RECURSIVE_SCOPE: &str = "#recursive-scope";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ReferenceKind {
    Static,
    Dynamic,
    Recursive,
}
impl ReferenceKind {
    fn for_keyword(keyword: &str) -> Self {
        match keyword {
            "$ref" => Self::Static,
            "$dynamicRef" => Self::Dynamic,
            "$recursiveRef" => Self::Recursive,
            _ => unreachable!("reference keyword"),
        }
    }
}
type ReferenceQuery = Arc<Result<openbindings_internal_schema::Target, QueryFailure>>;
type PreparedQueries = HashMap<(usize, ReferenceKind), ReferenceQuery>;
type PreparedPatterns = HashMap<(usize, usize), Arc<patterns::Program>>;

/// Conservative demand over this Plan's complete activated original graph.
/// An omitted coordinate is unobserved, not a proof that it was unevaluated.
#[derive(Clone, Copy, Default)]
struct AnnotationDemand {
    properties: bool,
    items: bool,
}

#[derive(Clone, Copy)]
struct Interpreted<'a> {
    value: JsonRef<'a>,
    profile: Profile,
    fields: readings::Fields,
}
impl<'a> Interpreted<'a> {
    fn get(self, keyword: &str) -> Option<JsonRef<'a>> {
        if self.fields.may_read(keyword) {
            self.profile.get(self.value, keyword)
        } else {
            None
        }
    }
}

pub(super) struct Plan {
    complete_scans: bool,
    environment: SchemaEnvironment,
    entry: usize,
    limits: Limits,
    preparation: PreparationLimits,
    custom: Vec<usize>,
    resources: Vec<usize>,
    formats: HashMap<usize, formats::Format>,
    queries: PreparedQueries,
    patterns: PreparedPatterns,
    operands: HashMap<usize, operands::Prepared>,
    annotations: AnnotationDemand,
    fields: HashMap<usize, readings::Fields>,
    // Keep candidate ordering stable for repeated attempts on this contract.
    value_hash: std::collections::hash_map::RandomState,
}
impl Plan {
    pub(super) fn compiled_node_count(&self) -> usize {
        self.fields.len()
    }
    /// Reuse this Plan's completed original-node interpretation and resolved
    /// queries. Missing scan facts never certify a closed compiler input.
    pub(super) fn compiled_reach(
        &self,
        control: &dyn openbindings_internal_schema::Control,
    ) -> Result<Option<openbindings_internal_schema::Reach>, PreparationFailure> {
        control.check()?;
        if !self.complete_scans
            || self.fields.len() > crate::compiled::MAXIMUM_NODES
            || !self.compiled_static_queries()
            || !self.fields.contains_key(&self.entry)
        {
            return Ok(None);
        }
        let mut reach = openbindings_internal_schema::Reach::default();
        for &node in self.fields.keys() {
            control.check()?;
            reach.nodes.insert(node);
        }
        reach.resources.extend(self.resources.iter().copied());
        for (&(holder, kind), query) in &self.queries {
            control.check()?;
            let Ok(target) = query.as_ref() else {
                return Ok(None);
            };
            if kind != ReferenceKind::Static
                || !reach.nodes.contains(&holder)
                || !reach.nodes.contains(&target.node)
            {
                return Ok(None);
            }
            reach.targets.insert((holder, false), target.clone());
            reach.edges.entry(holder).or_default().push(target.node);
        }
        Ok(Some(reach))
    }
    pub(super) fn with_compiled(
        environment: SchemaEnvironment,
        limits: Limits,
        preparation: PreparationLimits,
        control: &dyn openbindings_internal_schema::Control,
        caller: &dyn WorkControl,
    ) -> Result<(Self, crate::compiled::Lane), PreparationFailure> {
        let entry = environment.entry();
        let construction = Construction::new(environment, limits.clone(), control)?;
        let result = (|| -> Result<Self, PreparationFailure> {
            let plan = Self::at(&construction, entry, preparation)?;
            meta::validate(&plan, &construction)?;
            Ok(plan)
        })();
        construction.finish()?;
        let plan = result?;
        // The compiled lane is optional and comes last: what it is refused
        // leaves the plan's own preparation as it is.
        let lane =
            crate::compiled::Lane::prepare(&plan, &limits, caller, control, &|source, control| {
                construction.compiled_reading(source, control)
            })?;
        Ok((plan, lane))
    }
    pub(super) fn compiled_environment(&self) -> &SchemaEnvironment {
        &self.environment
    }
    pub(super) fn compiled_known_patterns(&self) -> bool {
        self.patterns.values().all(|program| {
            matches!(
                program.as_ref(),
                patterns::Program::Simple { .. } | patterns::Program::Vm { .. }
            )
        })
    }
    pub(super) fn compiled_static_queries(&self) -> bool {
        self.queries
            .iter()
            .all(|((_, kind), query)| *kind == ReferenceKind::Static && query.is_ok())
    }
    #[cfg(test)]
    pub(super) fn new(
        environment: SchemaEnvironment,
        limits: Limits,
        preparation: PreparationLimits,
        control: &dyn openbindings_internal_schema::Control,
    ) -> Result<Self, PreparationFailure> {
        let entry = environment.entry();
        let construction = Construction::new(environment, limits, control)?;
        let result = (|| {
            let plan = Self::at(&construction, entry, preparation)?;
            meta::validate(&plan, &construction)?;
            Ok(plan)
        })();
        construction.finish()?;
        result
    }
    /// Evaluate an original schema position without constructing a replacement
    /// document or changing its resource base and dynamic scope.
    fn at(
        construction: &Construction<'_>,
        entry: usize,
        preparation: PreparationLimits,
    ) -> Result<Self, PreparationFailure> {
        let checked = preparation::check_from(construction, entry, preparation.max_schema_depth)?;
        Ok(Self {
            complete_scans: checked.complete_scans,
            environment: construction.environment().clone(),
            entry,
            limits: construction.limits().clone(),
            preparation,
            custom: checked.custom,
            resources: checked.resources,
            formats: checked.formats,
            queries: checked.queries,
            patterns: checked.patterns,
            operands: checked.operands,
            annotations: checked.annotations,
            fields: checked.fields,
            value_hash: std::collections::hash_map::RandomState::new(),
        })
    }
    fn fields(&self, node: usize) -> readings::Fields {
        self.fields
            .get(&node)
            .copied()
            .unwrap_or(readings::Fields::ORIGINAL)
    }
    pub(super) fn evaluate(
        &self,
        value: &JsonValue,
        detail: Detail,
        control: &dyn WorkControl,
    ) -> ValueOutcome {
        self.evaluate_with_preparation(value, detail, control, None)
    }
    pub(super) fn evaluate_with_preparation(
        &self,
        value: &JsonValue,
        detail: Detail,
        control: &dyn WorkControl,
        attempt: Option<&dyn openbindings_internal_schema::Control>,
    ) -> ValueOutcome {
        self.evaluate_within(value, detail, control, attempt, self.allowance())
    }
    /// Evaluate after the compiled lane charged `used` evaluation work units
    /// to this invocation's allowance.
    pub(super) fn evaluate_after(
        &self,
        value: &JsonValue,
        detail: Detail,
        control: &dyn WorkControl,
        used: usize,
    ) -> ValueOutcome {
        self.evaluate_within(value, detail, control, None, self.allowance_after(used))
    }
    fn evaluate_within(
        &self,
        value: &JsonValue,
        detail: Detail,
        control: &dyn WorkControl,
        attempt: Option<&dyn openbindings_internal_schema::Control>,
        allowance: decision::Allowance,
    ) -> ValueOutcome {
        let first = self.evaluate_pass(value, control, attempt, &mut None, allowance, false);
        if detail != Detail::Explain || !matches!(first.outcome, ValueOutcome::Fails { .. }) {
            return first.outcome;
        }
        let second = self.evaluate_pass(value, control, attempt, &mut None, first.remaining, true);
        if matches!(second.outcome, ValueOutcome::Fails { .. }) {
            second.outcome
        } else {
            first.outcome
        }
    }
    fn allowance(&self) -> decision::Allowance {
        self.allowance_after(0)
    }
    fn allowance_after(&self, used: usize) -> decision::Allowance {
        decision::Allowance {
            bytes: self.limits.evaluation_sdk_reservation_bytes,
            work: self
                .limits
                .evaluation_sdk_work_units
                .map(|work| work.saturating_sub(used)),
        }
    }
    /// The compiled lane has already established failure, charging `used`
    /// evaluation work units; the diagnostic pass shares what remains.
    /// Diagnostic limits or cancellation can make the explanation incomplete,
    /// never undo that fact.
    pub(super) fn explain_failure(
        &self,
        value: &JsonValue,
        control: &dyn WorkControl,
        failure: ValueOutcome,
        used: usize,
    ) -> ValueOutcome {
        let explained = self.evaluate_pass(
            value,
            control,
            None,
            &mut None,
            self.allowance_after(used),
            true,
        );
        if matches!(explained.outcome, ValueOutcome::Fails { .. }) {
            explained.outcome
        } else {
            failure
        }
    }
    fn evaluate_tracking_unavailable(
        &self,
        value: &JsonValue,
        control: &dyn WorkControl,
        attempt: Option<&dyn openbindings_internal_schema::Control>,
        unavailable: &mut Option<String>,
    ) -> ValueOutcome {
        self.evaluate_pass(
            value,
            control,
            attempt,
            unavailable,
            self.allowance(),
            false,
        )
        .outcome
    }
    #[inline(never)]
    fn evaluate_pass(
        &self,
        value: &JsonValue,
        control: &dyn WorkControl,
        attempt: Option<&dyn openbindings_internal_schema::Control>,
        unavailable: &mut Option<String>,
        allowance: decision::Allowance,
        record_witnesses: bool,
    ) -> Completed {
        let marker = 0u8;
        let origin = std::hint::black_box(std::ptr::addr_of!(marker)) as usize;
        let mut graph = Graph::with_preparation(
            allowance.bytes,
            allowance.work,
            MAXIMUM_EFFECTS,
            control,
            attempt,
        );
        graph.observe_stack(stack::Observation::new(origin, SAMPLED_STACK_BYTES));
        let outcome = self.evaluate_bounded(value, control, unavailable, graph, record_witnesses);
        std::hint::black_box(&marker);
        outcome
    }
    #[inline(never)]
    fn evaluate_bounded(
        &self,
        value: &JsonValue,
        control: &dyn WorkControl,
        unavailable: &mut Option<String>,
        mut graph: Graph<'_>,
        record_witnesses: bool,
    ) -> Completed {
        if let Err(cancelled) = control.check() {
            return Completed {
                outcome: ValueOutcome::NoVerdict {
                    detail: cancelled.into(),
                },
                remaining: graph.remaining(),
            };
        }
        if value.has_duplicate_names() {
            return Completed {
                outcome: ValueOutcome::NoVerdict {
                    detail: no_verdict(
                        NoVerdictReason::UnsupportedCapability,
                        "duplicate-instance-members",
                        "a value with repeated JSON member names has no unambiguous interpretation",
                    ),
                },
                remaining: graph.remaining(),
            };
        }
        if let Err(detail) = graph.tick().and_then(|()| graph.charge(64)) {
            return Completed {
                outcome: ValueOutcome::NoVerdict { detail },
                remaining: graph.remaining(),
            };
        }
        let mut partial_failure = None;
        let mut run = Run {
            plan: self,
            root_instance: backend::ref_id(value.view()),
            record_witnesses,
            partial_failure: &mut partial_failure,
            graph,
            atoms: Vec::new(),
            values: values::Values::default(),
            effects: BTreeMap::new(),
            active: storage::Entries::default(),
            alias_path: storage::Entries::default(),
            empty_context: Arc::new(Vec::new()),
            opaque_cycles: BTreeSet::new(),
            pending_cycles: BTreeSet::new(),
            cuts: HashSet::new(),
            provisional: BTreeSet::new(),
            memo: BTreeMap::new(),
            facts: BTreeMap::new(),
            pending_facts: BTreeMap::new(),
            supports: BTreeMap::new(),
            support_memo_count: 0,
            patterns: storage::Entries::default(),
            enums: membership::Queries::default(),
        };
        let (mut outcome, witness) = run.evaluate_root(value, unavailable);
        if record_witnesses
            && let ValueOutcome::Fails {
                problems,
                problems_complete,
                ..
            } = &mut outcome
            && let Some(witnesses) = witness
        {
            (*problems, *problems_complete) = run.materialize_explanation(&witnesses, value);
        }
        if let Some(problems) = run.partial_failure.take()
            && !matches!(&outcome, ValueOutcome::Fails { problems, .. } if !problems.is_empty())
        {
            outcome = ValueOutcome::Fails {
                message: FAILURE_MESSAGE.into(),
                problems,
                problems_complete: false,
            };
        }
        Completed {
            outcome,
            remaining: run.graph.remaining(),
        }
    }
}
struct Completed {
    outcome: ValueOutcome,
    remaining: decision::Allowance,
}
impl Run<'_> {
    fn evaluate_root(
        &mut self,
        value: &JsonValue,
        unavailable: &mut Option<String>,
    ) -> (ValueOutcome, Option<Arc<explain::Witnesses>>) {
        loop {
            let result = self.execute(self.plan.entry, value.view());
            if matches!(&result, Ok(execution::Attempt::Abort)) {
                match self.finish_attempt() {
                    Ok(true) => continue,
                    Ok(false) => {
                        return (
                            self.finish_root(
                                value.view(),
                                ValueOutcome::NoVerdict {
                                    detail: cycle_inability(),
                                },
                                unavailable,
                            ),
                            None,
                        );
                    }
                    Err(detail) => return (ValueOutcome::NoVerdict { detail }, None),
                }
            }
            let result = result.and_then(|attempt| {
                let execution::Attempt::Complete(state) = attempt else {
                    unreachable!("handled abort")
                };
                if self.pending_cycles.is_empty()
                    || independent(state.valid, &mut self.graph, &self.cuts)?
                {
                    debug_assert!(
                        state
                            .witness
                            .as_ref()
                            .is_none_or(|w| w.valid_for(state.valid))
                    );
                    return self
                        .conclude(state.valid, unavailable)
                        .map(|outcome| Some((outcome, state.witness)));
                }
                // An enclosing applicator may eliminate a provisional cut. Only
                // make unresolved components opaque after completing that proof
                // attempt. Certified summaries remain valid across retries.
                if self.finish_attempt()? {
                    Ok(None)
                } else {
                    Err(cycle_inability())
                }
            });
            match result {
                Ok(Some((outcome, witness))) => {
                    return (
                        self.finish_root(value.view(), outcome, unavailable),
                        witness,
                    );
                }
                Ok(None) => {}
                Err(detail) => {
                    return (
                        self.finish_root(
                            value.view(),
                            ValueOutcome::NoVerdict { detail },
                            unavailable,
                        ),
                        None,
                    );
                }
            }
        }
    }
}
fn preparation_control_inability(failure: openbindings_internal_schema::Failure) -> NoVerdict {
    use openbindings_internal_schema::FailureReason;
    let reason = match failure.reason {
        FailureReason::LimitExceeded => NoVerdictReason::LimitExceeded,
        FailureReason::Cancelled => NoVerdictReason::Cancelled,
        _ => return preparation_inability(failure.into()),
    };
    NoVerdict::new(
        reason,
        failure.code,
        "semantic analysis could not prepare a primitive predicate",
    )
}
fn preparation_inability(failure: PreparationFailure) -> NoVerdict {
    let (reason, code) = match failure.kind {
        PreparationFailureKind::Cancelled => {
            (NoVerdictReason::Cancelled, "caller-cancelled".into())
        }
        PreparationFailureKind::LimitExceeded { resource } => {
            (NoVerdictReason::LimitExceeded, resource)
        }
        PreparationFailureKind::UnsupportedCapability { capability } => {
            (NoVerdictReason::UnsupportedCapability, capability)
        }
        _ => (
            NoVerdictReason::UnsupportedCapability,
            "semantic-predicate-preparation".into(),
        ),
    };
    no_verdict(
        reason,
        code,
        "semantic analysis could not prepare a primitive predicate",
    )
}
fn cycle_inability() -> NoVerdict {
    no_verdict(
        NoVerdictReason::UnsupportedCapability,
        "semantic-cycle-summary",
        "a recursive summary remains provisional",
    )
}
// Effective outermost bindings, not an ever-growing resource-entry history.
type Context = Arc<Vec<(String, Option<usize>)>>;
type AliasPath = storage::Entries<(usize, Context), Option<String>>;
fn context_work(context: &Context) -> usize {
    context.iter().fold(1usize, |work, (name, _)| {
        work.saturating_add(name.len().saturating_mul(16).saturating_add(16))
    })
}
// Shared scopes do not copy their owned names. Their semantic order/equality
// still reads those names, so every key operation retains a work charge.
fn reserve_context(graph: &mut Graph<'_>, context: &Context) -> Result<(), NoVerdict> {
    graph.work(context_work(context))
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Visit {
    schema: usize,
    instance: usize,
    context: Context,
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Subject {
    Instance(usize),
    Text(Vec<u16>),
    Member(usize, Vec<u16>),
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Effect {
    node: usize,
    predicate: String,
    subject: Subject,
    context: Context,
}
struct Atom {
    class: Class,
    node: usize,
    keyword: String,
    uri: Option<String>,
    cause: Option<Cause>,
}
enum Cause {
    Undefined {
        code: &'static str,
        message: &'static str,
    },
    NoVerdict(NoVerdict),
}
#[derive(Clone)]
struct State {
    valid: Formula,
    witness: Option<Arc<explain::Witnesses>>,
    properties: BTreeMap<Vec<u16>, Formula>,
    items: BTreeMap<usize, Formula>,
}
impl State {
    fn copied(&self, graph: &mut Graph<'_>) -> Result<Self, NoVerdict> {
        debug_assert!(
            self.witness
                .as_ref()
                .is_none_or(|w| w.valid_for(self.valid))
        );
        graph.work(
            self.items
                .len()
                .saturating_add(self.properties.len())
                .saturating_add(1),
        )?;
        // Empty maps clone without owned storage; formula and witness Arc
        // handles stay inline/shared. Keep work and even the zero-byte charge
        // so enclosing attempt failures retain the same checks and precedence.
        let mut bytes = if self.properties.is_empty() && self.items.is_empty() {
            0
        } else {
            256usize.saturating_add(self.items.len().saturating_mul(128))
        };
        for name in self.properties.keys() {
            graph.work(name.len().saturating_add(1))?;
            bytes = bytes.saturating_add(name.len().saturating_mul(2).saturating_add(256));
        }
        graph.charge(bytes)?;
        Ok(self.clone())
    }
    fn truth(valid: Formula) -> Self {
        Self {
            valid,
            witness: None,
            properties: BTreeMap::new(),
            items: BTreeMap::new(),
        }
    }
    fn independent(&self, graph: &mut Graph<'_>, cuts: &HashSet<u32>) -> Result<bool, NoVerdict> {
        for formula in std::iter::once(&self.valid)
            .chain(self.properties.values())
            .chain(self.items.values())
        {
            if !independent(*formula, graph, cuts)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
fn independent(
    formula: Formula,
    graph: &mut Graph<'_>,
    cuts: &HashSet<u32>,
) -> Result<bool, NoVerdict> {
    if cuts.is_empty() || formula < 2 {
        return Ok(true);
    }
    Ok(graph.support(formula)?.iter().all(|id| !cuts.contains(id)))
}

struct Run<'a> {
    plan: &'a Plan,
    // Occurrence identity in this call's live immutable value arena. Child and
    // member-name tokens retain distinct IDs; no value or proof enters Plan.
    root_instance: usize,
    record_witnesses: bool,
    // Materialized before further child work can exhaust diagnostic allowance.
    partial_failure: &'a mut Option<Vec<ValueProblem>>,
    graph: Graph<'a>,
    atoms: Vec<Atom>,
    values: values::Values,
    effects: BTreeMap<Effect, Formula>,
    active: storage::Entries<Visit>,
    alias_path: AliasPath,
    empty_context: Context,
    opaque_cycles: BTreeSet<Visit>,
    pending_cycles: BTreeSet<Visit>,
    cuts: HashSet<u32>,
    provisional: BTreeSet<Visit>,
    memo: BTreeMap<Visit, State>,
    facts: BTreeMap<Visit, refinement::Facts>,
    pending_facts: BTreeMap<Visit, refinement::Facts>,
    supports: BTreeMap<Visit, Arc<Option<refinement::Support>>>,
    support_memo_count: usize,
    patterns: storage::Entries<(usize, usize), patterns::Search>,
    enums: membership::Queries,
}
impl Run<'_> {
    fn units(&mut self, value: JsonRef<'_>) -> Result<Vec<u16>, NoVerdict> {
        let bound = value.encoded_len();
        self.graph
            .work(bound.saturating_mul(16).saturating_add(1))?;
        self.graph
            .charge(bound.saturating_mul(2).saturating_add(32))?;
        let mut units = Vec::with_capacity(bound);
        units.extend(value.as_string().expect("string").utf16_units());
        Ok(units)
    }
    fn copy_uri(&mut self, uri: Option<&str>) -> Result<Option<String>, NoVerdict> {
        let Some(uri) = uri else {
            return Ok(None);
        };
        self.graph.work(uri.len().saturating_add(1))?;
        self.graph.charge(uri.len().saturating_add(32))?;
        Ok(Some(uri.into()))
    }
    fn query(&mut self, node: usize, keyword: &str) -> Result<ReferenceQuery, NoVerdict> {
        self.graph.tick()?;
        self.plan
            .queries
            .get(&(node, ReferenceKind::for_keyword(keyword)))
            .cloned()
            .ok_or_else(|| {
                no_verdict(
                    NoVerdictReason::EvaluatorFailure,
                    "unprepared-reference-query",
                    "the evaluator reached a reference outside its prepared original-node graph",
                )
            })
    }
    fn context_copy(&mut self, context: &Context) -> Result<(), NoVerdict> {
        reserve_context(&mut self.graph, context)
    }
    fn finish_attempt(&mut self) -> Result<bool, NoVerdict> {
        // Only an earlier completed round supplies facts to the next one. Do
        // not discard a still-refinable component into the opaque fallback.
        let new_coordinates = self.commit_coordinates()?;
        let new_complete_states = self.memo.len() > self.support_memo_count;
        if new_complete_states {
            self.support_memo_count = self.memo.len();
            self.supports.clear();
        }
        if new_coordinates || new_complete_states {
            self.pending_cycles.clear();
            self.provisional.clear();
            return Ok(true);
        }
        let mut progress = false;
        for visit in std::mem::take(&mut self.pending_cycles) {
            if !self.memo.contains_key(&visit) {
                progress |= self.opaque_cycles.insert(visit);
            }
        }
        self.provisional.clear();
        Ok(progress)
    }
    fn space(&self) -> &SchemaSpace {
        self.plan.environment.space()
    }
    fn child(&self, holder: usize, child: JsonRef<'_>) -> Result<usize, NoVerdict> {
        let source = self.space().node(holder).source;
        self.space()
            .source(source)
            .positions
            .get(&backend::ref_id(child))
            .copied()
            .ok_or_else(|| {
                no_verdict(
                    NoVerdictReason::UnsupportedCapability,
                    "semantic-schema-position",
                    "the original inventory does not establish this subschema position",
                )
            })
    }
    fn enter(&mut self, node: usize, context: &Context) -> Result<Context, NoVerdict> {
        self.context_copy(context)?;
        let space = self.plan.environment.space();
        let original = space.node(node);
        let resource = space.resource(original.resource);
        let recursive = original.profile == Some(Profile::standard(Dialect::Draft201909))
            && original
                .value
                .get("$recursiveAnchor")
                .and_then(|v| v.as_bool())
                == Some(true);
        let absent = |name: &str| {
            context
                .binary_search_by(|(key, _)| key.as_str().cmp(name))
                .is_err()
        };
        let mut extends = recursive && absent(RECURSIVE_SCOPE);
        for (name, anchors) in &resource.anchors {
            self.graph
                .work(name.len().saturating_mul(16).saturating_add(anchors.len()))?;
            extends |= anchors.iter().any(|(_, dynamic)| *dynamic) && absent(name);
        }
        if !extends {
            return Ok(context.clone());
        }
        // A changed effective map owns a new sorted vector and copied names.
        // Reserve its temporary ordered map and final shared vector before use.
        let mut bytes = 256usize;
        for (name, _) in context.iter() {
            bytes = bytes.saturating_add(name.len().saturating_mul(2).saturating_add(256));
        }
        self.graph.charge(bytes)?;
        let mut out: BTreeMap<_, _> = context.iter().cloned().collect();
        for (name, anchors) in &resource.anchors {
            self.graph
                .work(name.len().saturating_mul(16).saturating_add(anchors.len()))?;
            if anchors.iter().any(|(_, dynamic)| *dynamic) && !out.contains_key(name) {
                self.graph
                    .charge(name.len().saturating_mul(2).saturating_add(256))?;
                out.insert(
                    name.clone(),
                    if anchors.len() == 1 {
                        Some(anchors[0].0)
                    } else {
                        None
                    },
                );
            }
        }
        if recursive && !out.contains_key(RECURSIVE_SCOPE) {
            self.graph.charge(256)?;
            out.insert(RECURSIVE_SCOPE.into(), resource.root);
        }
        self.graph
            .charge(out.len().saturating_mul(64).saturating_add(64))?;
        Ok(Arc::new(out.into_iter().collect()))
    }
    fn atom(
        &mut self,
        class: Class,
        node: usize,
        predicate: String,
        subject: Subject,
        context: &Context,
        uri: Option<String>,
    ) -> Result<Formula, NoVerdict> {
        // An external schema cannot name the OBI document resource (§7.2).
        // Keep this original predicate private only when the inventory proves
        // that boundary; every identified/supplied case stays conservative.
        let class = if class == Class::Undefined && node != usize::MAX {
            let original = self.space().node(node);
            let resource = self.space().resource(original.resource);
            if resource.anonymous
                && resource.origin == openbindings_internal_schema::ResourceOrigin::Contained
                && self.space().source(original.source).uri.is_none()
            {
                Class::PrivateUndefined
            } else {
                class
            }
        } else {
            class
        };
        self.context_copy(context)?;
        if let Subject::Text(units) | Subject::Member(_, units) = &subject {
            self.graph
                .work(units.len().saturating_mul(4).saturating_add(1))?;
        }
        self.graph.work(predicate.len().saturating_add(1))?;
        self.graph.charge(predicate.len().saturating_add(256))?;
        let key = Effect {
            node,
            predicate: predicate.clone(),
            subject,
            context: context.clone(),
        };
        if let Some(&known) = self.effects.get(&key) {
            return Ok(known);
        }
        let text_bytes = predicate.len()
            + context
                .iter()
                .map(|(name, _)| name.len() + 32)
                .sum::<usize>()
            + match &key.subject {
                Subject::Text(units) | Subject::Member(_, units) => units.len() * 2,
                Subject::Instance(_) => 0,
            };
        self.graph.charge(256usize.saturating_add(text_bytes))?;
        let (index, formula) = self.graph.variable(class)?;
        assert_eq!(index as usize, self.atoms.len());
        self.atoms.push(Atom {
            class,
            node,
            keyword: predicate,
            uri,
            cause: None,
        });
        self.effects.insert(key, formula);
        Ok(formula)
    }
    fn cause(&mut self, formula: Formula, detail: NoVerdict) -> Result<(), NoVerdict> {
        let atom = &mut self.atoms[self.graph.variable_index(formula)];
        if atom.cause.is_none() {
            self.graph
                .charge(detail.code.len() + detail.message.len() + 128)?;
            atom.cause = Some(Cause::NoVerdict(detail));
        }
        Ok(())
    }
    fn undefined_cause(&mut self, formula: Formula, code: &'static str, message: &'static str) {
        let atom = &mut self.atoms[self.graph.variable_index(formula)];
        atom.cause.get_or_insert(Cause::Undefined { code, message });
    }
    fn effect(
        &mut self,
        class: Class,
        node: usize,
        keyword: &str,
        value: JsonRef<'_>,
        context: &Context,
        uri: Option<String>,
    ) -> Result<State, NoVerdict> {
        let identity = self.values.intern(value, &mut self.graph)?;
        let valid = self.atom(
            class,
            node,
            keyword.into(),
            Subject::Instance(identity),
            context,
            uri,
        )?;
        Ok(State::truth(valid))
    }
    fn unknown_schema(
        &mut self,
        class: Class,
        node: usize,
        keyword: &str,
        value: JsonRef<'_>,
        context: &Context,
        uri: Option<String>,
    ) -> Result<State, NoVerdict> {
        let identity = self.values.intern(value, &mut self.graph)?;
        let copied_uri = self.copy_uri(uri.as_deref())?;
        let mut state = self.effect(class, node, keyword, value, context, copied_uri)?;
        let valid = state.valid;
        // Unknown schema contents may produce annotations. This is a conservative
        // enlargement, so its variables cannot witness an Undefined conclusion.
        // A reference's possible annotations follow its same validity choice.
        // Finite property/index selections are coherent across repeated calls.
        if self.plan.annotations.properties
            && let Some(members) = value.members()
        {
            for member in members {
                let name = self.units(member.name)?;
                self.graph.charge(
                    name.len()
                        .saturating_mul(2)
                        .saturating_add(keyword.len())
                        .saturating_add(256),
                )?;
                let copied_uri = self.copy_uri(uri.as_deref())?;
                let selected = self.atom(
                    class,
                    node,
                    format!("{keyword}/annotation"),
                    Subject::Member(identity, name.clone()),
                    context,
                    copied_uri,
                )?;
                let selected = self.graph.and(valid, selected)?;
                self.graph.charge(96 + name.len() * 2)?;
                state.properties.insert(name, selected);
            }
        }
        if self.plan.annotations.items
            && let Some(elements) = value.elements()
        {
            for (index, _) in elements.enumerate() {
                self.graph.charge(keyword.len().saturating_add(256))?;
                let copied_uri = self.copy_uri(uri.as_deref())?;
                let selected = self.atom(
                    class,
                    node,
                    format!("{keyword}/annotation/{index}"),
                    Subject::Instance(identity),
                    context,
                    copied_uri,
                )?;
                self.graph.charge(96)?;
                state.items.insert(index, self.graph.and(valid, selected)?);
            }
        }
        Ok(state)
    }
    fn annotations(
        &mut self,
        target: &mut State,
        source: &State,
        guard: Formula,
    ) -> Result<(), NoVerdict> {
        for (name, &formula) in &source.properties {
            self.graph.tick()?;
            let guarded = self.graph.and(formula, guard)?;
            let old = target.properties.get(name).copied().unwrap_or(FALSE);
            let combined = self.graph.or(old, guarded)?;
            self.graph.charge(96 + name.len() * 2)?;
            target.properties.insert(name.clone(), combined);
        }
        for (&index, &formula) in &source.items {
            self.graph.tick()?;
            let guarded = self.graph.and(formula, guard)?;
            let old = target.items.get(&index).copied().unwrap_or(FALSE);
            target.items.insert(index, self.graph.or(old, guarded)?);
            self.graph.charge(96)?;
        }
        Ok(())
    }
    fn conjunction(&mut self, target: &mut State, other: &State) -> Result<(), NoVerdict> {
        target.valid = self.graph.and(target.valid, other.valid)?;
        self.inherit_failure(target, other, TRUE)?;
        self.annotations(target, other, TRUE)
    }
    fn alias(
        &mut self,
        node: usize,
        incoming: &Context,
    ) -> Result<(usize, Context, bool), NoVerdict> {
        let mut path = std::mem::take(&mut self.alias_path);
        debug_assert_eq!(path.len(), 0);
        // Save every returned result before cleanup: no fallible branch may
        // leave path membership behind. Reverse pops restore earlier positions
        // without filling the capacity retained by an earlier long traversal.
        let result = self.alias_walk(node, incoming, &mut path);
        while path.pop().is_some() {}
        self.alias_path = path;
        result
    }
    fn alias_walk(
        &mut self,
        mut node: usize,
        incoming: &Context,
        path: &mut AliasPath,
    ) -> Result<(usize, Context, bool), NoVerdict> {
        self.context_copy(incoming)?;
        let mut context = incoming.clone();
        loop {
            self.graph.tick()?;
            context = self.enter(node, &context)?;
            let key = (node, context.clone());
            if let Some(start) = path.find(&key, context_work(&context), &mut self.graph)? {
                let canonical = path
                    .suffix(start)
                    .map(|((node, _), _)| *node)
                    .min()
                    .expect("nonempty cycle");
                self.context_copy(&context)?;
                let mut relevant = Vec::new();
                for (name, binding) in context.iter() {
                    let mut used_here = false;
                    for (_, used) in path.suffix(start) {
                        self.graph.work(name.len().saturating_add(1))?;
                        used_here |= used.as_ref() == Some(name);
                    }
                    if used_here {
                        let needed = relevant.len().saturating_add(1);
                        storage::reserve(&mut relevant, needed, &mut self.graph)?;
                        self.graph.charge(name.len())?;
                        relevant.push((name.clone(), *binding));
                    }
                }
                self.graph.charge(64)?;
                return Ok((canonical, Arc::new(relevant), true));
            }
            let plan = self.plan;
            let original = plan.environment.space().node(node);
            let schema = &original.value;
            if !self.space().eligible(original.resource)
                || original.profile.is_none()
                || self.space().query_inventory(original.resource).is_err()
                || schema.get("$id").is_some_and(|id| {
                    id.as_str()
                        .is_none_or(|id| !openbindings_internal_schema::uri::valid(&id))
                })
            {
                return Ok((node, context, false));
            }
            let profile = original.profile.expect("known alias profile");
            let mut alias = None;
            let Some(fields) = schema.view().members() else {
                return Ok((node, context, false));
            };
            for field in fields {
                if field.name.as_str().is_some_and(|key| {
                    !profile.active(&key)
                        || (profile.reference_object(schema.view()) && key != "$ref")
                }) {
                    continue;
                }
                match field.name.as_str().as_deref() {
                    Some(
                        "$ref" | "$dynamicRef" | "$recursiveRef" | "allOf" | "anyOf" | "oneOf",
                    ) if alias.is_none() => alias = Some((field.name, field.value)),
                    Some(
                        "$schema" | "$id" | "$anchor" | "$dynamicAnchor" | "$recursiveAnchor"
                        | "$defs" | "definitions" | "$comment" | "title" | "description"
                        | "default" | "examples" | "deprecated" | "readOnly" | "writeOnly"
                        | "contentEncoding" | "contentMediaType" | "contentSchema",
                    ) => {}
                    Some("format") if !profile.asserts_format() => {}
                    _ => return Ok((node, context, false)),
                }
            }
            let Some((keyword, operand)) = alias else {
                return Ok((node, context, false));
            };
            let keyword = keyword.as_str().expect("matched alias keyword");
            let keyword = &*keyword;
            let (selected, dynamic) = if matches!(keyword, "allOf" | "anyOf" | "oneOf") {
                let Some(mut children) = operand.elements() else {
                    return Ok((node, context, false));
                };
                let Some(child) = children.next() else {
                    return Ok((node, context, false));
                };
                if children.next().is_some() {
                    return Ok((node, context, false));
                }
                (self.child(node, child)?, None)
            } else {
                let Some(reference) = operand.as_str() else {
                    return Ok((node, context, false));
                };
                if keyword == "$recursiveRef" && reference != "#" {
                    return Ok((node, context, false));
                }
                let query = self.query(node, keyword)?;
                let Ok(target) = query.as_ref() else {
                    return Ok((node, context, false));
                };
                if let Some(name) = &target.dynamic_name {
                    self.graph.work(name.len().saturating_add(1))?;
                    self.graph.charge(name.len().saturating_add(64))?;
                }
                let dynamic = if keyword == "$recursiveRef" && self.recursive_target(target.node) {
                    self.graph.work(RECURSIVE_SCOPE.len().saturating_add(1))?;
                    self.graph.charge(RECURSIVE_SCOPE.len())?;
                    Some(RECURSIVE_SCOPE.into())
                } else {
                    (keyword == "$dynamicRef")
                        .then(|| target.dynamic_name.clone())
                        .flatten()
                };
                let selected = if let Some(name) = &dynamic {
                    match context.iter().find(|(binding, _)| binding == name) {
                        Some((_, Some(selected))) => *selected,
                        Some((_, None)) => return Ok((node, context, false)),
                        None => target.node,
                    }
                } else {
                    target.node
                };
                (selected, dynamic)
            };
            // Prepay cleanup before publication. Even an exhausted/cancelled
            // traversal must remove its entries without asking for more work.
            self.graph.tick()?;
            path.push(
                (node, context.clone()),
                dynamic,
                context_work(&context),
                &mut self.graph,
            )?;
            node = selected;
        }
    }
    fn recursive_target(&self, node: usize) -> bool {
        let target = self.space().node(node);
        target.profile == Some(Profile::standard(Dialect::Draft201909))
            && target
                .value
                .get("$recursiveAnchor")
                .and_then(|v| v.as_bool())
                == Some(true)
    }
    fn reference(
        &mut self,
        node: usize,
        keyword: &str,
        reference: JsonRef<'_>,
        value: JsonRef<'_>,
        context: &Context,
    ) -> Result<execution::Reference, NoVerdict> {
        let Some(reference) = reference.as_str() else {
            // A JSON string containing an unpaired unit cannot be a URI
            // reference. Keep that local undefined fact visible to masking
            // applicators, just as for a malformed scalar URI reference.
            let class = if reference.kind() == JsonKind::String {
                Class::Undefined
            } else {
                Class::Inability
            };
            let state = self.effect(class, node, keyword, value, context, None)?;
            if class == Class::Undefined {
                self.undefined_cause(
                    state.valid,
                    "invalid-reference",
                    "the reference contains an unpaired UTF-16 code unit",
                );
            } else {
                self.cause(
                    state.valid,
                    no_verdict(
                        NoVerdictReason::UnsupportedCapability,
                        "invalid-reference",
                        "the reference operand must be a string",
                    ),
                )?;
            }
            return Ok(execution::Reference::Ready(state));
        };
        if keyword == "$recursiveRef" && reference != "#" {
            let state = self.effect(Class::Inability, node, keyword, value, context, None)?;
            self.cause(
                state.valid,
                no_verdict(
                    NoVerdictReason::UnsupportedCapability,
                    "recursive-reference",
                    "the evaluator supports only # as a $recursiveRef operand",
                ),
            )?;
            return Ok(execution::Reference::Ready(state));
        }
        let query = self.query(node, keyword)?;
        match query.as_ref() {
            Ok(target) => {
                let recursive = keyword == "$recursiveRef" && self.recursive_target(target.node);
                let selected = if keyword == "$dynamicRef" || recursive {
                    if let Some(name) = if recursive {
                        Some(RECURSIVE_SCOPE)
                    } else {
                        target.dynamic_name.as_deref()
                    } {
                        match context.iter().find(|(binding, _)| binding == name) {
                            Some((_, Some(target))) => *target,
                            Some((_, None)) => {
                                let state = self.effect(
                                    Class::Undefined,
                                    node,
                                    keyword,
                                    value,
                                    context,
                                    None,
                                )?;
                                self.undefined_cause(
                                    state.valid,
                                    "ambiguous-anchor",
                                    "the dynamic scope declares this anchor more than once",
                                );
                                return Ok(execution::Reference::Ready(state));
                            }
                            None => target.node,
                        }
                    } else {
                        target.node
                    }
                } else {
                    target.node
                };
                Ok(execution::Reference::Target(selected))
            }
            Err(QueryFailure::ResourceUnavailable(uri)) => {
                // The resource identity and original fragment identify one
                // predicate across all referrers in this environment.
                let fragment = reference.split_once('#').map_or("", |(_, f)| f);
                self.graph
                    .work(uri.len().saturating_add(fragment.len()).saturating_add(1))?;
                self.graph.charge(
                    uri.len()
                        .saturating_mul(4)
                        .saturating_add(fragment.len())
                        .saturating_add(512),
                )?;
                let predicate = format!("$external:{uri}#{fragment}");
                let first_new = self.atoms.len();
                let state = self.unknown_schema(
                    Class::External,
                    usize::MAX,
                    &predicate,
                    value,
                    context,
                    Some(uri.clone()),
                )?;
                // Effect keys still identify the missing predicate across
                // referrers. Its diagnostics retain the first real reference
                // location, including any new annotation choices.
                for atom in &mut self.atoms[first_new..] {
                    atom.node = node;
                    atom.keyword.clear();
                    atom.keyword.push_str(keyword);
                }
                Ok(execution::Reference::Ready(state))
            }
            Err(
                cause @ (QueryFailure::IdentityConflict
                | QueryFailure::UnsupportedDialect(_)
                | QueryFailure::UnsupportedCapability(_)
                | QueryFailure::InvalidExternalSchema),
            ) => {
                let state =
                    self.unknown_schema(Class::Inability, node, keyword, value, context, None)?;
                self.cause(state.valid, query_no_verdict(cause))?;
                Ok(execution::Reference::Ready(state))
            }
            Err(cause) => {
                let empty = self.empty_context.clone();
                let state = self.effect(Class::Undefined, node, keyword, value, &empty, None)?;
                let (_, code, message) = SchemaSpace::query_diagnostic(cause);
                self.undefined_cause(state.valid, code, message);
                Ok(execution::Reference::Ready(state))
            }
        }
    }
    fn pattern_atom(
        &mut self,
        class: Class,
        node: usize,
        keyword: &str,
        value: JsonRef<'_>,
    ) -> Result<Formula, NoVerdict> {
        // Linear matching borrows UTF-8 directly. Only an unknown match needs an
        // exact text key; reserve its allowance before decoding or retaining it.
        let units = self.units(value)?;
        let empty = self.empty_context.clone();
        self.atom(
            class,
            node,
            keyword.into(),
            Subject::Text(units),
            &empty,
            None,
        )
    }
    fn pattern(
        &mut self,
        node: usize,
        keyword: &str,
        pattern: JsonRef<'_>,
        value: JsonRef<'_>,
        _context: &Context,
    ) -> Result<Formula, NoVerdict> {
        if pattern.as_str().is_none() {
            let (code, message) = if pattern.kind() == JsonKind::String {
                (
                    "lone-surrogate-pattern",
                    "the pattern matcher cannot interpret an unpaired UTF-16 code unit in the regular expression",
                )
            } else {
                (
                    "invalid-pattern-operand",
                    "the pattern operand must be a string",
                )
            };
            let formula = self.pattern_atom(Class::Inability, node, keyword, value)?;
            self.cause(
                formula,
                no_verdict(NoVerdictReason::UnsupportedCapability, code, message),
            )?;
            return Ok(formula);
        }
        let key = backend::occurrence(pattern);
        let index = if let Some(index) = self.patterns.find(&key, 2, &mut self.graph)? {
            index
        } else {
            let program = self.plan.patterns.get(&key).ok_or_else(|| {
                no_verdict(
                    NoVerdictReason::EvaluatorFailure,
                    "unprepared-pattern-program",
                    "the original pattern operand has no prepared interpretation",
                )
            })?;
            let compiled = patterns::Search::new(program, &mut self.graph)?;
            let index = self.patterns.len();
            self.patterns.push(key, compiled, 2, &mut self.graph)?;
            index
        };
        match self.patterns.value_mut(index).evaluate(
            value.as_str().as_deref(),
            self.plan.limits.pattern_search_work_units,
            &mut self.graph,
        )? {
            patterns::ResultKind::Matched(matched) => Ok(if matched { TRUE } else { FALSE }),
            patterns::ResultKind::Invalid(message) => {
                let formula = self.pattern_atom(Class::Undefined, node, keyword, value)?;
                self.undefined_cause(formula, "invalid-pattern", message);
                Ok(formula)
            }
            patterns::ResultKind::Unsupported(why) => {
                let formula = self.pattern_atom(Class::Inability, node, keyword, value)?;
                self.cause(formula, super::unsupported_pattern(why, "pattern"))?;
                Ok(formula)
            }
            patterns::ResultKind::Unpaired => {
                let formula = self.pattern_atom(Class::Inability, node, keyword, value)?;
                self.cause(
                    formula,
                    no_verdict(
                        NoVerdictReason::UnsupportedCapability,
                        "lone-surrogate-instance",
                        "the pattern matcher cannot interpret an unpaired UTF-16 code unit",
                    ),
                )?;
                Ok(formula)
            }
        }
    }
    fn named<'v>(
        &mut self,
        object: JsonRef<'v>,
        name: JsonRef<'_>,
    ) -> Result<Option<JsonRef<'v>>, NoVerdict> {
        if let Some(name) = name.as_str() {
            return Ok(object.get(&name));
        }
        let exact = name.as_string().expect("member name");
        for member in object.members().into_iter().flatten() {
            self.graph.tick()?;
            if member.name.as_string().expect("member name") == exact {
                return Ok(Some(member.value));
            }
        }
        Ok(None)
    }
    fn origin(
        plan: &Plan,
        atom: &Atom,
        graph: &mut Graph<'_>,
    ) -> Result<Option<SchemaOrigin>, NoVerdict> {
        if atom.node == usize::MAX {
            return Ok(None);
        }
        let node = plan.environment.space().node(atom.node);
        let source = plan.environment.space().source(node.source);
        let location_keyword = if atom.keyword.starts_with("patternProperties/") {
            "patternProperties"
        } else {
            &atom.keyword
        };
        let overhead = source
            .uri
            .as_ref()
            .map_or(0, String::len)
            .saturating_add(location_keyword.len().saturating_mul(2));
        let Some(remaining) = (64usize * 1024).checked_sub(overhead) else {
            return Ok(None);
        };
        // Measure before materializing a potentially enormous original pointer.
        graph.work(64 * 1024)?;
        let Some(pointer_bytes) = backend::location_pointer_size(node.value.view(), remaining / 2)
        else {
            return Ok(None);
        };
        graph.charge(
            pointer_bytes
                .saturating_add(overhead)
                .saturating_mul(16)
                .saturating_add(1024),
        )?;
        let original = plan.environment.space().location(atom.node);
        let bytes = original.pointer.utf16_units().count().saturating_mul(2)
            + original.resource.as_ref().map_or(0, String::len)
            + location_keyword.len().saturating_mul(2);
        if bytes > 64 * 1024 {
            return Ok(None);
        }
        let mut pointer = Vec::with_capacity(bytes.saturating_add(32));
        pointer.extend(original.pointer.utf16_units());
        if atom.keyword == "pattern"
            || matches!(
                atom.keyword.as_str(),
                "$id" | "$ref" | "$dynamicRef" | "$recursiveRef"
            )
        {
            pointer.push(b'/' as u16);
            pointer.extend(atom.keyword.encode_utf16());
        } else if atom.keyword.starts_with("patternProperties/") {
            // Locate the original keyword without echoing authored regex text.
            pointer.extend("/patternProperties".encode_utf16());
        }
        Ok(Pointer::from_utf16(&pointer)
            .ok()
            .map(|pointer| SchemaOrigin::new(original.resource, pointer)))
    }
    fn conclude(
        &mut self,
        formula: Formula,
        unavailable: &mut Option<String>,
    ) -> Result<ValueOutcome, NoVerdict> {
        if formula == TRUE {
            return Ok(ValueOutcome::Satisfies);
        }
        if formula == FALSE {
            self.graph.work(FAILURE_MESSAGE.len())?;
            self.graph.charge(FAILURE_MESSAGE.len())?;
            return Ok(verdict_only_failure());
        }
        let yes = self.graph.witness(formula)?;
        let negated = self.graph.not(formula)?;
        let no = self.graph.witness(negated)?;
        let support = self.graph.support(formula)?;
        if yes == TRUE && no == TRUE {
            let mut undefined = support
                .iter()
                .map(|&i| &self.atoms[i as usize])
                .filter(|a| matches!(a.class, Class::Undefined | Class::PrivateUndefined));
            let first = undefined
                .next()
                .expect("dependence needs an undefined choice");
            let atom = std::iter::once(first)
                .chain(undefined)
                .find(|atom| matches!(atom.cause, Some(Cause::Undefined { .. })))
                .unwrap_or(first);
            let mut detail = match &atom.cause {
                Some(Cause::Undefined { code, message }) => UndefinedResult::new(*code, *message),
                _ => UndefinedResult::new(
                    "semantic-dependence",
                    "the value's validity depends on a known undefined schema result",
                ),
            };
            detail.location = Self::origin(self.plan, atom, &mut self.graph)?;
            return Ok(ValueOutcome::Undefined { detail });
        }
        let atom = support
            .iter()
            .map(|&i| &self.atoms[i as usize])
            .find(|a| a.class == Class::Inability)
            .or_else(|| {
                support
                    .iter()
                    .map(|&i| &self.atoms[i as usize])
                    .find(|a| a.class == Class::External)
            });
        let (reason, code, message) = match atom.map(|a| a.class) {
            Some(Class::External) => (
                NoVerdictReason::ResourceUnavailable,
                "resource-unavailable",
                "the value is not settled without external schema content",
            ),
            _ => (
                NoVerdictReason::UnsupportedCapability,
                "semantic-analysis-inconclusive",
                "the evaluator has not established the value's result",
            ),
        };
        if reason == NoVerdictReason::ResourceUnavailable
            && let Some(uri) = atom.and_then(|a| a.uri.as_ref())
        {
            self.graph.charge(uri.len().saturating_add(32))?;
            *unavailable = Some(uri.clone());
        }
        let mut detail = match atom.and_then(|atom| atom.cause.as_ref()) {
            Some(Cause::NoVerdict(detail)) => detail.clone(),
            _ => no_verdict(reason, code, message),
        };
        detail.location = match atom {
            Some(atom) => Self::origin(self.plan, atom, &mut self.graph)?,
            None => None,
        };
        // Keep missing identity and predicate metadata separate from source
        // origins; diagnostic formatting never needs to echo their text.
        if let Some(atom) = atom {
            let _ = (&atom.uri, &atom.keyword);
        }
        Ok(ValueOutcome::NoVerdict { detail })
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn certification_includes_every_evaluated_annotation() {
        let control = std::sync::atomic::AtomicBool::new(false);
        let mut graph = Graph::new(1 << 20, None, 32, &control);
        let (id, cut) = graph.variable(Class::Inability).unwrap();
        let cuts = HashSet::from([id]);
        let mut state = State::truth(TRUE);
        assert!(state.independent(&mut graph, &cuts).unwrap());
        state.properties.insert(vec![b'x' as u16], cut);
        assert!(!state.independent(&mut graph, &cuts).unwrap());
        state.properties.clear();
        state.items.insert(0, cut);
        assert!(!state.independent(&mut graph, &cuts).unwrap());
        state.items.insert(0, FALSE);
        assert!(state.independent(&mut graph, &cuts).unwrap());
        state.valid = cut;
        assert!(!state.independent(&mut graph, &cuts).unwrap());
    }

    fn original_plan(schema: &str, resources: &[(&str, &str)], limits: Limits) -> Plan {
        let document = Document::parse(format!(
            r#"{{"openbindings":"0.2.0","operations":{{"op":{{"input":{schema}}}}}}}"#
        ))
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
        let external = ExternalSchemas::new(resources.iter().map(|(uri, schema)| ExternalSchema {
            uri: (*uri).into(),
            document: JsonValue::parse(schema).unwrap(),
        }))
        .unwrap();
        let preparation = PreparationLimits::default();
        let control = std::sync::atomic::AtomicBool::new(false);
        let environment = document
            .operation("op")
            .unwrap()
            .input()
            .unwrap()
            .environment(&external, &preparation, &control)
            .unwrap();
        openbindings_internal_schema::preparation::Attempt::run(
            preparation.max_sdk_work_units,
            preparation.max_sdk_reservation_bytes,
            &control,
            |attempt| Plan::new(environment, limits, preparation, attempt),
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn prepared_query_keeps_long_uri_work_out_of_retained_evaluations() {
        let uri = format!("https://example.test/{}", "q".repeat(10_000));
        let schema = serde_json::json!({"$ref": uri}).to_string();
        let plan = original_plan(
            &schema,
            &[(&uri, "true")],
            Limits {
                evaluation_sdk_work_units: Some(128),
                ..Limits::default()
            },
        );
        let value = JsonValue::parse("1").unwrap();
        let control = std::sync::atomic::AtomicBool::new(false);
        for _ in 0..3 {
            assert!(matches!(
                plan.evaluate(&value, Detail::Outcome, &control),
                ValueOutcome::Satisfies
            ));
        }
        assert!(
            matches!(plan.evaluate(&value, Detail::Outcome, &std::sync::atomic::AtomicBool::new(true)),
            ValueOutcome::NoVerdict { detail } if detail.reason == NoVerdictReason::Cancelled)
        );
        assert!(matches!(
            plan.evaluate(&value, Detail::Outcome, &control),
            ValueOutcome::Satisfies
        ));
    }

    #[test]
    fn prepared_simple_patterns_do_not_repeat_parser_work() {
        let plan = original_plan(
            r#"{"pattern":"^a+$"}"#,
            &[],
            Limits {
                ..Limits::default()
            },
        );
        let control = std::sync::atomic::AtomicBool::new(false);
        for _ in 0..3 {
            for (text, valid) in [(r#""aa""#, true), (r#""b""#, false), ("null", true)] {
                let outcome =
                    plan.evaluate(&JsonValue::parse(text).unwrap(), Detail::Outcome, &control);
                assert!(
                    if valid {
                        matches!(outcome, ValueOutcome::Satisfies)
                    } else {
                        matches!(outcome, ValueOutcome::Fails { .. })
                    },
                    "{outcome:?}"
                );
            }
        }
        assert!(
            matches!(plan.evaluate(&JsonValue::parse(r#""a""#).unwrap(), Detail::Outcome, &std::sync::atomic::AtomicBool::new(true)), ValueOutcome::NoVerdict { detail } if detail.reason == NoVerdictReason::Cancelled)
        );
        assert!(matches!(
            plan.evaluate(
                &JsonValue::parse(r#""a""#).unwrap(),
                Detail::Outcome,
                &control
            ),
            ValueOutcome::Satisfies
        ));
    }

    #[test]
    fn prepared_counts_remove_schema_parsing_from_repeated_calls() {
        // Each exact count token costs over 2,000 work units to parse under the
        // original schedule. The prepared calls below have only 128 units.
        let hundred = format!("1e{}2", "0".repeat(253));
        let zero = format!("0.{}", "0".repeat(254));
        let control = std::sync::atomic::AtomicBool::new(false);
        for (schema, value) in [
            (format!(r#"{{"maxLength":{hundred}}}"#), r#""x""#),
            (format!(r#"{{"maxItems":{hundred}}}"#), "[1]"),
            (format!(r#"{{"maxProperties":{hundred}}}"#), r#"{"x":1}"#),
            (
                format!(r#"{{"contains":false,"minContains":{zero},"maxContains":{zero}}}"#),
                "[]",
            ),
        ] {
            let plan = original_plan(
                &schema,
                &[],
                Limits {
                    evaluation_sdk_work_units: Some(128),
                    ..Limits::default()
                },
            );
            let value = JsonValue::parse(value).unwrap();
            std::thread::scope(|threads| {
                for _ in 0..3 {
                    threads.spawn(|| {
                        assert!(matches!(
                            plan.evaluate(&value, Detail::Outcome, &control),
                            ValueOutcome::Satisfies
                        ));
                    });
                }
            });
            let stopped = std::sync::atomic::AtomicBool::new(true);
            assert!(
                matches!(plan.evaluate(&value, Detail::Outcome, &stopped), ValueOutcome::NoVerdict { detail } if detail.reason == NoVerdictReason::Cancelled)
            );
            assert!(matches!(
                plan.evaluate(&value, Detail::Explain, &control),
                ValueOutcome::Satisfies
            ));
        }
    }

    #[test]
    fn prepared_operand_fallback_preserves_large_unused_and_reached_counts() {
        let control = std::sync::atomic::AtomicBool::new(false);
        let giant = "1".repeat(3_000_000);
        for keyword in ["minimum", "maxLength"] {
            let schema = format!(r#"{{"properties":{{"unused":{{"{keyword}":{giant}}}}}}}"#);
            let plan = original_plan(&schema, &[], Limits::default());
            assert!(matches!(
                plan.evaluate(&JsonValue::parse("{}").unwrap(), Detail::Outcome, &control),
                ValueOutcome::Satisfies
            ));
        }
        let schema = format!(r#"{{"minContains":{giant}}}"#);
        let plan = original_plan(&schema, &[], Limits::default());
        assert!(matches!(
            plan.evaluate(&JsonValue::parse("[]").unwrap(), Detail::Outcome, &control),
            ValueOutcome::Satisfies
        ));

        // One byte over the eager-token policy remains a real assertion.
        let bound = format!("1e{}0", "0".repeat(254));
        let plan = original_plan(
            &format!(r#"{{"maxItems":{bound}}}"#),
            &[],
            Limits::default(),
        );
        let outcome = plan.evaluate(
            &JsonValue::parse("[1,2]").unwrap(),
            Detail::Outcome,
            &control,
        );
        assert!(matches!(outcome, ValueOutcome::Fails { .. }), "{outcome:?}");

        // Exhausting the node-record policy must not drop the later predicate.
        let children = std::iter::repeat_n(r#"{"maxItems":3}"#, 1_024)
            .chain(std::iter::once(r#"{"maxItems":0}"#))
            .collect::<Vec<_>>()
            .join(",");
        let plan = original_plan(
            &format!(r#"{{"allOf":[{children}]}}"#),
            &[],
            Limits::default(),
        );
        let outcome = plan.evaluate(&JsonValue::parse("[1]").unwrap(), Detail::Outcome, &control);
        assert!(matches!(outcome, ValueOutcome::Fails { .. }), "{outcome:?}");
    }

    #[test]
    fn prepared_operand_aggregate_fallback_and_comparison_costs_remain_real() {
        let hundred = format!("1e{}2", "0".repeat(253));
        let zero = format!("0.{}", "0".repeat(254));
        let children = std::iter::repeat_n(format!(r#"{{"maxItems":{hundred}}}"#), 256)
            .chain(std::iter::once(format!(r#"{{"maxItems":{zero}}}"#)))
            .collect::<Vec<_>>()
            .join(",");
        let plan = original_plan(
            &format!(r#"{{"allOf":[{children}]}}"#),
            &[],
            Limits::default(),
        );
        let control = std::sync::atomic::AtomicBool::new(false);
        let outcome = plan.evaluate(&JsonValue::parse("[1]").unwrap(), Detail::Outcome, &control);
        assert!(matches!(outcome, ValueOutcome::Fails { .. }), "{outcome:?}");

        // This token is cached, but comparing its exponent still needs the
        // schema-dependent magnitude allowance. A tiny work cap cannot fund it.
        let source = format!(r#"{{"minimum":1e{}}}"#, "9".repeat(200));
        let value = JsonValue::parse("1").unwrap();
        let plan = original_plan(
            &source,
            &[],
            Limits {
                evaluation_sdk_work_units: Some(128),
                ..Limits::default()
            },
        );
        assert!(
            matches!(plan.evaluate(&value, Detail::Outcome, &control), ValueOutcome::NoVerdict { detail } if detail.reason == NoVerdictReason::LimitExceeded)
        );
        let funded = original_plan(&source, &[], Limits::default());
        assert!(matches!(
            funded.evaluate(&value, Detail::Outcome, &control),
            ValueOutcome::Fails { .. }
        ));
    }

    #[test]
    fn reference_free_composites_preserve_annotations_and_equal_subject_effects() {
        let control = std::sync::atomic::AtomicBool::new(false);
        for (schema, text, expected) in [
            (
                r#"{"allOf":[{"properties":{"a":true}},{"properties":{"b":true}}],"unevaluatedProperties":false}"#,
                r#"{"a":1,"b":2}"#,
                "S",
            ),
            (
                r#"{"anyOf":[{"properties":{"a":true}},{"properties":{"b":true}}],"unevaluatedProperties":false}"#,
                r#"{"a":1,"c":2}"#,
                "F",
            ),
            (
                r#"{"contains":{"allOf":[{"pattern":"["}]},"minContains":1,"maxContains":1}"#,
                r#"["x","x"]"#,
                "F",
            ),
            (
                r#"{"contains":{"anyOf":[{"pattern":"["}]},"minContains":1,"maxContains":1}"#,
                r#"["x","y"]"#,
                "U",
            ),
        ] {
            let plan = original_plan(schema, &[], Limits::default());
            let value = JsonValue::parse(text).unwrap();
            for detail in [Detail::Outcome, Detail::Explain] {
                let outcome = plan.evaluate(&value, detail, &control);
                let label = match &outcome {
                    ValueOutcome::Satisfies => "S",
                    ValueOutcome::Fails { .. } => "F",
                    ValueOutcome::Undefined { .. } => "U",
                    ValueOutcome::NoVerdict { .. } => "N",
                };
                assert_eq!(label, expected, "{schema}/{text}: {outcome:?}");
            }
        }
    }

    #[test]
    fn reference_free_large_composites_stream_with_bounded_frame_storage() {
        let control = std::sync::atomic::AtomicBool::new(false);
        for branches in [6, 29] {
            let source = format!(
                r#"{{"type":"array","items":{{"allOf":[{}]}}}}"#,
                vec![r#"{"minimum":0}"#; branches].join(",")
            );
            let plan = original_plan(
                &source,
                &[],
                Limits {
                    evaluation_sdk_reservation_bytes: 32 * 1024,
                    evaluation_sdk_work_units: Some(1_000_000_000),
                    ..Limits::default()
                },
            );
            let value = JsonValue::parse(format!("[{}0]", "1,".repeat(4095))).unwrap();
            let measured =
                plan.evaluate_pass(&value, &control, None, &mut None, plan.allowance(), false);
            assert!(matches!(measured.outcome, ValueOutcome::Satisfies));
            for detail in [Detail::Outcome, Detail::Explain] {
                let outcome = plan.evaluate(&value, detail, &control);
                assert!(
                    matches!(outcome, ValueOutcome::Satisfies),
                    "{branches}: {outcome:?}"
                );
            }
        }
    }

    #[test]
    fn ordinary_large_containers_keep_no_unused_annotation_or_leaf_states() {
        let control = std::sync::atomic::AtomicBool::new(false);
        let array = original_plan(
            r#"{"type":"array","items":{"type":"integer","minimum":0}}"#,
            &[],
            Limits::default(),
        );
        let valid = serde_json::Value::Array((0..20_000).map(serde_json::Value::from).collect());
        let value = JsonValue::parse(valid.to_string()).unwrap();
        let outcome = array.evaluate(&value, Detail::Outcome, &control);
        assert!(matches!(outcome, ValueOutcome::Satisfies), "{outcome:?}");
        let mut invalid = valid;
        invalid[19_999] = serde_json::Value::from(-1);
        let outcome = array.evaluate(
            &JsonValue::parse(invalid.to_string()).unwrap(),
            Detail::Outcome,
            &control,
        );
        assert!(matches!(outcome, ValueOutcome::Fails { .. }), "{outcome:?}");

        let object = original_plan(
            r#"{"type":"object","additionalProperties":{"type":"integer"}}"#,
            &[],
            Limits::default(),
        );
        let fields: serde_json::Map<String, serde_json::Value> = (0..50_000)
            .map(|i| (format!("key{i}"), serde_json::Value::from(i)))
            .collect();
        let value = JsonValue::parse(serde_json::Value::Object(fields).to_string()).unwrap();
        let outcome = object.evaluate(&value, Detail::Outcome, &control);
        assert!(matches!(outcome, ValueOutcome::Satisfies), "{outcome:?}");
    }

    #[test]
    fn annotation_demand_preserves_local_selection_counts_and_consumers() {
        let control = std::sync::atomic::AtomicBool::new(false);
        for (schema, value, valid) in [
            (
                r#"{"patternProperties":{"^a":{"type":"integer"}},"additionalProperties":false}"#,
                r#"{"a":1}"#,
                true,
            ),
            (
                r#"{"patternProperties":{"^a":{"type":"integer"}},"additionalProperties":false}"#,
                r#"{"b":1}"#,
                false,
            ),
            (
                r#"{"contains":{"const":1},"minContains":2,"maxContains":2}"#,
                "[1,2,1]",
                true,
            ),
            (
                r#"{"contains":{"const":1},"minContains":2,"maxContains":2}"#,
                "[1,2,2]",
                false,
            ),
            (
                r#"{"allOf":[{"properties":{"a":true}}],"unevaluatedProperties":false}"#,
                r#"{"a":1}"#,
                true,
            ),
            (
                r#"{"allOf":[{"properties":{"a":true}}],"unevaluatedProperties":false}"#,
                r#"{"a":1,"b":2}"#,
                false,
            ),
            (
                r#"{"allOf":[{"contains":{"const":1}}],"unevaluatedItems":false}"#,
                "[1,1]",
                true,
            ),
            (
                r#"{"allOf":[{"contains":{"const":1}}],"unevaluatedItems":false}"#,
                "[1,2]",
                false,
            ),
        ] {
            let plan = original_plan(schema, &[], Limits::default());
            let outcome =
                plan.evaluate(&JsonValue::parse(value).unwrap(), Detail::Outcome, &control);
            assert!(
                if valid {
                    matches!(outcome, ValueOutcome::Satisfies)
                } else {
                    matches!(outcome, ValueOutcome::Fails { .. })
                },
                "{schema} {value}: {outcome:?}"
            );
        }
    }

    #[test]
    fn empty_custom_applicators_are_not_classified_as_leaves() {
        let meta = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true},"type":"object"}"#;
        let control = std::sync::atomic::AtomicBool::new(false);
        for (keyword, valid) in [("anyOf", false), ("oneOf", false), ("allOf", true)] {
            let consumer =
                serde_json::json!({"$schema":"https://fixture.test/meta",keyword:[]}).to_string();
            let plan = original_plan(
                r#"{"$ref":"https://fixture.test/schema"}"#,
                &[
                    ("https://fixture.test/meta", meta),
                    ("https://fixture.test/schema", &consumer),
                ],
                Limits::default(),
            );
            for value in ["null", "false", "0", r#""x""#, "[]", "{}"] {
                let outcome =
                    plan.evaluate(&JsonValue::parse(value).unwrap(), Detail::Outcome, &control);
                assert!(
                    if valid {
                        matches!(outcome, ValueOutcome::Satisfies)
                    } else {
                        matches!(outcome, ValueOutcome::Fails { .. })
                    },
                    "{keyword} {value}: {outcome:?}"
                );
            }
        }
    }

    #[test]
    fn recursive_support_keeps_foreign_leaf_absence_without_leaf_memo() {
        let control = std::sync::atomic::AtomicBool::new(false);
        for dialect in [
            "https://json-schema.org/draft/2019-09/schema",
            "https://json-schema.org/draft/2020-12/schema",
        ] {
            let resource = serde_json::json!({
                "$id":"https://compact.test/A",
                "allOf":[{"$ref":"#"},{"$id":"leaf","$schema":dialect,"type":"object"}]
            })
            .to_string();
            let plan = original_plan(
                r#"{"allOf":[{"$ref":"https://compact.test/A"}],"unevaluatedProperties":false}"#,
                &[("https://compact.test/A", &resource)],
                Limits::default(),
            );
            let outcome = plan.evaluate(
                &JsonValue::parse(r#"{"a":1}"#).unwrap(),
                Detail::Outcome,
                &control,
            );
            assert!(
                matches!(outcome, ValueOutcome::Fails { .. }),
                "{dialect}: {outcome:?}"
            );
        }
    }

    #[test]
    fn prepared_pattern_readings_keep_local_outcomes_and_call_owned_vm_state() {
        let plan = original_plan(
            r#"{"patternProperties":{"^(a|b)+$":{"type":"integer"}},"additionalProperties":false}"#,
            &[],
            Limits::default(),
        );
        std::thread::scope(|scope| {
            for (text, valid) in [
                (r#"{"ab":1}"#, true),
                (r#"{"ab":false}"#, false),
                (r#"{"c":1}"#, false),
            ] {
                let plan = &plan;
                scope.spawn(move || {
                    let value = JsonValue::parse(text).unwrap();
                    let control = std::sync::atomic::AtomicBool::new(false);
                    for _ in 0..3 {
                        let outcome = plan.evaluate(&value, Detail::Outcome, &control);
                        assert!(
                            if valid {
                                matches!(outcome, ValueOutcome::Satisfies)
                            } else {
                                matches!(outcome, ValueOutcome::Fails { .. })
                            },
                            "{outcome:?}"
                        );
                    }
                });
            }
        });
        for (pattern, undefined) in [("[", true), (r"\p{Cs}", false)] {
            let schema = serde_json::json!({"pattern":pattern}).to_string();
            let plan = original_plan(&schema, &[], Limits::default());
            let control = std::sync::atomic::AtomicBool::new(false);
            let outcome = plan.evaluate(
                &JsonValue::parse(r#""aa""#).unwrap(),
                Detail::Outcome,
                &control,
            );
            assert!(if undefined {
                matches!(outcome, ValueOutcome::Undefined { .. })
            } else {
                matches!(outcome, ValueOutcome::NoVerdict { detail } if detail.reason == NoVerdictReason::UnsupportedCapability)
            });
            assert!(matches!(
                plan.evaluate(&JsonValue::parse("1").unwrap(), Detail::Outcome, &control),
                ValueOutcome::Satisfies
            ));
            let plan = original_plan(
                &serde_json::json!({"anyOf":[{"pattern":pattern},true]}).to_string(),
                &[],
                Limits::default(),
            );
            assert!(matches!(
                plan.evaluate(
                    &JsonValue::parse(r#""aa""#).unwrap(),
                    Detail::Outcome,
                    &control
                ),
                ValueOutcome::Satisfies
            ));
        }
    }

    #[test]
    fn prepared_queries_preserve_original_bases_and_typed_missing_outcomes() {
        let plan = original_plan(
            r#"{"anyOf":[{"$ref":"https://example.test/a/entry"},{"$ref":"https://example.test/b/entry"}]}"#,
            &[
                ("https://example.test/a/entry", r#"{"$ref":"child"}"#),
                ("https://example.test/b/entry", r#"{"$ref":"child"}"#),
                ("https://example.test/a/child", r#"{"type":"string"}"#),
                ("https://example.test/b/child", r#"{"type":"integer"}"#),
            ],
            Limits::default(),
        );
        let control = std::sync::atomic::AtomicBool::new(false);
        for (text, valid) in [(r#""a""#, true), ("1", true), ("false", false)] {
            let result = plan.evaluate(&JsonValue::parse(text).unwrap(), Detail::Outcome, &control);
            assert!(
                if valid {
                    matches!(result, ValueOutcome::Satisfies)
                } else {
                    matches!(result, ValueOutcome::Fails { .. })
                },
                "{result:?}"
            );
        }
        let missing = r#"{"$ref":"https://example.test/missing"}"#;
        let plan = original_plan(missing, &[], Limits::default());
        assert!(
            matches!(plan.evaluate(&JsonValue::parse("1").unwrap(), Detail::Outcome, &control),
            ValueOutcome::NoVerdict { detail } if detail.reason == NoVerdictReason::ResourceUnavailable)
        );
        let independent = original_plan(
            &format!(r#"{{"anyOf":[true,{missing}]}}"#),
            &[],
            Limits::default(),
        );
        assert!(matches!(
            independent.evaluate(&JsonValue::parse("1").unwrap(), Detail::Outcome, &control),
            ValueOutcome::Satisfies
        ));
    }
}
