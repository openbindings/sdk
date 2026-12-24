//! What one attempt may use: the host's own limits, the context supplied with this
//! attempt, and what the source leaves open. Nothing is kept between attempts, so the
//! context of one caller or registration cannot reach another.
//!
//! The JSON shape of context is this trial's own. The candidate text leaves it to the
//! implementation (section 9.3, "Carriage").
use std::{fmt, net::SocketAddr, time::Duration};

use base64::{
    Engine as _,
    alphabet::STANDARD,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use grpc_kind_trial::{LoopbackGrant, Refusal};
use openbindings::{Binding, JsonRef, JsonValue};
use openbindings_context::{Context, ContextChallenge};

/// gRPC writes `-bin` values in base64 and requires readers to accept both paddings.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Where a host lets calls go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// This one address, whatever a source names.
    Only(SocketAddr),
    /// The address the source names, if it is a loopback address.
    AnyLoopback,
}

/// The host's limits for every attempt. It holds no metadata and no consent: both
/// belong to one attempt and arrive with it.
#[derive(Clone, Copy, Debug)]
pub struct Host {
    reach: Reach,
    deadline: Duration,
    max_message_bytes: Option<usize>,
}

impl Host {
    /// Calls go where `reach` says and take at most `deadline` each.
    pub fn new(reach: Reach, deadline: Duration) -> Self {
        Self {
            reach,
            deadline,
            max_message_bytes: None,
        }
    }
    /// Bound each message; the adapter's own bound otherwise.
    #[must_use]
    pub fn with_max_message_bytes(mut self, limit: usize) -> Self {
        self.max_message_bytes = Some(limit);
        self
    }

    /// The grant for one attempt, without consent to reflection.
    pub(crate) fn grant(
        &self,
        location: &str,
        supplied: &Supplied,
    ) -> Result<LoopbackGrant, Problem> {
        let destination = match self.reach {
            Reach::Only(address) => address,
            Reach::AnyLoopback => address(location).ok_or_else(|| {
                Problem::Refused(Refusal::DestinationNotAuthorized(format!(
                    "{location:?} is not a loopback address, and this host allows no other"
                )))
            })?,
        };
        let deadline = supplied
            .timeout
            .map_or(self.deadline, |asked| asked.min(self.deadline));
        let refused = |error: grpc_kind_trial::GrantError| Problem::Context(error.to_string());
        let mut grant = LoopbackGrant::new(destination, deadline).map_err(refused)?;
        if let Some(limit) = self.max_message_bytes {
            grant = grant.with_max_message_bytes(limit);
        }
        if supplied.transport == Some(Transport::Plaintext) {
            grant = grant.elect_plaintext();
        }
        for (key, value) in &supplied.metadata {
            grant = match value {
                Value::Text(text) => grant.with_metadata(key, text),
                Value::Bytes(bytes) => grant.with_binary_metadata(key, bytes),
            }
            .map_err(refused)?;
        }
        Ok(grant)
    }
}

/// The loopback address a location names, with or without a scheme.
fn address(location: &str) -> Option<SocketAddr> {
    let bare = ["grpc://", "grpcs://"]
        .iter()
        .find_map(|scheme| location.strip_prefix(scheme))
        .unwrap_or(location);
    bare.parse()
        .ok()
        .filter(|address: &SocketAddr| address.ip().is_loopback())
}

/// Why an attempt stops before the adapter is asked for anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// Supplied context cannot be used as it is.
    Context(String),
    Refused(Refusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    Plaintext,
    Tls,
}

#[derive(Clone, PartialEq, Eq)]
enum Value {
    Text(String),
    Bytes(Vec<u8>),
}

/// The context of one attempt, read. A member this trial does not know is refused,
/// never ignored: a caller who set it expects it to matter.
#[derive(Clone, Default)]
pub(crate) struct Supplied {
    pub(crate) transport: Option<Transport>,
    pub(crate) reflection: Option<bool>,
    metadata: Vec<(String, Value)>,
    timeout: Option<Duration>,
}

