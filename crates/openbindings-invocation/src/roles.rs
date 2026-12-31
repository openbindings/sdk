//! An already selected binding cannot report failure to select the
//! operation. A peer operation invoker can. ERR_BINDING_NOT_FOUND has
//! meaning on both sides.
pub(crate) const CHOICE: &str = "ERR_BINDING_SELECTION_REQUIRED";
pub(crate) const UNKNOWN: &str = "ERR_OPERATION_NOT_FOUND";
pub(crate) const MISSING: &str = "ERR_BINDING_NOT_FOUND";
pub(crate) const SELECTION_ERRORS: [&str; 2] = [UNKNOWN, CHOICE];
pub(crate) const CHALLENGE: &str = "CONTEXT_REQUIRED";

/// The member of an ambiguous choice's data that lists every possible key.
pub(crate) const CANDIDATES: &str = "candidates";

/// Why no binding was selected. An explicitly addressed binding that the
/// interface does not have is Missing too, before any provider work.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Unresolved {
    Unknown,
    Missing,
    Ambiguous,
}

pub(crate) fn unresolved(why: Unresolved) -> &'static str {
    match why {
        Unresolved::Unknown => UNKNOWN,
        Unresolved::Missing => MISSING,
        Unresolved::Ambiguous => CHOICE,
    }
}

/// Requirements belong only to a successful advisory result. A binding
/// provider also remains subject to the operation's reserved errors.
pub(crate) fn preflight_exclusions(binding: bool) -> impl Iterator<Item = &'static str> {
    std::iter::once(CHALLENGE).chain(SELECTION_ERRORS.into_iter().filter(move |_| binding))
}

/// Replaces an advisory answer the caller may not receive: an excluded code,
/// one above the error budget, or one that fails its checks.
pub(crate) const UNUSABLE_ADVICE: &str = "ERR_EXECUTION_FAILED";

/// The binding-invoker request requires a nonempty key. An operation
/// invoker's address has its own rules, including lookup of empty names.
pub(crate) fn binding_key_allowed(empty: bool) -> bool {
    !empty
}

/// A missing key stops both invocation and preflight before provider work.
pub(crate) fn binding_stop(present: bool) -> Option<&'static str> {
    (!present).then(|| unresolved(Unresolved::Missing))
}

/// At each advisory handoff, including the initial resolution, withdrawal
/// observed before the handoff wins. Never truncate recovery information.
pub(crate) fn preflight_stop(
    withdrawn: bool,
    oversized: bool,
    excluded: bool,
) -> Option<&'static str> {
    if withdrawn {
        Some("ERR_CANCELLED")
    } else if oversized || excluded {
        Some(UNUSABLE_ADVICE)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advisory_handoff_preserves_withdrawal_and_never_truncates() {
        for oversized in [false, true] {
            for excluded in [false, true] {
                assert_eq!(
                    preflight_stop(true, oversized, excluded),
                    Some("ERR_CANCELLED")
                );
            }
        }
        assert_eq!(preflight_stop(false, true, false), Some(UNUSABLE_ADVICE));
        assert_eq!(preflight_stop(false, false, true), Some(UNUSABLE_ADVICE));
        assert_eq!(preflight_stop(false, false, false), None);
    }

    #[test]
    fn admission_and_missing_binding_are_separate() {
        assert!(!binding_key_allowed(true));
        assert!(binding_key_allowed(false));
        assert_eq!(binding_stop(false), Some(MISSING));
        assert_eq!(binding_stop(true), None);
    }

    #[test]
    fn each_unresolved_address_keeps_its_own_code() {
        for (why, code) in [
            (Unresolved::Unknown, "ERR_OPERATION_NOT_FOUND"),
            (Unresolved::Missing, "ERR_BINDING_NOT_FOUND"),
            (Unresolved::Ambiguous, "ERR_BINDING_SELECTION_REQUIRED"),
        ] {
            assert_eq!(unresolved(why), code);
        }
    }

    #[test]
    fn only_the_operation_can_report_selection_failure() {
        for binding in [false, true] {
            let excluded = preflight_exclusions(binding).collect::<Vec<_>>();
            assert!(excluded.contains(&"CONTEXT_REQUIRED"));
            assert_eq!(excluded.contains(&"ERR_OPERATION_NOT_FOUND"), binding);
            assert_eq!(
                excluded.contains(&"ERR_BINDING_SELECTION_REQUIRED"),
                binding
            );
            assert!(!excluded.contains(&"ERR_BINDING_NOT_FOUND"));
            assert!(!excluded.contains(&"sample.failure"));
        }
    }
}
