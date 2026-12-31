//! Shared synchronous work allowances for construction and evaluation, with a
//! stack guard for backend instance traversal.
//!
//! An application that sets the evaluator's work cap gets one allowance per
//! evaluation pass. This crate's adapter charges a unit for each element,
//! member and member-name lookup the library reads and for each step of an
//! exact literal comparison; the evaluator charges its own keywords. Outside a
//! pass with an allowance, as in core's fixed checks, nothing is counted.
//!
//! A guarded pass may also use only so much stack. Every read the library
//! makes of a child instance passes through a charge, so each level of the
//! value is checked: the charge compares the stack address it runs at with the
//! address the guard started at (stacks grow toward lower addresses on every
//! target the SDK supports), and once the pass has used more than it may,
//! every charge fails, so the library stops descending.
use std::cell::Cell;

/// The pass's allowance ran out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spent;

/// An already observed stop in an enclosing synchronous work scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A charge exhausted the inherited work allowance.
    Work,
    /// A child traversal exceeded the inherited stack guard.
    Stack,
}

/// Inspect the inherited stop without charging, granting, or resetting work.
pub fn stopped() -> Option<Stop> {
    STATE.with(|state| {
        if state.allowance.get().spent {
            Some(Stop::Work)
        } else if state.deep.get() {
            Some(Stop::Stack)
        } else {
            None
        }
    })
}

#[derive(Clone, Copy)]
struct Allowance {
    active: bool,
    remaining: usize,
    spent: bool,
}
const NONE: Allowance = Allowance {
    active: false,
    remaining: 0,
    spent: false,
};
// What a charge has to do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    // Nothing: no allowance and no guard is active.
    Off,
    // Debit the allowance, with no guard to check.
    Allowance,
    // Check the guard, and debit any allowance.
    Guarded,
}
// One thread's work state, reached through one thread-local access per
// charge.
struct State {
    // What a charge does; a charge outside an allowance and a guard reads
    // only this.
    mode: Cell<Mode>,
    allowance: Cell<Allowance>,
    // A guarded pass's starting stack address and the bytes it may use.
    stack: Cell<Option<(usize, usize)>>,
    // Whether the guarded pass has used more.
    deep: Cell<bool>,
}
impl State {
    fn engage(&self) {
        self.mode.set(if self.stack.get().is_some() {
            Mode::Guarded
        } else if self.allowance.get().active {
            Mode::Allowance
        } else {
            Mode::Off
        });
    }
}
thread_local! {
    static STATE: State = const {
        State {
            mode: Cell::new(Mode::Off),
            allowance: Cell::new(NONE),
            stack: Cell::new(None),
            deep: Cell::new(false),
        }
    };
}
// Restores the enclosing allowance, less what this one used, also on unwinding.
struct Scope {
    outer: Allowance,
    granted: usize,
}
impl Drop for Scope {
    fn drop(&mut self) {
        STATE.with(|state| {
            let inner = state.allowance.get();
            let mut outer = self.outer;
            if outer.active {
                outer.remaining = outer
                    .remaining
                    .saturating_sub(self.granted.saturating_sub(inner.remaining));
                outer.spent |= inner.spent;
            }
            state.allowance.set(outer);
            state.engage();
        });
    }
}

/// Run `evaluate` using at most `bytes` of stack below this call, also
/// returning whether it used more: from then on every charge failed.
// A distinct live frame keeps the origin above charges made by the callback.
#[inline(never)]
pub fn guard<T>(bytes: usize, evaluate: impl FnOnce() -> T) -> (T, bool) {
    struct Restore(Option<(usize, usize)>, bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            STATE.with(|state| {
                state.stack.set(self.0);
                state.deep.set(self.1);
                state.engage();
            });
        }
    }
    // Keep the origin in this live frame, not a temporary TLS/setup frame.
    let probe = 0u8;
    let start = std::hint::black_box(std::ptr::addr_of!(probe)) as usize;
    let _restore = STATE.with(|state| {
        let saved = Restore(state.stack.get(), state.deep.get());
        state.stack.set(Some((start, bytes)));
        state.deep.set(false);
        state.engage();
        saved
    });
    let result = evaluate();
    std::hint::black_box(&probe);
    (result, STATE.with(|state| state.deep.get()))
}

