//! What one attempt may use: the host's own limits and rules, the context supplied with
//! this attempt, and what the source leaves open. Nothing is kept between attempts, so the
//! context of one caller or registration cannot reach another.
//!
//! The JSON form of context is the kind's (GRPC-P-56). What a caller cannot say there, such
//! as whom to trust or which server may be asked for its schema, is the host's.
use std::{fmt, future::Future, net::SocketAddr, pin::Pin, sync::Arc, time::Duration};

use base64::{
    Engine as _,
    alphabet::STANDARD,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use grpc_kind_trial::{
    Destination, DialAddress, Evaluator, Grant, GrantError, Host as Name, Interaction, Refusal,
    Scheme, Sent,
};
use openbindings::{Binding, JsonRef, JsonValue};
use openbindings_context::{Context, ContextChallenge};

/// Base64 as ProtoJSON reads it: either alphabet, padded or not.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Where a host lets calls go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// This one address, whatever a source or a context names.
    Only(SocketAddr),
    /// The address named, if it is a loopback address or `localhost`.
    AnyLoopback,
}

/// Whether a server may be asked for its schema with nobody asked first. This is a host's
/// rule. The kind has none, and a caller's context cannot change it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reflection {
    /// Never.
    #[default]
    Ask,
    /// Yes, if it is the server that the source names. Any other is asked about.
    SameServer,
}

/// A host's answer to a question, when it has one.
pub type Answer = Pin<Box<dyn Future<Output = bool> + Send>>;

type Asked = dyn Fn(&str) -> Answer + Send + Sync;
type Watched = dyn Fn(Sent) + Send + Sync;
type Addresses = dyn Fn(&Destination) -> Option<SocketAddr> + Send + Sync;

/// The host's limits and rules for every attempt. It holds no metadata: that belongs to
/// one attempt and arrives with it.
#[derive(Clone)]
pub struct Host {
    reach: Reach,
    addresses: Option<Arc<Addresses>>,
    deadline: Duration,
    max_message_bytes: Option<usize>,
    reflection: Reflection,
    ask: Option<Arc<Asked>>,
    watch: Option<Arc<Watched>>,
    trust: Option<Arc<[u8]>>,
    identities: Vec<Identity>,
    evaluator: Option<Arc<dyn Evaluator>>,
}

/// A client certificate with its key, in PEM, for one server.
#[derive(Clone)]
struct Identity {
    server: Destination,
    chain: Arc<[u8]>,
    key: Arc<[u8]>,
}

// An identity holds a private key.
impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host")
            .field("reach", &self.reach)
            .field("deadline", &self.deadline)
            .field("reflection", &self.reflection)
            .finish_non_exhaustive()
    }
}

