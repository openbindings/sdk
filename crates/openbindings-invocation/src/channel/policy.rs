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
