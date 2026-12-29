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

/// A provider handoff the SDK does not pass on. Each host keeps the finding
/// for its own caller. The name and location never enter a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    TerminalResourceLimit,
    ChallengeAfterOutput,
    OutputResourceLimit,
    ReservedProviderCode,
}

impl Refusal {
    /// Where the refused part is, and the code the caller sees in its place.
    /// Effects remain possible, so that code claims nothing about them.
    pub(crate) fn report(self) -> (&'static str, &'static str) {
        let path = match self {
            Self::TerminalResourceLimit | Self::ChallengeAfterOutput => "/error",
            Self::OutputResourceLimit => "/output",
            Self::ReservedProviderCode => "/error/code",
        };
        (path, "ERR_EXECUTION_FAILED")
    }
}

/// Priority of competing terminal facts. Hosts measure error size and
/// supply the committed output history at the point of settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    PreserveSettled,
    Refuse(Refusal),
    Pass,
}

pub(crate) fn action(settled: bool, oversized: bool, late_challenge: bool) -> Action {
    if settled {
        Action::PreserveSettled
    } else if oversized {
        Action::Refuse(Refusal::TerminalResourceLimit)
    } else if late_challenge {
        Action::Refuse(Refusal::ChallengeAfterOutput)
    } else {
        Action::Pass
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
        let (size, challenge) = (
            Refuse(Refusal::TerminalResourceLimit),
            Refuse(Refusal::ChallengeAfterOutput),
        );
        for (oversized, late, expected) in [
            (false, false, Pass),
            (false, true, challenge),
            (true, false, size),
            (true, true, size),
        ] {
            assert_eq!(action(false, oversized, late), expected);
            assert_eq!(action(true, oversized, late), PreserveSettled);
        }
    }

    #[test]
    fn a_refused_handoff_names_its_place_and_claims_no_cause() {
        use Refusal::*;
        for (refusal, path) in [
            (TerminalResourceLimit, "/error"),
            (ChallengeAfterOutput, "/error"),
            (OutputResourceLimit, "/output"),
            (ReservedProviderCode, "/error/code"),
        ] {
            assert_eq!(refusal.report(), (path, "ERR_EXECUTION_FAILED"));
        }
    }
}