impl Host {
    /// Calls go where `reach` says and take at most `deadline` each.
    pub fn new(reach: Reach, deadline: Duration) -> Self {
        Self {
            reach,
            addresses: None,
            deadline,
            max_message_bytes: None,
            reflection: Reflection::default(),
            ask: None,
            watch: None,
            trust: None,
            identities: Vec::new(),
            evaluator: None,
        }
    }
    /// Let calls go to the destinations that `address_of` has an address for, and to no
    /// others, in place of what `reach` allows. Nothing is looked up. Only the connection
    /// goes to that address: TLS, credentials and consent stay those of the destination.
    #[must_use]
    pub fn with_addresses(
        mut self,
        address_of: impl Fn(&Destination) -> Option<SocketAddr> + Send + Sync + 'static,
    ) -> Self {
        self.addresses = Some(Arc::new(address_of));
        self
    }
    /// When a server may be asked for its schema; [`Reflection::Ask`] otherwise.
    #[must_use]
    pub fn with_reflection(mut self, rule: Reflection) -> Self {
        self.reflection = rule;
        self
    }
    /// Whom to ask about a server that the rule does not cover, named as
    /// `grpc://host:port` or `grpcs://host:port`. Without this the answer is no.
    #[must_use]
    pub fn asking(mut self, ask: impl Fn(&str) -> Answer + Send + Sync + 'static) -> Self {
        self.ask = Some(Arc::new(ask));
        self
    }
    /// Tell the host of each attempt whose call may start, before it does. When a call was
    /// given up, no outcome says whether the server may have got it, and [`Sent`] does:
    /// drop the attempt, then ask. It is about the bound RPC. A schema may have been asked
    /// for all the same.
    #[must_use]
    pub fn watching(mut self, watch: impl Fn(Sent) + Send + Sync + 'static) -> Self {
        self.watch = Some(Arc::new(watch));
        self
    }
    /// What evaluates the expressions of bindings. Without it, a binding that has one is
    /// refused.
    #[must_use]
    pub fn with_evaluator(mut self, evaluator: Arc<dyn Evaluator>) -> Self {
        self.evaluator = Some(evaluator);
        self
    }
    /// Bound each message; the adapter's own bound otherwise.
    #[must_use]
    pub fn with_max_message_bytes(mut self, limit: usize) -> Self {
        self.max_message_bytes = Some(limit);
        self
    }
    /// Trust the certificate authorities in `pem`, and no others; the computer's own
    /// otherwise.
    pub fn with_trust(mut self, pem: &[u8]) -> Result<Self, GrantError> {
        trial_grant()?.with_tls_ca(pem)?;
        self.trust = Some(pem.into());
        Ok(self)
    }
    /// Hold a client certificate for `server`, a `host:port`. It is presented only to that
    /// server, and only to an attempt whose context asks for it (GRPC-P-49).
    pub fn with_client_certificate(
        mut self,
        server: &str,
        chain: &[u8],
        key: &[u8],
    ) -> Result<Self, GrantError> {
        trial_grant()?.with_client_identity(chain, key)?;
        let server = DialAddress::parse(server).map_err(GrantError::Destination)?;
        self.identities.push(Identity {
            server: server.destination().clone(),
            chain: chain.into(),
            key: key.into(),
        });
        Ok(self)
    }

    pub(crate) fn watches(&self, call: &Interaction) {
        if let Some(watch) = &self.watch {
            watch(call.sent());
        }
    }
    /// Whether `target` may be asked for its schema. Asks whoever answers for the host if
    /// its rule does not say.
    pub(crate) async fn lets_reflect(&self, target: &Target) -> bool {
        match (self.unasked(target), &self.ask) {
            (true, _) => true,
            (false, Some(ask)) => ask(&target.server).await,
            (false, None) => false,
        }
    }
    /// Whether [`Self::lets_reflect`] could say yes. Asks nobody.
    pub(crate) fn could_reflect(&self, target: &Target) -> bool {
        self.unasked(target) || self.ask.is_some()
    }
    fn unasked(&self, target: &Target) -> bool {
        self.reflection == Reflection::SameServer && !target.elsewhere
    }

