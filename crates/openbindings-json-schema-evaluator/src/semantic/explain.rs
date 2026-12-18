//! Bounded evidence from the original interpreter, collected only after failure.
use super::*;

// Bound retained assertions independently of the caller's work/storage allowance.
// Problems nested in alternatives count toward the same cap.
pub(super) const MAX_EXPLANATION_PROBLEMS: usize = 100;
// The deepest list of alternatives' problems below the outcome's own list. Each
// level nests four containers, so a serialized outcome nests at most 125,
// within the 128 that `JsonValue::from_serializable` admits.
pub(super) const MAX_ALTERNATIVE_DEPTH: usize = 30;

#[derive(Clone)]
pub(super) struct WitnessSeed {
    schema: usize,
    keyword: Option<&'static str>,
    instance: usize,
    evidence: Evidence,
}
impl WitnessSeed {
    fn member(&self) -> Option<usize> {
        match self.evidence {
            Evidence::Member(member) => Some(member),
            _ => None,
        }
    }
}
// One assertion at one occurrence is one problem, whatever its alternatives
// established under another dynamic scope.
impl PartialEq for WitnessSeed {
    fn eq(&self, other: &Self) -> bool {
        (self.schema, self.keyword, self.instance, self.member())
            == (other.schema, other.keyword, other.instance, other.member())
    }
}

// What a seed knows beyond its location.
#[derive(Clone)]
enum Evidence {
    Located,
    // Original required-array member, including dependencies.
    Member(usize),
    // What the alternatives of a failed anyOf or oneOf established.
    Alternatives(Arc<Alternatives>),
}

pub(super) enum Alternatives {
    // Every alternative failed: each one's evidence, in the schema's order.
    Failed {
        branches: Vec<Option<Arc<Witnesses>>>,
        with_evidence: usize,
    },
    // More than one oneOf alternative was satisfied: their indexes.
    Matched(Vec<usize>),
}
// Failed alternatives can nest as deeply as the evaluated value. Release them
// from a heap list, so dropping never recurses once per level.
impl Drop for Alternatives {
    fn drop(&mut self) {
        let Self::Failed { branches, .. } = self else {
            return;
        };
        let mut pending = std::mem::take(branches);
        while let Some(branch) = pending.pop() {
            let Some(witnesses) = branch.and_then(Arc::into_inner) else {
                continue;
            };
            for seed in witnesses.seeds {
                if let Evidence::Alternatives(nested) = seed.evidence
                    && let Some(mut nested) = Arc::into_inner(nested)
                    && let Self::Failed { branches, .. } = &mut nested
                {
                    pending.append(branches);
                }
            }
        }
    }
}

// What each alternative of one anyOf or oneOf established, collected only
// while explaining. Its storage is reserved once for every alternative and
// released when the applicator completes; a failure keeps what it needs.
#[derive(Default)]
pub(super) struct Observations {
    entries: Vec<Observed>,
    reserved: usize,
}
enum Observed {
    Failed(Option<Arc<Witnesses>>),
    Satisfied,
    Unsettled,
}

#[derive(Clone)]
pub(super) struct Witnesses {
    seeds: Vec<WitnessSeed>,
    complete: bool,
}

impl Witnesses {
    pub(super) fn valid_for(&self, valid: Formula) -> bool {
        self.seeds.len() <= MAX_EXPLANATION_PROBLEMS
            && (self.seeds.is_empty() || valid == FALSE)
            && (!self.seeds.is_empty() || !self.complete)
    }
}

fn witnesses<'a>(
    state: &'a mut State,
    graph: &mut Graph<'_>,
) -> Result<&'a mut Witnesses, NoVerdict> {
    let shared = state
        .witness
        .as_ref()
        .is_some_and(|v| Arc::strong_count(v) > 1);
    if state.witness.is_none() || shared {
        let count = state.witness.as_ref().map_or(0, |v| v.seeds.len());
        graph.work(count + 1)?;
        graph.charge(
            size_of::<Witnesses>() + 2 * size_of::<usize>() + count * size_of::<WitnessSeed>(),
        )?;
    }
    let evidence = state.witness.get_or_insert_with(|| {
        Arc::new(Witnesses {
            seeds: Vec::new(),
            complete: true,
        })
    });
    Ok(Arc::make_mut(evidence))
}

