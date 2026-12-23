# OpenBindings context

Exact context objects and `{message, schema}` challenges shared by the optional
interface companions. This applies the [context document at the pinned interface
revision](https://github.com/openbindings/interfaces/blob/f58cdbdadf40b4752a6c6084f2621ba0fff0ff9d/context/README.md).

```rust
use openbindings::JsonValue;
use openbindings_context::{Context, ContextChallenge};

let context = Context::try_from(JsonValue::parse(r#"{"apiKey":"provided-for-this-attempt"}"#)?)?;
let challenge = ContextChallenge::try_from(JsonValue::parse(
    r#"{"message":"An API key is required.","schema":{"type":"object","properties":{"apiKey":{"type":"string","writeOnly":true}},"required":["apiKey"]}}"#,
)?)?;
assert_eq!(challenge.message().as_str().as_deref(), Some("An API key is required."));
assert!(context.value().member("apiKey")?.is_some());
# Ok::<(), Box<dyn std::error::Error>>(())
```

`Context::new(JsonObject)` and `TryFrom<JsonValue>` return `CarrierError`
(`ExpectedObject` or `DuplicateMember` at the context root) and leave members
opaque. `CarrierError` is the one shape error of every interface carrier the
companions admit: `kind()` gives a Copy, non-exhaustive `CarrierErrorKind` and
`pointer()` locates the failure relative to the admitted carrier, using only fixed
field names and indices.

Context admission is SDK policy: every object in context, including objects
inside arrays, must have unique decoded member names. The pinned context
document is silent on duplicates. This follows the parser-differential reason
in [OBI-01](https://github.com/openbindings/spec/blob/7f9d9b6980325d4ad90e7696ff857af7a2d15cf2/openbindings.md#10-conformance):
the same bytes can yield different values across parsers. Context is an opaque
JSON object the caller provides by value on each attempt. It can carry a
credential, an approval or a configuration value the artifact does not supply.
In an invocation request it holds what the OpenBindings specification calls
binding context. A source check or pull uses the same object for what the kind
needs to reach the source. Reading a source is not an invocation through one of its
bindings, so that is not binding context.
The SDK refuses ambiguity without interpreting members, using the exact JSON's
existing duplicate index. Every request decoder
that admits a context member applies the same check and reports it through its
own error type.

`ContextChallenge` checks the closed outer carrier, a nonempty message and an
object-form schema, refusing with `CarrierError` at `/message`, `/schema` or the
challenge root. It preserves the exact schema, including the `oauth2`
acquisition annotation, without evaluating it. An object-form schema is not a
schema-validity proof.
The message accessor preserves JSON strings that cannot be represented by `&str`.

To check an acquired context object, supply `challenge.schema().into_value()` as an
`openbindings::ExternalSchema` under a URI the caller chooses, build
`ExternalSchemas`, then call `resources.prepare(uri, &evaluator)` and evaluate the
context value. The URI is the resource's retrieval identity for relative
references and diagnostics; its own `$id` governs the reference base when present.
Supply referenced resources in the same set. This prepares the challenge schema
as its own root through the usual evaluator seam, preserving `#/$defs/...` and
`{"$ref":"#"}` without embedding it in an OBI. Handle preparation failure separately
from value outcomes. Passing the schema still leaves disclosure and retry choices
with the application.

Clones share immutable JSON storage. Debug and error formatting omit producer and
caller data. Acquiring context, deciding what to disclose, combining sources,
storage and retry policy belong to the application. This package performs no I/O
and depends only on the core's exact JSON API. It adds no OBI document fields.

Borrow an admitted carrier's exact object with `value()`; use `value().clone()`
when an owned object is needed. On interface carriers, `to_json` means bounded
encoding, as on invocation errors and requests.

Applications that keep context for reuse key each value by the exact source entry:
source key, kind and exact data. Absent data differs from JSON null. If any of
these changes, the changed entry starts with no kept context and the application
acquires what the producer asks for again. Context never becomes source data.

Source checking and pulling use `ContextChallengeResult` when the source needs
context. Its exact JSON answer is `{challenge}`. A service's own context challenge
still travels through invoker error data.