    /// The grant for one attempt, without consent to reflection, and where it leads.
    pub(crate) fn grant(
        &self,
        source: &DialAddress,
        supplied: &Supplied,
    ) -> Result<(Grant, Target), Problem> {
        let target = supplied.target(source);
        let deadline = supplied
            .timeout
            .map_or(self.deadline, |asked| asked.min(self.deadline));
        let refused = |error: GrantError| Problem::Context(error.to_string());
        let destination = target.address.destination();
        let not_authorized = |why: &str| {
            Problem::Refused(Refusal::DestinationNotAuthorized(format!(
                "{destination} {why}"
            )))
        };
        let allowed = match (&self.addresses, self.reach) {
            (Some(address_of), _) if address_of(destination).is_some() => place(&target.address),
            (Some(_), _) => {
                return Err(not_authorized(
                    "is not one that this host has an address for",
                ));
            }
            (None, Reach::Only(address)) => Place::Address(address),
            (None, Reach::AnyLoopback) => loopback(&target.address).ok_or_else(|| {
                not_authorized("is not a loopback address, and this host allows no other")
            })?,
        };
        let mut grant = match (&supplied.server, allowed) {
            (Some(replaced), Place::Address(address))
                if *replaced.destination() != Destination::from(address) =>
            {
                return Err(Problem::Refused(Refusal::DestinationMismatch {
                    location: replaced.as_str().to_owned(),
                    authorized: address.into(),
                }));
            }
            (Some(replaced), _) => Grant::replacing(replaced.as_str(), deadline),
            // The adapter refuses a source that names another address.
            (None, Place::Address(address)) => Grant::new(address, deadline),
            (None, Place::Name(name, port)) => Grant::named(&name, port, deadline),
        }
        .map_err(refused)?;
        if let Some(address_of) = self.addresses.clone() {
            grant = grant.with_addresses(move |to| address_of(to));
        }
        if let Some(limit) = self.max_message_bytes {
            grant = grant.with_max_message_bytes(limit);
        }
        if let Some(evaluator) = &self.evaluator {
            grant = grant.with_evaluator(evaluator.clone());
        }
        if let Some(pem) = &self.trust {
            grant = grant.with_tls_ca(pem).map_err(refused)?;
        }
        if let Some(transport) = &supplied.transport {
            grant = match transport.tls {
                Some(true) => grant.elect_tls(),
                Some(false) => grant.elect_plaintext(),
                None => grant,
            };
            if let Some(name) = &transport.server_name {
                grant = grant.with_server_name(name).map_err(refused)?;
            }
            if transport.client_certificate {
                let held = self.identities.iter();
                let mut held = held.filter(|held| held.server == *target.address.destination());
                let Some(Identity { chain, key, .. }) = held.next() else {
                    return Err(Problem::Context(format!(
                        "this host holds no client certificate for {}",
                        target.address.destination()
                    )));
                };
                grant = grant.with_client_identity(chain, key).map_err(refused)?;
            }
        }
        for (key, value) in supplied.placed(&target)? {
            grant = match value {
                Value::Text(text) => grant.with_metadata(&key, &text),
                Value::Bytes(bytes) => grant.with_binary_metadata(&key, &bytes),
            }
            .map_err(refused)?;
        }
        Ok((grant, target))
    }
}

/// A grant that is only used to check what a host is given.
fn trial_grant() -> Result<Grant, GrantError> {
    Grant::new(
        SocketAddr::from(([127, 0, 0, 1], 1)),
        Duration::from_secs(1),
    )
}

/// The effective target of one attempt.
pub(crate) struct Target {
    address: DialAddress,
    /// As the kind writes a destination: `grpc://` or `grpcs://`, by what is used and not
    /// by what the address says. Only if that is known.
    server: String,
    /// Whether nothing says yet if TLS is used (GRPC-P-57).
    pub(crate) unsettled: bool,
    /// Whether it is another server than the source names.
    elsewhere: bool,
}

enum Place {
    Address(SocketAddr),
    Name(String, u16),
}

fn place(address: &DialAddress) -> Place {
    match address.host() {
        Name::Ip(ip) => Place::Address(SocketAddr::new(*ip, address.port())),
        Name::Dns(name) => Place::Name(name.clone(), address.port()),
    }
}

/// The place on this computer that an address names. `localhost` is never looked up
/// anywhere else (RFC 6761 section 6.3).
fn loopback(address: &DialAddress) -> Option<Place> {
    let local = match address.host() {
        Name::Ip(ip) => ip.is_loopback(),
        Name::Dns(name) => name.eq_ignore_ascii_case("localhost"),
    };
    local.then(|| place(address))
}

/// Why an attempt stops before the adapter is asked for anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// Supplied context cannot be used as it is.
    Context(String),
    Refused(Refusal),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Text(String),
    Bytes(Vec<u8>),
}

/// GRPC-P-49.
#[derive(Clone, Default)]
struct Transport {
    tls: Option<bool>,
    server_name: Option<String>,
    client_certificate: bool,
}

