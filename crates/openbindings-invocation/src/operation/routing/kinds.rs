//! Peer selection is possible only for a whole set of supported kinds.
//! The host supplies key and exact kind membership for the current row.
//! For a named answer both sets are singletons. For advice they describe
//! the complete set of reported keys and the kinds those keys carry.

#[derive(Clone, Copy, Debug)]
pub(crate) enum Observation {
    NextBinding,
    NextListed,
    Key,
    Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    SoleForKind,
    SiblingKey,
    SiblingKind,
    FirstForKind,
    ListedKind,
    ListedKey,
    WholeKinds,
    ReportedKind,
    ReportedKey,
    Confirm,
    Reject,
}

/// State, observation, next on true, next on false. Each scan starts at
/// the corresponding membership or advice check, after address validation.
pub(crate) const STEPS: &[(State, Observation, State, State)] = {
    use Observation::*;
    use State::*;
    &[
        // An automatic winner cannot have a second candidate of its kind.
        (SoleForKind, NextBinding, SiblingKey, Confirm),
        (SiblingKey, Key, SoleForKind, SiblingKind),
        (SiblingKind, Kind, Reject, SoleForKind),
        // The first listed key of the reported kind would have won.
        (FirstForKind, NextListed, ListedKind, Reject),
        (ListedKind, Kind, ListedKey, FirstForKind),
        (ListedKey, Key, Confirm, Reject),
        // Advice may omit a kind, never one of its candidates.
        (WholeKinds, NextBinding, ReportedKind, Confirm),
        (ReportedKind, Kind, ReportedKey, WholeKinds),
        (ReportedKey, Key, WholeKinds, Reject),
    ]
};

#[cfg(test)]
mod tests {
    use super::{Observation::*, STEPS, State::*};

    #[test]
    fn kind_claims_respect_the_source_of_each_scan() {
        // Three distinct sources. u and w share a kind, v does not.
        let check = |mut state, listed: &[u8], reported: &[u8]| {
            let kind = |key| key == b'v';
            let mut all = b"uvw".iter().copied();
            let mut order = listed.iter().copied();
            let mut current = None;
            for _ in 0..32 {
                if state == Confirm || state == Reject {
                    return state == Confirm;
                }
                let (from, observation, yes, no) = STEPS[state as usize];
                assert_eq!(from, state);
                let fact = match observation {
                    NextBinding => {
                        current = all.next();
                        current.is_some()
                    }
                    NextListed => {
                        current = order.next();
                        current.is_some()
                    }
                    Key => reported.contains(&current.unwrap()),
                    Kind => reported.iter().any(|&k| kind(k) == kind(current.unwrap())),
                };
                state = if fact { yes } else { no };
            }
            panic!("kind scan did not terminate");
        };
        assert!(check(SoleForKind, b"", b"v"));
        assert!(!check(SoleForKind, b"", b"u"));
        assert!(!check(SoleForKind, b"", b"w"));
        assert!(check(FirstForKind, b"uuv", b"v"));
        assert!(check(FirstForKind, b"wwu", b"w"));
        assert!(!check(FirstForKind, b"uvw", b"w"));
        assert!(!check(FirstForKind, b"v", b"u"));
        assert!(check(WholeKinds, b"", b"wu"));
        assert!(check(WholeKinds, b"", b"vuw"));
        assert!(!check(WholeKinds, b"", b"uv"));
        assert!(!check(WholeKinds, b"", b"vw"));
    }
}
