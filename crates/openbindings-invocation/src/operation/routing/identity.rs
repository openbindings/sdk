//! A decoded response can confirm the peer's selection, never choose a local
//! replacement. Membership is requested only when the name may be adopted.
pub(crate) const SELECTION_ERRORS: [&str; 2] =
    ["ERR_OPERATION_NOT_FOUND", "ERR_BINDING_SELECTION_REQUIRED"];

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
