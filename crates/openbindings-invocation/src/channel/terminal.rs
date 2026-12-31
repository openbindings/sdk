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

/// Selection errors belong to the operation invoker even if a provider
/// returns one after it has accepted the binding.
pub(crate) fn provider_refusal(code: &str) -> Option<Refusal> {
    crate::roles::SELECTION_ERRORS
        .contains(&code)
        .then_some(Refusal::ReservedProviderCode)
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

/// Who ends an invocation's input. Settlement ends it for the provider too.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Closer {
    Caller,
    Provider,
    Settlement,
}

/// What ending input does to accepted values the provider has not received,
/// and whether the caller gets a notice behind the outputs committed so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Closing {
    pub(crate) discard: bool,
    pub(crate) notice: bool,
}

/// `closed` tells whether the provider's side had already ended. Accepted
/// values still drain after the caller finishes. Values the provider has not
/// taken when it stops, or when the invocation ends, are discarded.
pub(crate) fn close(by: Closer, closed: bool) -> Closing {
    Closing {
        discard: !matches!(by, Closer::Caller),
        notice: matches!(by, Closer::Provider) && !closed,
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
    fn only_a_providers_first_closure_is_an_event() {
        for (by, discard) in [
            (Closer::Caller, false),
            (Closer::Provider, true),
            (Closer::Settlement, true),
        ] {
            for closed in [false, true] {
                let notice = matches!(by, Closer::Provider) && !closed;
                assert_eq!(close(by, closed), Closing { discard, notice });
            }
        }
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
