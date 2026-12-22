//! Binding context, supplied explicitly by the host: one authorized loopback
//! destination, an optional plaintext election, outgoing metadata, a deadline, a
//! message-size bound and an optional, separate consent to Server Reflection. Nothing
//! else is forwarded to the server.
use std::{
    fmt,
    net::SocketAddr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use tonic::metadata::{
    AsciiMetadataKey, AsciiMetadataValue, BinaryMetadataKey, BinaryMetadataValue, MetadataMap,
};

use crate::{
    address::{DialAddress, Host, Scheme},
    error::{GrantError, Refusal},
};

const DEFAULT_MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Keys the transport owns: the stack replaces `te`, `content-type` and `user-agent`;
/// HTTP/2 forbids the connection-specific `connection`, `keep-alive`,
/// `proxy-connection`, `transfer-encoding` and `upgrade` (RFC 9113 §8.2.2); and `host`
/// would name an authority beside the authorized `:authority` (§8.3.1). A granted value
/// would not ride as granted, or would ride to another recipient, so these are refused
/// like `grpc-`.
const PROTOCOL_OWNED_KEYS: [&str; 9] = [
    "te",
    "content-type",
    "user-agent",
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Grant identities. Each grant value a builder step produces takes a fresh one and
/// clones share it, so a reflected binding records whose context fetched its schema
/// without holding any metadata value.
static NEXT_CONTEXT: AtomicU64 = AtomicU64::new(0);

/// What the host authorizes for invocations through a binding.
#[derive(Clone)]
pub struct LoopbackGrant {
    pub(crate) destination: SocketAddr,
    pub(crate) deadline: Duration,
    pub(crate) plaintext: bool,
    pub(crate) metadata: Vec<Metadata>,
    pub(crate) max_message_bytes: usize,
    /// Consent to Server Reflection, covering this many leading metadata entries.
    pub(crate) reflection: Option<usize>,
    /// This grant value's identity.
    pub(crate) context: u64,
}

impl LoopbackGrant {
    /// Authorize exactly `destination`, which must be a loopback address. `deadline`
    /// bounds each invocation from dispatch; it is required, never defaulted.
    pub fn new(destination: SocketAddr, deadline: Duration) -> Result<Self, GrantError> {
        if !destination.ip().is_loopback() {
            return Err(GrantError::NotLoopback(destination));
        }
        Ok(Self {
            destination,
            deadline,
            plaintext: false,
            metadata: Vec::new(),
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
            reflection: None,
            context: fresh_context(),
        })
    }

    /// Elect plaintext at the transport point. Required for a bare `host:port` and
    /// redundant for `grpc://`. It never downgrades `grpcs://`: that location stays
    /// TLS, which this prototype refuses, for the call and for reflection alike.
    #[must_use]
    pub fn elect_plaintext(mut self) -> Self {
        self.plaintext = true;
        self.renewed()
    }

    /// Add one ASCII metadata entry, sent with every invocation under this grant.
    pub fn with_metadata(mut self, key: &str, value: &str) -> Result<Self, GrantError> {
        check_key(key, false)?;
        if value.is_empty() || !value.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Err(GrantError::Metadata(format!(
                "the value for {key:?} is not printable ASCII"
            )));
        }
        let key = AsciiMetadataKey::from_bytes(key.as_bytes())
            .map_err(|error| GrantError::Metadata(error.to_string()))?;
        let value = AsciiMetadataValue::try_from(value)
            .map_err(|error| GrantError::Metadata(error.to_string()))?;
        self.metadata.push(Metadata::Ascii(key, value));
        Ok(self.renewed())
    }

    /// Add one binary metadata entry; its key must end in `-bin`.
    pub fn with_binary_metadata(mut self, key: &str, value: &[u8]) -> Result<Self, GrantError> {
        check_key(key, true)?;
        let key = BinaryMetadataKey::from_bytes(key.as_bytes())
            .map_err(|error| GrantError::Metadata(error.to_string()))?;
        self.metadata.push(Metadata::Binary(
            key,
            BinaryMetadataValue::from_bytes(value),
        ));
        Ok(self.renewed())
    }

    /// Bound each encoded or decoded message. Defaults to 4 MiB.
    #[must_use]
    pub fn with_max_message_bytes(mut self, limit: usize) -> Self {
        self.max_message_bytes = limit;
        self.renewed()
    }

    /// Separately authorize Server Reflection for location-only sources, used only
    /// through [`crate::GrpcBinding::resolve_reflecting`]. Reflection then goes to
    /// this grant's destination over its transport, carrying all the metadata added
    /// so far and nothing else, within the grant's deadline. Metadata added later is
    /// not covered: reflection under such a grant is refused before dialing. It is
    /// never sent without that metadata.
    #[must_use]
    pub fn authorize_reflection(mut self) -> Self {
        self.reflection = Some(self.metadata.len());
        self.renewed()
    }

    /// The authorized destination.
    pub fn destination(&self) -> SocketAddr {
        self.destination
    }

    /// The per-invocation deadline.
    pub fn deadline(&self) -> Duration {
        self.deadline
    }

    /// A changed grant is another context.
    fn renewed(mut self) -> Self {
        self.context = fresh_context();
        self
    }
}

fn fresh_context() -> u64 {
    NEXT_CONTEXT.fetch_add(1, Ordering::Relaxed)
}

// Metadata values can be credentials: show keys only.
impl fmt::Debug for LoopbackGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopbackGrant")
            .field("destination", &self.destination)
            .field("deadline", &self.deadline)
            .field("plaintext", &self.plaintext)
            .field(
                "metadata_keys",
                &self.metadata.iter().map(Metadata::key).collect::<Vec<_>>(),
            )
            .field("max_message_bytes", &self.max_message_bytes)
            .field("reflection_covers", &self.reflection)
            .finish()
    }
}

