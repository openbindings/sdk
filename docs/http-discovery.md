# HTTP discovery policy

Origins must first be RFC 3986 URIs, which are ASCII only: a non-ASCII domain
name such as `https://bücher.example` is refused in Rust and TypeScript, so pass
its IDNA A-label form, `https://xn--bcher-kva.example`. An admitted origin is
then parsed and serialized with the same WHATWG `url` implementation as reqwest.
It must have no credentials, resource path, query or fragment; a root slash is
accepted. By default, HTTPS is required except for normalized literal IPv4 127/8 and IPv6
`::1`. Names such as `localhost`, `.localhost` or `127.example` do not
establish loopback. Alternate IP spellings are normalized before admission and
`requested_url` records the normalized URL actually supplied to the transport.

An application can set `ClientOptions { allow_http: true, ..Default::default() }`
to admit plain HTTP origins by name or address, including `http://localhost`,
and HTTP-to-HTTP redirect hops on both native and portable discovery; TypeScript
uses `allowHttp`. The default is `false`. Plain HTTP exposes requests, credentials and documents
to network observation and modification. This is an application security
choice, not a requirement of the HTTP Discovery specification. HTTPS-to-HTTP
redirects are always refused, including after an HTTP-to-HTTPS upgrade.
Credentials in URLs, foreign schemes, origin framing, the ten-redirect cap and
the native credential-replay rule are unchanged.

`endpoint(origin)` keeps the default policy. Use `options.endpoint(origin)` to
construct a URL with the selected `ClientOptions` policy without I/O. A refused
plain-HTTP origin still returns `ConfigurationError` with code `origin-policy`;
its `Display` (and TypeScript error message) identifies the configured scheme
policy by writing Rust's `message` field, which is also available for explicit
inspection. Refused redirects still return a `TransportError` with
`ErrorKind::RedirectPolicy` and the observed redirect metadata.

The safe native constructor accepts the application's `ClientBuilder`, installs
the SDK redirect policy last and builds a reusable client. It follows 301, 302,
303, 307 and 308, resolves relative Location values, allows at most ten redirects,
and refuses every HTTPS-to-HTTP hop before dispatch, even to loopback. It also
refuses a hop whose target has the same origin as the preceding URL when that
preceding URL has a different origin from the original request. This prevents
credential replay in tower-http 0.6.11 / reqwest 0.13.5: tower-http restores the
original headers on each hop, while reqwest strips credentials only when the
next scheme, host or port differs from the immediately preceding hop. Thus
A -> B -> B is refused before the second request to B. A -> B, A -> A -> B and
A -> B -> A retain their ordinary behavior. Applications needing the refused
chains must use `Client::with_delegated_policy` and own credential policy across
every hop, as well as the scheme and redirect-limit obligations for the selected
`allow_http` policy. Delegation never permits an HTTPS-to-HTTP hop. A visible
301/302/303/307/308 with Location left unfollowed by the native host is a typed
redirect-policy refusal, including malformed Location that bypassed its callback.
SDK-owned refusals retain `ResponseMetadata` with the observed 3xx status,
the responding URL and the original `Location` header, just as portable discovery
does. The refused target is never dispatched and no document body is retained.
An already-built client is accepted only by `Client::with_delegated_policy`.
Observing a final HTTPS URL cannot prove that all intermediate hops used HTTPS.

Portable Rust and TypeScript use one Rust decision for each visible response.
It checks the reported URL, redirect status, raw Location, destination and
redirect count, and classifies terminal statuses using the original target
(origin discovery or direct document retrieval). Fetch supplies its own
WHATWG resolution, transport visibility, cancellation and response cleanup.
A following host exposes only the final URL when available.

Native discovery keeps reqwest's redirect execution, so its policy sees only the
URL that tower-http's WHATWG join resolved, never the raw Location. A Location
that is not an RFC 3986 URI-reference is therefore recovered, as RFC 9110
section 10.2.2 permits: a space is percent-encoded and a backslash is read as a
slash, so `/tar get` is requested as `/tar%20get` and `\target` as `/target`.
Portable Rust validates RFC 3986 URI-reference syntax. TypeScript rejects
whitespace, non-ASCII characters and backslashes, then uses WHATWG resolution;
it does not validate the full URI-reference grammar and can admit malformed
percent escapes such as `/document%ZZ`. Both refuse spaces and backslashes
before a second request. Every path that sees a hop
admits the URL actually requested, so the selected HTTP policy, embedded-credential,
downgrade and hop-limit rules are the same on each.

The application scopes credentials on redirects. On a cross-origin hop, reqwest
removes only `Authorization`, `Cookie`, `Proxy-Authorization` and
`WWW-Authenticate`; any other credential header, such as an `x-api-key` set
through `ClientBuilder::default_headers`, reaches the redirect target. Carry a
credential in `Authorization` where the service accepts it, or build a client
whose redirect policy refuses foreign-origin hops and pass it to
`Client::with_delegated_policy`, which then owns the per-hop obligations above.

