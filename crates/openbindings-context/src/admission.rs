//! Both hosts observe the same five facts about an immediate field.
//! Nothing inside the schema is inspected.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Fact {
    Missing,
    EmptyString,
    Text,
    Object,
    Other,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Problem {
    Missing,
    Empty,
    Type,
}

/// A closed object admits each declared member at most once. Required
/// fields and their shapes are checked separately, after scanning.
pub(crate) struct Closed<const N: usize>(pub(crate) [&'static str; N]);

pub(crate) const CHALLENGE: Closed<2> = Closed(["message", "schema"]);
pub(crate) const UNIQUE_CONTEXT_MEMBERS: bool = true;

/// Apply this after rejecting duplicate and unknown outer names. The Rust
/// emitter evaluates this same decision for each pair of lexical facts.
pub(crate) fn challenge(
    [message, schema]: [Fact; 2],
) -> Result<(), (Problem, &'static str, &'static str)> {
    let error = match message {
        Fact::Missing => Problem::Missing,
        Fact::EmptyString => Problem::Empty,
        Fact::Text => {
            let problem = match schema {
                Fact::Missing => Problem::Missing,
                Fact::Object => return Ok(()),
                _ => Problem::Type,
            };
            return Err((problem, CHALLENGE.0[1], "/schema"));
        }
        _ => Problem::Type,
    };
    Err((error, CHALLENGE.0[0], "/message"))
}