impl Run<'_> {
    pub(super) fn explanation_full(&mut self, state: &mut State) -> Result<bool, NoVerdict> {
        if !state
            .witness
            .as_ref()
            .is_some_and(|witness| witness.seeds.len() == MAX_EXPLANATION_PROBLEMS)
        {
            return Ok(false);
        }
        self.truncate_explanation(state)
    }

    #[cold]
    fn truncate_explanation(&mut self, state: &mut State) -> Result<bool, NoVerdict> {
        witnesses(state, &mut self.graph)?.complete = false;
        Ok(true)
    }

    #[cold]
    pub(super) fn preserve_failure(&mut self, state: &State, value: JsonRef<'_>) {
        debug_assert!(state.valid == FALSE && self.partial_failure.is_none());
        // Only the root application's evidence is unconditional. A failing
        // child inside anyOf or not cannot establish the root's failure.
        *self.partial_failure = Some(state.witness.as_ref().map_or_else(Vec::new, |witness| {
            self.materialize_explanation(witness, &value.to_owned()).0
        }));
    }

    pub(super) fn uncertain_failure(
        &mut self,
        state: &mut State,
        formula: Formula,
    ) -> Result<(), NoVerdict> {
        if self.record_witnesses && formula > TRUE {
            witnesses(state, &mut self.graph)?.complete = false;
        }
        Ok(())
    }

    pub(super) fn inherit_failure(
        &mut self,
        state: &mut State,
        other: &State,
        applies: Formula,
    ) -> Result<(), NoVerdict> {
        if !self.record_witnesses || applies == FALSE || other.valid == TRUE {
            return Ok(());
        }
        if applies != TRUE || other.valid != FALSE {
            witnesses(state, &mut self.graph)?.complete = false;
            return Ok(());
        }
        let Some(evidence) = &other.witness else {
            witnesses(state, &mut self.graph)?.complete = false;
            return Ok(());
        };
        if state.witness.is_none() {
            state.witness = Some(evidence.clone());
            return Ok(());
        }
        for seed in &evidence.seeds {
            self.retain_failure(state, seed.clone())?;
        }
        if !evidence.complete {
            witnesses(state, &mut self.graph)?.complete = false;
        }
        Ok(())
    }

    fn retain_failure(&mut self, state: &mut State, seed: WitnessSeed) -> Result<(), NoVerdict> {
        let evidence = witnesses(state, &mut self.graph)?;
        self.graph.work(evidence.seeds.len() + 1)?;
        // Repeated references to the same assertion and occurrence are one problem.
        if evidence.seeds.contains(&seed) {
            return Ok(());
        }
        if evidence.seeds.len() == MAX_EXPLANATION_PROBLEMS {
            evidence.complete = false;
            return Ok(());
        }
        let needed = evidence.seeds.len() + 1;
        storage::reserve(&mut evidence.seeds, needed, &mut self.graph)?;
        evidence.seeds.push(seed);
        Ok(())
    }

    pub(super) fn record_failure(
        &mut self,
        state: &mut State,
        schema: usize,
        value: JsonRef<'_>,
        keyword: Option<&'static str>,
    ) -> Result<(), NoVerdict> {
        if !self.record_witnesses {
            return Ok(());
        }
        self.retain_failure(
            state,
            WitnessSeed {
                schema,
                keyword,
                instance: backend::ref_id(value),
                evidence: Evidence::Located,
            },
        )
    }

    // Keep what one of `count` anyOf or oneOf alternatives established. Its
    // evidence was already collected and charged; this holds another handle.
    pub(super) fn observe_alternative(
        &mut self,
        observations: &mut Observations,
        count: usize,
        result: &State,
    ) -> Result<(), NoVerdict> {
        if !self.record_witnesses {
            return Ok(());
        }
        if observations.reserved == 0 {
            let bytes = count
                .checked_mul(size_of::<Observed>())
                .ok_or_else(|| decision::limit("semantic-analysis-memory-limit"))?;
            self.graph.work(1)?;
            self.graph.charge(bytes)?;
            observations.reserved = bytes;
            observations
                .entries
                .try_reserve_exact(count)
                .map_err(|_| decision::limit("semantic-analysis-memory-limit"))?;
        }
        debug_assert!(observations.entries.len() < count);
        observations.entries.push(match result.valid {
            FALSE => Observed::Failed(result.witness.clone()),
            TRUE => Observed::Satisfied,
            _ => Observed::Unsettled,
        });
        Ok(())
    }

    // An applicator that did not fail needs none of what its alternatives
    // established.
    pub(super) fn release_alternatives(&mut self, observations: Observations) {
        if observations.reserved != 0 {
            self.graph.release(observations.reserved);
        }
    }

    // A failed anyOf or oneOf names its applicator, with what its alternatives
    // established: every alternative's failures when none was satisfied, or
    // the satisfied ones when a oneOf had more than one.
    pub(super) fn record_alternatives(
        &mut self,
        state: &mut State,
        schema: usize,
        value: JsonRef<'_>,
        keyword: &'static str,
        observations: Observations,
    ) -> Result<(), NoVerdict> {
        if !self.record_witnesses {
            return Ok(());
        }
        let Observations { entries, reserved } = observations;
        let satisfied = entries
            .iter()
            .filter(|o| matches!(o, Observed::Satisfied))
            .count();
        let settled = !entries.iter().any(|o| matches!(o, Observed::Unsettled));
        self.graph.work(entries.len().saturating_add(1))?;
        let alternatives = if satisfied > 1 {
            let mut indexes = Vec::new();
            storage::reserve(&mut indexes, satisfied, &mut self.graph)?;
            indexes.extend(
                entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| matches!(o, Observed::Satisfied).then_some(i)),
            );
            Some(Alternatives::Matched(indexes))
        } else if satisfied == 0 && settled {
            let mut branches = Vec::new();
            storage::reserve(&mut branches, entries.len(), &mut self.graph)?;
            let mut with_evidence = 0;
            branches.extend(entries.into_iter().map(|o| match o {
                Observed::Failed(witnesses) => {
                    if witnesses
                        .as_ref()
                        .is_some_and(|branch| !branch.seeds.is_empty())
                    {
                        with_evidence += 1;
                    }
                    witnesses
                }
                _ => unreachable!("every alternative failed"),
            }));
            Some(Alternatives::Failed {
                branches,
                with_evidence,
            })
        } else {
            // Correlated unknown alternatives can fail a oneOf without either
            // reason being established for any one alternative. Like an
            // unavailable alternative beside two satisfied ones, that leaves
            // no established failure unreported.
            None
        };
        self.graph.release(reserved);
        let evidence = match alternatives {
            Some(alternatives) => {
                // The shared allocation holds two counts beside its contents.
                self.graph
                    .charge(size_of::<Alternatives>() + 2 * size_of::<usize>())?;
                Evidence::Alternatives(Arc::new(alternatives))
            }
            None => Evidence::Located,
        };
        self.retain_failure(
            state,
            WitnessSeed {
                schema,
                keyword: Some(keyword),
                instance: backend::ref_id(value),
                evidence,
            },
        )
    }

    pub(super) fn explain_primitives(
        &mut self,
        state: &mut State,
        node: usize,
        schema: &Interpreted<'_>,
        value: JsonRef<'_>,
    ) -> Result<Option<&'static str>, NoVerdict> {
        // The primitive vocabulary is finite. The ordinary visitor keeps only
        // its first failure; this visitor collects without an unbounded buffer.
        let mut failed = [None; 32];
        let mut count = 0;
        let mut complete = true;
        self.visit_primitives(node, schema, value, |valid, keyword| {
            if !valid && !failed.contains(&Some(keyword)) {
                if count < failed.len() {
                    failed[count] = Some(keyword);
                    count += 1;
                } else {
                    complete = false;
                }
            }
        })?;
        for keyword in failed.iter().flatten().copied() {
            if matches!(keyword, "required" | "dependentRequired" | "dependencies") {
                self.explain_required(state, node, schema, value, keyword)?;
            } else {
                self.record_failure(state, node, value, Some(keyword))?;
            }
        }
        if !complete {
            witnesses(state, &mut self.graph)?.complete = false;
        }
        Ok(failed[0])
    }

    fn explain_required(
        &mut self,
        state: &mut State,
        node: usize,
        schema: &Interpreted<'_>,
        value: JsonRef<'_>,
        keyword: &'static str,
    ) -> Result<(), NoVerdict> {
        let operand = schema.get(keyword).expect("failed required operand");
        if keyword == "required" {
            return self.missing_members(state, node, value, keyword, operand);
        }
        for dependency in operand.members().expect("validated dependencies") {
            self.graph.tick()?;
            if dependency.value.kind() == JsonKind::Array
                && self.named(value, dependency.name)?.is_some()
            {
                self.missing_members(state, node, value, keyword, dependency.value)?;
            }
        }
        Ok(())
    }

    fn missing_members(
        &mut self,
        state: &mut State,
        node: usize,
        value: JsonRef<'_>,
        keyword: &'static str,
        operand: JsonRef<'_>,
    ) -> Result<(), NoVerdict> {
        for member in operand.elements().expect("validated required array") {
            self.graph.tick()?;
            if self.named(value, member)?.is_none() {
                self.retain_failure(
                    state,
                    WitnessSeed {
                        schema: node,
                        keyword: Some(keyword),
                        instance: backend::ref_id(value),
                        evidence: Evidence::Member(backend::ref_id(member)),
                    },
                )?;
            }
        }
        Ok(())
    }

    /// The outcome's problems, each failed anyOf or oneOf with its
    /// alternatives' problems. Lists fill breadth first, so shallower detail
    /// is retained before deeper detail. At each level, unions that fit
    /// take their turns before wider unions.
    pub(super) fn materialize_explanation(
        &mut self,
        witnesses: &Witnesses,
        root: &JsonValue,
    ) -> (Vec<ValueProblem>, bool) {
        let (top, complete, exhausted) =
            self.materialize_list(witnesses, root, witnesses.seeds.iter());
        if exhausted || top.alternatives.is_empty() {
            return (top.problems, complete);
        }
        let mut lists = Vec::new();
        if storage::reserve(&mut lists, 1, &mut self.graph).is_err() {
            return (top.problems, false);
        }
        let remaining = MAX_EXPLANATION_PROBLEMS - top.problems.len();
        lists.push(top);
        let mut output = Explanation {
            lists,
            attachments: Vec::new(),
            remaining,
            complete,
        };
        let mut level = 0..1;
        for depth in 1.. {
            if output
                .expand_level(self, root, level.clone(), depth)
                .is_none()
            {
                output.complete = false;
                break;
            }
            level = level.end..output.lists.len();
            if level.is_empty() {
                break;
            }
        }
        output.finish()
    }

    // Choose the deepest collected assertions whenever a branch must be cut.
    // The final list still uses the usual instance and schema ordering.
    fn materialize_branch(
        &mut self,
        branch: &Witnesses,
        root: &JsonValue,
        limit: usize,
    ) -> Result<(List, bool, bool), NoVerdict> {
        if branch.seeds.len() <= limit {
            return Ok(self.materialize_list(branch, root, branch.seeds.iter()));
        }
        let mut ranks = [(std::cmp::Reverse(0usize), 0usize); MAX_EXPLANATION_PROBLEMS];
        let ranks = &mut ranks[..branch.seeds.len()];
        let root_id = backend::ref_id(root.view());
        self.graph.work(ranks.len() * ranks.len())?;
        for (index, seed) in branch.seeds.iter().enumerate() {
            let mut depth = 0;
            let mut node = backend::node(root, seed.instance);
            while let Some(current) = node {
                if backend::ref_id(current) == root_id {
                    break;
                }
                self.graph.tick()?;
                node = backend::parent(current);
                depth += 1;
            }
            ranks[index] = (std::cmp::Reverse(depth), index);
        }
        ranks.sort_unstable();
        let seeds = ranks[..limit]
            .iter()
            .map(|&(_, index)| &branch.seeds[index]);
        Ok(self.materialize_list(branch, root, seeds))
    }

    // One sorted list from the selected evidence, with each
    // problem's failed alternatives beside it.
    // `exhausted` when the allowance ran out before the list was finished.
    fn materialize_list<'a>(
        &mut self,
        witnesses: &Witnesses,
        root: &JsonValue,
        seeds: impl ExactSizeIterator<Item = &'a WitnessSeed> + Clone,
    ) -> (List, bool, bool) {
        let mut list = List::default();
        let count = seeds.len();
        let nested = seeds
            .clone()
            .any(|seed| seed.failed_alternatives().is_some());
        let mut sort_width = 0usize;
        let mut complete = witnesses.complete && count != 0 && count == witnesses.seeds.len();
        let mut exhausted = false;
        for seed in seeds {
            let next = self.materialize(seed, root).and_then(|problem| {
                storage::reserve(&mut list.problems, count, &mut self.graph)?;
                if nested {
                    storage::reserve(&mut list.alternatives, count, &mut self.graph)?;
                }
                Ok(problem)
            });
            match next {
                Ok(Some((problem, width, facts_complete))) => {
                    complete &= facts_complete;
                    sort_width = sort_width.max(width);
                    list.problems.push(problem);
                    if nested {
                        list.alternatives.push(seed.failed_alternatives());
                    }
                }
                Ok(None) => complete = false,
                Err(_) => {
                    complete = false;
                    exhausted = true;
                    break;
                }
            }
        }
        // Charge a conservative comparison bound before sorting. In-place sort
        // needs no scratch allocation and never compares rejected value text.
        let problems = &mut list.problems;
        if problems.len() < 2 {
            return (list, complete, exhausted);
        }
        if self
            .graph
            .work(
                sort_width
                    .saturating_mul(problems.len().saturating_mul(problems.len()))
                    .saturating_mul(8)
                    .saturating_add(1),
            )
            .is_err()
        {
            return (List::default(), false, true);
        }
        let compare = |a: &ValueProblem, b: &ValueProblem| {
            a.instance
                .utf16_units()
                .cmp(b.instance.utf16_units())
                .then_with(|| a.schema.retrieval_uri.cmp(&b.schema.retrieval_uri))
                .then_with(|| {
                    a.schema
                        .pointer
                        .utf16_units()
                        .cmp(b.schema.pointer.utf16_units())
                })
        };
        // At most 100 problems: stable insertion sort needs no scratch storage.
        // Equal locations retain witness order, including the required array.
        // Failed alternatives move with their problems.
        for index in 1..problems.len() {
            let mut at = index;
            while at > 0 && compare(&problems[at - 1], &problems[at]).is_gt() {
                problems.swap(at - 1, at);
                if nested {
                    list.alternatives.swap(at - 1, at);
                }
                at -= 1;
            }
        }
        (list, complete, exhausted)
    }

    pub(super) fn materialize(
        &mut self,
        seed: &WitnessSeed,
        root: &JsonValue,
    ) -> Result<Option<(ValueProblem, usize, bool)>, NoVerdict> {
        let Some(instance) = backend::node(root, seed.instance) else {
            return Ok(None);
        };
        let node = self.plan.environment.space().node(seed.schema);
        let source = self.plan.environment.space().source(node.source);
        // The exact source extents bound all ancestor-name scans and final
        // writing, including UTF-16 decoding and keyword lookup. Include the
        // original retrieval URI's copy; no temporary ancestry is allocated.
        let work = root
            .encoded_len()
            .checked_add(source.value.encoded_len())
            .and_then(|size| size.checked_add(source.uri.as_ref().map_or(0, String::len)))
            .and_then(|size| size.checked_mul(8))
            .and_then(|size| size.checked_add(1))
            .ok_or_else(|| decision::limit("evaluation-work-limit"))?;
        self.graph.work(work)?;
        let schema = if let Some(keyword) = seed.keyword {
            let Some(value) = node.value.view().get(keyword) else {
                return Ok(None);
            };
            value
        } else {
            node.value.view()
        };
        let available = self.graph.remaining().bytes;
        let Some(instance_bytes) = backend::relative_pointer_size(instance, root.view(), available)
        else {
            return Ok(None);
        };
        let Some(schema_bytes) =
            backend::relative_pointer_size(schema, source.value.view(), available)
        else {
            return Ok(None);
        };
        let code = seed.keyword.unwrap_or("falseSchema");
        let message = "value fails this schema assertion";
        let bytes = [
            instance_bytes,
            schema_bytes,
            source.uri.as_ref().map_or(0, String::len),
            code.len(),
            message.len(),
        ]
        .into_iter()
        .try_fold(0usize, usize::checked_add)
        .ok_or_else(|| decision::limit("semantic-analysis-memory-limit"))?;
        self.graph.tick()?;
        self.graph.charge(bytes)?;
        let mut problem = ValueProblem::new(
            backend::relative_pointer(instance, root.view()),
            SchemaOrigin::new(
                source.uri.clone(),
                backend::relative_pointer(schema, source.value.view()),
            ),
            code,
            message,
        );
        let (details, facts_complete) = match &seed.evidence {
            Evidence::Alternatives(alternatives) => match &**alternatives {
                Alternatives::Matched(indexes) => matched_facts(&mut self.graph, indexes)?,
                // Attached once its alternatives' own lists are made.
                Alternatives::Failed { .. } => (None, true),
            },
            _ => {
                let member = seed
                    .member()
                    .and_then(|id| backend::node(&source.value, id));
                schema_facts(&mut self.graph, code, schema, member)?
            }
        };
        problem.details = details;
        self.graph.tick()?;
        Ok(Some((problem, bytes, facts_complete)))
    }
}