Application policy still controls TLS roots, credentials, proxies and resolved
network addresses. URL admission is not an IP allowlist. For restricted native
hosts, supply a `ClientBuilder::dns_resolver` implementation that filters every
resolved address before returning it. Its connector/proxy policy must enforce
that restriction at connection time, including literal destinations and proxies;
resolver filtering alone cannot restrict literal IPs. The SDK redirect policy
checks URL admission at every hop, while the application must enforce its own
additional address restrictions at every connection. Portable transports carry
the same obligations. Ordinary browser Fetch cannot expose DNS or peer addresses.

The SDK does not enable reqwest gzip, brotli, deflate or stream features. An
application needing decoding enables those features in its own manifest and
configures its supplied builder/client. Decoded bytes remain bounded at 1 MiB by
default; `ClientOptions::default()` selects that byte default; explicit zero and `usize::MAX` are refused. Native
responses yield `ErrorKind::Decode` only when the SDK refuses a response whose
Content-Encoding the host left undecoded. Native body-read errors, including
truncated and corrupt-coded bodies, yield `BodyError` with `ErrorKind::Network`.
The native adapter uses a fixed body-read diagnostic because reqwest's chunk
errors do not establish the codec as the cause. Native request diagnostics
identify connection refusal and DNS failure. Other connector failures use the
connection setup diagnostic. SDK-classified failures expose a redacted cause
through `RequestError::source`. A refused connection's cause includes the raw
operating-system error code when available.
Identified transport deadlines yield `Timeout`. Portable transports may report
their own decoding failures as `Decode`.
A transport may buffer larger chunks internally. Only complete bounded 200 bodies
enter validation; oversized or incomplete prefixes never become OBIs.

Rust callers can set `ClientOptions::json_limits` for validation of complete
bodies. The decoded byte limit bounds retrieval. By default a body within it
is validated under admission limits whose byte limit is the bound when that
exceeds the default 32 MiB, with the default 1,000,000 nodes and 10,000 container levels, so
raising the bound admits larger documents, which keep those limits. A body past
the node or depth limit is undetermined, with `node-limit` or `depth-limit`
findings at the parser offset.
Validate the retained body with `validate_document_with_limits`
(`validateDocument` with `limits` in TypeScript) and a larger node limit to admit it. A deadline only
bounds time, so it is the application's choice: an attempt has no deadline
unless `ClientOptions::timeout` sets one, and without one it runs until it
completes or the caller cancels it. A host that needs a bound, such as an
interactive tool that should give up on an unresponsive origin, sets
`Some(duration)`; thirty seconds is a reasonable starting point there. The
deadline then covers connect, TLS, response headers, the redirect chain, body
acquisition and validation, and redirects and reads never reset it. A zero
duration is the `invalid-timeout` configuration error. Native discovery creates
Tokio timers, the attempt timer when a deadline is set and the bounded drain of
a small non-200 body, so it must run on a Tokio runtime with timers enabled
(`enable_time` or `enable_all`), as reqwest's own timeouts do; without them,
Tokio panics when a timer is created. An application-client timeout is an
additional bound and yields `Timeout`. Caller `CancellationToken` cancellation
remains `Cancelled`; caller cancellation wins when both sources are ready at the
same poll, and the first observed terminal cause ends acquisition.

Portable `discover(origin, &options, &control, &timer, transport)` requires a host `DiscoveryTimer`
providing monotonic time and a wake-capable absolute timer. Its repeatable
callback returns one hop, never follows redirects internally, dispatches the
supplied normalized URL unchanged, delivers decoded bytes or a typed refusal,
and releases work when dropped. The SDK calls it again for each admitted
redirect, including one to another origin, and passes only the URL: the callback
decides which credentials that URL's origin receives, as a browser or reqwest
does for its standard credential headers. Portable results record the URL the SDK
last dispatched as `final_url`. Observable hidden following is a policy failure;
this contract cannot sandbox arbitrary callback code. Local
non-Send futures are supported. When a deadline is set, the SDK races and drops
one host timer per attempt, and redirects and chunk reads never reset it; without
one it never consults the timer.

TypeScript `discover` owns its AbortController, and a timer when `timeoutMs` is
set. Without `timeoutMs` an attempt has no deadline; a positive finite value sets
one, and zero, negative and non-finite values are refused with `invalid-timeout`.
It requests Fetch `redirect: "manual"`. Where the host returns the redirect
response itself, as Node does, the SDK checks every hop before dispatching it,
with the policy of the Rust checked paths: it follows 301, 302, 303, 307 and 308,
resolves relative Location values against the URL it dispatched, refuses a
Location containing whitespace, non-ASCII characters or backslashes, refuses every
HTTPS-to-HTTP hop, any destination the origin rules above refuse and an eleventh
redirect, and reports the URL it last dispatched as `finalUrl`. A transport that
reports another URL or a followed response did not honor manual mode, which is a
`redirect-policy` failure.

A Fetch callback is called once per hop. As on the portable path, the SDK calls
it again for each admitted redirect, including one to another origin, with only
its own Accept header. The callback must scope any credentials it adds by the URL
it is given, as the Rust portable callback must: the SDK cannot strip headers the
callback adds itself, so a credential the callback adds unconditionally reaches
every admitted hop.

