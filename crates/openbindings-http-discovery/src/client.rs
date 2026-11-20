use crate::CancellationToken;
use crate::*;
use openbindings::{
    Conformance, ConformantDocument, DocumentValidation, JsonLimits, VersionRefusal,
    validate_document_with_limits,
};
use serde::Serialize;
use std::{
    future::{Future, poll_fn},
    pin::pin,
    sync::Arc,
    task::Poll,
};

#[derive(Clone, PartialEq, Eq, Serialize)]
/// Owned HTTP header name and uninterpreted value bytes, preserving non-UTF-8 values.
pub struct Header {
    /// Header name; lookup uses ASCII case-insensitive comparison.
    pub name: String,
    /// Raw field value bytes; consumers choose an appropriate text-decoding/display policy.
    pub value: Vec<u8>,
}
impl Header {
    /// Copy a header name and byte value into owned response metadata.
    pub fn new(name: impl Into<String>, value: impl AsRef<[u8]>) -> Self {
        Self {
            name: name.into(),
            value: value.as_ref().into(),
        }
    }
}
#[derive(Clone, Serialize)]
/// Response facts retained independently from body acquisition or document validation.
/// Later versions may add fields: read them by name and match with `..`.
#[non_exhaustive]
pub struct ResponseMetadata {
    /// Normalized initial URL sent to the caller's transport.
    pub requested_url: String,
    /// Resolved URL of the observed response, metadata only and never a schema
    /// base. Portable discovery follows each hop itself and always records the
    /// URL it last dispatched; on a host-following transport, `None` when the
    /// host cannot expose the final URL.
    pub final_url: Option<String>,
    /// Observed HTTP status code; only 200 bodies enter validation.
    pub status: u16,
    /// Owned observed headers, retaining repeated names and raw values.
    pub headers: Vec<Header>,
}
impl ResponseMetadata {
    /// Borrow the first case-insensitive matching header value, or `None`; does not combine repeated fields.
    pub fn header(&self, name: &str) -> Option<&[u8]> {
        self.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_slice())
    }
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
/// Transport-provided failure category; distinct from document evidence and HTTP response status.
/// Later versions may add categories, so a `match` needs a fallback arm.
#[non_exhaustive]
pub enum ErrorKind {
    /// The transport could not complete a network operation.
    Network,
    /// A transport-owned deadline expired.
    Timeout,
    /// Redirect policy refused a destination, hidden hop or exhausted hop limit.
    RedirectPolicy,
    /// The native SDK refused a response whose Content-Encoding the host left
    /// undecoded. Native body-read errors cannot establish a codec failure and
    /// are Network; identified transport deadlines instead yield Timeout.
    /// Portable transports may also report their own decoding failures here.
    Decode,
    /// The transport reports cancellation or abortion.
    Aborted,
    /// The transport cannot classify the failure more specifically.
    Other,
}
#[derive(Clone, Serialize)]
/// Caller-transport failure during request or body reading. Its message is supplied by the adapter, not normative evidence.
/// Transports build one with [`Self::new`]. SDK-classified failures carry a
/// redacted cause through [`std::error::Error::source`]. Later versions may add
/// fields: read them by name and match with `..`.
#[non_exhaustive]
pub struct RequestError {
    /// Transport failure category.
    pub kind: ErrorKind,
    /// Adapter-provided explanation, available through this field and serialization.
    /// Diagnostic formatting uses only the category or an SDK-classified cause.
    pub message: String,
    #[serde(skip)]
    cause: Option<RequestCause>,
}
impl RequestError {
    /// A transport failure of this category with an adapter-owned explanation.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            cause: None,
        }
    }

    pub(crate) fn classified(kind: ErrorKind, summary: &'static str, detail: &'static str) -> Self {
        Self::with_cause(kind, RequestCause::Classified { summary, detail })
    }

    pub(crate) fn with_cause(kind: ErrorKind, cause: RequestCause) -> Self {
        Self {
            kind,
            message: cause.summary().into(),
            cause: Some(cause),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RequestCause {
    #[cfg(all(feature = "native", not(target_arch = "wasm32")))]
    ConnectionRefused(Option<i32>),
    Classified {
        summary: &'static str,
        detail: &'static str,
    },
}
impl RequestCause {
    fn summary(&self) -> &'static str {
        match self {
            #[cfg(all(feature = "native", not(target_arch = "wasm32")))]
            Self::ConnectionRefused(_) => "connection refused",
            Self::Classified { summary, .. } => summary,
        }
    }
}
impl std::fmt::Display for RequestCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(all(feature = "native", not(target_arch = "wasm32")))]
            Self::ConnectionRefused(Some(code)) => {
                write!(f, "TCP connect returned OS error {code}")
            }
            #[cfg(all(feature = "native", not(target_arch = "wasm32")))]
            Self::ConnectionRefused(None) => f.write_str("TCP connect reported a refusal"),
            Self::Classified { detail, .. } => f.write_str(detail),
        }
    }
}
impl std::error::Error for RequestCause {}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(cause) = &self.cause {
            return f.write_str(cause.summary());
        }
        f.write_str(match self.kind {
            ErrorKind::Network => "HTTP transport network failure",
            ErrorKind::Timeout => "HTTP transport deadline expired",
            ErrorKind::RedirectPolicy => "HTTP redirect policy refused the request",
            ErrorKind::Decode => "HTTP response decoding failed",
            ErrorKind::Aborted => "HTTP transport was aborted",
            ErrorKind::Other => "HTTP transport could not complete",
        })
    }
}
impl std::error::Error for RequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.as_ref().map(|cause| cause as _)
    }
}

