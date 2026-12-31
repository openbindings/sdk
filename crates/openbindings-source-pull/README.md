# OpenBindings source pulling

`PULL_SOURCE` is the full pinned source-puller operation key for aliases and
support claims. `CarrierError` and `CarrierErrorKind`, the one shape error of
every interface carrier, are re-exported with `Context` and `ContextChallenge`.

For a complete protocol implementation walkthrough, read
[writing a kind implementation](https://github.com/openbindings/sdk/blob/main/docs/writing-a-kind.md).

This unpublished companion implements source-puller version
0.1 at interfaces revision `2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5`.
It carries additions to one original document and the report for the
pulled source. Kind implementations own source interpretation and projection.
A report is a producer claim, not proof of live availability or fidelity.

Checked pulls and `PullResult::validate_for` return
`PullValidationError::UnsupportedNativeReferences` for a proof that uses
native references. The checked caller stops before provider work.
A report addresses entries in one authored document and cannot assign edits
to shared targets or other owners. Keep the original proof and its resources.

All additions undergo the same document assessment. A new native hop in
the prospective document also prevents transfer. Input locations in `existing`, `through`, `references` and `alsoIdentifies`
use JSON Pointer tokens without the leading slash. For instance
`operations/a/input` is the input slot of `a`, while `operations/a~1input` is the
operation `a/input`. Escape tilde as `~0` before escaping slash as `~1`.
Percent signs are literal. Ordinary key fields and entry-only labels such as
`uses` and `item` retain the exact key after the first slash. The interface's
descriptions state these forms.

The carriers preserve exact JSON, allowed output metadata and absence versus null.
`OmittedEntry` borrows `item`, `existing`, `also_identifies`, `offered`, `through`
and `identifier` through accessors using the pinned
[Report contract's label forms](https://github.com/openbindings/interfaces/blob/2443b2d14f57da066b5d62ca6cf5d9b178fbd8c5/source-puller/README.md#report); absent
members stay `None`. A proposal carries only fields the kind owns. Unknown metadata does not propose an edit. The TypeScript package has no source pulling.

On an `unassessed` entry, `ExistingEntry::judged_parts_current()` reads the
puller's finding that every part it judged is current. A missing finding gives
no assurance. The kind still explains the uncertainty with its reason code and
message, and the pull remains incomplete. Callers choose how to use the finding.

`AddedEntry::notices()` and `ExistingEntry::notices()` read source facts in
report order. Each `PullNotice` carries the kind's code, a message and optional
structured details. For example, a binding's notice can say that the source
marks its target deprecated. It changes no authored field, proposal, status or
completeness. The operation's and binding's deprecation fields express the
author's recommendation (OpenBindings §5.1 and §5.3).

`PullRequest` retains a complete `ConformantDocument`, the pulled source's key and
optional shared `Context` and optional `keyPrefix`. Use
`PullRequest::with_key_prefix` to supply a nonempty prefix from Rust. The puller
reads the exact string with `key_prefix()` and
applies it to its projected keys and references.
`PullRequest::from_json` applies the shared
[SDK admission policy](https://github.com/openbindings/sdk/blob/main/crates/openbindings-context/README.md)
to context and refuses an object anywhere in it that repeats a decoded member
name as `RequestError::Shape` holding a `CarrierError` of kind
`DuplicateMember` at `/context`.
`SourcePuller` supplies borrowed finite work and its
own native operational error through `handle_pull_source`. Import `SourcePullerExt`
to call the SDK-owned `pull_source` method directly on the implementation. It checks source existence before dispatch,
then checks that each added binding names the pulled source, key/alias collisions,
report coverage, operation keys, uses labels and input-document labels in binding
`references` and omitted `existing`, `alsoIdentifies` and `through` fields.
Input-document labels use map keys, with operation slots required to exist. It does
not check that added keys carry the request's `keyPrefix`, which the puller applies.
It validates the pulled document
with all additions before returning
`PullOutcome::Pulled((result, pulled))`. The pulled document retains
the original JSON limits. `PullOutcome::Challenge` carries the source's
`ContextChallengeResult` as an answer, before any addition or report checks. The original remains
unchanged and stale proposals are never applied.
Use `pull_source_with_limits(request, control, limits)` for caller-selected limits.
The blanket implementation cannot be overridden by a kind implementation; explicit calls to
`handle_pull_source` bypass its checks. Local checked failures are `PullError`.

`SourcePuller` is not a trait object, because its future borrows the provider. A
host serving several kinds holds each puller as a `BoxSourcePuller<E>` (`Send`
futures) or `LocalBoxSourcePuller<E>` (local futures), built with the function
mapping the puller's native error to the host's `E`. Both implement
`SourcePuller`, so `pull_source` works over them; each call allocates its future
once.

```rust
use openbindings::ConformantDocument;
use openbindings_source_pull::{CancellationToken, PullError, PullOutcome, SourcePullerExt, PullRequest, SourcePuller};

async fn inspect<P: SourcePuller>(provider: P, document: ConformantDocument)
    -> Result<Option<bool>, PullError<P::Error>>
{
    let request = PullRequest::new(document, "catalog");
    let answer = provider.pull_source(request, CancellationToken::new()).await?;
    Ok(answer.into_pulled().map(|(result, _)| result.report().is_complete()))
}
```

`is_complete` means exhaustive with no implementation-unsupported omission and
no unassessed existing entry. It
does not independently verify that the source was read. A context challenge is
returned to the caller; no context collection, source check, retry or source
operation is performed automatically. Dropping pending work cancels its child
token before dropping the provider's future. On cancellation that future is
never polled again, so it cannot perform async cleanup afterward. The token lets
detached work and synchronous loops stop cooperatively; synchronous `Drop` can
release resources held by the future.

`Display` prints each SDK error's own layer; `Debug` hides provider payloads.
When the native error implements `std::error::Error + 'static`,
`PullError::source()` leads to `PullFailure`, then to that native error.
Validation failures are sources too. Apply the application's disclosure policy
before printing a native cause or a cause chain.

`PullFailure::map_error` and `PullError::map_error` consume the failure and map
only its native error parameter with an `FnOnce`. Local validation failures and
both cancellation layers pass through unchanged, without
calling the closure. A concrete host combining kinds can use
`failure.map_error(HostError::FirstKind)` without matching unknown variants.
`RequestError`, `PullValidationError`, `PullFailure` and `PullError` are
non-exhaustive. Refuse an unknown failure or propagate it unchanged.

`CarrierError` is a struct with `kind() -> CarrierErrorKind`, a Copy category,
and `pointer() -> Option<&openbindings::Pointer>`. A malformed `added`, `existing`
or `omitted` row is located as `/existing/1`, or `/report/existing/1` when admitted
through `PullResult::from_json`. Nested loss and proposal failures identify their
enclosing row. Other failures may have no pointer. Formatting never repeats
supplied names, messages or data; `Display` retains the category's fixed wording. Both category formatters omit
labels, including caller-constructed labels; inspect them through `kind()`.

`PullValidationError::Relationship` carries a `RelationshipError` struct with
`kind() -> RelationshipErrorKind`, a Copy, non-exhaustive category, and
`pointer() -> Option<&openbindings::Pointer>`. Report failures identify their
exact row, such as `/report/added/2`, including nested proposal and label checks.
Conflicting report rows identify the later row. A missing coverage row or an
addition with no corresponding report row has no pointer. `Display` omits
locations. `PullValidationError::source()` exposes the relationship cause, as it
does edit and version errors. Failure mapping preserves both category and pointer.
`RequestError::Shape` and `PullValidationError::LimitExceeded` also omit caller-built
labels from formatting; read the label through `CarrierError::kind()` or by
matching the variant.

`PullResult::validate_for` also checks an already supplied result and returns the
pulled document after establishing its OpenBindings conformance. Offered
schema identity behind a reuse claim, faithful execution, live availability,
change judgments and needs hidden in binding data remain the responsibility of
the kind or caller. Treat the validated document as prospective. Even for
a whole pull, each binding marked `reused` needs the author's explicit choice.
Omit and report any entry or proposal that depends on an unchosen binding,
including through other additions. To keep part of a pull, a caller inserts
the remaining chosen bindings, their operations when added, and what their
`uses` names. Follow schema references to further additions, including references
through existing entries. Each reached added binding brings its own operation
and `uses`. Repeat until nothing new comes in, then validate the edited snapshot.
Apply permitted proposal fields through explicit edits and follow their schema
references and binding data `uses` the same way. The source-pull consumer's
[`using_the_result.rs`](https://github.com/openbindings/sdk/blob/main/examples/source-pull-consumer/src/using_the_result.rs)
shows both as application code.

`PullLimits` defaults to 32 MiB request/response handoffs, 100,000 indexed entries
and uses labels, no relationship work cap (`max_relationship_work: None`),
and 64 MiB of conservative reservations for storage held at once. Each uses
check releases its scratch, and relationship indexes drop before edit metadata
is built. A time bound is the caller's choice through `WorkControl` cancellation
or `Some(work_units)`; units are not a portable duration. See the dated
[measurements](https://github.com/openbindings/sdk/blob/main/docs/performance-boundaries.md#limits-principle-november-2026). They exclude provider work and
already admitted carriers. Rebuilding and validating the pulled document
uses the original document's JSON and finding limits. The SDK checks
cancellation before and after those synchronous calls.
Requests read through `from_json` are admitted before caller limits, so byte
consumers should first choose explicit JSON parsing limits. Native operational
errors are not measured as JSON; exact context challenges are.

The default memory and entry limits support the intended 10,000-item catalog
workflow. Checked B-tree search accounting follows the supported Rust node
fanout when a caller selects a work cap. Wider keys, denser relationships or
larger retained indexes may require caller-selected memory limits.
These allowances are SDK policy, not specification
requirements or a whole-call memory guarantee.

Binding proposals carry `data`, `input`, `output`, or a nonempty `remove` list
naming the fields the kind would no longer write. Source proposals carry `data`
or `remove: ["data"]`. Schema proposals carry `{schema}`. Omission leaves
a field unchanged; `data: null` sets null. Applying proposals remains the caller's
explicit edit. Added entries carry a nonempty array of `lossy` disclosures when
needed. Exhaustive reports carry no limitation.

`uses` on an added entry names other additions the binding's data needs; on a
binding proposal it names what the proposed `data` needs. A schema reference
shows its own target and is left out. The list is not transitive. Each label is
`<map>/<key>`, names an addition, appears once and does not name its own binding.
Only the kind can establish needs hidden in binding data. Schema proposals have
no `uses` accessor; an additional member with that name is retained as unknown
metadata. Existing binding `references` name what the data refers to in the
input document; follow schema references for what those entries reach in turn.

Qualification includes the 45 pinned pull-report cases (33 valid, 12 invalid, three of them reusing operations
through a recursive schema under the accounted-reference rule), six published report examples and one challenge example,
74 independently designed controls and two illustrative kind consumers. The old
inspection/synthesis companions and consumers are removed; full SDK integration
and final performance qualification remain separate work.

Borrow an admitted carrier's exact object with `value()`; use `value().clone()`
when an owned object is needed. On interface carriers, `to_json` means bounded
encoding, as on invocation errors and requests.

The source-puller reference rule applies to reuse and existing entries alike.
The offered item's additions or the puller's report account for reference targets.
Corresponding references with the same spelling can then remain leaves, including in recursive schemas. Use the
comparison companion's `identical_with_references` for that identity question.
This crate validates carriers, report relationships and the pulled document;
it does not reconcile offered schemas or assess a reuse claim's identity.