// Share slots one per unfinished branch per round. Count branches by size so a
// round only visits the count for branches that finish there. The final partial
// round gives one extra slot to each of the first unfinished branches in schema
// order. The caller handles unions wider than the remaining budget.
fn alternative_limits(branches: &[Option<Arc<Witnesses>>], mut budget: usize) -> (usize, usize) {
    let mut by_size = [0; MAX_EXPLANATION_PROBLEMS + 1];
    let mut active = 0;
    for branch in branches.iter().flatten() {
        if !branch.seeds.is_empty() {
            active += 1;
            by_size[branch.seeds.len()] += 1;
        }
    }
    for (round, finished) in by_size.into_iter().enumerate().skip(1) {
        if active > budget {
            return (round - 1, budget);
        }
        budget -= active;
        active -= finished;
        if active == 0 {
            break;
        }
    }
    (MAX_EXPLANATION_PROBLEMS, 0)
}

impl WitnessSeed {
    fn failed_alternatives(&self) -> Option<Arc<Alternatives>> {
        match &self.evidence {
            Evidence::Alternatives(alternatives)
                if matches!(**alternatives, Alternatives::Failed { .. }) =>
            {
                Some(alternatives.clone())
            }
            _ => None,
        }
    }
}

// A list awaiting its place in the explanation.
#[derive(Default)]
struct List {
    problems: Vec<ValueProblem>,
    // Beside each problem, the failed alternatives it still needs; empty when
    // no problem in the list needs any.
    alternatives: Vec<Option<Arc<Alternatives>>>,
}

