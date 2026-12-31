//! Edit wire rules shared by the batch reader and the generated host preflight.
//! Keep this module dependency-free for tools/emit-budget.rs.
pub(crate) const ENVELOPE_DEPTH: usize = 2;
pub(crate) const OP: &str = "op";
pub(crate) const POINTER: &str = "pointer";
pub(crate) const VALUE: &str = "value";
pub(crate) const FIELDS: [&str; 3] = [OP, POINTER, VALUE];
pub(crate) const SET: &str = "set";
pub(crate) const REMOVE: &str = "remove";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Set,
    Remove,
}

pub(crate) fn operation(
    op: Option<&str>,
    extra: bool,
    pointer_text: bool,
    value: bool,
) -> Result<Operation, (&'static str, &'static str)> {
    let operation = match op {
        Some(SET) => Operation::Set,
        Some(REMOVE) => Operation::Remove,
        _ => return Err(("invalid-edits", "Expected an edit op of set or remove.")),
    };
    if extra || (operation == Operation::Remove && value) {
        return Err(("invalid-edits", "Unexpected edit member."));
    }
    if !pointer_text {
        return Err(("invalid-pointer", "Edit pointers must be strings."));
    }
    if operation == Operation::Set && !value {
        return Err(("invalid-edits", "Set edits require a value."));
    }
    Ok(operation)
}
