//! All policy branches live here. Both executors supply observations and
//! implement the actions. Neither executor determines a transition.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    Direct,
    Lookup,
    Identify,
    Ordered,
    Advance,
    Belongs,
    Rewind,
    /// Ask once per exact kind in this selection, including negative answers.
    /// Preflight and a later invocation each make their own observations.
    SupportsKindOnce,
    Candidates,
    Next,
    Save,
    Empty,
    Single,
    Choose,
    Sole,
    Ambiguous,
    Unknown,
    Missing,
}

/// A lookup is scoped to one selection and keyed by the exact kind.
/// A negative answer is as conclusive for its siblings as a positive one.
#[derive(Clone, Copy, Debug)]
pub enum Support {
    QueryAndStore,
    Recall,
}

pub fn support(cached: bool) -> Support {
    if cached {
        Support::Recall
    } else {
        Support::QueryAndStore
    }
}

macro_rules! program {
    ($($state:ident: $action:ident => $yes:ident, $no:ident;)*) => {
        #[derive(Clone, Copy)]
        pub enum State { $($state,)* }
        pub const START: State = State::Begin;
        pub const STEPS: &[(Action, State, State)] = &[
            $((Action::$action, State::$yes, State::$no),)*
        ];
    }
}

program! {
    Begin: Direct => Find, Resolve;
    Find: Lookup => Pick, Unavailable;
    Resolve: Identify => Mode, Absent;
    Mode: Ordered => Validate, Gather;
    Validate: Advance => Check, Restart;
    Check: Belongs => Validate, Unavailable;
    Restart: Rewind => Scan, Scan;
    Scan: Advance => Probe, Unavailable;
    Probe: SupportsKindOnce => Pick, Scan;
    Gather: Candidates => Read, Read;
    Read: Next => Ask, Count;
    Ask: SupportsKindOnce => Remember, Read;
    Remember: Save => Read, Read;
    Count: Empty => Unavailable, Unique;
    Unique: Single => ReturnOne, Alternatives;
    Pick: Choose => Pick, Pick;
    ReturnOne: Sole => ReturnOne, ReturnOne;
    Alternatives: Ambiguous => Alternatives, Alternatives;
    Absent: Unknown => Absent, Absent;
    Unavailable: Missing => Unavailable, Unavailable;
}