struct Explanation {
    lists: Vec<List>,
    attachments: Vec<Attachment>,
    remaining: usize,
    complete: bool,
}

impl Explanation {
    fn expand_level(
        &mut self,
        run: &mut Run<'_>,
        root: &JsonValue,
        level: std::ops::Range<usize>,
        depth: usize,
    ) -> Option<()> {
        // A fitting union gets the same turn it would have if wide unions
        // were skipped. Take any remaining slots for the deferred unions.
        let mut deferred = false;
        for allow_partial in [false, true] {
            for list in level.clone() {
                for problem in 0..self.lists[list].alternatives.len() {
                    let Some(alternatives) = self.lists[list].alternatives[problem].take() else {
                        continue;
                    };
                    let Alternatives::Failed {
                        branches,
                        with_evidence,
                    } = &*alternatives
                    else {
                        continue;
                    };
                    if depth > MAX_ALTERNATIVE_DEPTH || self.remaining == 0 {
                        self.complete = false;
                    } else if !allow_partial && *with_evidence > self.remaining {
                        self.lists[list].alternatives[problem] = Some(alternatives);
                        deferred = true;
                    } else {
                        self.attach(run, root, list, problem, branches, *with_evidence)?;
                    }
                }
            }
            if !deferred {
                break;
            }
        }
        Some(())
    }

