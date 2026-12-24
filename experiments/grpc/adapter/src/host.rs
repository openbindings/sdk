//! Binding context, supplied explicitly by the host: one authorized destination, an
//! optional transport election, TLS material, outgoing metadata, a deadline, a
//! message-size bound and an optional, separate consent to Server Reflection. Nothing
//! else is forwarded to the server.
use std::{
    fmt,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tonic::metadata::{
    AsciiMetadataKey, AsciiMetadataValue, BinaryMetadataKey, BinaryMetadataValue, MetadataMap,
};

use crate::{
    adapt::Evaluator,
    address::{Destination, DialAddress, Scheme},
    connect::Dial,
    error::{GrantError, Refusal},
    tls::Material,
};

const DEFAULT_MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Keys the transport owns (GRPC-P-54): the stack sets `te`, `content-type`,
/// `content-length` and `user-agent`;
/// HTTP/2 forbids the connection-specific `connection`, `keep-alive`,
/// `proxy-connection`, `transfer-encoding` and `upgrade` (RFC 9113 §8.2.2); and `host`
/// would name an authority beside the authorized `:authority` (§8.3.1). A granted value
/// would not ride as granted, or would ride to another recipient, so these are refused
/// like `grpc-`.
const PROTOCOL_OWNED_KEYS: [&str; 10] = [
    "te",
    "content-type",
    "content-length",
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

/// The host's own answer to where a destination is reached.
pub(crate) type Addresses = Arc<dyn Fn(&Destination) -> Option<SocketAddr> + Send + Sync>;

/// What the host authorizes for invocations through a binding.
#[derive(Clone)]
pub struct Grant {
    pub(crate) destination: Destination,
    /// Used in place of every source's `location`. Its host and port are `destination`.
    pub(crate) target: Option<DialAddress>,
    pub(crate) deadline: Duration,
    /// Asked for the address to connect to, in place of a name lookup.
    pub(crate) addresses: Option<Addresses>,
    pub(crate) plaintext: bool,
    pub(crate) tls: Material,
    pub(crate) metadata: Vec<Metadata>,
    pub(crate) max_message_bytes: usize,
    /// Consent to Server Reflection, covering this many leading metadata entries.
    pub(crate) reflection: Option<usize>,
    /// What evaluates the expressions of bindings. Nothing of it is sent anywhere.
    pub(crate) evaluator: Option<Arc<dyn Evaluator>>,
    /// This grant value's identity.
    pub(crate) context: u64,
}

impl Grant {
    /// Authorize exactly the address `destination`, never a name that resolves to it.
    /// `deadline` bounds each invocation from dispatch, name lookup and connecting
    /// included; it is required, never defaulted.
    pub fn new(destination: SocketAddr, deadline: Duration) -> Result<Self, GrantError> {
        Self::to(destination.into(), deadline)
    }

    /// As [`Self::new`], for a DNS name and port. The name is looked up when an RPC is
    /// dispatched, and every address it then has is authorized with it.
    pub fn named(host: &str, port: u16, deadline: Duration) -> Result<Self, GrantError> {
        let destination = Destination::named(host, port).map_err(GrantError::Destination)?;
        Self::to(destination, deadline)
    }

    /// Send to `target`, a `grpc://` or `grpcs://` address, in place of the location the
    /// source has, and authorize nothing else (GRPC-P-48). It replaces where reflection
    /// goes too, never the schema or the method. A `grpcs://` location still requires
    /// TLS: a `grpc://` target is then refused, unless this grant elects TLS.
    pub fn replacing(target: &str, deadline: Duration) -> Result<Self, GrantError> {
        let target = DialAddress::parse(target).map_err(GrantError::Destination)?;
        if target.scheme().is_none() {
            let why = "an address in place of a location needs grpc:// or grpcs://";
            return Err(GrantError::Destination(why.into()));
        }
        let mut grant = Self::to(target.destination().clone(), deadline)?;
        grant.target = Some(target);
        Ok(grant)
    }

    fn to(destination: Destination, deadline: Duration) -> Result<Self, GrantError> {
        if destination.port() == 0 {
            return Err(GrantError::Destination("port 0 names no recipient".into()));
        }
        Ok(Self {
            destination,
            target: None,
            deadline,
            addresses: None,
            plaintext: false,
            tls: Material::default(),
            metadata: Vec::new(),
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
            reflection: None,
            evaluator: None,
            context: fresh_context(),
        })
    }

    /// Connect to the address `address_of` gives for the destination, a name or an address, in
    /// place of looking it up. Without one the connection fails as a name without an address
    /// does, and nothing is looked up. Only the socket changes: the scheme, the certificate's
    /// name, `:authority` and what this grant authorizes stay those of the destination, for
    /// the call and for reflection. It is asked once for each connection and has to answer at
    /// once.
    #[must_use]
    pub fn with_addresses(
        mut self,
        address_of: impl Fn(&Destination) -> Option<SocketAddr> + Send + Sync + 'static,
    ) -> Self {
        self.addresses = Some(Arc::new(address_of));
        self.renewed()
    }

    /// Elect plaintext at the transport point. Required for a bare `host:port` and
    /// redundant for `grpc://`. It never downgrades `grpcs://` or a grant that elects TLS:
    /// both are refused, for the call and for reflection alike.
    #[must_use]
    pub fn elect_plaintext(mut self) -> Self {
        self.plaintext = true;
        self.renewed()
    }

    /// Elect TLS at the transport point: for a bare `host:port`, and in place of
    /// `grpc://`. Redundant for `grpcs://`.
    #[must_use]
    pub fn elect_tls(mut self) -> Self {
        self.tls.elected = true;
        self.renewed()
    }

    /// Trust the certificate authorities in `pem`, and no others, to sign the server's
    /// certificate. Without this the host's default trust applies. It does not elect TLS.
    /// Refused unless every certificate in `pem` can be used.
    pub fn with_tls_ca(mut self, pem: &[u8]) -> Result<Self, GrantError> {
        self.tls.trust(pem).map_err(GrantError::Tls)?;
        Ok(self.renewed())
    }

    /// Identify to a server that asks for a client certificate: the PEM chain and its
    /// private key. It elects TLS. For a host that holds one, this is the choice to
    /// present it, which only the caller's context makes (GRPC-P-49). Refused unless the two belong together.
    pub fn with_client_identity(mut self, chain: &[u8], key: &[u8]) -> Result<Self, GrantError> {
        self.tls.identify(chain, key).map_err(GrantError::Tls)?;
        Ok(self.renewed())
    }

    /// Verify the server's certificate against `name`, a DNS name or an address, instead
    /// of the target's host. It elects TLS, and changes neither where the call goes nor
    /// the authority it names.
    pub fn with_server_name(mut self, name: &str) -> Result<Self, GrantError> {
        self.tls.name(name).map_err(GrantError::Tls)?;
        Ok(self.renewed())
    }

    /// Add one ASCII metadata entry, sent with every invocation under this grant.
    pub fn with_metadata(mut self, key: &str, value: &str) -> Result<Self, GrantError> {
        check_key(key, false)?;
        // gRPC lets a receiver trim spaces at the ends, so what arrived could differ.
        if value.is_empty()
            || !value.bytes().all(|b| (0x20..=0x7e).contains(&b))
            || value.starts_with(' ')
            || value.ends_with(' ')
        {
            return Err(GrantError::Metadata(format!(
                "the value for {key:?} is not printable ASCII without spaces at its ends"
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
    pub fn destination(&self) -> &Destination {
        &self.destination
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

// Metadata values can be credentials: show keys only. Of TLS material, show which is there.
impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("destination", &self.destination)
            .field("replaces_location", &self.target.is_some())
            .field("deadline", &self.deadline)
            .field("has_addresses", &self.addresses.is_some())
            .field("plaintext", &self.plaintext)
            .field("tls", &self.tls)
            .field(
                "metadata_keys",
                &self.metadata.iter().map(Metadata::key).collect::<Vec<_>>(),
            )
            .field("max_message_bytes", &self.max_message_bytes)
            .field("reflection_covers", &self.reflection)
            .field("evaluates", &self.evaluator.is_some())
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
pub(crate) fn check_key(key: &str, binary: bool) -> Result<(), GrantError> {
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

/// The transport and target points: the one decision the bound call and Server
/// Reflection both make, synchronously, before anything is dialed. The transport
/// decision comes first. The effective target is the grant's, or the source's location.
/// Its host and port must equal the authorized destination, and a DNS name never stands
/// for an address or the reverse.
pub(crate) fn authorize(location: &DialAddress, grant: &Grant) -> Result<Dial, Refusal> {
    let target = grant.target.as_ref().unwrap_or(location);
    let secure = is_tls(effective_scheme(location, target, grant)?, grant)?;
    if *target.destination() != grant.destination {
        return Err(Refusal::DestinationMismatch {
            location: target.as_str().to_owned(),
            authorized: grant.destination.clone(),
        });
    }
    let tls = if secure {
        Some(grant.tls.to(target.host())?)
    } else {
        None
    };
    Ok(Dial {
        to: target.destination().clone(),
        addresses: grant.addresses.clone(),
        tls,
    })
}

/// What a source's `grpcs://` still requires of the target that replaces it. This is the
/// only place that decides it, because the kind text leaves it open (its question 1): a
/// target that says plaintext is refused, unless the grant elects TLS for it.
fn effective_scheme(
    source: &DialAddress,
    target: &DialAddress,
    grant: &Grant,
) -> Result<Option<Scheme>, Refusal> {
    match (source.scheme(), target.scheme()) {
        (Some(Scheme::Tls), Some(Scheme::Plaintext)) if !grant.tls.elects() => {
            Err(Refusal::TransportConflict)
        }
        (_, scheme) => Ok(scheme),
    }
}

/// GRPC-P-02's table. `grpcs://` is TLS and nothing in a grant makes it plaintext. An
/// election of TLS, by itself or by a server name or client identity, makes any target TLS
/// (GRPC-P-49). Otherwise `grpc://` is plaintext and a bare address needs an election.
fn is_tls(scheme: Option<Scheme>, grant: &Grant) -> Result<bool, Refusal> {
    let tls = scheme == Some(Scheme::Tls) || grant.tls.elects();
    if tls && grant.plaintext {
        return Err(Refusal::TransportConflict);
    }
    if !tls && scheme.is_none() && !grant.plaintext {
        return Err(Refusal::TransportElectionRequired);
    }
    Ok(tls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> Grant {
        Grant::new(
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
            base.clone().elect_tls(),
            base.clone().with_server_name("a.example").expect("name"),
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
        Plaintext,
        Tls,
        ElectionRequired,
        Conflict,
        Mismatch,
    }

    fn verdict(location: &str, grant: &Grant) -> Verdict {
        let parsed = DialAddress::parse(location).expect("dial address");
        match authorize(&parsed, grant) {
            Ok(dial) => {
                assert_eq!(dial.to, grant.destination, "{location}");
                if dial.tls.is_some() {
                    Verdict::Tls
                } else {
                    Verdict::Plaintext
                }
            }
            Err(Refusal::TransportElectionRequired) => Verdict::ElectionRequired,
            Err(Refusal::TransportConflict) => Verdict::Conflict,
            Err(Refusal::DestinationMismatch {
                location: reported,
                authorized,
            }) if reported == location && authorized == grant.destination => Verdict::Mismatch,
            other => panic!("{location}: unexpected {other:?}"),
        }
    }

    #[test]
    fn grpcs_is_never_downgraded_and_transport_precedes_the_recipient() {
        use Verdict::{Conflict, ElectionRequired, Mismatch, Plaintext, Tls};
        // (location, then the verdict with no election, plaintext, TLS, and both).
        let cases = [
            ("127.0.0.1:1", [ElectionRequired, Plaintext, Tls, Conflict]),
            (
                "127.0.0.1:2",
                [ElectionRequired, Mismatch, Mismatch, Conflict],
            ),
            ("[::1]:1", [ElectionRequired, Mismatch, Mismatch, Conflict]),
            (
                "localhost:1",
                [ElectionRequired, Mismatch, Mismatch, Conflict],
            ),
            ("grpc://127.0.0.1:1", [Plaintext, Plaintext, Tls, Conflict]),
            (
                "grpc://127.0.0.1:2",
                [Mismatch, Mismatch, Mismatch, Conflict],
            ),
            (
                "grpc://localhost:1",
                [Mismatch, Mismatch, Mismatch, Conflict],
            ),
            ("grpcs://127.0.0.1:1", [Tls, Conflict, Tls, Conflict]),
            (
                "grpcs://127.0.0.1:2",
                [Mismatch, Conflict, Mismatch, Conflict],
            ),
            (
                "grpcs://localhost:1",
                [Mismatch, Conflict, Mismatch, Conflict],
            ),
        ];
        for (location, wanted) in cases {
            let grants = [
                grant(),
                grant().elect_plaintext(),
                grant().elect_tls(),
                grant().elect_tls().elect_plaintext(),
            ];
            for (grant, want) in grants.iter().zip(wanted) {
                assert_eq!(verdict(location, grant), want, "{location} {grant:?}");
            }
        }
    }

    #[test]
    fn a_name_is_its_own_destination_whatever_its_case() {
        let named = Grant::named("LocalHost", 1, Duration::from_secs(1)).expect("grant");
        for (location, want) in [
            ("grpc://localhost:1", Verdict::Plaintext),
            ("grpc://LOCALHOST:1", Verdict::Plaintext),
            ("grpcs://localhost:1", Verdict::Tls),
            ("grpc://localhost:2", Verdict::Mismatch),
            ("grpc://127.0.0.1:1", Verdict::Mismatch),
            ("grpc://localhost.example:1", Verdict::Mismatch),
        ] {
            assert_eq!(verdict(location, &named), want, "{location}");
        }
    }

    /// GRPC-P-49.
    #[test]
    fn a_name_to_verify_elects_tls() {
        let named = grant().with_server_name("other.example").expect("name");
        for location in ["grpc://127.0.0.1:1", "127.0.0.1:1", "grpcs://127.0.0.1:1"] {
            assert_eq!(verdict(location, &named), Verdict::Tls, "{location}");
            let elected = named.clone().elect_plaintext();
            assert_eq!(verdict(location, &elected), Verdict::Conflict, "{location}");
        }
    }

    /// GRPC-P-49: whom to trust is the host's own setting, not a choice of TLS.
    #[test]
    fn a_ca_elects_nothing() {
        let trusting = grant()
            .with_tls_ca(include_bytes!("../tests/fixtures/tls/ca.pem"))
            .expect("the public test authority");
        let elected = trusting.clone().elect_plaintext();
        for (location, want, want_elected) in [
            ("grpc://127.0.0.1:1", Verdict::Plaintext, Verdict::Plaintext),
            ("127.0.0.1:1", Verdict::ElectionRequired, Verdict::Plaintext),
            ("grpcs://127.0.0.1:1", Verdict::Tls, Verdict::Conflict),
        ] {
            assert_eq!(verdict(location, &trusting), want, "{location}");
            assert_eq!(verdict(location, &elected), want_elected, "{location}");
        }
    }

    /// G-102 to G-105 and G-333 to G-335: what a `grpcs://` source requires of its
    /// replacement.
    #[test]
    fn a_replaced_target_keeps_the_tls_its_source_requires() {
        use Verdict::{Conflict, Plaintext, Tls};
        let sources = ["grpcs://a.example:1", "grpc://a.example:1", "a.example:1"];
        // (target, then the verdict for each source).
        let cases = [
            ("grpcs://b.example:2", [Tls, Tls, Tls]),
            ("grpc://b.example:2", [Conflict, Plaintext, Plaintext]),
        ];
        for (target, wanted) in cases {
            let grant = Grant::replacing(target, Duration::from_secs(1)).expect("a target");
            let elected = grant.clone().elect_tls();
            for (source, want) in sources.iter().zip(wanted) {
                assert_eq!(verdict(source, &grant), want, "{source} to {target}");
                assert_eq!(verdict(source, &elected), Tls, "{source} to {target}");
            }
            // An election of plaintext does not lift the requirement.
            let elected = grant.elect_plaintext();
            assert_eq!(verdict(sources[0], &elected), Conflict, "{target}");
        }
        for target in ["b.example:2", "https://b.example", "b.example", ""] {
            let refused = Grant::replacing(target, Duration::from_secs(1));
            assert!(
                matches!(refused, Err(GrantError::Destination(_))),
                "{target:?}: {refused:?}"
            );
        }
    }

    /// GRPC-P-54, G-257 to G-260.
    #[test]
    fn a_metadata_value_that_might_not_arrive_as_given_is_refused() {
        for value in ["", " a", "a ", " ", "a\nb", "\u{e9}"] {
            let refused = grant().with_metadata("x-tag", value);
            assert!(
                matches!(refused, Err(GrantError::Metadata(_))),
                "{value:?}: {refused:?}"
            );
        }
        assert!(grant().with_metadata("x-tag", "a b").is_ok());
    }

    #[test]
    fn destinations_and_tls_material_that_cannot_be_used_are_refused_by_the_grant() {
        let second = Duration::from_secs(1);
        for (host, port) in [("", 1), ("a b", 1), ("a:1", 1), ("a/b", 1), ("a", 0)] {
            let refused = Grant::named(host, port, second);
            assert!(
                matches!(refused, Err(GrantError::Destination(_))),
                "{host:?} {port}: {refused:?}"
            );
        }
        let zero = Grant::new(SocketAddr::from(([127, 0, 0, 1], 0)), second);
        assert!(matches!(zero, Err(GrantError::Destination(_))), "{zero:?}");
        for refused in [
            grant().with_tls_ca(b"").map(|_| ()),
            grant().with_tls_ca(b"not a certificate").map(|_| ()),
            grant().with_client_identity(b"", b"").map(|_| ()),
            grant().with_server_name("not a name").map(|_| ()),
        ] {
            assert!(matches!(refused, Err(GrantError::Tls(_))), "{refused:?}");
        }
    }
}