Browsers hide redirects from manual mode, answering with an opaqueredirect, and
only that observed response tells the SDK a transport cannot expose hops; it never
detects the host otherwise, and Node never answers this way. With the default
`allowHttp: false`, the SDK then repeats
the request with `redirect: "follow"` and remembers the observation for that
transport for the life of the module: the supplied callback, or the host `fetch`
function when none is supplied. Later discoveries through the same transport use
`redirect: "follow"` directly, so only the first redirected discovery repeats a
request. A different callback that exposes hops keeps its per-hop checks in the
same runtime; a callback created anew for each call is a new transport and is
observed again. The browser follows under its own per-hop policy,
including mixed-content blocking in secure contexts and private-network rules,
and the SDK checks the final URL it can observe: it refuses a final HTTPS-to-HTTP
downgrade, and a 301, 302, 303, 307 or 308 that still carries a visible Location
was left unfollowed and is a `redirect-policy` transport error, as in Rust. The
SDK cannot observe hidden hops or enforce its ten-hop limit there, and a final
HTTPS URL proves no hop history. Fetch then removes `Authorization` on a
cross-origin redirect but keeps other request headers. Opaque responses, and an
opaqueredirect after a followed hop, are typed policy failures because policy
cannot be established, never absence or document violations. A supplied Fetch
callback must honor the URL, redirect mode and cancellation contract. A standard
TimeoutError caller signal is a timeout; ordinary abort is cancellation.

TypeScript exposes the same opt-in as
`discover(origin, { allowHttp: true })`; URL-only callers can use
`endpoint(origin, { allowHttp: true })`. Node and Worker transports that
expose manual redirect responses apply it to the first URL and every hop. With
`allowHttp: true`, a hidden redirect instead returns a `transport-error` with
kind `redirect-policy`, without retrying in follow mode, even if that transport
previously hid redirects on a default-policy request. This preserves downgrade
refusal when the host cannot expose the chain. Nonredirected responses can still
succeed. Browser and Worker mixed-content, CORS, private-network and other host
restrictions remain in force: if Fetch rejects a request, discovery returns a
network `transport-error`. The option grants SDK admission only; it cannot make
a host send plain HTTP or reveal hidden redirects. There is no proxy or automatic
following workaround for an opted-in request.

Timers cannot preempt a blocking Rust poll or synchronous Wasm validation. Each
path checks monotonic time and cancellation at validation boundaries and discards
late success. A hard CPU latency bound requires isolated validation and a
responsive supervisor, such as a browser Worker. Complete bounded bytes and
observed metadata survive validation-boundary expiry.

DISC-S-01 allows a server to publish a conformant document of any line. This SDK
can prove and publish documents of the stable 0.2 line. When discovery retrieves
a document declaring another line, the result carries the bounded bytes, a
version refusal and the response metadata. For 0.1 relative references, use the
final retrieval URI after redirects (`final_url` in Rust, `finalUrl` in
TypeScript). OpenBindings 0.2 uses no retrieval base.

Only an origin-discovery 404 means absence. Under DISC-C-03, a 304 to a conditional
request confirms the cached representation. The SDK exposes the 304 as
`HttpStatus` in Rust or `http-status` in TypeScript. The caller owns the cache. A 404 at an explicit document URL
remains an HTTP status. A 401 or 403 means the server gated the request.
Other statuses remain explicit. An observed status is committed before best-effort cleanup; timeout or
cancellation stops cleanup without replacing the status. Native HTTP/1 cleanup
has a 2 KiB / 100 ms bound, further limited by the attempt's remaining time when
a deadline is set.
Dropping other bodies closes response state. TypeScript clears timers and
listeners, cancels readers/late bodies and releases locks without awaiting an
unbounded cancellation promise. No response cache or global client is installed.

## Fetching an explicit document URL

Use native `Client::fetch_document(url)`, portable
`fetch_document(url, &options, &control, &timer, transport)`, or TypeScript
`fetchDocument(url, options)` when the document's URL is already known.
These operations use the discovery client's transport and validation policy.
They send the URL's path and query after URL normalization, remove its
fragment for HTTP, and accept a root path as an explicit target. The initial
URL must be an absolute ASCII URI with a host and without user information.
Use the origin operations to look up `/.well-known/openbindings`.

## Publication

Publication retains conformant immutable bytes. GET serves those bytes; HEAD
returns the same headers without a body. Other methods return 405 with
`Allow: GET, HEAD`; other paths return 404. Pass the route path without query or
fragment, its escapes undecoded. A percent-encoded unreserved character matches
that character, since RFC 3986 section 2.3 makes the spellings equivalent, so
`/.well-known/%6Fpenbindings` is served; a reserved escape such as `%2F` is never
decoded into `/`.

CORS defaults to `AllowOrigin::Any`. Select `Omit`, `Null` or `Exact` explicitly
when needed. Exact origins must use canonical ASCII browser serialization.
Authentication, credentialed CORS, preflight and request-dependent origin policy
belong to application middleware.
