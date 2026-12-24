use crate::ComparisonFailure;
use crate::ComparisonFailureKind as FailureKind;
use crate::{Comparison, Direction, settled::Settled, value::Value};
use openbindings::WorkControl;
use std::sync::Arc;

/// Local memory policy and optional work budget, including failed work.
/// Start from `Default` and set the fields to change; later versions may add limits.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct ComparisonLimits {
    /// Optional cooperative normalization/comparison work cap; None by default.
    /// A time bound is the caller's choice, through WorkControl cancellation or
    /// this field. Work units are not a portable duration or a hard deadline.
    pub max_work: Option<usize>,
    /// Conservative reservations for storage held at once; default 64 MiB.
    /// Scratch is released after each slot; shared indexes, normalized targets
    /// and retained reports stay charged. Estimates are not allocator accounting.
    pub max_allocation_bytes: usize,
    /// Maximum normalization/comparison nesting; default and fixed ceiling 128.
    /// Smaller values tighten the local policy; larger values do not raise the ceiling.
    pub max_depth: usize,
}
impl Default for ComparisonLimits {
    fn default() -> Self {
        Self {
            max_work: None,
            max_allocation_bytes: 64 * 1024 * 1024,
            max_depth: 128,
        }
    }
}
type NormalizedKey = (usize, (usize, usize), usize, usize);
type LocalResource = (usize, (usize, usize), crate::reference::Resources);
pub(crate) struct Attempt<'a> {
    pub(crate) contexts: Vec<crate::ComparisonContext>,
    pub(crate) normalized:
        std::collections::BTreeMap<NormalizedKey, crate::normalize::CachedTarget>,
    // Both sides can share cached binders in one attempt.
    next_cycle_mark: usize,
    // A merge that invalidated a binder prevents publishing its enclosing targets.
    pub(crate) blocked_merges: usize,
    pub(crate) local_resources: Vec<LocalResource>,
    settled: Settled,
    /// The deepest position reached since `within` last began.
    deepest: usize,
    limits: ComparisonLimits,
    work: usize,
    allocation: usize,
    retained: usize,
    failure: Option<FailureKind>,
    control: &'a dyn WorkControl,
}
impl<'a> Attempt<'a> {
    pub(crate) fn new(limits: ComparisonLimits, control: &'a dyn WorkControl) -> Self {
        Self {
            contexts: Vec::new(),
            normalized: Default::default(),
            next_cycle_mark: 0,
            blocked_merges: 0,
            local_resources: Vec::new(),
            settled: Settled::default(),
            deepest: 0,
            limits,
            work: 0,
            allocation: 0,
            retained: 0,
            failure: None,
            control,
        }
    }
    pub(crate) fn new_cycle_mark(&mut self) -> usize {
        self.next_cycle_mark += 1;
        self.next_cycle_mark
    }
    pub(crate) fn check(&self) -> Result<(), ComparisonFailure> {
        if self.control.is_cancelled() {
            Err(ComparisonFailure::from(FailureKind::Cancelled))
        } else if let Some(failure) = self.failure {
            Err(failure.into())
        } else {
            Ok(())
        }
    }
    fn exhausted(&mut self, resource: &'static str) -> ComparisonFailure {
        let failure = FailureKind::LimitExceeded(resource);
        self.failure = Some(failure);
        failure.into()
    }
    pub(crate) fn work(&mut self, amount: usize) -> Result<(), ComparisonFailure> {
        self.check()?;
        if self.limits.max_work.is_none() {
            return Ok(());
        }
        self.work = self
            .work
            .checked_add(amount)
            .ok_or_else(|| self.exhausted("work"))?;
        if self
            .limits
            .max_work
            .is_some_and(|maximum| self.work > maximum)
        {
            Err(self.exhausted("work"))
        } else {
            Ok(())
        }
    }
    pub(crate) fn allocate(&mut self, bytes: usize) -> Result<(), ComparisonFailure> {
        self.check()?;
        self.allocation = self
            .allocation
            .checked_add(bytes)
            .ok_or_else(|| self.exhausted("allocation-bytes"))?;
        if self.room(0) { Ok(()) } else { self.forget() }
    }
    /// Kept answers only save work. They use the room nothing else needs, so
    /// keeping them never refuses a comparison that would have finished.
    #[cold]
    fn forget(&mut self) -> Result<(), ComparisonFailure> {
        self.settled = Settled::default();
        if self.room(0) {
            Ok(())
        } else {
            Err(self.exhausted("allocation-bytes"))
        }
    }
    /// Indexes and shared normalized targets survive scratch scopes.
    pub(crate) fn retain(&mut self, bytes: usize) -> Result<(), ComparisonFailure> {
        self.allocate(bytes)?;
        self.retained += bytes;
        Ok(())
    }
    pub(crate) fn allocation_mark(&self) -> (usize, usize) {
        (self.allocation, self.retained)
    }
    /// Promote newly allocated storage when publishing a shared cached target.
    pub(crate) fn retain_since(&mut self, mark: (usize, usize)) {
        self.retained += (self.allocation - mark.0) - (self.retained - mark.1);
    }
    pub(crate) fn release(&mut self, bytes: usize) {
        self.allocation -= bytes;
    }
    /// The closure drops its scratch before returning; retained data stays charged.
    pub(crate) fn scratch<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        let mark = self.allocation_mark();
        let result = run(self);
        self.allocation = mark.0 + (self.retained - mark.1);
        result
    }
    fn room(&self, bytes: usize) -> bool {
        self.allocation
            .saturating_add(self.settled.bytes)
            .saturating_add(bytes)
            <= self.limits.max_allocation_bytes
    }
    /// Kept answers can hold storage allocated since `mark` past its scope.
    pub(crate) fn hold_since(&mut self, mark: (usize, usize)) {
        self.settled.bytes += self.allocation - mark.0;
    }
    fn look_up(&mut self) -> Result<(), ComparisonFailure> {
        self.work(self.settled.len().saturating_add(1).ilog2() as usize + 1)
    }
    /// Decide something at a position, and say how far below it that went.
    pub(crate) fn within<T>(
        &mut self,
        depth: usize,
        run: impl FnOnce(&mut Self) -> Result<T, ComparisonFailure>,
    ) -> Result<(usize, T), ComparisonFailure> {
        let outer = std::mem::replace(&mut self.deepest, depth);
        let result = run(self);
        let height = self.deepest - depth;
        self.deepest = self.deepest.max(outer);
        Ok((height, result?))
    }
    /// Whether the depth limit allows here what went `height` below its position.
    pub(crate) fn reaches(&mut self, depth: usize, height: usize) -> bool {
        let deepest = depth.saturating_add(height);
        let allowed = deepest <= self.max_depth();
        if allowed {
            self.deepest = self.deepest.max(deepest);
        }
        allowed
    }
    fn max_depth(&self) -> usize {
        self.limits.max_depth.min(128)
    }
    /// Whether two shared targets were found equal, when already decided.
    pub(crate) fn known_equal(
        &mut self,
        pair: (&Arc<Value>, &Arc<Value>),
        depth: usize,
    ) -> Result<Option<bool>, ComparisonFailure> {
        self.look_up()?;
        Ok(match self.settled.equal(pair) {
            Some((height, answer)) if self.reaches(depth, height) => Some(answer),
            _ => None,
        })
    }
    pub(crate) fn keep_equal(
        &mut self,
        pair: (&Arc<Value>, &Arc<Value>),
        height: usize,
        answer: bool,
    ) {
        if self.room(Settled::ENTRY) {
            self.settled.bytes += Settled::ENTRY;
            self.settled.keep_equal(pair, height, answer);
        }
    }
    /// Whether a shared target admits everything, when already decided.
    pub(crate) fn known_top(
        &mut self,
        target: &Arc<Value>,
        depth: usize,
    ) -> Result<Option<bool>, ComparisonFailure> {
        self.look_up()?;
        Ok(match self.settled.top(target) {
            Some((height, answer)) if self.reaches(depth, height) => Some(answer),
            _ => None,
        })
    }
    pub(crate) fn keep_top(&mut self, target: &Arc<Value>, height: usize, answer: bool) {
        if self.room(Settled::ENTRY) {
            self.settled.bytes += Settled::ENTRY;
            self.settled.keep_top(target, height, answer);
        }
    }
    /// The answer for two shared targets at a position, when already decided.
    pub(crate) fn known_comparison(
        &mut self,
        direction: Direction,
        pair: (&Arc<Value>, &Arc<Value>),
        depth: usize,
        coverage: bool,
    ) -> Result<Option<Comparison>, ComparisonFailure> {
        self.look_up()?;
        let Some((height, known)) = self.settled.compared(direction, pair, coverage) else {
            return Ok(None);
        };
        let answer = known.clone();
        if !self.reaches(depth, height) {
            return Ok(None);
        }
        let bytes = answer.retained_bytes();
        self.work(bytes)?;
        self.allocate(bytes)?;
        Ok(Some(answer))
    }
    pub(crate) fn keep_comparison(
        &mut self,
        direction: Direction,
        pair: (&Arc<Value>, &Arc<Value>),
        height: usize,
        coverage: bool,
        answer: &Comparison,
    ) -> Result<(), ComparisonFailure> {
        let bytes = Settled::ENTRY.saturating_add(answer.retained_bytes());
        if self.room(bytes) {
            self.work(answer.retained_bytes())?;
            self.settled.bytes += bytes;
            self.settled
                .keep_compared(direction, pair, height, coverage, answer.clone());
        }
        Ok(())
    }
    /// Whether a shared receiver accepts this part of the authored value being
    /// checked, when already decided.
    pub(crate) fn known_literal(
        &mut self,
        key: (usize, usize),
        depth: usize,
    ) -> Result<Option<bool>, ComparisonFailure> {
        self.work(self.settled.literals.len().saturating_add(1).ilog2() as usize + 1)?;
        Ok(match self.settled.literals.get(&key).copied() {
            Some((height, accepted)) if self.reaches(depth, height) => Some(accepted),
            _ => None,
        })
    }
    pub(crate) fn keep_literal(&mut self, key: (usize, usize), height: usize, accepted: bool) {
        if self.room(Settled::LITERAL)
            && (self.settled.literals)
                .insert(key, (height, accepted))
                .is_none()
        {
            self.settled.bytes += Settled::LITERAL;
        }
    }
    /// End the check of one authored value.
    pub(crate) fn forget_literals(&mut self) {
        let kept = std::mem::take(&mut self.settled.literals);
        self.settled.bytes -= kept.len() * Settled::LITERAL;
    }
    pub(crate) fn depth(&mut self, depth: usize) -> Result<(), ComparisonFailure> {
        self.work(1)?;
        if depth > self.max_depth() {
            Err(self.exhausted("depth"))
        } else {
            self.deepest = self.deepest.max(depth);
            Ok(())
        }
    }
    pub(crate) fn vector<T>(&mut self, count: usize) -> Result<Vec<T>, ComparisonFailure> {
        self.check()?;
        let bytes = count
            .checked_mul(std::mem::size_of::<T>())
            .ok_or_else(|| self.exhausted("allocation-bytes"))?;
        self.allocate(bytes)?;
        Ok(Vec::with_capacity(count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    #[test]
    fn every_resource_refusal_remains_sticky() {
        let control = AtomicBool::new(false);
        let limits = ComparisonLimits {
            max_work: Some(usize::MAX),
            max_allocation_bytes: usize::MAX,
            max_depth: 128,
        };
        for route in 0..5 {
            let mut attempt = Attempt::new(limits, &control);
            let refusal = match route {
                0 => {
                    attempt.work(usize::MAX).unwrap();
                    attempt.work(1)
                }
                1 => {
                    attempt.allocate(usize::MAX).unwrap();
                    attempt.allocate(1)
                }
                2 => attempt.depth(129),
                3 => attempt.vector::<u64>(usize::MAX).map(|_| ()),
                _ => {
                    attempt.limits.max_allocation_bytes = 0;
                    attempt.allocate(1)
                }
            }
            .unwrap_err();
            assert_eq!(attempt.check(), Err(refusal.clone()));
            assert_eq!(attempt.work(0), Err(refusal.clone()));
            assert_eq!(attempt.allocate(0), Err(refusal.clone()));
            assert_eq!(attempt.depth(0), Err(refusal.clone()));
            assert_eq!(attempt.vector::<u8>(0), Err(refusal.clone()));
            assert_eq!(attempt.vector::<u64>(usize::MAX), Err(refusal.clone()));
        }
    }

    #[test]
    fn scratch_release_keeps_outer_and_published_storage_charged() {
        let control = AtomicBool::new(false);
        let mut attempt = Attempt::new(
            ComparisonLimits {
                max_allocation_bytes: 150,
                ..Default::default()
            },
            &control,
        );
        // Storage held outside the scratch scope: 64 + 9 - 4 bytes.
        attempt.allocate(64).unwrap();
        attempt.retain(9).unwrap();
        attempt.release(4);
        attempt.scratch(|attempt| {
            attempt.allocate(13).unwrap(); // Scratch before publication.
            let before_publication = attempt.allocation_mark();
            attempt.allocate(17).unwrap();
            attempt.retain(5).unwrap(); // Retained directly.
            // Publishes the other 17 bytes and counts the 5 once.
            attempt.retain_since(before_publication);
            attempt.allocate(21).unwrap(); // Scratch after publication.
        });
        // Only the two scratch reservations are released.
        let held = 64 + 9 - 4 + 17 + 5;
        attempt.allocate(150 - held).unwrap();
        assert_eq!(
            attempt.allocate(1).unwrap_err().kind(),
            FailureKind::LimitExceeded("allocation-bytes")
        );
    }

    #[test]
    fn kept_answers_take_only_the_room_nothing_else_needs() {
        let control = AtomicBool::new(false);
        let room = Settled::ENTRY + 100;
        let mut attempt = Attempt::new(
            ComparisonLimits {
                max_allocation_bytes: room,
                ..Default::default()
            },
            &control,
        );
        let [a, b, c] = [true, false, true].map(|value| Arc::new(Value::Boolean(value)));
        attempt.allocate(100).unwrap();
        attempt.keep_equal((&a, &b), 3, false);
        // Deciding it went 3 deeper, which the limit allows down to 125.
        assert_eq!(attempt.known_equal((&a, &b), 125), Ok(Some(false)));
        assert_eq!(attempt.known_equal((&a, &b), 126), Ok(None));
        assert_eq!(attempt.known_equal((&b, &a), 3), Ok(None));
        // No room for another, which is no refusal.
        attempt.keep_equal((&a, &c), 3, true);
        assert_eq!(attempt.known_equal((&a, &c), 3), Ok(None));
        assert_eq!(attempt.known_equal((&a, &b), 3), Ok(Some(false)));
        // The comparison itself can still have the whole allowance.
        attempt.allocate(room - 100).unwrap();
        assert_eq!(attempt.known_equal((&a, &b), 3), Ok(None));
        assert!(attempt.allocate(1).is_err());
    }

    #[test]
    fn depth_allowance_includes_the_selected_and_fixed_boundaries() {
        let control = AtomicBool::new(false);
        for (configured, admitted) in [(2, 2), (usize::MAX, 128)] {
            let mut attempt = Attempt::new(
                ComparisonLimits {
                    max_depth: configured,
                    ..Default::default()
                },
                &control,
            );
            attempt.depth(admitted).unwrap();
            assert_eq!(
                attempt.depth(admitted + 1).unwrap_err().kind(),
                FailureKind::LimitExceeded("depth")
            );
        }
    }
}