    fn attach(
        &mut self,
        run: &mut Run<'_>,
        root: &JsonValue,
        list: usize,
        problem: usize,
        branches: &[Option<Arc<Witnesses>>],
        with_evidence: usize,
    ) -> Option<()> {
        let (branches, per_branch, mut extra) = if with_evidence > self.remaining {
            self.complete = false;
            // Include empty indexes before the last funded branch.
            let mut count = self.remaining;
            if with_evidence != branches.len() {
                let mut needed = self.remaining;
                for (index, branch) in branches.iter().enumerate() {
                    run.graph.tick().ok()?;
                    if branch.as_ref().is_some_and(|b| !b.seeds.is_empty()) {
                        needed -= 1;
                        if needed == 0 {
                            count = index + 1;
                            break;
                        }
                    }
                }
            }
            (&branches[..count], 1, 0)
        } else if with_evidence == self.remaining {
            (branches, 1, 0)
        } else {
            run.graph.work(branches.len()).ok()?;
            let (per_branch, extra) = alternative_limits(branches, self.remaining);
            (branches, per_branch, extra)
        };
        let first = self.lists.len();
        let count = branches.len();
        let mut gathered = Vec::new();
        storage::reserve(&mut self.lists, first + count, &mut run.graph).ok()?;
        let needed = self.attachments.len() + 1;
        storage::reserve(&mut self.attachments, needed, &mut run.graph).ok()?;
        storage::reserve(&mut gathered, count, &mut run.graph).ok()?;
        for branch in branches {
            let (child, complete, exhausted) = match branch {
                Some(branch) => {
                    let mut limit = per_branch;
                    if extra > 0 && branch.seeds.len() > per_branch {
                        limit += 1;
                        extra -= 1;
                    }
                    run.materialize_branch(branch, root, limit).ok()?
                }
                None => (List::default(), false, false),
            };
            if exhausted {
                return None;
            }
            self.complete &= complete;
            self.remaining -= child.problems.len();
            self.lists.push(child);
        }
        self.attachments.push(Attachment {
            list,
            problem,
            first,
            count,
            gathered,
        });
        Some(())
    }

