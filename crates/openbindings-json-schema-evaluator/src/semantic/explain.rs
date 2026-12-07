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
    Failed(Vec<Option<Arc<Witnesses>>>),
    // More than one oneOf alternative was satisfied: their indexes.
    Matched(Vec<usize>),
}
// Failed alternatives can nest as deeply as the evaluated value. Release them
// from a heap list, so dropping never recurses once per level.
impl Drop for Alternatives {
    fn drop(&mut self) {
        let Self::Failed(branches) = self else {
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
                    && let Self::Failed(branches) = &mut nested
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
    // A wide union has room for one problem per retained branch. Prefer the
    // deepest instance reached and keep the first witness at equal depth.
    fn deepest<'a>(
        &'a self,
        root: &JsonValue,
        graph: &mut Graph<'_>,
    ) -> Result<&'a [WitnessSeed], NoVerdict> {
        if self.seeds.len() <= 1 {
            return Ok(&self.seeds);
        }
        let root_id = backend::ref_id(root.view());
        let mut deepest = &self.seeds[..0];
        let mut max_depth = 0;
        for seed in &self.seeds {
            graph.tick()?;
            let Some(mut node) = backend::node(root, seed.instance) else {
                continue;
            };
            let mut depth = 0;
            while backend::ref_id(node) != root_id {
                graph.tick()?;
                let Some(parent) = backend::parent(node) else {
                    break;
                };
                node = parent;
                depth += 1;
            }
            if deepest.is_empty() || depth > max_depth {
                deepest = std::slice::from_ref(seed);
                max_depth = depth;
            }
        }
        Ok(deepest)
    }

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
            branches.extend(entries.into_iter().map(|o| match o {
                Observed::Failed(witnesses) => witnesses,
                _ => unreachable!("every alternative failed"),
            }));
            Some(Alternatives::Failed(branches))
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
    /// is retained before deeper detail. Failed alternatives share the
    /// remaining slots in schema order.
    pub(super) fn materialize_explanation(
        &mut self,
        witnesses: &Witnesses,
        root: &JsonValue,
    ) -> (Vec<ValueProblem>, bool) {
        let (top, mut complete, exhausted) =
            self.materialize_list(witnesses, root, 0, &witnesses.seeds);
        if exhausted || top.alternatives.is_empty() {
            return (top.problems, complete);
        }
        let mut budget = MAX_EXPLANATION_PROBLEMS.saturating_sub(top.problems.len());
        let mut lists = Vec::new();
        if storage::reserve(&mut lists, 1, &mut self.graph).is_err() {
            return (top.problems, false);
        }
        lists.push(top);
        let mut attachments = Vec::new();
        let mut next = 0;
        'lists: while next < lists.len() {
            for problem in 0..lists[next].alternatives.len() {
                let Some(alternatives) = lists[next].alternatives[problem].take() else {
                    continue;
                };
                let Alternatives::Failed(branches) = &*alternatives else {
                    continue;
                };
                let depth = lists[next].depth + 1;
                if depth > MAX_ALTERNATIVE_DEPTH || budget == 0 {
                    complete = false;
                    continue;
                }
                let wide = branches.len() > budget;
                complete &= !wide;
                let branches = &branches[..budget.min(branches.len())];
                let (prefix, mut extra) = alternative_prefixes(branches, budget);
                let first = lists.len();
                let mut gathered = Vec::new();
                let funded = storage::reserve(&mut lists, first + branches.len(), &mut self.graph)
                    .and_then(|()| {
                        let needed = attachments.len() + 1;
                        storage::reserve(&mut attachments, needed, &mut self.graph)
                    })
                    .and_then(|()| {
                        storage::reserve(&mut gathered, branches.len(), &mut self.graph)
                    });
                if funded.is_err() {
                    complete = false;
                    break 'lists;
                }
                for branch in branches {
                    let (list, list_complete, exhausted) = match branch {
                        Some(branch) => {
                            let seeds = if wide {
                                let Ok(seeds) = branch.deepest(root, &mut self.graph) else {
                                    lists.truncate(first);
                                    complete = false;
                                    break 'lists;
                                };
                                seeds
                            } else {
                                let mut limit = prefix;
                                if extra > 0 && branch.seeds.len() > prefix {
                                    limit += 1;
                                    extra -= 1;
                                }
                                &branch.seeds[..limit.min(branch.seeds.len())]
                            };
                            self.materialize_list(branch, root, depth, seeds)
                        }
                        // An alternative established to fail without evidence.
                        None => (List::new(depth), false, false),
                    };
                    if exhausted {
                        lists.truncate(first);
                        complete = false;
                        break 'lists;
                    }
                    complete &= list_complete;
                    // An empty list still occupies its branch index.
                    budget -= list.problems.len().max(1);
                    lists.push(list);
                }
                attachments.push(Attachment {
                    list: next,
                    problem,
                    first,
                    count: branches.len(),
                    gathered,
                });
            }
            next += 1;
        }
        // An attachment's lists were made with it and their own attachments
        // later, so attaching in reverse completes inner lists first. Each
        // gathering vector already holds room for its lists.
        for attachment in attachments.into_iter().rev() {
            let Attachment {
                list,
                problem,
                first,
                count,
                mut gathered,
            } = attachment;
            gathered.extend(
                lists[first..first + count]
                    .iter_mut()
                    .map(|list| std::mem::take(&mut list.problems)),
            );
            lists[list].problems[problem].details =
                Some(ValueProblemDetails::Alternatives { problems: gathered });
        }
        (std::mem::take(&mut lists[0].problems), complete)
    }

    // One sorted list from the selected evidence, with each
    // problem's failed alternatives beside it.
    // `exhausted` when the allowance ran out before the list was finished.
    fn materialize_list(
        &mut self,
        witnesses: &Witnesses,
        root: &JsonValue,
        depth: usize,
        seeds: &[WitnessSeed],
    ) -> (List, bool, bool) {
        let mut list = List::new(depth);
        let nested = seeds
            .iter()
            .any(|seed| seed.failed_alternatives().is_some());
        let mut sort_width = 0usize;
        let mut complete =
            witnesses.complete && !seeds.is_empty() && seeds.len() == witnesses.seeds.len();
        let mut exhausted = false;
        for seed in seeds {
            let next = self.materialize(seed, root).and_then(|problem| {
                storage::reserve(&mut list.problems, seeds.len(), &mut self.graph)?;
                if nested {
                    storage::reserve(&mut list.alternatives, seeds.len(), &mut self.graph)?;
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
            return (List::new(depth), false, true);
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
            .text()
            .len()
            .checked_add(source.value.text().len())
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
                Alternatives::Failed(_) => (None, true),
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
fn alternative_prefixes(branches: &[Option<Arc<Witnesses>>], mut budget: usize) -> (usize, usize) {
    if budget == branches.len() {
        return (1, 0);
    }
    let mut by_size = [0; MAX_EXPLANATION_PROBLEMS + 1];
    let mut active = branches.len();
    for branch in branches {
        let size = branch.as_ref().map_or(1, |b| b.seeds.len().max(1));
        by_size[size] += 1;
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
                if matches!(**alternatives, Alternatives::Failed(_)) =>
            {
                Some(alternatives.clone())
            }
            _ => None,
        }
    }
}

// A list awaiting its place in the explanation.
struct List {
    problems: Vec<ValueProblem>,
    // Beside each problem, the failed alternatives it still needs; empty when
    // no problem in the list needs any.
    alternatives: Vec<Option<Arc<Alternatives>>>,
    depth: usize,
}
impl List {
    fn new(depth: usize) -> Self {
        Self {
            problems: Vec::new(),
            alternatives: Vec::new(),
            depth,
        }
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
            fact_string(graph, Some(operand.text()))?
                .map(|bound| ValueProblemDetails::NumericBound { bound })
        }
        "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties" | "maxProperties" => {
            fact_string(graph, Some(operand.text()))?
                .map(|bound| ValueProblemDetails::SizeBound { bound })
        }
        "enum" => fact_strings(graph, || {
            operand
                .elements()
                .expect("validated enum")
                .map(|v| Some(v.text()))
        })?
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

fn fact_string(graph: &mut Graph<'_>, text: Option<&str>) -> Result<Option<String>, NoVerdict> {
    let Some(text) = text else {
        // A Rust String cannot preserve an unpaired UTF-16 unit.
        return Ok(None);
    };
    Ok(fact_fits(graph, Some(text.len()))?.then(|| text.to_owned()))
}

fn fact_strings<'a, I: ExactSizeIterator<Item = Option<&'a str>>>(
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
        values.push(text.expect("preflight checked exact strings").to_owned());
    }
    Ok(Some(values))
}

#[cfg(test)]
mod tests;
