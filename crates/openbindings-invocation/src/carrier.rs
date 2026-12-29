//! Operation-invoker 0.1 opening and invocation error structure.
//! The ordered selection is a control, never a value or a credential.
pub(crate) const OPEN: &[&str] = &["interface", "operation", "binding", "selection", "context"];
pub(crate) const ERROR: &[&str] = &["code", "data"];

/// Interpreting an admitted scalar code is separate from recognizing
/// provider roles or checking recovery advice for a particular request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorRule {
    Empty,
    Challenge,
    Opaque,
}

pub(crate) const ERROR_RULES: &[(&str, ErrorRule)] = &[
    ("", ErrorRule::Empty),
    (crate::roles::CHALLENGE, ErrorRule::Challenge),
];
pub(crate) const OTHER_ERROR: ErrorRule = ErrorRule::Opaque;

pub(crate) fn error_rule(code: &str) -> ErrorRule {
    ERROR_RULES
        .iter()
        .find_map(|&(name, rule)| (name == code).then_some(rule))
        .unwrap_or(OTHER_ERROR)
}

/// Only these invocation-interface codes may appear in SDK diagnostics.
/// Data and arbitrary application codes stay private.
pub(crate) const DIAGNOSTIC_CODES: &[&str] = &[
    crate::roles::CHALLENGE,
    "ERR_REFUSED",
    "ERR_CANCELLED",
    "ERR_EXECUTION_FAILED",
    "ERR_TRANSPORT_CLOSED",
    "ERR_FRAME_PROTOCOL",
    crate::roles::UNKNOWN,
    "ERR_BINDING_NOT_FOUND",
    crate::roles::CHOICE,
];

pub(crate) enum Address<T> {
    Operation(T),
    Binding(T),
}

/// Choose by presence before decoding the addressed name. An empty name
/// can be a lookup miss. It is not the absence of an address.
pub(crate) fn address<T>(
    operation: Option<T>,
    binding: Option<T>,
    selection: bool,
) -> Option<Address<T>> {
    match (operation, binding, selection) {
        (Some(name), None, _) => Some(Address::Operation(name)),
        (None, Some(key), false) => Some(Address::Binding(key)),
        _ => None,
    }
}

pub(crate) enum SelectionError {
    EmptyList,
    EmptyKey,
}

/// For a supplied list. Absence of selection is handled by the caller.
pub(crate) fn selection(empty_list: bool, empty_key: bool) -> Option<SelectionError> {
    match (empty_list, empty_key) {
        (true, _) => Some(SelectionError::EmptyList),
        (_, true) => Some(SelectionError::EmptyKey),
        _ => None,
    }
}
