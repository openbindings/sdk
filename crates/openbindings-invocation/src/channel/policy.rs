//! Shared handoff bounds. Hosts choose how to represent a count and
//! distinguish an absent override from an invalid one.
pub(crate) const POLL_CREDITS: usize = 64;
pub(crate) const INPUT_CAPACITY: usize = 1;
pub(crate) const OUTPUT_CAPACITY: usize = 4;
pub(crate) const VALUE_BYTES: Option<usize> = None;
pub(crate) const ERROR_BYTES: usize = 64 * 1024;
pub(crate) const MIN_CAPACITY: usize = 1;
pub(crate) const MIN_ERROR_BYTES: usize = 256;
