//! Shared handoff bounds. Hosts choose how to represent a count and
//! distinguish an absent override from an invalid one.
pub(crate) const POLL_CREDITS: usize = 64;
pub(crate) const INPUT_CAPACITY: usize = 1;
pub(crate) const OUTPUT_CAPACITY: usize = 4;
pub(crate) const VALUE_BYTES: Option<usize> = None;
pub(crate) const ERROR_BYTES: usize = 64 * 1024;
pub(crate) const MIN_CAPACITY: usize = 1;
pub(crate) const MIN_ERROR_BYTES: usize = 256;

/// Decide whether the caller may try the queue. Admission does not reserve
/// capacity. Each host checks for closure again before committing a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Write {
    Closed,
    TooLarge,
    TryQueue,
}

pub(crate) fn write(closed: bool, oversized: impl FnOnce() -> bool) -> Write {
    if closed {
        Write::Closed
    } else if oversized() {
        Write::TooLarge
    } else {
        Write::TryQueue
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    Wait,
    Settled,
    Refuse,
    Commit,
}

/// Only a value we can commit needs a queue slot. Ask for credit lazily:
/// the host can park even a settled send while it releases the active poll.
pub(crate) fn output(
    settled: bool,
    invalid: bool,
    full: bool,
    credit: impl FnOnce() -> bool,
) -> Output {
    if (!settled && !invalid && full) || !credit() {
        Output::Wait
    } else if settled {
        Output::Settled
    } else if invalid {
        Output::Refuse
    } else {
        Output::Commit
    }
}

#[cfg(test)]
mod tests {
    use super::{Output, output};

    #[test]
    fn full_queue_spends_no_credit_until_a_handoff_is_possible() {
        assert_eq!(output(false, false, true, || unreachable!()), Output::Wait);
        for full in [false, true] {
            assert_eq!(output(false, true, full, || false), Output::Wait);
            assert_eq!(output(false, true, full, || true), Output::Refuse);
            assert_eq!(output(true, true, full, || false), Output::Wait);
            assert_eq!(output(true, true, full, || true), Output::Settled);
        }
        assert_eq!(output(false, false, false, || true), Output::Commit);
    }
}