/// The context of one attempt, read by GRPC-P-56: what is not in the form its table gives
/// is refused, and a member that the table does not name is left alone.
#[derive(Clone, Default)]
pub(crate) struct Supplied {
    server: Option<DialAddress>,
    transport: Option<Transport>,
    /// By destination, as written. Only the target's own is read.
    credentials: Vec<(String, JsonValue)>,
    metadata: Vec<(String, Value)>,
    pub(crate) timeout: Option<Duration>,
}

// Credentials, and metadata that can be one.
impl fmt::Debug for Supplied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Supplied").finish_non_exhaustive()
    }
}

impl Supplied {
    pub(crate) fn read(context: Option<&Context>) -> Result<Self, Problem> {
        let mut supplied = Self::default();
        let Some(context) = context else {
            return Ok(supplied);
        };
        let members = context.value().value().view().members();
        for member in members.into_iter().flatten() {
            let value = member.value;
            match member.name.as_str().as_deref() {
                Some("server") => supplied.server = Some(server(value)?),
                Some("transport") => supplied.transport = Some(transport(value)?),
                Some("credentials") => {
                    let members = value
                        .members()
                        .ok_or_else(|| wrong("credentials", "an object keyed by destination"))?;
                    // A name that is not text is no destination either.
                    let read = members.filter_map(|member| {
                        Some((member.name.as_str()?.into_owned(), member.value.to_owned()))
                    });
                    supplied.credentials = read.collect();
                }
                Some("metadata") => supplied.metadata = metadata("metadata", value)?,
                Some("timeout") => {
                    let given = value.as_str().and_then(|text| duration(&text));
                    supplied.timeout =
                        Some(given.ok_or_else(|| {
                            wrong("timeout", "a time above zero, such as \"2.5s\"")
                        })?);
                }
                _ => {}
            }
        }
        Ok(supplied)
    }

    fn target(&self, source: &DialAddress) -> Target {
        let address = self.server.as_ref().unwrap_or(source);
        let transport = self.transport.as_ref();
        // GRPC-P-02 and GRPC-P-49. What cannot go together the adapter refuses.
        let secure = transport.map(|transport| transport.tls.unwrap_or(true));
        let secure = match (secure, address.scheme()) {
            (Some(secure), _) => Some(secure),
            (None, Some(scheme)) => Some(scheme == Scheme::Tls),
            (None, None) => None,
        };
        let scheme = if secure == Some(true) {
            "grpcs"
        } else {
            "grpc"
        };
        Target {
            server: format!("{scheme}://{}", written(address)),
            unsettled: secure.is_none(),
            elsewhere: address.destination() != source.destination(),
            address: address.clone(),
        }
    }

    /// The metadata that goes to `target`: its own credentials, then `metadata`
    /// (GRPC-P-65).
    fn placed(&self, target: &Target) -> Result<Vec<(String, Value)>, Problem> {
        let mut own = (self.credentials.iter())
            .filter(|(key, _)| !target.unsettled && key.eq_ignore_ascii_case(&target.server));
        let mut placed = match own.next() {
            Some((_, value)) => metadata("credentials", value.view())?,
            None => Vec::new(),
        };
        if own.next().is_some() {
            return Err(Problem::Context(format!(
                "context has credentials for {} twice",
                target.server
            )));
        }
        let twice = (self.metadata.iter())
            .find(|(name, _)| placed.iter().any(|(credential, _)| credential == name));
        if let Some((name, _)) = twice {
            return Err(Problem::Context(format!(
                "context has {name:?} in credentials and in metadata"
            )));
        }
        placed.extend(self.metadata.iter().cloned());
        Ok(placed)
    }
}

/// The `host:port` of an address as it is written there.
fn written(address: &DialAddress) -> &str {
    let text = address.as_str();
    text.split_once("://").map_or(text, |(_, rest)| rest)
}