    fn finish(mut self) -> (Vec<ValueProblem>, bool) {
        // An attachment's lists were made with it and their own attachments
        // later, so attaching in reverse completes inner lists first. Each
        // gathering vector already holds room for its lists.
        for attachment in self.attachments.into_iter().rev() {
            let Attachment {
                list,
                problem,
                first,
                count,
                mut gathered,
            } = attachment;
            gathered.extend(
                self.lists[first..first + count]
                    .iter_mut()
                    .map(|list| std::mem::take(&mut list.problems)),
            );
            self.lists[list].problems[problem].details =
                Some(ValueProblemDetails::Alternatives { problems: gathered });
        }
        (std::mem::take(&mut self.lists[0].problems), self.complete)
    }
}

// Where `count` lists starting at `first` go: the alternatives of one problem.
struct Attachment {
    list: usize,
    problem: usize,
    first: usize,
    count: usize,
    gathered: Vec<Vec<ValueProblem>>,
}

// The complete list of satisfied alternatives, or none.
fn matched_facts(
    graph: &mut Graph<'_>,
    indexes: &[usize],
) -> Result<(Option<ValueProblemDetails>, bool), NoVerdict> {
    let bytes = indexes.len().checked_mul(size_of::<usize>());
    if !fact_fits(graph, bytes)? {
        return Ok((None, false));
    }
    let details = ValueProblemDetails::Matched {
        alternatives: indexes.to_vec(),
    };
    Ok((Some(details), true))
}