// Metadata values can be credentials.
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
            let name = member.name.as_str();
            match name.as_deref() {
                Some("transport") => {
                    supplied.transport = Some(match member.value.as_str().as_deref() {
                        Some("plaintext") => Transport::Plaintext,
                        Some("tls") => Transport::Tls,
                        _ => return Err(wrong("transport", "\"plaintext\" or \"tls\"")),
                    });
                }
                Some("reflection") => {
                    let given = member.value.as_bool();
                    supplied.reflection =
                        Some(given.ok_or_else(|| wrong("reflection", "true or false"))?);
                }
                Some("timeoutMillis") => {
                    let millis = member.value.text().parse().ok().filter(|n| *n > 0);
                    let millis = millis.ok_or_else(|| {
                        wrong("timeoutMillis", "a whole number of milliseconds above 0")
                    })?;
                    supplied.timeout = Some(Duration::from_millis(millis));
                }
                Some("metadata") => supplied.metadata = metadata(member.value)?,
                _ => {
                    return Err(Problem::Context(format!(
                        "context member {} is not one that gRPC calls take here: transport, metadata, timeoutMillis or reflection",
                        member.name.json().text()
                    )));
                }
            }
        }
        Ok(supplied)
    }
}

fn wrong(member: &str, expected: &str) -> Problem {
    Problem::Context(format!("context member {member:?} must be {expected}"))
}

/// `{"key": "value"}`, or an array of values for a key sent more than once. Values of
/// `-bin` keys are base64, as gRPC itself writes them.
fn metadata(value: JsonRef<'_>) -> Result<Vec<(String, Value)>, Problem> {
    let shape = || {
        wrong(
            "metadata",
            "an object of strings, or of arrays of strings for repeated keys",
        )
    };
    let mut entries = Vec::new();
    for member in value.members().ok_or_else(shape)? {
        let key = member.name.as_str().ok_or_else(shape)?.into_owned();
        let one = |value: JsonRef<'_>| {
            let text = value.as_str().ok_or_else(shape)?;
            Ok(if key.ends_with("-bin") {
                let bytes = BASE64.decode(text.as_bytes());
                Value::Bytes(bytes.map_err(|_| {
                    Problem::Context(format!("the value for metadata key {key:?} is not base64"))
                })?)
            } else {
                Value::Text(text.into_owned())
            })
        };
        match member.value.elements() {
            Some(values) => {
                for value in values {
                    entries.push((key.clone(), one(value)?));
                }
            }
            None => entries.push((key.clone(), one(member.value)?)),
        }
    }
    Ok(entries)
}

/// The source's `location` as written. `None` leaves the finding to the adapter.
pub(crate) fn location(binding: &Binding) -> Option<String> {
    let data = binding.source().data()?;
    let location = data.get("location")?.as_str()?;
    Some(location.into_owned())
}

/// What a call cannot do without, and only the caller or host can say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    pub(crate) transport: bool,
    pub(crate) reflection: bool,
}

impl Needs {
    /// One challenge for everything that is missing, so that nobody is asked twice.
    pub(crate) fn challenge(self, location: &str) -> Option<ContextChallenge> {
        let mut reasons = Vec::new();
        let mut properties = Vec::new();
        let mut required = Vec::new();
        if self.transport {
            reasons.push(format!(
                "{location} does not say whether the server uses TLS."
            ));
            required.push(r#""transport""#);
            properties.push(format!(
                r#""transport":{{"enum":["plaintext","tls"],"description":{}}}"#,
                quoted("plaintext sends the call and its metadata unencrypted.")
            ));
        }
        if self.reflection {
            reasons.push(format!(
                "The source holds no schema. {location} can be asked for it with gRPC Server Reflection."
            ));
            required.push(r#""reflection""#);
            properties.push(format!(
                r#""reflection":{{"type":"boolean","description":{}}}"#,
                quoted("true asks the server for its schema before the call. The question carries the same metadata as the call.")
            ));
        }
        if required.is_empty() {
            return None;
        }
        let text = format!(
            r#"{{"message":{},"schema":{{"type":"object","properties":{{{}}},"required":[{}]}}}}"#,
            quoted(&reasons.join(" ")),
            properties.join(","),
            required.join(",")
        );
        let value = JsonValue::parse(text).expect("composed from quoted strings");
        Some(ContextChallenge::try_from(value).expect("a message and an object schema"))
    }
}

fn quoted(text: &str) -> String {
    let value = JsonValue::string(text).expect("Rust text is a JSON string");
    value.text().into_owned()
}
