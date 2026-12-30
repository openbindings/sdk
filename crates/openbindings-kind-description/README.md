# OpenBindings kind description

`LIST_KINDS`, `DESCRIBE_KIND` and `CHECK_SOURCE` are the full pinned operation
keys for aliases and support claims. Disclosure checks use the invocation and
source-pull crates' operation constants. `CarrierError` and `CarrierErrorKind`,
the one shape error of every interface carrier, are re-exported with `Context`
and `ContextChallenge`. Checks also use the shared `ContextChallengeResult`.

For a complete protocol implementation walkthrough, read
[writing a kind implementation](https://github.com/openbindings/sdk/blob/main/docs/writing-a-kind.md).

Exact carriers and directly callable implementations of the kind-descriptor interface:
listed kinds, kind descriptions, check disclosures, proposed sources and checked
source entries. Support is a list of operation keys claimed by the provider for
that kind. An absent operation key makes no claim.

Constructors check carrier shape and retain original JSON. Allowed unknown output
members and extensions survive; absent data differs from present null. Data
schemas remain exact object/boolean values. These carriers prove neither document
conformance nor JSON Schema validity, availability, trust or permission to execute.
Applications inspect `CheckDescription::executes` before choosing to perform a
check. Context is supplied separately from the source entry authored afterward.

Use `DescribeKindRequest::new(kind)` or
`CheckSourceRequest::new(kind, data, context)` to construct requests from typed
values. Both apply the same carrier checks as `from_json`, escape the kind name,
and use default exact-JSON admission limits. Data and context retain their exact
JSON and number spellings. Data may retain duplicate nested members. Context
follows the shared
[SDK admission policy](https://github.com/openbindings/sdk/blob/main/crates/openbindings-context/README.md):
`CheckSourceRequest::from_json` refuses an object anywhere in it that repeats a
decoded member name as `CarrierErrorKind::DuplicateMember`.

A kind writes its records with typed builders rather than assembled JSON:
`KindSummary::builder(kind)`, `KindDescription::builder(kind, description)`, the
disclosures' `new(description, executes)`, `SourceEntry::new(kind, data)` and
`CheckRejection::new(code, message, data)`. Each admits the published JSON
through the carrier's `from_json`, so a built carrier passes exactly the checks a
decoded one does and a refusal is the same `CarrierError` at the same location.

```rust
use openbindings_kind_description::{CHECK_SOURCE, CheckDescription, KindDescription};

let description = KindDescription::builder("example.memory@1", "Values kept in memory.")
    .supports([CHECK_SOURCE])
    .check(CheckDescription::new("Reads one local entry.", false)?)
    .build()?;
assert!(!description.check().unwrap().executes());
# Ok::<(), openbindings_kind_description::CarrierError>(())
```

`CarrierError` is a struct with `kind() -> CarrierErrorKind`, a Copy,
non-exhaustive category, and `pointer() -> Option<&openbindings::Pointer>`.
Locations are relative to the admitted carrier: `/description` for a standalone
disclosure, `/pull/description` inside a kind description, or `/supports/2` for a
support entry. Ambiguous member names identify their containing object; opaque
context failures identify `/context`. Category conversion alone has no pointer.
Labels remain inspectable through `kind()`, but both `Display` and `Debug` omit
all labels, including caller-constructed labels.

To evaluate proposed data against `KindDescription::source_data()` or
`binding_data()`, supply that exact `JsonValue` as an `openbindings::ExternalSchema`
under a URI the caller chooses, build `ExternalSchemas`, then call
`resources.prepare(uri, &evaluator)`. The URI is the resource's retrieval identity
for relative references and diagnostics; its own `$id` governs the reference base
when present. Supply referenced resources in the same set. The resource is its own
schema root, so `#/$defs/...` and `{"$ref":"#"}` stay inside it. Preparation failure is
separate from every data value outcome. This uses the same evaluator seam as
contained operation schemas and needs no synthetic OBI or `openbindings::Schema`.

`KindDescriptor` provides the two capability queries; `SourceChecker` provides
source checking. Their borrowed futures require no async runtime, `Send` bound or
implicit network access. Implement `handle_list_kinds`, `handle_describe_kind` and
`handle_check_source` as appropriate. Import `KindDescriptorExt` or `SourceCheckerExt`
to call the checked `list_kinds`, `describe_kind` and `check_source` methods.
Their SDK-owned blanket implementations apply carrier handoff limits, exact
request/response kind matching and cooperative cancellation. The corresponding
`*_with_limits` methods take caller-selected `DescriptionLimits` as the last argument.
Explicit `handle_*` calls bypass SDK checks. Local checked failures are `KindError`.

`CheckFailure::map_error` consumes a failure and maps only its native operational
error with an `FnOnce`. Cancellation passes through without calling the closure. `KindError::map_error` maps its
provider failure and preserves every local failure. A host combining kinds with
different errors can use `failure.map_error(HostError::FirstKind)`; for a checked
source check, use `error.map_error(|failure| failure.map_error(HostError::FirstKind))`.
These methods preserve future variants inside the defining crate, so a host does
not need a wildcard that invents an operational failure.

The roles' associated futures borrow the provider, so neither trait is a trait
object. A host serving several kinds holds each as a `BoxKindDescriptor<E>` or
`BoxSourceChecker<E>` (`Send` futures) or their `LocalBox*` twins (local futures).
`new(provider, error)` takes the function mapping the provider's native error to
the host's `E`; rejections, challenges and cancellation pass through. The twins
implement the role traits, so the checked calls work over them; each call
allocates its future once.
Providers own admission of their outputs. A transport, decoding or admission
failure uses `CheckFailure::Operational`. The three `CheckResult` answers are a
checked source entry, a rejection with code and readable message, or a source
context challenge. `CheckRejection::value` retains the complete `{rejection}`
envelope. `ContextChallengeResult::value` retains the `{challenge}` envelope.
The SDK leaves context acquisition and any next attempt to the caller.
Native errors are not serialized or measured as JSON carriers. `Display` prints
each SDK error's own layer and `Debug` keeps payloads hidden, including caller-built
`KindError::LimitExceeded` labels. Match the variant to read its label. Read a rejection's
`code()` and `message()` explicitly. For native errors implementing
`std::error::Error + 'static`, `KindError::source()` and `CheckFailure::source()`
retain the underlying cause. Apply the application's disclosure policy before
printing a native cause or a cause chain.

```rust
use openbindings::JsonValue;
use openbindings_kind_description::{
    CancellationToken, CheckFailure, CheckResult, CheckSourceRequest,
    KindError, SourceCheckerExt, SourceChecker,
};

async fn check_explicit_proposal<P: SourceChecker>(
    provider: &P,
    control: CancellationToken,
) -> Result<CheckResult, KindError<CheckFailure<P::Error>>> {
    // The application has already chosen to run the kind's disclosed check.
    let proposal = CheckSourceRequest::new(
        "example.embedded@1", Some(JsonValue::null()), None,
    ).unwrap();
    provider.check_source(proposal, control).await
}
```

Calls are lazy: dropping an unpolled future does not invoke a provider. Cancellation
before dispatch prevents it. While a call is pending, caller cancellation reaches
the provider's attempt token and wakes the caller. Dropping work cancels that
attempt before releasing the provider future; it never cancels the caller token.
Cancellation during provider cleanup takes precedence over handing off a result.
On cancellation the provider future is dropped and never polled again, so async
cleanup cannot run inside it afterward. Synchronous `Drop` can release held
resources. The attempt token is useful for detached work and synchronous loops
that stop cooperatively. The SDK does not undo effects already performed.

This unpublished companion applies interface version `0.1` at revision
`cefb97e8d86d96ab7a75c877bfbf48b6993b40dd`, alongside the OpenBindings 0.2 document
model. Interface and SDK versions are independent. The TypeScript package has no
kind description.

Descriptions carry `pull` exactly when `supports` names
`openbindings.source-puller.pullSource`, and `invoke` exactly when it names
`openbindings.binding-invoker.invokeBinding`. `PullDescription` and
`InvokeDescription` retain each disclosure's sentence and `executes` flag.
Unknown operation keys in `supports` remain valid claims. These disclosures do
not grant permission to execute.

Borrow an admitted carrier's exact object with `value()`; use `value().clone()`
when an owned object is needed. On interface carriers, `to_json` means bounded
encoding, as on invocation errors and requests.

`KindDescription::from_json` requires `check`, `pull` and `invoke` to be present
exactly when `supports` names `openbindings.kind-descriptor.checkSource`,
`openbindings.source-puller.pullSource` and
`openbindings.binding-invoker.invokeBinding`, respectively. A vendor operation
key alone does not admit a `check` disclosure.