#[derive(Clone)]
pub(crate) enum Metadata {
    Ascii(AsciiMetadataKey, AsciiMetadataValue),
    Binary(BinaryMetadataKey, BinaryMetadataValue),
}

impl Metadata {
    pub(crate) fn apply(&self, map: &mut MetadataMap) {
        match self {
            Self::Ascii(key, value) => {
                map.append(key.clone(), value.clone());
            }
            Self::Binary(key, value) => {
                map.append_bin(key.clone(), value.clone());
            }
        }
    }
    fn key(&self) -> &str {
        match self {
            Self::Ascii(key, _) => key.as_str(),
            Self::Binary(key, _) => key.as_str(),
        }
    }
}

/// gRPC's custom-metadata key grammar: nonempty `[0-9a-z_.-]`, never `grpc-`, never a
/// protocol-owned key, and binary values only through `-bin` keys. Refused, never
/// normalized into place.
fn check_key(key: &str, binary: bool) -> Result<(), GrantError> {
    if key.is_empty() {
        return Err(GrantError::Metadata("a key must not be empty".into()));
    }
    if !key
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z' | b'_' | b'-' | b'.'))
    {
        return Err(GrantError::Metadata(format!(
            "{key:?} violates the metadata key grammar"
        )));
    }
    if key.starts_with("grpc-") {
        return Err(GrantError::Metadata(format!(
            "{key:?} uses the reserved grpc- prefix"
        )));
    }
    if PROTOCOL_OWNED_KEYS.contains(&key) {
        return Err(GrantError::Metadata(format!(
            "{key:?} is owned by the transport"
        )));
    }
    if key.ends_with("-bin") != binary {
        return Err(GrantError::Metadata(format!(
            "{key:?}: binary values ride only, and always, under -bin keys"
        )));
    }
    Ok(())
}