// Only original schema references enter this function. Facts are materialized
// after failure; the outcome and compiled lanes never read or copy them.
fn schema_facts(
    graph: &mut Graph<'_>,
    keyword: &str,
    operand: JsonRef<'_>,
    member: Option<JsonRef<'_>>,
) -> Result<(Option<ValueProblemDetails>, bool), NoVerdict> {
    let details = match keyword {
        "required" | "dependentRequired" | "dependencies" => {
            fact_string(graph, member.and_then(JsonRef::as_str))?
                .map(|member| ValueProblemDetails::Required { member })
        }
        "type" => {
            let expected = if operand.kind() == JsonKind::Array {
                fact_strings(graph, || operand.elements().unwrap().map(JsonRef::as_str))?
            } else {
                fact_strings(graph, || std::iter::once(operand.as_str()))?
            };
            expected.map(|expected| ValueProblemDetails::Type { expected })
        }
        "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
            fact_text(graph, operand)?.map(|bound| ValueProblemDetails::NumericBound { bound })
        }
        "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties" | "maxProperties" => {
            fact_text(graph, operand)?.map(|bound| ValueProblemDetails::SizeBound { bound })
        }
        "enum" => fact_texts(graph, || operand.elements().expect("validated enum"))?
            .map(|choices| ValueProblemDetails::Enum { choices }),
        _ => return Ok((None, true)),
    };
    let complete = details.is_some();
    Ok((details, complete))
}

