//! Operation-invoker 0.1 opening and invocation error structure.
//! The ordered selection is a control, never a value or a credential.
pub(crate) const OPEN: &[&str] = &["interface", "operation", "binding", "selection", "context"];
pub(crate) const ERROR: &[&str] = &["code", "data"];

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
