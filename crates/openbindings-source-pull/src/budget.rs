use crate::{PullRequest, PullValidationError as Failure};
use openbindings::WorkControl;

/// Local handoff/memory bounds and an optional relationship work cap.
/// Provider work and prior JSON admission are outside these allowances. A pull
/// makes core edit and validation passes bounded by the JSON and core limits.
/// Relationship indexes and edit metadata use the allocation ledger.
/// Cancellation is checked between core passes.
/// Start from `Default` and set the fields to change; later versions may add limits.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct PullLimits {
    /// Maximum inline request bytes, including separately supplied context; default 32 MiB.
    pub max_request_bytes: usize,
    /// Maximum original response or challenge JSON bytes; default 32 MiB.
    pub max_response_bytes: usize,
    /// Cumulative indexed entries and declared uses labels; default 100,000.
    pub max_entries: usize,
    /// Optional cooperative relationship scanning/search work cap; None by default.
    /// A time bound is the caller's choice, through WorkControl cancellation or
    /// this field. Work units are not a portable duration or a hard deadline.
    pub max_relationship_work: Option<usize>,
    /// Conservative reservations for storage held at once; default 64 MiB.
    /// Each uses check releases its scratch; relationship indexes are released
    /// before edit metadata is built. Estimates are not allocator accounting.
    pub max_relationship_allocation_bytes: usize,
}

