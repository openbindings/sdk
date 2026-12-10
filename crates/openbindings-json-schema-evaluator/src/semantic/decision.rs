//! Exact Boolean reasoning over an explicitly constructed semantic model.
//! Constant bounds are universal proofs. Dependence additionally needs coherent
//! effect identities and an exact model; a wide interval is never a witness.
use openbindings::{NoVerdict, NoVerdictReason, WorkControl};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) type Formula = u32;
pub(super) const FALSE: Formula = 0;
pub(super) const TRUE: Formula = 1;
#[derive(Clone, Copy)]
pub(super) struct Allowance {
    pub(super) bytes: usize,
    pub(super) work: Option<usize>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    /// An effect in a resource external content could address.
    Undefined,
    /// An original effect in the OBI's unnameable document resource.
    PrivateUndefined,
    External,
    Inability,
}
#[derive(Clone, Copy)]
struct Node {
    variable: u32,
    low: Formula,
    high: Formula,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Op {
    And,
    Or,
    Xor,
}

pub(super) struct Graph<'a> {
    nodes: Vec<Node>,
    classes: Vec<Class>,
    unique: BTreeMap<(u32, Formula, Formula), Formula>,
    applied: BTreeMap<(Op, Formula, Formula), Formula>,
    bytes: usize,
    maximum_bytes: usize,
    steps: u64,
    maximum_steps: Option<usize>,
    maximum_variables: usize,
    control: &'a dyn WorkControl,
    preparation: Option<&'a dyn openbindings_internal_schema::Control>,
    stack: Option<super::stack::Observation>,
}
pub(super) fn limit(resource: &'static str) -> NoVerdict {
    NoVerdict::new(
        NoVerdictReason::LimitExceeded,
        resource,
        "semantic analysis exceeded its configured resource allowance",
    )
}
impl<'a> Graph<'a> {
    pub(super) fn variable_index(&self, formula: Formula) -> usize {
        let node = self.node(formula);
        debug_assert!(node.low == FALSE && node.high == TRUE);
        node.variable as usize
    }