/// Run `evaluate` with an allowance of `units` (no more than an enclosing
/// allowance has left); [`Spent`] if a charge exceeded it.
pub fn scope<T>(units: usize, evaluate: impl FnOnce() -> T) -> Result<T, Spent> {
    let _scope = STATE.with(|state| {
        let outer = state.allowance.get();
        let granted = if outer.active {
            units.min(outer.remaining)
        } else {
            units
        };
        state.allowance.set(Allowance {
            active: true,
            remaining: granted,
            spent: outer.active && outer.spent,
        });
        state.engage();
        Scope { outer, granted }
    });
    let result = evaluate();
    if STATE.with(|state| state.allowance.get().spent) {
        Err(Spent)
    } else {
        Ok(result)
    }
}

/// Run optional work that the caller abandons when it runs out: `evaluate` may
/// charge at most `units` (`None`: no allowance of its own) and no more than an
/// enclosing allowance has left, also returning the units it charged. Its
/// charges are debited from the enclosing allowance. Running out returns
/// [`Spent`] and debits what it was granted, but does not stop the enclosing
/// allowance, so the caller can continue without that work. Outside an
/// allowance, `None` counts nothing.
pub fn trial<T>(units: Option<usize>, evaluate: impl FnOnce() -> T) -> Result<(T, usize), Spent> {
    within(units, false, evaluate)
}

/// Run `evaluate` with an allowance of its own of `units`, no more than an
/// enclosing allowance has left, also returning the units it charged, which
/// are debited from the enclosing allowance. Running out of its own allowance
/// returns [`Spent`] without stopping the enclosing one; running out of what
/// the enclosing allowance had left, a smaller grant, stops that one as well,
/// as a nested [`scope`] does.
pub fn capped<T>(units: usize, evaluate: impl FnOnce() -> T) -> Result<(T, usize), Spent> {
    within(Some(units), true, evaluate)
}

fn within<T>(
    units: Option<usize>,
    stops_enclosing: bool,
    evaluate: impl FnOnce() -> T,
) -> Result<(T, usize), Spent> {
    struct Restore {
        outer: Allowance,
        granted: usize,
        // Whether running out stops the enclosing allowance: the grant was
        // all it had left, and smaller than this allowance's own.
        stops_enclosing: bool,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            STATE.with(|state| {
                let inner = state.allowance.get();
                let mut outer = self.outer;
                if outer.active {
                    outer.remaining = outer
                        .remaining
                        .saturating_sub(self.granted.saturating_sub(inner.remaining));
                    outer.spent |= self.stops_enclosing && inner.spent;
                }
                state.allowance.set(outer);
                state.engage();
            });
        }
    }
    let restore = STATE.with(|state| {
        let outer = state.allowance.get();
        let inner = match (outer.active, units) {
            (true, units) => {
                Some(units.map_or(outer.remaining, |units| units.min(outer.remaining)))
            }
            (false, units) => units,
        };
        let granted = inner.unwrap_or(0);
        if let Some(granted) = inner {
            state.allowance.set(Allowance {
                active: true,
                remaining: granted,
                spent: outer.active && outer.spent,
            });
            state.engage();
        }
        Restore {
            outer,
            granted,
            stops_enclosing: stops_enclosing
                && outer.active
                && units.is_some_and(|units| outer.remaining < units),
        }
    });
    let result = evaluate();
    let (spent, used) = STATE.with(|state| {
        let inner = state.allowance.get();
        (
            inner.active && inner.spent,
            if inner.active {
                restore.granted.saturating_sub(inner.remaining)
            } else {
                0
            },
        )
    });
    drop(restore);
    if spent {
        Err(Spent)
    } else {
        Ok((result, used))
    }
}