fn fact_fits(graph: &mut Graph<'_>, bytes: Option<usize>) -> Result<bool, NoVerdict> {
    let Some(bytes) = bytes.filter(|bytes| *bytes <= graph.remaining().bytes) else {
        return Ok(false);
    };
    graph.charge(bytes)?;
    Ok(true)
}

fn fact_string(
    graph: &mut Graph<'_>,
    text: Option<std::borrow::Cow<'_, str>>,
) -> Result<Option<String>, NoVerdict> {
    let Some(text) = text else {
        // A Rust String cannot preserve an unpaired UTF-16 unit.
        return Ok(None);
    };
    Ok(fact_fits(graph, Some(text.len()))?.then(|| text.into_owned()))
}

// Exact token text, charged by its encoded length before any export or copy.
fn fact_text(graph: &mut Graph<'_>, value: JsonRef<'_>) -> Result<Option<String>, NoVerdict> {
    Ok(fact_fits(graph, Some(value.encoded_len()))?.then(|| value.text().into_owned()))
}

fn fact_texts<'a, I: ExactSizeIterator<Item = JsonRef<'a>>>(
    graph: &mut Graph<'_>,
    values: impl Fn() -> I,
) -> Result<Option<Vec<String>>, NoVerdict> {
    // As fact_strings: charge every token and the vector backing first.
    let bytes = values().try_fold(0usize, |bytes, value| {
        bytes
            .checked_add(size_of::<String>())?
            .checked_add(value.encoded_len())
    });
    if !fact_fits(graph, bytes)? {
        return Ok(None);
    }
    let values = values();
    let mut texts = Vec::with_capacity(values.len());
    for value in values {
        texts.push(value.text().into_owned());
    }
    Ok(Some(texts))
}

fn fact_strings<'a, I: ExactSizeIterator<Item = Option<std::borrow::Cow<'a, str>>>>(
    graph: &mut Graph<'_>,
    texts: impl Fn() -> I,
) -> Result<Option<Vec<String>>, NoVerdict> {
    // Charge all string bytes and the exact vector backing before allocating.
    // Refusal never copies a prefix of an enum or expected-type list.
    let bytes = texts().try_fold(0usize, |bytes, text| {
        bytes
            .checked_add(size_of::<String>())?
            .checked_add(text?.len())
    });
    if !fact_fits(graph, bytes)? {
        return Ok(None);
    }
    let texts = texts();
    let mut values = Vec::with_capacity(texts.len());
    for text in texts {
        values.push(text.expect("preflight checked exact strings").into_owned());
    }
    Ok(Some(values))
}

#[cfg(test)]
mod tests;
