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
    Supports,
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
    Probe: Supports => Pick, Scan;
    Gather: Candidates => Read, Read;
    Read: Next => Ask, Count;
    Ask: Supports => Remember, Read;
    Remember: Save => Read, Read;
    Count: Empty => Unavailable, Unique;
    Unique: Single => ReturnOne, Alternatives;
    Pick: Choose => Pick, Pick;
    ReturnOne: Sole => ReturnOne, ReturnOne;
    Alternatives: Ambiguous => Alternatives, Alternatives;
    Absent: Unknown => Absent, Absent;
    Unavailable: Missing => Unavailable, Unavailable;
}