    pub(super) fn remaining(&self) -> Allowance {
        Allowance {
            bytes: self.maximum_bytes.saturating_sub(self.bytes),
            work: self
                .maximum_steps
                .map(|maximum| maximum.saturating_sub(self.steps.min(usize::MAX as u64) as usize)),
        }
    }
    #[cfg(test)]
    pub(super) fn new(
        bytes: usize,
        steps: Option<usize>,
        variables: usize,
        control: &'a dyn WorkControl,
    ) -> Self {
        Self::with_preparation(bytes, steps, variables, control, None)
    }
    pub(super) fn with_preparation(
        bytes: usize,
        steps: Option<usize>,
        variables: usize,
        control: &'a dyn WorkControl,
        preparation: Option<&'a dyn openbindings_internal_schema::Control>,
    ) -> Self {
        Self {
            nodes: Vec::new(),
            classes: Vec::new(),
            unique: BTreeMap::new(),
            applied: BTreeMap::new(),
            bytes: 0,
            maximum_bytes: bytes,
            steps: 0,
            maximum_steps: steps,
            maximum_variables: variables,
            control,
            preparation,
            stack: None,
        }
    }
    pub(super) fn observe_stack(&mut self, stack: super::stack::Observation) {
        self.stack = Some(stack);
    }
    pub(super) fn tick(&mut self) -> Result<(), NoVerdict> {
        self.work(1)
    }
    pub(super) fn work(&mut self, units: usize) -> Result<(), NoVerdict> {
        self.work_units(units as u64)
    }
    pub(super) fn work_units(&mut self, units: u64) -> Result<(), NoVerdict> {
        self.control.check().map_err(NoVerdict::from)?;
        if let Some(stack) = &mut self.stack {
            stack.check()?;
        }
        if let Some(attempt) = self.preparation {
            // A preparation cap is still usize-sized. Split a wider debit so
            // its control sees the full charge without truncation on wasm32.
            let mut remaining = units;
            while remaining > usize::MAX as u64 {
                attempt
                    .charge_work(usize::MAX)
                    .map_err(super::preparation_control_inability)?;
                remaining -= usize::MAX as u64;
            }
            attempt
                .charge_work(remaining as usize)
                .map_err(super::preparation_control_inability)?;
        }
        // An uncapped call has no work ledger to overflow, as in comparison's
        // Attempt. A requested cap is checked in fixed-width arithmetic.
        if let Some(maximum) = self.maximum_steps {
            self.steps = self
                .steps
                .checked_add(units)
                .ok_or_else(|| limit("evaluation-work-limit"))?;
            if self.steps > maximum as u64 {
                return Err(limit("evaluation-work-limit"));
            }
        }
        Ok(())
    }
    pub(super) fn charge(&mut self, bytes: usize) -> Result<(), NoVerdict> {
        if let Some(attempt) = self.preparation {
            attempt
                .charge_allocation(bytes)
                .map_err(super::preparation_control_inability)?;
        }
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .ok_or_else(|| limit("semantic-analysis-memory-limit"))?;
        if self.bytes > self.maximum_bytes {
            return Err(limit("semantic-analysis-memory-limit"));
        }
        Ok(())
    }
    pub(super) fn allocated(&self) -> usize {
        self.bytes
    }
    pub(super) fn release(&mut self, bytes: usize) {
        self.bytes -= bytes;
        if let Some(attempt) = self.preparation {
            attempt.release_allocation(bytes);
        }
    }
    fn node(&self, formula: Formula) -> Node {
        self.nodes[(formula - 2) as usize]
    }
    fn make(&mut self, variable: u32, low: Formula, high: Formula) -> Result<Formula, NoVerdict> {
        if low == high {
            return Ok(low);
        }
        if let Some(&known) = self.unique.get(&(variable, low, high)) {
            return Ok(known);
        }
        self.charge(256)?;
        let id = u32::try_from(self.nodes.len())
            .ok()
            .and_then(|n| n.checked_add(2))
            .ok_or_else(|| limit("semantic-analysis-memory-limit"))?;
        self.nodes.push(Node {
            variable,
            low,
            high,
        });
        self.unique.insert((variable, low, high), id);
        Ok(id)
    }
    pub(super) fn variable(&mut self, class: Class) -> Result<(u32, Formula), NoVerdict> {
        self.tick()?;
        if self.classes.len() >= self.maximum_variables {
            return Err(NoVerdict::new(
                NoVerdictReason::LimitExceeded,
                "semantic-effect-limit",
                "the evaluation requires more symbolic effects than the supported maximum",
            ));
        }
        let variable = self.classes.len() as u32;
        self.charge(32)?;
        self.classes.push(class);
        Ok((variable, self.make(variable, FALSE, TRUE)?))
    }
    pub(super) fn and(&mut self, a: Formula, b: Formula) -> Result<Formula, NoVerdict> {
        if a == FALSE || b == FALSE {
            return self.immediate(FALSE);
        }
        if a == TRUE {
            return self.immediate(b);
        }
        if b == TRUE || a == b {
            return self.immediate(a);
        }
        self.apply(Op::And, a, b)
    }
    pub(super) fn or(&mut self, a: Formula, b: Formula) -> Result<Formula, NoVerdict> {
        if a == TRUE || b == TRUE {
            return self.immediate(TRUE);
        }
        if a == FALSE {
            return self.immediate(b);
        }
        if b == FALSE || a == b {
            return self.immediate(a);
        }
        self.apply(Op::Or, a, b)
    }
    fn immediate(&self, result: Formula) -> Result<Formula, NoVerdict> {
        // Trivial algebra needs no symbolic traversal. Growing caller loops
        // own their progress checks; an enclosing shared attempt stays sticky.
        if let Some(attempt) = self.preparation {
            attempt
                .charge_work(0)
                .map_err(super::preparation_control_inability)?;
        }
        Ok(result)
    }
    pub(super) fn not(&mut self, a: Formula) -> Result<Formula, NoVerdict> {
        self.apply(Op::Xor, a, TRUE)
    }
    pub(super) fn implies(&mut self, a: Formula, b: Formula) -> Result<Formula, NoVerdict> {
        let not = self.not(a)?;
        self.or(not, b)
    }
    pub(super) fn choose(
        &mut self,
        condition: Formula,
        yes: Formula,
        no: Formula,
    ) -> Result<Formula, NoVerdict> {
        let yes = self.and(condition, yes)?;
        let condition = self.not(condition)?;
        let no = self.and(condition, no)?;
        self.or(yes, no)
    }
    fn apply(&mut self, op: Op, mut a: Formula, mut b: Formula) -> Result<Formula, NoVerdict> {
        self.tick()?;
        if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        match op {
            Op::And if a == FALSE => return Ok(FALSE),
            Op::And if a == TRUE || a == b => return Ok(b),
            Op::Or if a == TRUE || b == TRUE => return Ok(TRUE),
            Op::Or if a == FALSE || a == b => return Ok(b),
            Op::Xor if a == b => return Ok(FALSE),
            Op::Xor if a == FALSE => return Ok(b),
            _ => {}
        }
        if let Some(&known) = self.applied.get(&(op, a, b)) {
            return Ok(known);
        }
        let variable = [a, b]
            .into_iter()
            .filter(|&n| n >= 2)
            .map(|n| self.node(n).variable)
            .min()
            .expect("nonterminal operand");
        let split = |id| {
            if id >= 2 && self.node(id).variable == variable {
                let node = self.node(id);
                (node.low, node.high)
            } else {
                (id, id)
            }
        };
        let (al, ah) = split(a);
        let (bl, bh) = split(b);
        let low = self.apply(op, al, bl)?;
        let high = self.apply(op, ah, bh)?;
        let result = self.make(variable, low, high)?;
        self.charge(128)?;
        self.applied.insert((op, a, b), result);
        Ok(result)
    }
    pub(super) fn exists_undefined(&mut self, root: Formula) -> Result<Formula, NoVerdict> {
        self.quantify(root, Class::Undefined, true)
    }
    #[cfg(test)]
    fn forall_unknown(&mut self, root: Formula) -> Result<Formula, NoVerdict> {
        let root = self.quantify(root, Class::Inability, false)?;
        self.quantify(root, Class::External, false)
    }
    /// A sufficient dependence witness: ∃addressable D ∀external ∃private D
    /// ∀inability. External content may refer to addressable original effects;
    /// an opaque local summary may also depend on private original effects.
    pub(super) fn witness(&mut self, root: Formula) -> Result<Formula, NoVerdict> {
        let root = self.quantify(root, Class::Inability, false)?;
        let root = self.quantify(root, Class::PrivateUndefined, true)?;
        let root = self.quantify(root, Class::External, false)?;
        self.exists_undefined(root)
    }
    fn quantify(
        &mut self,
        root: Formula,
        class: Class,
        existential: bool,
    ) -> Result<Formula, NoVerdict> {
        fn visit(
            graph: &mut Graph<'_>,
            root: Formula,
            class: Class,
            existential: bool,
            cache: &mut HashMap<Formula, Formula>,
        ) -> Result<Formula, NoVerdict> {
            graph.tick()?;
            if root < 2 {
                return Ok(root);
            }
            if let Some(&known) = cache.get(&root) {
                return Ok(known);
            }
            let node = graph.node(root);
            let low = visit(graph, node.low, class, existential, cache)?;
            let high = visit(graph, node.high, class, existential, cache)?;
            let result = if graph.classes[node.variable as usize] == class {
                if existential {
                    graph.or(low, high)?
                } else {
                    graph.and(low, high)?
                }
            } else {
                graph.make(node.variable, low, high)?
            };
            graph.charge(96)?;
            cache.insert(root, result);
            Ok(result)
        }
        visit(self, root, class, existential, &mut HashMap::new())
    }
    pub(super) fn support(&mut self, root: Formula) -> Result<Vec<u32>, NoVerdict> {
        let mut pending = vec![root];
        let mut seen = HashSet::new();
        let mut variables = HashSet::new();
        while let Some(id) = pending.pop() {
            self.tick()?;
            if id < 2 || !seen.insert(id) {
                continue;
            }
            self.charge(128)?;
            let node = self.node(id);
            variables.insert(node.variable);
            pending.extend([node.low, node.high]);
        }
        let mut variables: Vec<_> = variables.into_iter().collect();
        variables.sort_unstable();
        Ok(variables)
    }
    #[cfg(test)]
    fn evaluate(&self, mut formula: Formula, values: &[bool]) -> bool {
        while formula >= 2 {
            let node = self.node(formula);
            formula = if values[node.variable as usize] {
                node.high
            } else {
                node.low
            };
        }
        formula == TRUE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn trivial_composition_is_not_a_symbolic_work_boundary() {
        struct CancelledCalls(AtomicUsize);
        impl WorkControl for CancelledCalls {
            fn is_cancelled(&self) -> bool {
                self.0.fetch_add(1, Ordering::Relaxed);
                true
            }
        }
        let control = CancelledCalls(AtomicUsize::new(0));
        let mut graph = Graph::new(0, Some(0), 0, &control);
        for (a, b, conjunction, disjunction) in [
            (FALSE, FALSE, FALSE, FALSE),
            (FALSE, TRUE, FALSE, TRUE),
            (TRUE, FALSE, FALSE, TRUE),
            (TRUE, TRUE, TRUE, TRUE),
        ] {
            assert_eq!(graph.and(a, b).unwrap(), conjunction);
            assert_eq!(graph.or(a, b).unwrap(), disjunction);
        }
        // Public entry/progress and actual symbolic work still observe the
        // caller; only this private constant-time operation is pure.
        assert_eq!(
            graph.variable(Class::Undefined).unwrap_err().reason,
            NoVerdictReason::Cancelled
        );
    }

    #[test]
    fn trivial_composition_preserves_shared_attempt_exhaustion() {
        use openbindings_internal_schema::{Control as _, preparation::Attempt};
        let control = AtomicBool::new(false);
        Attempt::run(0, 0, &control, |attempt| {
            let mut graph = Graph::with_preparation(0, Some(0), 0, &control, Some(attempt));
            assert_eq!(graph.and(TRUE, FALSE).unwrap(), FALSE);
            assert_eq!(graph.or(FALSE, TRUE).unwrap(), TRUE);
        })
        .unwrap();
        for allocation in [false, true] {
            let work = if allocation { 8 } else { 0 };
            let expected = if allocation {
                "preparation-sdk-reservation-bytes"
            } else {
                "preparation-sdk-work-units"
            };
            let result = Attempt::run(work, 0, &control, |attempt| {
                let failure = if allocation {
                    attempt.charge_allocation(1).unwrap_err()
                } else {
                    attempt.charge_work(1).unwrap_err()
                };
                assert_eq!(failure.code, expected);
                let mut graph = Graph::with_preparation(0, Some(0), 0, &control, Some(attempt));
                assert_eq!(graph.and(TRUE, FALSE).unwrap_err().code, failure.code);
                assert_eq!(graph.or(FALSE, TRUE).unwrap_err().code, failure.code);
            });
            assert_eq!(result.unwrap_err().code, expected);
        }
    }

    #[test]
    fn coherent_repetition_and_quantifier_order_match_concrete_completions() {
        let control = AtomicBool::new(false);
        let mut graph = Graph::new(1 << 20, None, 32, &control);
        let (_, d) = graph.variable(Class::Undefined).unwrap();
        let (_, e) = graph.variable(Class::External).unwrap();
        let (_, c) = graph.variable(Class::Inability).unwrap();
        let not = graph.not(d).unwrap();
        assert_eq!(graph.or(d, not).unwrap(), TRUE);
        assert_eq!(graph.apply(Op::Xor, d, d).unwrap(), FALSE);
        for op in [Op::And, Op::Or, Op::Xor] {
            let formula = graph.apply(op, d, e).unwrap();
            let negated = graph.not(formula).unwrap();
            let yes = graph.exists_undefined(formula).unwrap();
            let no = graph.exists_undefined(negated).unwrap();
            for external in [false, true] {
                let expected: Vec<_> = [false, true]
                    .into_iter()
                    .map(|undefined| match op {
                        Op::And => undefined && external,
                        Op::Or => undefined || external,
                        Op::Xor => undefined ^ external,
                    })
                    .collect();
                assert_eq!(
                    graph.evaluate(yes, &[false, external, false]),
                    expected.contains(&true)
                );
                assert_eq!(
                    graph.evaluate(no, &[false, external, false]),
                    expected.contains(&false)
                );
            }
        }
        assert_eq!(graph.exists_undefined(e).unwrap(), e);
        assert_eq!(graph.exists_undefined(c).unwrap(), c);
    }
    #[test]
    fn unknown_content_can_correlate_with_undefined_choices() {
        let control = AtomicBool::new(false);
        let mut graph = Graph::new(4 << 20, None, 32, &control);
        let (_, d) = graph.variable(Class::Undefined).unwrap();
        let (_, e) = graph.variable(Class::External).unwrap();
        // All two-variable Boolean functions; each external completion can be
        // any of the four functions of d, including identity and negation.
        for table in 0..16 {
            let mut formula = FALSE;
            for dv in [false, true] {
                for ev in [false, true] {
                    if table & (1 << (usize::from(dv) * 2 + usize::from(ev))) != 0 {
                        let dx = if dv { d } else { graph.not(d).unwrap() };
                        let ex = if ev { e } else { graph.not(e).unwrap() };
                        let term = graph.and(dx, ex).unwrap();
                        formula = graph.or(formula, term).unwrap();
                    }
                }
            }
            let all_yes = graph.forall_unknown(formula).unwrap();
            let yes = graph.exists_undefined(all_yes).unwrap() == TRUE;
            let not = graph.not(formula).unwrap();
            let all_no = graph.forall_unknown(not).unwrap();
            let no = graph.exists_undefined(all_no).unwrap() == TRUE;
            let always_dependent = (0..4).all(|completion| {
                let low = graph.evaluate(formula, &[false, completion & 1 != 0]);
                let high = graph.evaluate(formula, &[true, completion & 2 != 0]);
                low != high
            });
            assert_eq!(yes && no, always_dependent, "truth table {table}");
        }
    }
    #[test]
    fn private_effects_remain_independent_of_external_content_but_not_opaque_local_summaries() {
        let control = AtomicBool::new(false);
        let mut graph = Graph::new(32 << 20, None, 32, &control);
        let (_, a) = graph.variable(Class::Undefined).unwrap();
        let (_, p) = graph.variable(Class::PrivateUndefined).unwrap();
        let (_, e) = graph.variable(Class::External).unwrap();
        let (_, i) = graph.variable(Class::Inability).unwrap();
        for table in 0..256 {
            let mut formula = FALSE;
            for av in [false, true] {
                for pv in [false, true] {
                    for ev in [false, true] {
                        let at = usize::from(av) * 4 + usize::from(pv) * 2 + usize::from(ev);
                        if table & (1 << at) != 0 {
                            let mut term = TRUE;
                            for (var, value) in [(a, av), (p, pv), (e, ev)] {
                                let chosen = if value { var } else { graph.not(var).unwrap() };
                                term = graph.and(term, chosen).unwrap();
                            }
                            formula = graph.or(formula, term).unwrap();
                        }
                    }
                }
            }
            let yes = graph.witness(formula).unwrap() == TRUE;
            let not = graph.not(formula).unwrap();
            let no = graph.witness(not).unwrap() == TRUE;
            let required = (0..4).all(|external_function| {
                let mut outcomes = [false; 2];
                for av in [false, true] {
                    for pv in [false, true] {
                        let ev = external_function & (1 << usize::from(av)) != 0;
                        outcomes[usize::from(graph.evaluate(formula, &[av, pv, ev, false]))] = true;
                    }
                }
                outcomes == [true, true]
            });
            assert_eq!(yes && no, required, "truth table {table}");
        }
        let opaque = graph.apply(Op::Xor, p, i).unwrap();
        assert_eq!(graph.witness(opaque).unwrap(), FALSE);
        let negated = graph.not(opaque).unwrap();
        assert_eq!(graph.witness(negated).unwrap(), FALSE);
    }
    #[test]
    fn exhausted_or_cancelled_analysis_never_produces_a_formula() {
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            Graph::new(1024, None, 10, &cancelled)
                .variable(Class::Undefined)
                .unwrap_err()
                .reason,
            NoVerdictReason::Cancelled
        );
        let control = AtomicBool::new(false);
        for (bytes, steps, variables) in [(0, None, 10), (1024, Some(0), 10), (1024, None, 0)] {
            assert_eq!(
                Graph::new(bytes, steps, variables, &control)
                    .variable(Class::Undefined)
                    .unwrap_err()
                    .reason,
                NoVerdictReason::LimitExceeded
            );
        }
    }
}
