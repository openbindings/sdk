//! Native discovery with SDK redirect policy and, when the application sets a
//! timeout, one Tokio attempt timer. Application builders retain TLS,
//! credentials, proxy, resolver and decoding choices.
//!
//! Discovery must run on a Tokio runtime with timers enabled (`enable_time` or
//! `enable_all`), as reqwest's own timeouts require; without them Tokio panics
//! when the SDK creates a timer: the attempt timer when
//! [`ClientOptions::timeout`] is set, and the bounded wait that drains a small
//! non-200 body for connection reuse. Tokio offers no way to detect a disabled
//! timer driver before that point, so the SDK cannot return an error instead.
use crate::CancellationToken;
use crate::client::RequestCause;
use crate::*;
use std::{cell::Cell, error::Error, io};

// A stopped redirect keeps the response metadata, but reqwest does not expose
// why the policy stopped. Record the limit on the future driving this attempt.
tokio::task_local! {
    static REDIRECT_LIMIT_REACHED: Cell<bool>;
}

#[derive(Clone)]
/// Reusable reqwest discovery adapter. No global client or response cache is installed.
pub struct Client {
    http: reqwest::Client,
    options: ClientOptions,
}
impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Build the application builder after installing the SDK redirect policy last.
    /// HTTP is allowed only for literal loopback unless [`ClientOptions::allow_http`]
    /// is set; every HTTPS-to-HTTP hop is
    /// refused before dispatch, and at most ten redirects are followed. A foreign-origin
    /// hop followed by a same-origin hop is refused to prevent upstream header replay.
    ///
    /// Redirects keep reqwest's execution, so the policy sees only the URL that
    /// tower-http's WHATWG join resolved. A Location that is not an RFC 3986
    /// URI-reference is recovered, as RFC 9110 section 10.2.2 permits: a space is
    /// percent-encoded and a backslash is read as a slash, so `/tar get` is requested
    /// as `/tar%20get`. Portable [`crate::discover`] refuses such a Location before a
    /// second request; both admit the URL actually requested at every hop.
    ///
    /// The application scopes credentials across origins. On a cross-origin hop
    /// reqwest removes only `Authorization`, `Cookie`, `Proxy-Authorization` and
    /// `WWW-Authenticate`; another credential header, such as an `x-api-key` in
    /// the builder's default headers, reaches the redirect target. Carry such a
    /// credential in `Authorization`, or refuse foreign-origin hops in a client
    /// passed to [`Self::with_delegated_policy`].
    ///
    /// # Errors
    /// Returns a configuration error for invalid byte or timeout limits, or if the configured HTTP client cannot be built.
    pub fn new(
        builder: reqwest::ClientBuilder,
        options: ClientOptions,
    ) -> Result<Self, ConfigurationError> {
        validate_options(options)?;
        let http = builder
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                // Keep a refused hop's response so discovery can retain its
                // status and Location before reporting the policy failure.
                if attempt.previous().len() > MAX_REDIRECTS {
                    let _ = REDIRECT_LIMIT_REACHED.try_with(|reached| reached.set(true));
                    return attempt.stop();
                }
                if let Some(previous) = attempt.previous().last()
                    && admit_redirect(previous, attempt.url(), options.allow_http).is_err()
                {
                    return attempt.stop();
                }
                if let (Some(first), Some(previous)) =
                    (attempt.previous().first(), attempt.previous().last())
                    && credential_replay_hop(first, previous, attempt.url())
                {
                    return attempt.stop();
                }
                attempt.follow()
            }))
            .build()
            .map_err(|_| ConfigurationError {
                code: "http-client-build",
                message: "could not build the configured discovery HTTP client",
            })?;
        Ok(Self { http, options })
    }
    /// Retain an already-built client through explicit policy delegation.
    /// The application MUST enforce the same per-hop admission for the selected
    /// [`ClientOptions::allow_http`] policy, including refusing every HTTPS-to-HTTP
    /// hop, and the ten-redirect
    /// limit before dispatch. Applications needing a foreign-origin hop followed by
    /// a same-origin hop must own credential policy to prevent original-header replay
    /// by tower-http 0.6.11 / reqwest 0.13.5. A final URL cannot prove hop safety.
    /// TLS, resolved-address, proxy, credential and decoding restrictions remain
    /// the application's responsibility on both construction paths. The SDK
    /// still owns the optional whole-attempt timer and the caller cancellation race.
    ///
    /// # Errors
    /// Returns a configuration error for invalid byte or timeout limits.
    pub fn with_delegated_policy(
        http: reqwest::Client,
        options: ClientOptions,
    ) -> Result<Self, ConfigurationError> {
        validate_options(options)?;
        Ok(Self { http, options })
    }
    /// Run one discovery attempt with a fresh uncancelled control and the retained HTTP client.
    ///
    /// # Errors
    /// Returns a configuration error for an invalid origin, byte limit, or timeout. HTTP, transport, body, and document failures are represented in the returned discovery outcome.
    pub async fn discover(&self, origin: &str) -> Result<DiscoveryResult, ConfigurationError> {
        self.discover_with_control(origin, &CancellationToken::new())
            .await
    }
    /// Run one cooperatively cancellable discovery attempt. Request/body work can be interrupted; synchronous validation observes cancellation only at its boundaries.
    ///
    /// # Errors
    /// Returns a configuration error for an invalid origin, byte limit, or timeout. HTTP, transport, body, and document failures are represented in the returned discovery outcome.
    pub async fn discover_with_control(
        &self,
        origin: &str,
        control: &CancellationToken,
    ) -> Result<DiscoveryResult, ConfigurationError> {
        self.retrieve(Target::Origin(origin), control).await
    }
    /// Fetch and validate an OBI at an explicit URL using this client's discovery
    /// policy. The path and query address the resource, and the fragment is omitted.
    /// A 404 is [`DiscoveryOutcome::HttpStatus`].
    ///
    /// # Errors
    /// Returns a configuration error for an invalid URL, byte limit, or timeout.
    pub async fn fetch_document(&self, url: &str) -> Result<DiscoveryResult, ConfigurationError> {
        self.fetch_document_with_control(url, &CancellationToken::new())
            .await
    }
    /// Like [`Self::fetch_document`], with caller cancellation as in
    /// [`Self::discover_with_control`].
    ///
    /// # Errors
    /// Returns a configuration error for an invalid URL, byte limit, or timeout.
    pub async fn fetch_document_with_control(
        &self,
        url: &str,
        control: &CancellationToken,
    ) -> Result<DiscoveryResult, ConfigurationError> {
        self.retrieve(Target::Document(url), control).await
    }

    async fn retrieve(
        &self,
        target: Target<'_>,
        control: &CancellationToken,
    ) -> Result<DiscoveryResult, ConfigurationError> {
        validate_options(self.options)?;
        let timer = Timer(tokio::time::Instant::now());
        let attempt = self.options.retrieve(
            target,
            control,
            &timer,
            |request| async move {
                let response = self
                    .http
                    .get(request.url)
                    .header(reqwest::header::ACCEPT, request.accept)
                    .send()
                    .await
                    .map_err(failure)?;
                let status = response.status().as_u16();
                let final_url = Some(response.url().as_str().into());
                let headers = response
                    .headers()
                    .iter()
                    .map(|(k, v)| Header::new(k.as_str(), v.as_bytes()))
                    .collect();
                let unsupported_coding = response
                    .headers()
                    .get_all(reqwest::header::CONTENT_ENCODING)
                    .iter()
                    .any(|value| {
                        value.to_str().map_or(true, |value| {
                            value
                                .split(',')
                                .map(str::trim)
                                .filter(|coding| !coding.is_empty())
                                .any(|coding| !coding.eq_ignore_ascii_case("identity"))
                        })
                    });
                let may_drain = matches!(
                    response.version(),
                    reqwest::Version::HTTP_09
                        | reqwest::Version::HTTP_10
                        | reqwest::Version::HTTP_11
                ) && response.content_length().is_none_or(|n| n <= 2048);
                Ok(HttpResponse {
                    status,
                    final_url,
                    headers,
                    body: Body {
                        response,
                        pending: bytes::Bytes::new(),
                        offset: 0,
                        may_drain,
                        unsupported_coding,
                    },
                })
            },
            false,
        );
        REDIRECT_LIMIT_REACHED
            .scope(Cell::new(false), async {
                let mut result = attempt.await?;
                if REDIRECT_LIMIT_REACHED.with(Cell::get)
                    && matches!(
                        &result.outcome,
                        DiscoveryOutcome::TransportError { error }
                            if error.kind == ErrorKind::RedirectPolicy
                    )
                {
                    result.outcome = crate::client::redirect_limit();
                }
                Ok(result)
            })
            .await
    }
}
fn failure(error: reqwest::Error) -> RequestError {
    let (kind, summary, detail) = if error.is_timeout() {
        return RequestError::new(ErrorKind::Timeout, "HTTP transport deadline expired");
    } else if error.is_redirect() {
        (
            ErrorKind::RedirectPolicy,
            "HTTP redirect policy refused the request",
            "the HTTP client rejected a redirect hop",
        )
    } else if error.is_builder() {
        (
            ErrorKind::Other,
            "could not build the HTTP request",
            "the HTTP client rejected the request configuration",
        )
    } else if error.is_dns() {
        (
            ErrorKind::Network,
            "DNS resolution failed",
            "the resolver could not supply an address",
        )
    } else if error.is_connect() {
        if let Some(cause) = error.source().and_then(connection_refusal) {
            return RequestError::with_cause(ErrorKind::Network, cause);
        }
        (
            ErrorKind::Network,
            "HTTP connection setup failed",
            "the connector could not establish a connection",
        )
    } else {
        (
            ErrorKind::Network,
            "HTTP transport network failure",
            "the HTTP exchange ended before a response was obtained",
        )
    };
    RequestError::classified(kind, summary, detail)
}