/// A decoded response body. `read` must not write outside `output` and returns
/// zero only at EOF. Dropping the body must release/cancel host response state.
/// Futures need not be Send, permitting local browser/Worker transports.
pub trait ResponseBody {
    /// Read at most `output.len()` decoded bytes and return their count; zero means EOF. Do not return more than the buffer length. Dropping the body must release/cancel acquisition; futures need not be `Send`.
    ///
    /// # Errors
    /// Return a [`RequestError`] when the body cannot be read. Classify it with
    /// [`ErrorKind::Timeout`] for a transport-owned deadline, which discovery
    /// reports as its timeout outcome, [`ErrorKind::Decode`] for a body that
    /// cannot be decoded, [`ErrorKind::Aborted`] for cancellation, and
    /// [`ErrorKind::Network`] or [`ErrorKind::Other`] otherwise. Discovery reports
    /// every kind but `Timeout` as a body error and keeps the response metadata.
    fn read(&mut self, output: &mut [u8]) -> impl Future<Output = Result<usize, RequestError>>;
    /// Optional bounded cleanup for connection reuse. The default closes on drop.
    /// Implementations must bound their own cleanup time and bytes; failures must
    /// never replace an already observed HTTP status.
    fn discard_status(&mut self) -> impl Future<Output = ()> {
        std::future::ready(())
    }
}
/// One response before bounded body reading. Portable transports expose individual hops;
/// credentials, TLS, DNS/peer restrictions and decoding remain host obligations.
pub struct HttpResponse<B> {
    /// Final URL when known, for metadata only; never an implicit schema base or acquisition permission.
    pub final_url: Option<String>,
    /// Observed HTTP response status.
    pub status: u16,
    /// Owned response headers, preserving repeated fields and raw bytes.
    pub headers: Vec<Header>,
    /// Decoded-body stream whose drop releases transport resources.
    pub body: B,
}
impl<B> std::fmt::Debug for HttpResponse<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
/// One finite request constructed by the portable discovery client; the callback performs acquisition.
/// Later versions may add fields: read them by name and match with `..`.
#[non_exhaustive]
pub struct DiscoveryRequest {
    /// Absolute normalized HTTP(S) URL to request.
    pub url: String,
    /// Companion Accept header value to send with the request.
    pub accept: &'static str,
}

/// Host-owned monotonic clock and wake-capable timer for portable discovery.
/// `now` and `sleep_until` must use the same epoch. Polls must be cooperative;
/// dropping the timer future must release it. Local futures are supported.
/// Discovery consults the timer only when [`ClientOptions::timeout`] sets a deadline.
pub trait DiscoveryTimer {
    /// Monotonic time elapsed since the host's clock epoch.
    fn now(&self) -> std::time::Duration;
    /// Wake the attempt when the absolute monotonic deadline is reached.
    fn sleep_until(&self, deadline: std::time::Duration) -> impl Future<Output = ()>;
}

