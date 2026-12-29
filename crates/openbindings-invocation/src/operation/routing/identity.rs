//! A decoded response can confirm the peer's selection, never choose a local
//! replacement. Membership is requested only when the name may be adopted.
pub(crate) use crate::roles::SELECTION_ERRORS;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum Action {
    Bind,
    Relay,
    RejectCode,
    RejectBinding,
}

/// None means an event other than an error. The host checks frame syntax,
/// performs any requested lookup and commits the selected binding itself.
pub(crate) fn response(
    error: Option<&str>,
    selected: bool,
    named: bool,
    permits: impl FnOnce() -> bool,
) -> Action {
    if error.is_some_and(|code| SELECTION_ERRORS.contains(&code)) && (selected || named) {
        return Action::RejectCode;
    }
    if named {
        return if !selected && permits() {
            Action::Bind
        } else {
            Action::RejectBinding
        };
    }
    if !selected && error.is_none() {
        Action::RejectBinding
    } else {
        Action::Relay
    }
}

/// Check the reported key and the structural validity of any ordered list.
/// A delegate cannot choose on the peer's behalf or infer its supported
/// kinds. Both advisory answers and invocation replies use this check.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum Member {
    Known,
    Direct,
    SameKey,
    Belongs,
    Ordered,
    Listed,
    Advance,
    Candidate,
    Confirm,
    Reject,
}

/// Begin at the first observation. Each row gives the next step after
/// a true or false observation respectively.
pub(crate) const MEMBERSHIP: &[(Member, Member, Member)] = {
    use Member::*;
    &[
        (Known, Direct, Reject),
        (Direct, SameKey, Belongs),
        (SameKey, Confirm, Reject),
        (Belongs, Ordered, Reject),
        (Ordered, Listed, Confirm),
        (Listed, Advance, Reject),
        (Advance, Candidate, Confirm),
        (Candidate, Advance, Reject),
    ]
};

/// A peer can act on a different subset of the operation's bindings.
/// Verify necessary facts only. The caller owns the choice and any retry.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum ChoiceFact {
    OperationAddress,
    NoSelection,
    Identified,
    MultipleKeys,
    Distinct,
    AllBelong,
}

pub(crate) fn permits_advice(code: &str, ask: impl FnMut(ChoiceFact) -> bool) -> bool {
    use ChoiceFact::*;
    code != crate::roles::CHOICE
        || [
            OperationAddress,
            NoSelection,
            Identified,
            MultipleKeys,
            Distinct,
            AllBelong,
        ]
        .into_iter()
        .all(ask)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advice_only_concerns_an_unresolved_choice() {
        use crate::roles::CHOICE;
        use ChoiceFact::*;
        assert!(permits_advice("ERR_BINDING_NOT_FOUND", |_| unreachable!()));
        assert!(permits_advice("app.failed", |_| unreachable!()));
        assert!(permits_advice(CHOICE, |_| true));
        for absent in [
            OperationAddress,
            NoSelection,
            Identified,
            MultipleKeys,
            Distinct,
            AllBelong,
        ] {
            let mut stopped = false;
            assert!(!permits_advice(CHOICE, |fact| {
                assert!(!stopped);
                stopped = fact == absent;
                !stopped
            }));
        }
    }

    #[test]
    fn only_an_admissible_first_name_needs_membership() {
        for error in [None, Some("host.failure"), Some("CONTEXT_REQUIRED")] {
            assert_eq!(response(error, false, true, || true), Action::Bind);
            assert_eq!(
                response(error, false, true, || false),
                Action::RejectBinding
            );
            assert_eq!(
                response(error, true, true, || unreachable!()),
                Action::RejectBinding
            );
            assert_eq!(
                response(error, true, false, || unreachable!()),
                Action::Relay
            );
        }
        for code in SELECTION_ERRORS {
            for (prior, named) in [(true, true), (true, false), (false, true)] {
                assert_eq!(
                    response(Some(code), prior, named, || unreachable!()),
                    Action::RejectCode
                );
            }
            assert_eq!(
                response(Some(code), false, false, || unreachable!()),
                Action::Relay
            );
        }
        assert_eq!(
            response(None, false, false, || unreachable!()),
            Action::RejectBinding
        );
        assert_eq!(
            response(Some("host.failure"), false, false, || unreachable!()),
            Action::Relay
        );
    }

    #[test]
    fn check_only_the_reported_key_and_only_the_needed_facts() {
        use Member::*;
        for (facts, verdict) in [
            (&[(Known, false)][..], Reject),
            (&[(Known, true), (Direct, true), (SameKey, false)], Reject),
            (&[(Known, true), (Direct, true), (SameKey, true)], Confirm),
            (&[(Known, true), (Direct, false), (Belongs, false)], Reject),
            (
                &[
                    (Known, true),
                    (Direct, false),
                    (Belongs, true),
                    (Ordered, false),
                ],
                Confirm,
            ),
            (
                &[
                    (Known, true),
                    (Direct, false),
                    (Belongs, true),
                    (Ordered, true),
                    (Listed, false),
                ],
                Reject,
            ),
            (
                &[
                    (Known, true),
                    (Direct, false),
                    (Belongs, true),
                    (Ordered, true),
                    (Listed, true),
                    (Advance, true),
                    (Candidate, true),
                    (Advance, false),
                ],
                Confirm,
            ),
            (
                &[
                    (Known, true),
                    (Direct, false),
                    (Belongs, true),
                    (Ordered, true),
                    (Listed, true),
                    (Advance, true),
                    (Candidate, true),
                    (Advance, true),
                    (Candidate, false),
                ],
                Reject,
            ),
        ] {
            let mut next = MEMBERSHIP[0].0;
            for &(probe, observation) in facts {
                assert_eq!(next, probe);
                let &(_, yes, no) = MEMBERSHIP.iter().find(|row| row.0 == next).unwrap();
                next = if observation { yes } else { no };
            }
            assert_eq!(next, verdict);
        }
    }
}