fn connection_refusal(mut error: &(dyn Error + 'static)) -> Option<RequestCause> {
    loop {
        if let Some(io) = error.downcast_ref::<io::Error>() {
            if io.kind() == io::ErrorKind::ConnectionRefused {
                return Some(RequestCause::ConnectionRefused(io.raw_os_error()));
            }
            if let Some(inner) = io.get_ref() {
                error = inner;
                continue;
            }
        }
        error = error.source()?;
    }
}

fn body_failure(error: reqwest::Error) -> RequestError {
    if error.is_timeout() {
        RequestError::new(ErrorKind::Timeout, "HTTP transport deadline expired")
    } else {
        RequestError::classified(
            ErrorKind::Network,
            "HTTP response body could not be read",
            "the HTTP client could not supply the next body chunk",
        )
    }
}
fn same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}
fn credential_replay_hop(first: &url::Url, previous: &url::Url, next: &url::Url) -> bool {
    // F1: tower-http 0.6.11 follow_redirect/mod.rs:327 restores the original headers
    // for each hop. reqwest 0.13.5 redirect.rs:239 strips credentials only relative
    // to the immediately previous origin. A -> B -> B therefore restores A's secrets.
    same_origin(previous, next) && !same_origin(first, previous)
}
struct Body {
    response: reqwest::Response,
    pending: bytes::Bytes,
    offset: usize,
    may_drain: bool,
    unsupported_coding: bool,
}
impl ResponseBody for Body {
    async fn read(&mut self, output: &mut [u8]) -> Result<usize, RequestError> {
        if self.unsupported_coding {
            return Err(RequestError::classified(
                ErrorKind::Decode,
                "host did not decode the response content coding",
                "the response still had an unsupported content coding",
            ));
        }
        if output.is_empty() {
            return Ok(0);
        }
        while self.offset == self.pending.len() {
            match self.response.chunk().await.map_err(body_failure)? {
                None => return Ok(0),
                Some(chunk) => {
                    self.pending = chunk;
                    self.offset = 0;
                }
            }
        }
        let count = output.len().min(self.pending.len() - self.offset);
        output[..count].copy_from_slice(&self.pending[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
    async fn discard_status(&mut self) {
        if !self.may_drain {
            return;
        }
        let _ = tokio::time::timeout(std::time::Duration::from_millis(100), async {
            let mut buffer = [0; 2048];
            let mut remaining = buffer.len();
            while remaining > 0 {
                match self.read(&mut buffer[..remaining]).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => remaining -= n,
                }
            }
        })
        .await;
    }
}

struct Timer(tokio::time::Instant);
impl DiscoveryTimer for Timer {
    fn now(&self) -> std::time::Duration {
        self.0.elapsed()
    }
    async fn sleep_until(&self, deadline: std::time::Duration) {
        tokio::time::sleep_until(self.0 + deadline).await;
    }
}

fn validate_options(options: ClientOptions) -> Result<(), ConfigurationError> {
    options.byte_limit()?;
    if let Some(duration) = options.attempt_timeout()?
        && tokio::time::Instant::now().checked_add(duration).is_none()
    {
        return Err(ConfigurationError {
            code: "invalid-timeout",
            message: "attempt deadline exceeds the native clock range",
        });
    }
    Ok(())
}

#[cfg(test)]
mod review_tests {
    use super::*;
    #[test]
    fn credential_replay_guard_uses_reqwest_origin_comparison() {
        // path changes do not authorize original headers on B.
        let a = url::Url::parse("https://a.test/start").unwrap();
        let b = url::Url::parse("https://b.test/first").unwrap();
        for (previous, next, refused) in [
            (&b, "https://b.test:443/final", true),
            (&b, "https://b.test:444/final", false),
            (&b, "http://b.test/final", false),
            (&b, "https://a.test/final", false),
            (&a, "https://a.test/next", false),
            (&a, "https://b.test/first", false),
        ] {
            assert_eq!(
                credential_replay_hop(&a, previous, &url::Url::parse(next).unwrap()),
                refused,
                "{next}"
            );
        }
    }
    #[test]
    fn native_refusal_cause_contains_only_owned_classification() {
        let refused = io::Error::other(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "private address and response body",
        ));
        let cause = connection_refusal(&refused).unwrap();
        let failure = RequestError::with_cause(ErrorKind::Network, cause);
        assert_eq!(failure.to_string(), "connection refused");
        let cause = failure.source().unwrap();
        assert_eq!(cause.to_string(), "TCP connect reported a refusal");
        assert!(!format!("{cause:?}").contains("private"));

        let cause = RequestCause::ConnectionRefused(Some(123));
        assert_eq!(cause.to_string(), "TCP connect returned OS error 123");
        assert!(connection_refusal(&io::Error::other("connection refused")).is_none());
    }
}