impl Default for PullLimits {
    fn default() -> Self {
        Self {
            max_request_bytes: 32 * 1024 * 1024,
            max_response_bytes: 32 * 1024 * 1024,
            max_entries: 100_000,
            max_relationship_work: None,
            max_relationship_allocation_bytes: 64 * 1024 * 1024,
        }
    }
}
pub(crate) struct Attempt<'a> {
    limits: PullLimits,
    control: &'a dyn WorkControl,
    work: usize,
    allocation: usize,
    entries: usize,
    failure: Option<&'static str>,
}
impl<'a> Attempt<'a> {
    pub(crate) fn new(limits: PullLimits, control: &'a dyn WorkControl) -> Self {
        Self {
            limits,
            control,
            work: 0,
            allocation: 0,
            entries: 0,
            failure: None,
        }
    }
    pub(crate) fn check(&self) -> Result<(), Failure> {
        if self.control.is_cancelled() {
            Err(Failure::Cancelled)
        } else if let Some(resource) = self.failure {
            Err(Failure::LimitExceeded(resource))
        } else {
            Ok(())
        }
    }
    fn refuse(&mut self, resource: &'static str) -> Failure {
        self.failure = Some(resource);
        Failure::LimitExceeded(resource)
    }
    pub(crate) fn work(&mut self, amount: usize) -> Result<(), Failure> {
        self.check()?;
        if self.limits.max_relationship_work.is_none() {
            return Ok(());
        }
        self.work = self
            .work
            .checked_add(amount)
            .ok_or_else(|| self.refuse("relationship-work"))?;
        if self
            .limits
            .max_relationship_work
            .is_some_and(|maximum| self.work > maximum)
        {
            return Err(self.refuse("relationship-work"));
        }
        Ok(())
    }
    pub(crate) fn allocate(&mut self, amount: usize) -> Result<(), Failure> {
        self.check()?;
        self.allocation = self
            .allocation
            .checked_add(amount)
            .ok_or_else(|| self.refuse("relationship-allocation-bytes"))?;
        if self.allocation > self.limits.max_relationship_allocation_bytes {
            return Err(self.refuse("relationship-allocation-bytes"));
        }
        Ok(())
    }
    /// All storage allocated in this check is dropped before it returns.
    /// Work, entry admission, cancellation and sticky refusals are unchanged.
    pub(crate) fn scratch<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        let allocation = self.allocation;
        let result = run(self);
        self.allocation = allocation;
        result
    }
    pub(crate) fn entry(&mut self) -> Result<(), Failure> {
        self.work(1)?;
        self.entries = self
            .entries
            .checked_add(1)
            .ok_or_else(|| self.refuse("entries"))?;
        if self.entries > self.limits.max_entries {
            return Err(self.refuse("entries"));
        }
        Ok(())
    }
    pub(crate) fn response(&mut self, bytes: usize) -> Result<(), Failure> {
        self.check()?;
        if bytes > self.limits.max_response_bytes {
            return Err(self.refuse("response-bytes"));
        }
        self.work(bytes)
    }
    pub(crate) fn request(&mut self, request: &PullRequest) -> Result<(), Failure> {
        self.check()?;
        // The report and prospective edits address the authored consumer.
        // A referenced entry may be owned elsewhere or shared by many keys.
        if request.interface().uses_native_references() {
            return Err(Failure::UnsupportedNativeReferences);
        }
        // Count the request envelope with its original exact JSON tokens.
        // Check the source length before scanning it for JSON escapes.
        let source = request.source();
        if source.len() > self.limits.max_request_bytes {
            return Err(self.refuse("request-bytes"));
        }
        self.work(source.len())?;
        let mut quoted = 2usize;
        for byte in source.bytes() {
            quoted = quoted
                .checked_add(match byte {
                    b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
                    0..=31 => 6,
                    _ => 1,
                })
                .ok_or_else(|| self.refuse("request-bytes"))?;
        }
        let bytes = 24usize
            .checked_add(request.interface().as_bytes().len())
            .and_then(|n| n.checked_add(quoted))
            .and_then(|n| match request.key_prefix() {
                Some(prefix) => n.checked_add(13)?.checked_add(prefix.json().encoded_len()),
                None => Some(n),
            })
            .and_then(|n| match request.context() {
                Some(context) => n
                    .checked_add(11)?
                    .checked_add(context.value().value().encoded_len()),
                None => Some(n),
            })
            .ok_or_else(|| self.refuse("request-bytes"))?;
        if bytes > self.limits.max_request_bytes {
            return Err(self.refuse("request-bytes"));
        }
        self.work(bytes)?;
        let root = request.interface().value();
        // No lazy core namespace indexes are populated by this boundary.
        let found = root.get("sources").and_then(|s| s.get(source));
        if found.is_none() {
            return Err(Failure::MissingSource);
        }
        Ok(())
    }
    pub(crate) fn search(&mut self, entries: usize, key_bytes: usize) -> Result<(), Failure> {
        self.check()?;
        // The supported Rust BTreeMap has at most 11 keys per node, at least
        // 5 in each non-root node and at least 2 root children. A height h tree
        // therefore has at least 2*6^h - 1 keys. Charge one extra comparison per
        // visited node and all possible compared key bytes. The recurrence
        // avoids logarithm rounding and checked arithmetic covers huge inputs.
        let amount = btree_levels(entries)
            .checked_mul(12)
            .and_then(|n| n.checked_mul(key_bytes.checked_add(1)?))
            .ok_or_else(|| self.refuse("relationship-work"))?;
        self.work(amount)
    }
    pub(crate) fn map_insert<K, V>(
        &mut self,
        entries: usize,
        key_bytes: usize,
    ) -> Result<(), Failure> {
        self.entry()?;
        self.search(entries, key_bytes)?;
        // Insertion-only std BTreeMap: two maximal nodes per insertion cover
        // cumulative splits/new roots; borrowed keys and values allocate nothing.
        self.allocate(2 * (12 * std::mem::size_of::<(K, V)>() + 256))
    }
    pub(crate) fn vector<T>(&mut self, count: usize) -> Result<Vec<T>, Failure> {
        self.check()?;
        let bytes = count
            .checked_mul(std::mem::size_of::<T>())
            .ok_or_else(|| self.refuse("relationship-allocation-bytes"))?;
        self.allocate(bytes)?;
        Ok(Vec::with_capacity(count))
    }
}

