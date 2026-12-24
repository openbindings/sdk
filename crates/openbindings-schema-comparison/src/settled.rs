//! What one attempt has already decided about two shared targets.
//!
//! References make a normalized schema a graph: a target reached along many
//! paths is one allocation. Comparing it path by path would double the work
//! with every level that names the one below it twice. An answer about two
//! shared targets depends on nothing outside them, so it is decided once and
//! kept here for every other path that brings the same two together.
use crate::{Comparison, Direction, value::Value};
use std::{collections::BTreeMap, sync::Arc};

type Pair = (usize, usize);

/// Kept answers, and the storage they hold.
#[derive(Default)]
pub(crate) struct Settled {
    equal: BTreeMap<Pair, Known<bool>>,
    /// Whether a target admits everything, under itself on both sides.
    top: BTreeMap<Pair, Known<bool>>,
    compared: BTreeMap<(Pair, bool, bool), Known<Comparison>>,
    /// Whether a shared receiver accepts one part of an authored value, by the
    /// addresses of the part and the receiver, with how far below its position
    /// deciding it went. Both outlive the check of that value, which brings
    /// the two together along many paths, and nothing is kept past it.
    pub(crate) literals: BTreeMap<Pair, (usize, bool)>,
    pub(crate) bytes: usize,
}
struct Known<T> {
    // While an entry lasts, its key's addresses cannot come to name others.
    _pair: (Arc<Value>, Arc<Value>),
    /// How far below its position deciding it went. Where the depth limit no
    /// longer allows that, it is decided again, and refused.
    height: usize,
    answer: T,
}
impl<T> Known<T> {
    fn new(pair: (&Arc<Value>, &Arc<Value>), height: usize, answer: T) -> Self {
        Self {
            _pair: (pair.0.clone(), pair.1.clone()),
            height,
            answer,
        }
    }
}
fn addresses(pair: (&Arc<Value>, &Arc<Value>)) -> Pair {
    (Arc::as_ptr(pair.0).addr(), Arc::as_ptr(pair.1).addr())
}
impl Settled {
    /// A bound on what one entry adds to a map whose nodes are half full.
    pub(crate) const ENTRY: usize = 3 * size_of::<((Pair, bool, bool), Known<Comparison>)>();
    /// The same bound for one kept part of an authored value.
    pub(crate) const LITERAL: usize = 3 * size_of::<(Pair, (usize, bool))>();

    pub(crate) fn len(&self) -> usize {
        self.equal.len() + self.top.len() + self.compared.len()
    }
    /// The answer, and how far below its position deciding it went.
    pub(crate) fn equal(&self, pair: (&Arc<Value>, &Arc<Value>)) -> Option<(usize, bool)> {
        let known = self.equal.get(&addresses(pair))?;
        Some((known.height, known.answer))
    }
    pub(crate) fn keep_equal(
        &mut self,
        pair: (&Arc<Value>, &Arc<Value>),
        height: usize,
        answer: bool,
    ) {
        self.equal
            .insert(addresses(pair), Known::new(pair, height, answer));
    }
    pub(crate) fn top(&self, target: &Arc<Value>) -> Option<(usize, bool)> {
        let known = self.top.get(&addresses((target, target)))?;
        Some((known.height, known.answer))
    }
    pub(crate) fn keep_top(&mut self, target: &Arc<Value>, height: usize, answer: bool) {
        let pair = (target, target);
        self.top
            .insert(addresses(pair), Known::new(pair, height, answer));
    }
    pub(crate) fn compared(
        &self,
        direction: Direction,
        pair: (&Arc<Value>, &Arc<Value>),
        coverage: bool,
    ) -> Option<(usize, &Comparison)> {
        let known =
            self.compared
                .get(&(addresses(pair), direction == Direction::Input, coverage))?;
        Some((known.height, &known.answer))
    }
    pub(crate) fn keep_compared(
        &mut self,
        direction: Direction,
        pair: (&Arc<Value>, &Arc<Value>),
        height: usize,
        coverage: bool,
        answer: Comparison,
    ) {
        self.compared.insert(
            (addresses(pair), direction == Direction::Input, coverage),
            Known::new(pair, height, answer),
        );
    }
}
