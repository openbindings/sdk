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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_challenge_requires_no_committed_output() {
        assert!(forbidden_challenges(false).is_empty());
        assert_eq!(forbidden_challenges(true), &["CONTEXT_REQUIRED"]);
    }
}