#[derive(Clone, Copy, Debug)]
/// Discovery configuration. By default the decoded body is bounded at 1 MiB,
/// which protects the process, and an attempt has no deadline.
pub struct ClientOptions {
    /// Admit plain HTTP requests and HTTP-to-HTTP redirects beyond literal
    /// loopback. Defaults to `false`, which permits HTTP only for normalized
    /// IPv4 127/8 and IPv6 ::1, not names such as localhost.
    /// Plain HTTP exposes requests, credentials and documents to network
    /// observation and modification. HTTPS-to-HTTP redirects are always refused;
    /// all other admission and credential rules still apply. A transport may
    /// impose stricter restrictions, including browser mixed-content blocking.
    pub allow_http: bool,
    /// Positive bound on decoded bytes, with room for one over-limit sentinel.
    /// A body within it is validated under admission limits that admit its
    /// bytes: this bound when it exceeds [`JsonLimits::default`]'s byte limit,
    /// with the default 1,000,000 nodes and 10,000 container levels. A body past either is
    /// undetermined; validate [`DiscoveryResult::body`] with
    /// [`openbindings::validate_document_with_limits`] to admit it.
    pub max_document_bytes: usize,
    /// Whole-attempt deadline. `None`, the default, sets none: an attempt runs
    /// until it completes, a transport-owned timeout fires or the caller
    /// cancels it. A deadline only bounds time, so it is the application's
    /// choice; a host that needs a bound sets `Some(duration)`. Connect, TLS,
    /// response headers, every redirect, body reads and validation boundaries
    /// then share it, and redirects and successful reads never reset it. A zero
    /// duration is the `invalid-timeout` configuration error.
    pub timeout: Option<std::time::Duration>,
}
impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            allow_http: false,
            max_document_bytes: DEFAULT_MAX_DOCUMENT_BYTES,
            timeout: None,
        }
    }
}

/// Retrieve individual hops with a host-owned timer. The callback MUST NOT
/// follow redirects, must dispatch the supplied normalized URL unchanged,
/// enforce application DNS/peer/proxy restrictions at connection time, deliver
/// decoded bytes (or a typed decode refusal), and cancel/release work on drop.
/// The SDK follows at most ten admitted DISC-C-02 redirects. It stores no cache.
/// [`ClientOptions::allow_http`] admits plain HTTP beyond literal loopback;
/// HTTPS-to-HTTP hops are always refused before calling the transport.
/// A Location that is not an RFC 3986 URI-reference, such as one containing a
/// space or a backslash, is a redirect-policy failure; native discovery, which
/// keeps reqwest's redirect execution, recovers it instead.
///
/// The SDK calls the callback again for each admitted redirect, including one
/// to another origin, and passes only the URL. The callback scopes credentials:
/// it decides from that URL's origin which credentials the request carries.
/// The result's `final_url` is the URL the SDK last dispatched.
///
/// # Errors
/// Returns a configuration error for an invalid origin, byte limit, or timeout. HTTP, transport, body, and document failures are represented in the returned discovery outcome.
pub async fn discover<B, F, T, C>(
    origin: &str,
    options: &ClientOptions,
    control: &CancellationToken,
    timer: &C,
    transport: T,
) -> Result<DiscoveryResult, ConfigurationError>
where
    B: ResponseBody,
    F: Future<Output = Result<HttpResponse<B>, RequestError>>,
    T: FnMut(DiscoveryRequest) -> F,
    C: DiscoveryTimer,
{
    options
        .retrieve(Target::Origin(origin), control, timer, transport, true)
        .await
}