/// The transport and target points for this prototype: the one decision the bound
/// call and Server Reflection both make, synchronously, before anything is dialed.
/// Transport: `grpcs://` is TLS whatever the grant elects, and TLS is not covered; a
/// bare address needs an election; `grpc://` is plaintext. Target: no override; the
/// location's dial address must equal the authorized destination. The transport
/// decision comes first, so a `grpcs://` location is refused as TLS at any recipient.
pub(crate) fn authorize(
    location: &DialAddress,
    grant: &LoopbackGrant,
) -> Result<SocketAddr, Refusal> {
    match (location.scheme(), grant.plaintext) {
        // A plaintext election never downgrades a location that asks for TLS.
        (Some(Scheme::Tls), _) => return Err(Refusal::TransportNotCovered),
        (None, false) => return Err(Refusal::TransportElectionRequired),
        (Some(Scheme::Plaintext), _) | (None, true) => {}
    }
    let ip = match location.host() {
        Host::Ip(ip) => *ip,
        Host::Dns(name) => {
            return Err(Refusal::DestinationNotAuthorized(format!(
                "{name:?} would need name resolution, which this prototype never performs"
            )));
        }
    };
    let dial = SocketAddr::new(ip, location.port());
    if dial != grant.destination {
        return Err(Refusal::DestinationMismatch {
            location: location.as_str().to_owned(),
            authorized: grant.destination,
        });
    }
    Ok(dial)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> LoopbackGrant {
        LoopbackGrant::new(
            SocketAddr::from(([127, 0, 0, 1], 1)),
            Duration::from_secs(1),
        )
        .expect("loopback grant")
    }

    #[test]
    fn protocol_owned_keys_are_refused_by_the_grant() {
        for key in PROTOCOL_OWNED_KEYS {
            assert!(
                matches!(
                    grant().with_metadata(key, "v"),
                    Err(GrantError::Metadata(_))
                ),
                "{key:?}"
            );
            // Consent does not open another way in.
            assert!(
                matches!(
                    grant().authorize_reflection().with_metadata(key, "v"),
                    Err(GrantError::Metadata(_))
                ),
                "{key:?}"
            );
        }
    }

    #[test]
    fn neighbours_of_protocol_owned_keys_are_still_granted() {
        for key in [
            "x-te",
            "te.x",
            "content-type-x",
            "user-agent-x",
            "x-host",
            "host.x",
            "hostname",
            "keep-alive-x",
            "x-keep-alive",
            "upgrade-x",
            "x-upgrade",
            "proxy-connection-x",
            "proxy-authorization",
            "x-connection",
        ] {
            assert!(grant().with_metadata(key, "v").is_ok(), "{key:?}");
        }
        for key in ["te-bin", "host-bin", "keep-alive-bin", "upgrade-bin"] {
            assert!(
                grant().with_binary_metadata(key, b"\x00").is_ok(),
                "{key:?}"
            );
        }
    }

    #[test]
    fn every_builder_step_is_another_context_and_clones_share_one() {
        let base = grant();
        assert_eq!(base.clone().context, base.context);
        let steps = [
            base.clone().elect_plaintext(),
            base.clone().with_metadata("x-a", "v").expect("metadata"),
            base.clone()
                .with_binary_metadata("x-a-bin", b"\x00")
                .expect("metadata"),
            base.clone().with_max_message_bytes(1),
            base.clone().authorize_reflection(),
        ];
        for step in &steps {
            assert_ne!(step.context, base.context, "{step:?}");
        }
        // Equal contents, separately granted: still another context.
        assert_ne!(grant().context, base.context);
    }

    #[test]
    fn reflection_consent_covers_the_metadata_present_when_given() {
        assert_eq!(grant().reflection, None);
        let consented = grant()
            .with_metadata("x-a", "1")
            .expect("metadata")
            .authorize_reflection();
        assert_eq!(consented.reflection, Some(1));
        let extended = consented.with_metadata("x-b", "2").expect("metadata");
        assert_eq!((extended.reflection, extended.metadata.len()), (Some(1), 2));
    }

    /// What `authorize` decides, as a verdict without its diagnostic text.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Verdict {
        Dial,
        ElectionRequired,
        TlsNotCovered,
        Unresolved,
        Mismatch,
    }

    #[test]
    fn grpcs_is_never_downgraded_and_transport_precedes_the_recipient() {
        use Verdict::{Dial, ElectionRequired, Mismatch, TlsNotCovered, Unresolved};
        let authorized = SocketAddr::from(([127, 0, 0, 1], 1));
        // (location, plaintext elected, verdict): every form and election, at the
        // authorized recipient, another port, another loopback address and a DNS name.
        let cases = [
            ("127.0.0.1:1", false, ElectionRequired),
            ("127.0.0.1:1", true, Dial),
            ("127.0.0.1:2", false, ElectionRequired),
            ("127.0.0.1:2", true, Mismatch),
            ("[::1]:1", false, ElectionRequired),
            ("[::1]:1", true, Mismatch),
            ("localhost:1", false, ElectionRequired),
            ("localhost:1", true, Unresolved),
            ("grpc://127.0.0.1:1", false, Dial),
            ("grpc://127.0.0.1:1", true, Dial),
            ("grpc://127.0.0.1:2", false, Mismatch),
            ("grpc://127.0.0.1:2", true, Mismatch),
            ("grpc://[::1]:1", false, Mismatch),
            ("grpc://[::1]:1", true, Mismatch),
            ("grpc://localhost:1", false, Unresolved),
            ("grpc://localhost:1", true, Unresolved),
            ("grpcs://127.0.0.1:1", false, TlsNotCovered),
            ("grpcs://127.0.0.1:1", true, TlsNotCovered),
            ("grpcs://127.0.0.1:2", false, TlsNotCovered),
            ("grpcs://127.0.0.1:2", true, TlsNotCovered),
            ("grpcs://[::1]:1", false, TlsNotCovered),
            ("grpcs://[::1]:1", true, TlsNotCovered),
            ("grpcs://localhost:1", false, TlsNotCovered),
            ("grpcs://localhost:1", true, TlsNotCovered),
        ];
        for (text, elect, want) in cases {
            let location = DialAddress::parse(text).expect("dial address");
            let grant = if elect {
                grant().elect_plaintext()
            } else {
                grant()
            };
            let got = authorize(&location, &grant);
            let verdict = match &got {
                Ok(dial) if *dial == authorized => Dial,
                Err(Refusal::TransportElectionRequired) => ElectionRequired,
                Err(Refusal::TransportNotCovered) => TlsNotCovered,
                Err(Refusal::DestinationNotAuthorized(_)) => Unresolved,
                Err(Refusal::DestinationMismatch {
                    location: reported,
                    authorized: granted,
                }) if reported == text && *granted == authorized => Mismatch,
                other => panic!("{text} elect={elect}: unexpected {other:?}"),
            };
            assert_eq!(verdict, want, "{text} elect={elect}: {got:?}");
        }
    }
}