/// Run `evaluate` within whatever allowance an enclosing [`scope`] leaves, or
/// without a limit outside one, also returning the units it charged;
/// [`Spent`] if a charge exceeded that allowance.
pub fn measure<T>(evaluate: impl FnOnce() -> T) -> Result<(T, usize), Spent> {
    let remaining = || STATE.with(|state| state.allowance.get().remaining);
    scope(usize::MAX, || {
        let granted = remaining();
        let result = evaluate();
        (result, granted - remaining())
    })
}

/// Whether an allowance or a guard is active, so that a [`charge`] counts or
/// checks anything. Outside both every charge returns `true` and changes
/// nothing; this holds until the enclosing [`scope`] or [`guard`] ends.
#[inline]
pub fn counting() -> bool {
    STATE.with(|state| state.mode.get() != Mode::Off)
}

/// Charge `units` to the current allowance; `false` once it is spent, so the
/// caller stops. Without an allowance this counts nothing and returns `true`.
/// In a guarded pass it also fails once the pass has used more stack than it
/// may.
#[inline]
pub fn charge(units: usize) -> bool {
    STATE.with(|state| state.mode.get() == Mode::Off || engaged(state, units))
}
// A charge inside an allowance or a guard, kept out of line so that every read
// inlines only the mode test.
#[inline(never)]
fn engaged(state: &State, units: usize) -> bool {
    // An allowance without a guard only debits.
    if state.mode.get() == Mode::Allowance {
        let mut allowance = state.allowance.get();
        if !allowance.spent && units <= allowance.remaining {
            allowance.remaining -= units;
            state.allowance.set(allowance);
            return true;
        }
    }
    if let Some((start, bytes)) = state.stack.get() {
        if state.deep.get() {
            return false;
        }
        let probe = 0u8;
        let here = std::hint::black_box(std::ptr::addr_of!(probe)) as usize;
        if start.saturating_sub(here) > bytes {
            state.deep.set(true);
            return false;
        }
    }
    let mut allowance = state.allowance.get();
    if !allowance.active {
        return true;
    }
    if allowance.spent || units > allowance.remaining {
        allowance.spent = true;
        allowance.remaining = 0;
    } else {
        allowance.remaining -= units;
    }
    state.allowance.set(allowance);
    !allowance.spent
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observed_stops_are_inherited_without_granting_or_resetting_work() {
        assert_eq!(stopped(), None);
        assert_eq!(
            scope(0, || {
                assert!(!charge(1));
                assert_eq!(stopped(), Some(Stop::Work));
                assert_eq!(scope(usize::MAX, stopped), Err(Spent));
                assert_eq!(stopped(), Some(Stop::Work));
            }),
            Err(Spent)
        );
        assert_eq!(stopped(), None);
        let (_, deep) = guard(0, || {
            assert!(!charge(1));
            assert_eq!(stopped(), Some(Stop::Stack));
        });
        assert!(deep);
        assert_eq!(stopped(), None);
    }
    #[test]
    fn an_allowance_is_spent_by_its_charges_and_restored_after() {
        assert!(charge(usize::MAX));
        assert_eq!(scope(3, || (charge(2), charge(1))), Ok((true, true)));
        assert_eq!(scope(3, || (charge(2), charge(2))), Err(Spent));
        assert_eq!(scope(0, || charge(1)), Err(Spent));
        assert_eq!(scope(0, || 7), Ok(7));
        assert!(charge(usize::MAX));
    }
    #[test]
    fn a_measured_pass_counts_its_charges_within_the_enclosing_allowance() {
        assert_eq!(measure(|| (charge(2), charge(3))), Ok(((true, true), 5)));
        assert_eq!(measure(|| 7), Ok((7, 0)));
        let outcome = scope(10, || {
            let inner = measure(|| charge(4));
            (inner, charge(6), charge(1))
        });
        assert_eq!(outcome, Err(Spent));
        assert_eq!(scope(10, || measure(|| charge(11))), Err(Spent));
        assert_eq!(
            scope(10, || measure(|| charge(4)).map(|(_, used)| used)),
            Ok(Ok(4))
        );
        assert!(charge(usize::MAX));
    }
    #[test]
    fn an_abandoned_trial_debits_its_grant_without_stopping_the_enclosing_allowance() {
        assert_eq!(trial(None, || charge(usize::MAX)), Ok((true, 0)));
        assert_eq!(
            trial(Some(3), || (charge(2), charge(1))),
            Ok(((true, true), 3))
        );
        assert_eq!(trial(Some(3), || charge(4)), Err(Spent));
        let outcome = scope(10, || {
            let tried = trial(None, || charge(11));
            (tried, stopped(), charge(0))
        });
        assert_eq!(outcome, Ok((Err(Spent), None, true)));
        let outcome = scope(10, || {
            let tried = trial(Some(4), || charge(3));
            (tried, charge(7), charge(1))
        });
        assert_eq!(outcome, Err(Spent));
        assert_eq!(
            scope(10, || (trial(Some(4), || charge(5)), charge(6))),
            Ok((Err(Spent), true))
        );
        assert!(charge(usize::MAX));
    }
    #[test]
    fn a_capped_allowance_stops_the_enclosing_one_only_when_that_ran_out() {
        assert_eq!(capped(3, || (charge(2), charge(1))), Ok(((true, true), 3)));
        assert_eq!(capped(3, || charge(4)), Err(Spent));
        // Its own cap runs out: the enclosing allowance keeps what is left.
        assert_eq!(
            scope(10, || (capped(4, || charge(5)), stopped(), charge(6))),
            Ok((Err(Spent), None, true))
        );
        // The enclosing allowance runs out first: it is spent too.
        assert_eq!(
            scope(10, || (capped(20, || charge(11)), stopped())),
            Err(Spent)
        );
        assert!(charge(usize::MAX));
    }
    #[test]
    fn an_inner_allowance_shares_the_outer_one() {
        let outcome = scope(5, || {
            let inner = scope(10, || charge(4));
            (inner, charge(1), charge(1))
        });
        assert_eq!(outcome, Err(Spent));
        let outcome = scope(5, || scope(10, || charge(6)));
        assert_eq!(outcome, Err(Spent));
    }
    #[test]
    fn a_guarded_pass_fails_every_charge_once_it_uses_more_stack_than_it_may() {
        fn nest(levels: usize) -> bool {
            let frame = [0u8; 256];
            std::hint::black_box(&frame);
            if levels == 0 {
                charge(1)
            } else {
                nest(levels - 1) && charge(1)
            }
        }
        assert_eq!(guard(64 * 1024, || nest(8)), (true, false));
        assert_eq!(guard(4 * 1024, || nest(64)), (false, true));
        // The guard holds inside and around an allowance, and ends with it.
        assert_eq!(
            guard(4 * 1024, || scope(1_000_000, || nest(64))),
            (Ok(false), true)
        );
        assert_eq!(
            scope(1_000_000, || guard(4 * 1024, || nest(64))),
            Ok((false, true))
        );
        assert!(nest(64));
    }
    #[test]
    fn a_scope_left_by_unwinding_restores_the_enclosing_allowance() {
        let unwound = std::panic::catch_unwind(|| scope(0, || panic!("scope probe")));
        assert!(unwound.is_err());
        assert!(charge(usize::MAX));
        let outcome = scope(2, || {
            let _ = std::panic::catch_unwind(|| {
                scope(9, || {
                    charge(1);
                    panic!("inner probe")
                })
            });
            charge(1)
        });
        assert_eq!(outcome, Ok(true));
    }
}
