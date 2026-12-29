//! Determine which context challenges conflict with the committed output
//! history of this attempt. A closed input is not an output. The caller
//! cannot establish absence of effects from absence of output.
pub(crate) fn forbidden_challenges(emitted: bool) -> &'static [&'static str] {
    if emitted {
        &[crate::roles::CHALLENGE]
    } else {
        &[]
    }
}

/// Priority of competing terminal facts. Hosts measure error size and
/// supply the committed output history at the point of settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    PreserveSettled,
    RejectSize,
    RejectLateChallenge,
    Pass,
}

pub(crate) fn action(settled: bool, oversized: bool, late_challenge: bool) -> Action {
    if settled {
        Action::PreserveSettled
    } else if oversized {
        Action::RejectSize
    } else if late_challenge {
        Action::RejectLateChallenge
    } else {
        Action::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_challenge_requires_no_committed_output() {
        assert!(forbidden_challenges(false).is_empty());
        assert_eq!(forbidden_challenges(true), &["CONTEXT_REQUIRED"]);
    }

    #[test]
    fn settlement_then_size_then_challenge() {
        use Action::*;
        for (oversized, late, expected) in [
            (false, false, Pass),
            (false, true, RejectLateChallenge),
            (true, false, RejectSize),
            (true, true, RejectSize),
        ] {
            assert_eq!(action(false, oversized, late), expected);
            assert_eq!(action(true, oversized, late), PreserveSettled);
        }
    }
}

/// A provider can decline further input and continue producing output.
/// A pending notice keeps its position until settlement suppresses it.
/// It never consumes output capacity or counts as a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    InputClosed,
    Output,
    Terminal,
    Wait,
}

pub(crate) fn delivery(settled: bool, value: bool, notice_due: bool) -> Delivery {
    if notice_due && !settled {
        Delivery::InputClosed
    } else if value {
        Delivery::Output
    } else if settled {
        Delivery::Terminal
    } else {
        Delivery::Wait
    }
}