fn btree_levels(entries: usize) -> usize {
    let mut levels = 1;
    let mut minimum = 1usize;
    while let Some(next) = minimum.checked_mul(6).and_then(|n| n.checked_add(5)) {
        if next > entries {
            break;
        }
        levels += 1;
        minimum = next;
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbindings::{Document, JsonValue};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn search_height_covers_sparse_tree_boundaries_and_refuses_overflow() {
        let control = AtomicBool::new(false);
        let mut attempt = Attempt::new(
            PullLimits {
                max_relationship_work: Some(usize::MAX),
                ..PullLimits::default()
            },
            &control,
        );
        assert!(matches!(
            attempt.search(1, usize::MAX),
            Err(Failure::LimitExceeded("relationship-work"))
        ));
        assert!(matches!(
            attempt.search(0, 0),
            Err(Failure::LimitExceeded("relationship-work"))
        ));
    }

    #[test]
    fn compact_request_size_counts_context_and_all_source_escape_forms() {
        let document = Document::parse(
            r#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"kind":"example@1"}}}"#,
        )
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
        let context = crate::Context::try_from(
            JsonValue::parse(r#"{ "opaque":"\ud800", "large":1e9999 }"#).unwrap(),
        )
        .unwrap();
        for source in ["s", "\"", "\\", "\0\n\t\r\u{8}\u{c}", "π", "🪴"] {
            for supplied_context in [None, Some(context.clone())] {
                let mut request = PullRequest::new(document.clone(), source);
                if let Some(context) = supplied_context {
                    request = request.with_context(context);
                }
                let context_field = request
                    .context()
                    .map(|c| format!(",\"context\":{}", c.value().value().text()))
                    .unwrap_or_default();
                let encoded = format!(
                    "{{\"interface\":{},\"source\":{}{context_field}}}",
                    document.document().value().text(),
                    serde_json::to_string(source).unwrap()
                );
                let control = AtomicBool::new(false);
                let limits = PullLimits {
                    max_request_bytes: encoded.len(),
                    ..PullLimits::default()
                };
                let accepted = Attempt::new(limits, &control).request(&request);
                if source == "s" {
                    assert!(accepted.is_ok());
                } else {
                    assert!(matches!(accepted, Err(Failure::MissingSource)));
                }
                let too_small = PullLimits {
                    max_request_bytes: encoded.len() - 1,
                    ..limits
                };
                assert!(matches!(
                    Attempt::new(too_small, &control).request(&request),
                    Err(Failure::LimitExceeded("request-bytes"))
                ));
            }
        }
    }

    #[test]
    fn ledger_refusals_and_overflows_do_not_reset_on_later_operations() {
        let control = AtomicBool::new(false);
        for route in 0..5 {
            let mut attempt = Attempt::new(
                PullLimits {
                    max_relationship_work: Some(usize::MAX),
                    max_relationship_allocation_bytes: usize::MAX,
                    ..PullLimits::default()
                },
                &control,
            );
            let error = match route {
                0 => {
                    attempt.work(usize::MAX).unwrap();
                    attempt.work(1)
                }
                1 => {
                    attempt.allocate(usize::MAX).unwrap();
                    attempt.allocate(1)
                }
                2 => attempt.vector::<u64>(usize::MAX).map(|_| ()),
                3 => {
                    attempt.limits.max_entries = 0;
                    attempt.entry()
                }
                _ => {
                    attempt.limits.max_response_bytes = 0;
                    attempt.response(1)
                }
            }
            .unwrap_err();
            let Failure::LimitExceeded(expected) = error else {
                panic!("limit")
            };
            for later in [
                attempt.check(),
                attempt.work(0),
                attempt.allocate(0),
                attempt.entry(),
                attempt.vector::<u64>(usize::MAX).map(|_| ()),
            ] {
                assert!(matches!(later, Err(Failure::LimitExceeded(actual)) if actual == expected));
            }
        }
    }
}