/// GRPC-P-48.
fn server(value: JsonRef<'_>) -> Result<DialAddress, Problem> {
    let shape = || {
        wrong(
            "server",
            "{\"baseUrl\": \"grpc://host:port\"}, or with grpcs://",
        )
    };
    let mut members = value.members().ok_or_else(shape)?;
    let member = members.next().ok_or_else(shape)?;
    if member.name.as_str().as_deref() != Some("baseUrl") || members.next().is_some() {
        return Err(shape());
    }
    let text = member.value.as_str().ok_or_else(shape)?;
    let address = DialAddress::parse(&text).ok();
    let address = address.filter(|address| address.scheme().is_some());
    address.ok_or_else(shape)
}

fn transport(value: JsonRef<'_>) -> Result<Transport, Problem> {
    let shape = || {
        wrong(
            "transport",
            "an object with tls (true or false), serverName (text) or clientCertificate (true)",
        )
    };
    let mut transport = Transport::default();
    let mut empty = true;
    for member in value.members().ok_or_else(shape)? {
        empty = false;
        match member.name.as_str().as_deref() {
            Some("tls") => transport.tls = Some(member.value.as_bool().ok_or_else(shape)?),
            Some("serverName") => {
                let name = member.value.as_str().ok_or_else(shape)?;
                transport.server_name = Some(name.into_owned());
            }
            Some("clientCertificate") if member.value.as_bool() == Some(true) => {
                transport.client_certificate = true;
            }
            _ => return Err(shape()),
        }
    }
    let secured = transport.client_certificate || transport.server_name.is_some();
    match (empty, transport.tls) {
        (true, _) => Err(shape()),
        (_, Some(false)) if secured => Err(Problem::Context(
            "context asks for no TLS and for something only TLS has".into(),
        )),
        _ => Ok(transport),
    }
}

fn wrong(member: &str, expected: &str) -> Problem {
    Problem::Context(format!("context member {member:?} must be {expected}"))
}

/// A time above zero as ProtoJSON writes a `Duration`, with the same upper bound.
fn duration(text: &str) -> Option<Duration> {
    let number = text.strip_suffix('s')?;
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (number, None),
    };
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || fraction.is_some_and(|f| !digits(f) || f.len() > 9) {
        return None;
    }
    let seconds = whole.parse().ok().filter(|s| *s <= 315_576_000_000u64)?;
    let nanos = format!("{:0<9}", fraction.unwrap_or_default());
    let time = Duration::new(seconds, nanos.parse().ok()?);
    (!time.is_zero()).then_some(time)
}

/// GRPC-P-54, as far as JSON has it: the adapter checks names and characters. Nothing here
/// repeats a value, which can be a credential.
fn metadata(member: &str, value: JsonRef<'_>) -> Result<Vec<(String, Value)>, Problem> {
    let shape = || {
        wrong(
            member,
            "an object of strings, or of arrays of strings for repeated names",
        )
    };
    let mut entries = Vec::new();
    for member in value.members().ok_or_else(shape)? {
        let key = member.name.as_str().ok_or_else(shape)?.into_owned();
        let one = |value: JsonRef<'_>| {
            let text = value.as_str().ok_or_else(shape)?;
            Ok(if key.ends_with("-bin") {
                let text = text.replace('-', "+").replace('_', "/");
                let bytes = BASE64.decode(text);
                Value::Bytes(bytes.map_err(|_| {
                    Problem::Context(format!("the value for metadata key {key:?} is not base64"))
                })?)
            } else {
                Value::Text(text.into_owned())
            })
        };
        match member.value.elements() {
            Some(values) => {
                let before = entries.len();
                for value in values {
                    entries.push((key.clone(), one(value)?));
                }
                if entries.len() == before {
                    return Err(shape());
                }
            }
            None => entries.push((key.clone(), one(member.value)?)),
        }
    }
    Ok(entries)
}

