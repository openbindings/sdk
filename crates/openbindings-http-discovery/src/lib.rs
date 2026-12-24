#![doc = include_str!("../README.md")]
// A method that returns `Self` is a builder step; dropping its result loses the change.
#![warn(clippy::return_self_not_must_use)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
mod client;
mod publication;
pub use client::*;
pub use publication::*;
#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
pub mod native;

/// Fixed HTTP discovery route, `/.well-known/openbindings`.
pub const WELL_KNOWN_PATH: &str = "/.well-known/openbindings";
/// OpenBindings discovery media type, `application/vnd.openbindings+json`.
pub const MEDIA_TYPE: &str = "application/vnd.openbindings+json";
/// Request Accept value for the companion route, including JSON fallback.
pub const ACCEPT: &str = "application/vnd.openbindings+json, application/json";
/// Applied HTTP discovery companion version, independent of the SDK crate version.
pub const COMPANION_VERSION: &str = "0.1.0";
/// Exact specification revision defining this companion's behavior.
pub const APPLIED_COMPANION_REVISION: &str = "fb14d9f6d3464ad6b910a1fa493f456f8f3298ad";
/// Default decoded discovery-body limit: 1 MiB (1,048,576 bytes).
pub const DEFAULT_MAX_DOCUMENT_BYTES: usize = 1 << 20;

#[derive(Clone, PartialEq, Eq)]
/// Caller configuration rejected before acquisition/publication; contains stable code and fixed explanation.
/// Later versions may add fields: read them by name and match with `..`.
#[non_exhaustive]
pub struct ConfigurationError {
    /// Stable configuration failure identifier.
    pub code: &'static str,
    /// Human-readable explanation; branch on `code` instead.
    pub message: &'static str,
}
impl std::fmt::Debug for ConfigurationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = match self.code {
            "unsupported-native-references" => "unsupported-native-references",
            "invalid-allow-origin" => "invalid-allow-origin",
            "invalid-origin" => "invalid-origin",
            "origin-policy" => "origin-policy",
            "invalid-document-url" => "invalid-document-url",
            "document-url-policy" => "document-url-policy",
            "http-client-build" => "http-client-build",
            "invalid-timeout" => "invalid-timeout",
            "invalid-byte-limit" => "invalid-byte-limit",
            _ => "<redacted>",
        };
        f.debug_struct("ConfigurationError")
            .field("code", &code)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Display for ConfigurationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}
impl std::error::Error for ConfigurationError {}

/// Construct and admit the normalized discovery URL. The origin must first be
/// an RFC 3986 URI, which is ASCII only, so a non-ASCII domain name is refused;
/// pass its IDNA A-label form. It is then parsed and serialized with the same
/// WHATWG parser as reqwest. HTTP is permitted only for literal IPv4 127/8 or
/// IPv6 ::1. Use [`ClientOptions::endpoint`] to apply an application's
/// [`ClientOptions::allow_http`] choice. Credentials, resource paths, query and
/// fragment are refused before I/O.
///
/// # Errors
/// Returns a configuration error for a malformed origin, a non-HTTP(S) scheme, non-loopback HTTP, credentials, a resource path, query, or fragment.
pub fn endpoint(origin: &str) -> Result<String, ConfigurationError> {
    ClientOptions::default().endpoint(origin)
}

pub(crate) fn endpoint_with_policy(
    origin: &str,
    allow_http: bool,
) -> Result<String, ConfigurationError> {
    let invalid = || ConfigurationError {
        code: "invalid-origin",
        message: "expected an absolute HTTP(S) origin without credentials, resource path, query or fragment",
    };
    // Retain strict origin framing; do not let a forgiving URL parser erase input.
    let uri = fluent_uri::Uri::parse(origin).map_err(|_| invalid())?;
    let authority = uri.authority().ok_or_else(invalid)?;
    if authority.userinfo().is_some()
        || !matches!(uri.path().as_str(), "" | "/")
        || uri.query().is_some()
        || uri.fragment().is_some()
        || origin.contains('\\')
        || origin.bytes().any(|b| b <= b' ' || b == 127)
        || authority.port().is_some_and(|p| p.as_str().is_empty())
    {
        return Err(invalid());
    }
    let mut url = url::Url::parse(origin).map_err(|_| invalid())?;
    admit_url(&url, allow_http).map_err(|message| ConfigurationError {
        code: "origin-policy",
        message: if url.scheme() == "http" {
            message
        } else {
            "discovery requires HTTPS except for literal IPv4 127/8 or IPv6 ::1, without credentials"
        },
    })?;
    url.set_path(WELL_KNOWN_PATH);
    Ok(url.into())
}

pub(crate) fn document_url_with_policy(
    input: &str,
    allow_http: bool,
) -> Result<String, ConfigurationError> {
    let invalid = || ConfigurationError {
        code: "invalid-document-url",
        message: "expected a well-formed absolute HTTP(S) URL without user information",
    };
    let uri = fluent_uri::Uri::parse(input).map_err(|_| invalid())?;
    let authority = uri.authority().ok_or_else(invalid)?;
    if authority.userinfo().is_some()
        || authority.host().is_empty()
        || authority
            .port()
            .is_some_and(|port| port.as_str().is_empty())
    {
        return Err(invalid());
    }
    let mut url = url::Url::parse(input).map_err(|_| invalid())?;
    // The checks above leave only the scheme and plain-HTTP policy to refuse.
    admit_url(&url, allow_http).map_err(|_| ConfigurationError {
        code: "document-url-policy",
        message: "the client policy does not admit this URL's scheme or plain-HTTP destination",
    })?;
    url.set_fragment(None);
    Ok(url.into())
}

pub(crate) fn admit_url(url: &url::Url, allow_http: bool) -> Result<(), &'static str> {
    if !url.username().is_empty() || url.password().is_some() || url.host().is_none() {
        return Err("discovery destination must have a host and no credentials");
    }
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.octets()[0] == 127,
        Some(url::Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        _ => false,
    };
    match url.scheme() {
        "https" => Ok(()),
        "http" if allow_http || loopback => Ok(()),
        "http" => Err("client policy refused a plain-http discovery URL"),
        _ => Err("discovery requires HTTPS except for literal IPv4 127/8 or IPv6 ::1"),
    }
}

pub(crate) fn admit_redirect(
    previous: &url::Url,
    next: &url::Url,
    allow_http: bool,
) -> Result<(), &'static str> {
    if previous.scheme() == "https" && next.scheme() == "http" {
        return Err("HTTPS to HTTP discovery redirect refused");
    }
    admit_url(next, allow_http)
}

/// Maximum number of redirects followed by the checked native and portable paths.
pub const MAX_REDIRECTS: usize = 10;

// One token/future identity across all asynchronous companions.
pub use openbindings_internal_cancellation::{Cancellation, CancellationToken};