/// Fetch and validate an OBI at an explicit URL, using the same transport
/// contract, admission and limits as [`discover`]. The path and query address
/// the resource, and the fragment is omitted from HTTP. A 404 is [`DiscoveryOutcome::HttpStatus`].
///
/// # Errors
/// Returns a configuration error for an invalid URL, byte limit, or timeout.
/// Acquisition and validation failures are represented in the returned outcome.
pub async fn fetch_document<B, F, T, C>(
    url: &str,
    options: &ClientOptions,
    control: &CancellationToken,
    timer: &C,
    transport: T,
) -> Result<DiscoveryResult, ConfigurationError>
where
    B: ResponseBody,
    F: Future<Output = Result<HttpResponse<B>, RequestError>>,
    T: FnMut(DiscoveryRequest) -> F,
    C: DiscoveryTimer,
{
    options
        .retrieve(Target::Document(url), control, timer, transport, true)
        .await
}

#[derive(Clone, Copy)]
pub(crate) enum Target<'a> {
    Origin(&'a str),
    Document(&'a str),
}

impl ClientOptions {
    /// Construct the normalized discovery URL using this client's HTTP policy.
    /// Only [`Self::allow_http`] affects URL admission; this performs no I/O.
    /// Unlike [`crate::endpoint`], this can admit named plain-HTTP origins.
    ///
    /// # Errors
    /// Returns `invalid-origin` for malformed origins, credentials, resource
    /// paths, query or fragment, or `origin-policy` for a refused scheme or
    /// plain-HTTP origin. See [`crate::endpoint`] for the origin grammar.
    pub fn endpoint(&self, origin: &str) -> Result<String, ConfigurationError> {
        endpoint_with_policy(origin, self.allow_http)
    }

    /// Admit and normalize an absolute RFC 3986 document URL without doing I/O.
    /// Applies [`Self::allow_http`], refuses user information and removes the
    /// fragment. It does not substitute the well-known route for a root path.
    ///
    /// Private SDK bridge: the TypeScript package admits a `fetchDocument` URL
    /// through it before its host fetch. Rust callers pass the URL to
    /// `fetch_document`, which applies this admission itself.
    ///
    /// # Errors
    /// Returns `invalid-document-url` for malformed URLs or credentials and
    /// `document-url-policy` for a refused scheme or plain-HTTP destination.
    #[doc(hidden)]
    pub fn document_url(&self, url: &str) -> Result<String, ConfigurationError> {
        document_url_with_policy(url, self.allow_http)
    }

    /// Resolve the positive decoded-byte limit with room for one over-limit sentinel.
    ///
    /// # Errors
    /// Returns a configuration error for zero or `usize::MAX`, which leaves no room for the over-limit sentinel.
    pub fn byte_limit(&self) -> Result<usize, ConfigurationError> {
        match self.max_document_bytes {
            0 | usize::MAX => Err(ConfigurationError {
                code: "invalid-byte-limit",
                message: "maximum document bytes must be positive and fit the host's address space with one sentinel byte",
            }),
            limit => Ok(limit),
        }
    }

    // The configured deadline, refusing zero rather than expiring before any I/O.
    pub(crate) fn attempt_timeout(
        &self,
    ) -> Result<Option<std::time::Duration>, ConfigurationError> {
        match self.timeout {
            Some(duration) if duration.is_zero() => Err(ConfigurationError {
                code: "invalid-timeout",
                message: "attempt timeout must be a positive duration; None sets no deadline",
            }),
            timeout => Ok(timeout),
        }
    }

    pub(crate) async fn retrieve<B, F, T, C>(
        &self,
        target: Target<'_>,
        control: &CancellationToken,
        timer: &C,
        mut transport: T,
        individual_hops: bool,
    ) -> Result<DiscoveryResult, ConfigurationError>
    where
        B: ResponseBody,
        F: Future<Output = Result<HttpResponse<B>, RequestError>>,
        T: FnMut(DiscoveryRequest) -> F,
        C: DiscoveryTimer,
    {
        let limit = self.byte_limit()?;
        let duration = self.attempt_timeout()?;
        let requested_url = match target {
            Target::Origin(origin) => self.endpoint(origin)?,
            Target::Document(url) => self.document_url(url)?,
        };
        let deadline = duration
            .map(|duration| {
                timer.now().checked_add(duration).ok_or(ConfigurationError {
                    code: "invalid-timeout",
                    message: "attempt deadline exceeds the host clock range",
                })
            })
            .transpose()?;
        // At most one timer per attempt, started only for a configured deadline,
        // owned by the host facility and dropped on every exit.
        let expiry = async {
            if let Some(deadline) = deadline {
                timer.sleep_until(deadline).await
            } else {
                std::future::pending::<()>().await
            }
        };
        let mut expiry = pin!(expiry);
        let mut result = DiscoveryResult {
            metadata: None,
            body: None,
            outcome: DiscoveryOutcome::Cancelled,
        };
        let mut current = url::Url::parse(&requested_url).expect("admitted endpoint");
        let mut followed = 0;
        let mut response = loop {
            // Check before calling the callback, which itself may start I/O synchronously.
            if let Some(outcome) = stopped(control, timer, deadline) {
                result.outcome = outcome;
                return Ok(result);
            }
            let acquired = until_stopped(
                control,
                timer,
                deadline,
                expiry.as_mut(),
                transport(DiscoveryRequest {
                    url: current.to_string(),
                    accept: ACCEPT,
                }),
            )
            .await;
            let mut response = match acquired {
                Err(outcome) => {
                    result.outcome = outcome;
                    return Ok(result);
                }
                Ok(Err(failure)) => {
                    result.outcome = request_failure(failure, false);
                    return Ok(result);
                }
                Ok(Ok(response)) => response,
            };
            result.metadata = Some(ResponseMetadata {
                requested_url: requested_url.clone(),
                final_url: response.final_url.take(),
                status: response.status,
                headers: std::mem::take(&mut response.headers),
            });
            let metadata = result.metadata.as_mut().unwrap();
            if let Some(final_url) = &metadata.final_url {
                let observed = url::Url::parse(final_url);
                let admitted = observed.as_ref().ok().is_some_and(|url| {
                    admit_redirect(&current, url, self.allow_http).is_ok()
                        && (!individual_hops || url == &current)
                });
                if !admitted {
                    result.outcome = policy_failure(
                        "transport response URL violates the hop contract or destination policy",
                    );
                    return Ok(result);
                }
            }
            // On individual hops the SDK dispatched `current` itself, so it knows
            // the resolved URL even when the transport cannot report one.
            if individual_hops && metadata.final_url.as_deref() != Some(current.as_str()) {
                metadata.final_url = Some(current.as_str().into());
            }
            let metadata = &*metadata;
            // A stopped native policy preserves the refused response here.
            // A delegated host or malformed Location can also leave a visible
            // redirect unfollowed. All retain metadata and refuse the hop.
            if !individual_hops
                && matches!(response.status, 301 | 302 | 303 | 307 | 308)
                && metadata.header("location").is_some()
            {
                result.outcome = policy_failure("redirect destination or redirect limit refused");
                return Ok(result);
            }
            if individual_hops
                && matches!(response.status, 301 | 302 | 303 | 307 | 308)
                && let Some(location) = metadata.header("location")
            {
                if followed == MAX_REDIRECTS {
                    result.outcome = redirect_limit();
                    return Ok(result);
                }
                let next = std::str::from_utf8(location)
                    .ok()
                    .filter(|location| {
                        !location.contains('\\') && !location.bytes().any(|b| b <= b' ' || b == 127)
                    })
                    .filter(|location| fluent_uri::UriRef::parse(*location).is_ok())
                    .and_then(|location| current.join(location).ok());
                let next = match next {
                    Some(mut next) if admit_redirect(&current, &next, self.allow_http).is_ok() => {
                        next.set_fragment(None);
                        next
                    }
                    _ => {
                        result.outcome =
                            policy_failure("redirect destination or redirect limit refused");
                        return Ok(result);
                    }
                };
                // Drop the redirect body before dispatch; no redirect body is an OBI.
                drop(response);
                current = next;
                followed += 1;
                continue;
            }
            break response;
        };
        if response.status != 200 {
            result.outcome = match response.status {
                404 if matches!(target, Target::Origin(_)) => DiscoveryOutcome::Absent,
                401 | 403 => DiscoveryOutcome::Gated,
                _ => DiscoveryOutcome::HttpStatus,
            };
            // Status is committed. Cleanup has the remaining attempt time, never a fresh allowance;
            // without a deadline the transport bounds its own cleanup.
            let _ = until_stopped(
                control,
                timer,
                deadline,
                expiry.as_mut(),
                response.body.discard_status(),
            )
            .await;
            return Ok(result);
        }
        let mut body = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            let remaining = (limit + 1 - body.len()).min(buffer.len());
            match until_stopped(control, timer, deadline, expiry.as_mut(), async {
                let read = response.body.read(&mut buffer[..remaining]).await;
                // F3: successful EOF proves this bounded body complete before until_stopped's
                // post-poll check. Preserve it even when that check observes expiry/cancellation.
                if matches!(read, Ok(0)) {
                    result.body = Some(Arc::from(std::mem::take(&mut body)));
                }
                read
            })
            .await
            {
                Err(outcome) => {
                    result.outcome = outcome;
                    return Ok(result);
                }
                Ok(Err(failure)) => {
                    result.outcome = request_failure(failure, true);
                    return Ok(result);
                }
                Ok(Ok(0)) => break,
                Ok(Ok(n)) if n <= remaining => body.extend_from_slice(&buffer[..n]),
                Ok(Ok(_)) => {
                    result.outcome = DiscoveryOutcome::BodyError {
                        error: RequestError::new(
                            ErrorKind::Other,
                            "transport returned more bytes than the provided buffer",
                        ),
                    };
                    return Ok(result);
                }
            }
            if body.len() > limit {
                result.outcome = DiscoveryOutcome::BodyLimit { limit };
                return Ok(result);
            }
        }
        if let Some(outcome) = stopped(control, timer, deadline) {
            result.outcome = outcome;
            return Ok(result);
        }
        result.outcome = validate_body(result.body.as_deref().unwrap(), limit);
        if let Some(outcome) = stopped(control, timer, deadline) {
            result.outcome = outcome;
        }
        Ok(result)
    }
}
fn request_failure(error: RequestError, body: bool) -> DiscoveryOutcome {
    if error.kind == ErrorKind::Timeout {
        DiscoveryOutcome::Timeout
    } else if body {
        DiscoveryOutcome::BodyError { error }
    } else {
        DiscoveryOutcome::TransportError { error }
    }
}
fn policy_failure(message: &str) -> DiscoveryOutcome {
    DiscoveryOutcome::TransportError {
        error: RequestError::new(ErrorKind::RedirectPolicy, message),
    }
}
pub(crate) fn redirect_limit() -> DiscoveryOutcome {
    DiscoveryOutcome::TransportError {
        error: RequestError::classified(
            ErrorKind::RedirectPolicy,
            "HTTP redirect limit reached",
            "the SDK followed the maximum number of redirects",
        ),
    }
}
fn stopped<C: DiscoveryTimer>(
    control: &CancellationToken,
    timer: &C,
    deadline: Option<std::time::Duration>,
) -> Option<DiscoveryOutcome> {
    // deterministic tie rule, caller cancellation wins when both are ready.
    if control.is_cancelled() {
        Some(DiscoveryOutcome::Cancelled)
    } else if deadline.is_some_and(|deadline| timer.now() >= deadline) {
        Some(DiscoveryOutcome::Timeout)
    } else {
        None
    }
}
async fn until_stopped<C: DiscoveryTimer, F: Future, E: Future<Output = ()>>(
    control: &CancellationToken,
    timer: &C,
    deadline: Option<std::time::Duration>,
    mut expiry: std::pin::Pin<&mut E>,
    future: F,
) -> Result<F::Output, DiscoveryOutcome> {
    let mut future = pin!(future);
    let mut cancelled = pin!(control.cancelled());
    poll_fn(|cx| {
        if cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(DiscoveryOutcome::Cancelled));
        }
        if let Some(outcome) = stopped(control, timer, deadline) {
            return Poll::Ready(Err(outcome));
        }
        if expiry.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(DiscoveryOutcome::Timeout));
        }
        match future.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(value) => Poll::Ready(match stopped(control, timer, deadline) {
                Some(outcome) => Err(outcome),
                None => Ok(value),
            }),
        }
    })
    .await
}
#[derive(Clone, Debug)]
/// Acquisition and validation partition. Only `Found` carries normative proof; HTTP status, refusal and incomplete work remain distinct.
///
/// Later versions may add outcomes, so a `match` needs a fallback arm:
/// ```compile_fail,E0004
/// use openbindings_http_discovery::DiscoveryOutcome;
/// fn found(outcome: &DiscoveryOutcome) -> bool {
///     match outcome {
///         DiscoveryOutcome::Found { .. } => true,
///         DiscoveryOutcome::NonConformant { .. }
///         | DiscoveryOutcome::Undetermined { .. }
///         | DiscoveryOutcome::VersionRefused { .. }
///         | DiscoveryOutcome::Absent
///         | DiscoveryOutcome::Gated
///         | DiscoveryOutcome::HttpStatus
///         | DiscoveryOutcome::BodyLimit { .. }
///         | DiscoveryOutcome::Cancelled
///         | DiscoveryOutcome::Timeout
///         | DiscoveryOutcome::TransportError { .. }
///         | DiscoveryOutcome::BodyError { .. } => false,
///     }
/// }
/// ```
/// ```
/// use openbindings_http_discovery::DiscoveryOutcome;
/// fn found(outcome: &DiscoveryOutcome) -> bool {
///     match outcome {
///         DiscoveryOutcome::Found { .. } => true,
///         DiscoveryOutcome::NonConformant { .. }
///         | DiscoveryOutcome::Undetermined { .. }
///         | DiscoveryOutcome::VersionRefused { .. }
///         | DiscoveryOutcome::Absent
///         | DiscoveryOutcome::Gated
///         | DiscoveryOutcome::HttpStatus
///         | DiscoveryOutcome::BodyLimit { .. }
///         | DiscoveryOutcome::Cancelled
///         | DiscoveryOutcome::Timeout
///         | DiscoveryOutcome::TransportError { .. }
///         | DiscoveryOutcome::BodyError { .. } => false,
///         _ => false,
///     }
/// }
/// ```
#[must_use = "inspect the outcome before continuing"]
#[non_exhaustive]
pub enum DiscoveryOutcome {
    /// A complete bounded 200 body established normative document conformance.
    Found {
        #[doc = "Retained immutable proof for the exact acquired body."]
        document: ConformantDocument,
    },
    /// A complete 200 body established at least one normative violation, including invalid JSON.
    NonConformant {
        #[doc = "Report and document snapshot when input was admitted."]
        validation: DocumentValidation,
    },
    /// A complete 200 body could not be proved conformant or nonconformant within supported limits/capabilities.
    Undetermined {
        #[doc = "Report preserving inconclusive evidence and any admitted snapshot."]
        validation: DocumentValidation,
    },
    /// A complete 200 body declared a well-formed unsupported version.
    VersionRefused {
        #[doc = "Declared/supported version information, not conformance evidence."]
        refusal: VersionRefusal,
    },
    /// HTTP 404 from origin discovery; the only status interpreted as absence.
    Absent,
    /// HTTP 401 or 403; authorization is required or denied.
    Gated,
    /// An HTTP status outside the dedicated outcomes, including a 404 from an
    /// explicit URL. Inspect response metadata.
    HttpStatus,
    /// The decoded 200 body exceeded the configured byte limit; no partial body is published as a document.
    BodyLimit {
        #[doc = "Effective decoded-byte limit, in bytes."]
        limit: usize,
    },
    /// Caller cancellation was observed during acquisition or at validation boundaries.
    Cancelled,
    /// The whole-attempt or shorter transport deadline expired. Distinct from caller cancellation.
    Timeout,
    /// The request failed before response metadata was available.
    TransportError {
        #[doc = "Transport classification and adapter-owned explanation."]
        error: RequestError,
    },
    /// The response was obtained but decoded-body reading failed; response metadata remains available.
    BodyError {
        #[doc = "Body-reader classification and adapter-owned explanation."]
        error: RequestError,
    },
}
#[derive(Clone)]
/// Finite discovery receipt: semantic outcome, observed response metadata and complete bounded body when available. No response cache or server is created.
///
/// Only discovery builds results. Later versions may add fields: read them by
/// name and match with `..`.
/// ```compile_fail,E0639
/// use openbindings_http_discovery::{DiscoveryOutcome, DiscoveryResult};
/// let _ = DiscoveryResult { outcome: DiscoveryOutcome::Absent, metadata: None, body: None };
/// ```
/// ```
/// use openbindings_http_discovery::DiscoveryResult;
/// fn read(result: &DiscoveryResult) {
///     let DiscoveryResult { outcome, metadata, body, .. } = result;
/// }
/// ```
#[non_exhaustive]
pub struct DiscoveryResult {
    /// Distinct acquisition or validation outcome; do not collapse absence, gating and inability into invalidity.
    pub outcome: DiscoveryOutcome,
    /// Present once a response has been received, including body failures.
    pub metadata: Option<ResponseMetadata>,
    /// Exact complete bounded 200 bytes, including invalid/refused documents.
    pub body: Option<Arc<[u8]>>,
}
impl std::fmt::Debug for DiscoveryResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoveryResult")
            .field("outcome", &self.outcome)
            .field("metadata", &self.metadata)
            .field("body_bytes", &self.body.as_ref().map(|b| b.len()))
            .finish()
    }
}
// Classify a complete bounded body. Acquisition metadata is deliberately absent.
// A caller holding bytes obtained elsewhere judges them with
// `openbindings::validate_document`, which this wraps when `max_bytes` is within
// the default byte limit. A larger body bound raises only the admitted bytes to
// it: node and nesting limits keep their defaults, so a body past either is undetermined,
// and its findings name validating the retained body with
// `validate_document_with_limits`. A found document keeps these limits.
pub(crate) fn validate_body(body: &[u8], max_bytes: usize) -> DiscoveryOutcome {
    let limits = JsonLimits {
        max_bytes: max_bytes.max(JsonLimits::default().max_bytes),
        ..JsonLimits::default()
    };
    match validate_document_with_limits(body, limits) {
        Err(refusal) => DiscoveryOutcome::VersionRefused { refusal },
        Ok(validation) => match validation.report().conclusion {
            Conformance::Conformant => DiscoveryOutcome::Found {
                document: validation
                    .conformant()
                    .expect("conformant validation has a document"),
            },
            Conformance::NonConformant => DiscoveryOutcome::NonConformant { validation },
            Conformance::Undetermined => DiscoveryOutcome::Undetermined { validation },
        },
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod redirect_policy_tests {
    use super::*;
    struct Clock;
    impl DiscoveryTimer for Clock {
        fn now(&self) -> std::time::Duration {
            std::time::Duration::ZERO
        }
        async fn sleep_until(&self, _: std::time::Duration) {
            std::future::pending::<()>().await;
        }
    }
    struct Empty;
    impl ResponseBody for Empty {
        async fn read(&mut self, _: &mut [u8]) -> Result<usize, RequestError> {
            panic!("redirect body must not be read")
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn malformed_location_is_refused_for_exposed_and_host_followed_hops() {
        // a Location no parser resolves is refused on exposed and host-followed hops alike.
        for individual_hops in [true, false] {
            let r = ClientOptions::default()
                .retrieve(
                    Target::Origin("https://example.test"),
                    &CancellationToken::new(),
                    &Clock,
                    |_| async {
                        Ok(HttpResponse {
                            status: 302,
                            final_url: None,
                            headers: vec![Header::new("location", "http://[")],
                            body: Empty,
                        })
                    },
                    individual_hops,
                )
                .await
                .unwrap();
            assert!(matches!(
                r.outcome,
                DiscoveryOutcome::TransportError {
                    error: RequestError {
                        kind: ErrorKind::RedirectPolicy,
                        ..
                    }
                }
            ));
            assert_eq!(r.metadata.unwrap().status, 302);
            assert!(r.body.is_none());
        }
    }
}

impl std::fmt::Debug for Header {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Header")
            .field("value_bytes", &self.value.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ResponseMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseMetadata")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for DiscoveryRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoveryRequest").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestError")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}