/// The source's `location`. `None` leaves the finding to the adapter.
pub(crate) fn location(binding: &Binding) -> Option<DialAddress> {
    let data = binding.source().data()?;
    let location = data.get("location")?.as_str()?;
    DialAddress::parse(&location).ok()
}

/// The one thing a call cannot do without and only context can say (GRPC-P-57). Each
/// choice is complete, so that a tool can offer them as they are.
pub(crate) fn challenge(location: &DialAddress) -> ContextChallenge {
    let location = location.as_str();
    let text = serde_json::json!({
        "message": format!("{location} does not say whether the server uses TLS."),
        "schema": {
            "type": "object",
            "anyOf": [
                {
                    "title": "The server uses TLS",
                    "type": "object",
                    "properties": {"transport": {
                        "type": "object",
                        "properties": {"tls": {"const": true}},
                        "required": ["tls"]
                    }},
                    "required": ["transport"]
                },
                {
                    "title": "No TLS: the call and its metadata are sent unencrypted",
                    "type": "object",
                    "properties": {"transport": {
                        "type": "object",
                        "properties": {"tls": {"const": false}},
                        "required": ["tls"]
                    }},
                    "required": ["transport"]
                },
                {
                    "title": "Another address",
                    "type": "object",
                    "properties": {"server": {
                        "type": "object",
                        "properties": {"baseUrl": {
                            "type": "string",
                            "description": "grpcs://host:port with TLS, grpc://host:port without"
                        }},
                        "required": ["baseUrl"]
                    }},
                    "required": ["server"]
                }
            ]
        }
    });
    let value = JsonValue::parse(text.to_string()).expect("JSON");
    ContextChallenge::try_from(value).expect("a message and an object schema")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supplied(context: &str) -> Result<Supplied, Problem> {
        let value = JsonValue::parse(context).expect("test JSON");
        Supplied::read(Some(&Context::try_from(value).expect("an object")))
    }

    /// The server a context leads to, with the names and values it is sent.
    fn sent(location: &str, context: &str) -> Result<(String, String), Problem> {
        let supplied = supplied(context)?;
        let target = supplied.target(&DialAddress::parse(location).expect("a location"));
        let placed = supplied.placed(&target)?.into_iter();
        let placed: Vec<_> = placed
            .map(|(name, value)| match value {
                Value::Text(text) => format!("{name}={text}"),
                Value::Bytes(bytes) => format!("{name}={bytes:?}"),
            })
            .collect();
        Ok((target.server, placed.join(" ")))
    }

    /// The rows of the kind's own cases, G-333 to G-361, G-449 and G-450, that reading a
    /// context decides.
    #[test]
    fn a_context_that_is_not_in_its_form_cannot_be_sent() {
        for context in [
            r#"{"server":{"baseUrl":"b.example.com:443"}}"#,
            r#"{"server":{"baseUrl":"grpcs://b.example.com:443/"}}"#,
            r#"{"server":{"baseUrl":"grpcs://b.example.com:443","x":1}}"#,
            r#"{"server":{"url":"grpcs://api.example.com:443"}}"#,
            r#"{"server":"grpcs://api.example.com:443"}"#,
            r#"{"server":{}}"#,
            r#"{"transport":{}}"#,
            r#"{"transport":"tls"}"#,
            r#"{"transport":{"tls":"yes"}}"#,
            r#"{"transport":{"clientCertificate":false}}"#,
            r#"{"transport":{"tls":false,"serverName":"a.example"}}"#,
            r#"{"transport":{"tls":false,"clientCertificate":true}}"#,
            r#"{"transport":{"tls":true,"ca":"x"}}"#,
            r#"{"credentials":[]}"#,
            r#"{"metadata":{"x-tag":[]}}"#,
            r#"{"metadata":{"x-tag":5}}"#,
            r#"{"metadata":{"x-tag":[["a"]]}}"#,
            r#"{"metadata":{"trace-bin":"*"}}"#,
            r#"{"timeout":5}"#,
            r#"{"timeout":null}"#,
        ] {
            assert!(supplied(context).is_err(), "{context}");
        }
        assert!(supplied(r#"{"reflection":true,"apiKey":"for another kind"}"#).is_ok());
    }

    #[test]
    fn a_timeout_is_a_duration_above_zero() {
        for text in [
            "0s",
            "0.000s",
            "-1s",
            "+1s",
            "5",
            "s",
            ".5s",
            "1.s",
            "1.0000000001s",
            "1e3s",
            " 1s",
            "315576000001s",
        ] {
            assert_eq!(duration(text), None, "{text}");
        }
        assert_eq!(duration("1.5s"), Some(Duration::from_millis(1500)));
        assert_eq!(duration("0.000000001s"), Some(Duration::from_nanos(1)));
        assert_eq!(
            duration("315576000000s"),
            Some(Duration::from_secs(315_576_000_000))
        );
    }

    #[test]
    fn credentials_go_to_their_own_destination_alone() {
        const API: &str = "grpcs://api.example.com:443";
        const BARE: &str = "api.example.com:50051";
        let both = r#"{"grpcs://api.example.com:443":{"authorization":"one"},"grpcs://b.example.com:8443":{"authorization":"b"}}"#;
        for (location, context, server, metadata) in [
            (API, format!(r#"{{"credentials":{both}}}"#), API, "authorization=one"),
            (
                API,
                format!(r#"{{"credentials":{both},"metadata":{{"x-tag":["a","b"]}}}}"#),
                API,
                "authorization=one x-tag=a x-tag=b",
            ),
            (
                API,
                format!(r#"{{"credentials":{both},"server":{{"baseUrl":"grpcs://b.example.com:8443"}}}}"#),
                "grpcs://b.example.com:8443",
                "authorization=b",
            ),
            (
                API,
                format!(r#"{{"credentials":{both},"server":{{"baseUrl":"grpcs://c.example.com:443"}}}}"#),
                "grpcs://c.example.com:443",
                "",
            ),
            (
                API,
                r#"{"credentials":{"GRPCS://API.example.com:443":{"authorization":"one"}}}"#.into(),
                API,
                "authorization=one",
            ),
            // What does not go to the target is not read, and so not checked.
            (
                API,
                r#"{"credentials":{"https://api.example.com":"k","api.example.com:443":{"a":"k"},"grpcs://b.example.com:443":{"a":5}}}"#.into(),
                API,
                "",
            ),
            // By what is used, and not by what the address says.
            (
                BARE,
                r#"{"transport":{"tls":false},"credentials":{"grpcs://api.example.com:50051":{"a":"k"}}}"#.into(),
                "grpc://api.example.com:50051",
                "",
            ),
            (
                BARE,
                r#"{"transport":{"serverName":"x.example"},"credentials":{"grpcs://api.example.com:50051":{"a":"k"}}}"#.into(),
                "grpcs://api.example.com:50051",
                "a=k",
            ),
            (
                BARE,
                r#"{"metadata":{"trace-bin":"_-8"}}"#.into(),
                "grpc://api.example.com:50051",
                "trace-bin=[255, 239]",
            ),
        ] {
            let expected = (server.to_owned(), metadata.to_owned());
            assert_eq!(sent(location, &context), Ok(expected), "{context}");
        }
        for context in [
            r#"{"credentials":{"grpcs://api.example.com:443":{"authorization":"one"}},"metadata":{"authorization":"two"}}"#,
            r#"{"credentials":{"grpcs://api.example.com:443":{"authorization":{"token":"one"}}}}"#,
            r#"{"credentials":{"grpcs://api.example.com:443":"one"}}"#,
            r#"{"credentials":{"grpcs://api.example.com:443":{"a":"one"},"GRPCS://API.example.com:443":{"b":"one"}}}"#,
        ] {
            let Err(Problem::Context(why)) = sent(API, context) else {
                panic!("{context}");
            };
            assert!(!why.contains("one"), "{why}");
        }
    }
}
