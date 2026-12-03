# Pattern search admission

The default ceiling remains 250,000,000 SDK work units for one uncancellable
pattern search, on either matcher. These are conservative algorithmic work
units, not elapsed time or processor instructions. No dependency is modified
or newly enabled.

## Capture-free PikeVM

The pinned regex-automata 0.4.18 implementation is
`nfa/thompson/pikevm.rs`: `is_match` uses `earliest(true)` and `search_slots`
with no capture slots. `search_imp` processes at most input bytes plus one
positions. `nexts` visits each active state once per position.
`epsilon_closure_explore` inserts into a sparse visited set before expanding
a state, so each state's outgoing epsilon edges expand at most once per
position. Duplicate insertion attempts are covered by their incoming edges.
The engine has no prefilter here. Capture copying/restoration has zero slots.
The Reader emits only scalar-consuming atoms, start/end assertions and ASCII
word boundaries; it refuses the non-word-boundary form that can split UTF-8.
Consequently the empty-match UTF-8 split filter does not restart these searches.

The retained bound is the sum of four units per state plus four per outgoing
edge, with one unit per position for the outer loop. Binary unions have two
edges. Dense and byte-range transitions follow at most one edge. Look assertions
retain the conservative 32-edge allowance except Start and End, which each
perform one offset comparison and follow at most one edge.

Sparse transitions are different: `SparseTransitions::matches_byte` in
`nfa/thompson/nfa.rs` scans ranges, but follows at most one edge. A range costs
at most three comparisons (the ordered-scan check and both interval endpoints).
The eight-unit byte-range allowance contains two comparisons and six units for
state/edge processing, including closure insertion and stack bookkeeping.
Thus `6 + 3 * ranges` bounds a sparse state's work. We use the smaller of this
bound and the existing `4 * (ranges + 1)` bound. This does not assume binary
search, compiler removal of redundant comparisons, or favorable input bytes.

For a start-anchored NFA, there is only one start closure. The existing HIR
`maximum_len()` bounds every consuming path. When finite, at most that many
bytes plus one delayed match step can be visited before the active set empties.
We therefore charge `min(input_bytes, maximum_len + 1) + 1` positions. The
extra position is conservative. Unbounded or unanchored programs retain the
input-length bound. Computing the HIR property requires no additional traversal.

For an unanchored program whose full-input bound exceeds the ceiling, the one
search uses a prefix span of at most `ceiling / weight - 1` bytes. The engine
still receives the complete haystack, so end and word-boundary assertions do
not see an invented boundary. A match in that span proves a whole-input match.
No match in a shortened span returns `pattern-search-work-limit`, never Fails.
There is no retry or uncharged preflight search. Anchored hostile patterns are
refused before engine entry rather than spending the ceiling on a prefix.

## Simple matcher

The existing normalized-form weight remains unchanged. Its finite inspection
bound comes from the actual matcher: literal steps inspect their byte count,
other fixed steps consume at most four bytes per scalar, and a finite final
run reads at most its maximum plus one scalar. Without an end anchor the last
run only reads its minimum. An unbounded final run retains the full input bound.
The table fast path represents the same fixed steps. A final end check reads
the remaining slice's length, not its contents.

Both bounds are computed once during preparation. The per-value charge uses
constant-time arithmetic. Cancellation and cumulative work charging keep their
existing precedence. Retained program and allocation accounting include the
additional inline inspection bound.

## Backtracking matcher

A pattern with lookaround or a backreference that the linear engine cannot
match, `src/pattern/backtrack.rs`, follows ECMA-262 11th edition section
21.2.2: a quantifier resets its atom's captures on each iteration and refuses
an empty iteration past its minimum, lookaround is atomic, a lookbehind
matches right to left, and a reference to a group that has not matched
matches the empty string. A search tries each code point boundary in turn, as
`RegExpBuiltinExec` advances with the `u` flag. No existing crate fit unmodified.
fancy-regex 0.19.2, already present through jsonschema, departs from ECMA-262
(a reference to a group that has not matched fails, and captures persist
across iterations), and its limit counts backtracks rather than work. regress
0.12.0 follows ECMA-262 but cannot bound a search. jlens-regress 0.35.1, a
fork of regress maintained with the jlens JSONata engine, checks an interrupt
every 1,024 steps, with the work between checks bounded only by the pattern
and text lengths, and would be a new dependency.

The search is not cancelled from outside, so it counts its own steps. A step
runs one instruction, with its set lookup (a binary search over the set's
ranges), or takes back one choice. A backreference comparison takes one more
step for each 16 bytes compared, an iteration's capture reset one for each
capture, and leaving a lookaround one for each record it drops. Each step is
charged 16 SDK work units. On the reference host (macOS arm64, Rust release,
2026-12-02), steps of exponential searches through alternation, nested
quantifiers, lookaround, property sets and per-iteration capture resets took
1.2 to 6.1 ns each. Searches stopped by the default ceiling took 57 to 80 ms
natively and 72 to 131 ms in Node v22.23.0's Wasm, within the linear engine's
costliest admitted shape (122 ms and 193 ms in the 2026-11-14 calibration in
`docs/performance-boundaries.md`). A search that would pass
`pattern_search_work_units` stops with `pattern-search-work-limit`, and one
that would pass the caller's remaining cumulative cap first with
`evaluation-work-limit`; the steps taken are charged.

The matcher keeps a record for each choice it may take back and each capture,
count and lookaround it may restore. Its stack, with room for doubling, takes
from what remains of `evaluation_sdk_reservation_bytes`; past it the search
stops with `semantic-analysis-memory-limit`. Each stop gives no verdict. The
compiled lane does not run these patterns: a schema holding one keeps only its
Original plan. Building the matcher is charged as reading its source again
plus 384 bytes for each source byte; a run of `.`, the costliest, measured
about 240.

## Public regression corpora

`tests/fixtures/pattern-work-ordinary.json` specifies expected verdicts with a
250,000,000-unit ceiling and a target of zero false NoVerdicts.
`tests/fixtures/pattern-work-hostile.json` specifies rejection at that same
ceiling. `tests/pattern_search_work.rs` runs both through supplied roots and
document operation inputs, using both evaluate and explain. There is no
elapsed-time assertion. The hostile bound prevents engine entry; cache setup
is separately bounded by the existing work and storage controls.

Explanation first uses the same lane selection as evaluation. If the compiled
lane establishes failure, one Original diagnostic pass may enrich it. Exhausted
diagnostic work, storage or cancellation leaves that failure intact, with
incomplete problems. Limits select no lane: the compiled `pattern` keyword
charges each search with this same bound, leaves a search past the ceiling to
Original, and counts its charges against a caller's cumulative work cap.
