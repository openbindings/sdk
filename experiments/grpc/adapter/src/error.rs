//! Outcomes, kept apart by when they happen: resolution and refusal send nothing;
//! a failure ends an invocation that may already have emitted output.
use std::fmt;

use crate::{adapt::EvaluationError, address::Destination};

/// Where a refusal comes from, in the kind's own classes (its section 12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Class {
    /// Source or binding data that is not valid.
    NotValid,
    /// A method, or a declaration it needs, that is missing or defective.
    Unusable,
    /// Something the kind leaves out by name (GRPC-P-61).
    Excluded,
    /// A condition of this invocation: its input, its context or its time.
    CannotBeSent,
    /// Something the kind allows, and this adapter or this host does not do (GRPC-P-12).
    NotSupported,
}

/// Why a binding cannot be interpreted. Resolution sends nothing of the bound method;
/// only the opt-in reflecting path may have opened reflection streams.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResolveError {
    /// The source's kind is not exactly [`crate::PROTOTYPE_KIND`].
    KindNotCovered(String),
    /// Source `data` is absent, not an object, or has an undefined or ill-typed member.
    SourceData(String),
    /// `location` is not a dial address in one of the three port-explicit forms (GRPC-D-02).
    Location(String),
    /// A form the candidate defines but this path does not implement.
    NotCovered(&'static str),
    /// `content` is not a well-formed `FileDescriptorSet` in canonical JSON (GRPC-D-01), or
    /// builds no schema.
    Descriptor(String),
    /// Binding `data` is absent, not an object, or has an undefined or ill-typed member.
    BindingData(String),
    /// `selector` is not `<fully-qualified-service>/<method>` (GRPC-D-03).
    Selector(String),
    /// `selector` matches no method in the schema, compared byte-exactly.
    UnknownSelector(String),
    /// A slot of the binding's member map names no field of the request type, fits two, or
    /// names one that another slot names (GRPC-P-69).
    Slot(String),
    /// The bound method's message closure leaves the accepted schema range. The class is
    /// [`Class::Unusable`] for a type nothing declares, [`Class::Excluded`] for a file the
    /// kind leaves out, and [`Class::NotSupported`] for what only this adapter lacks.
    SchemaRange(Class, String),
    /// Reflecting path: the grant does not separately authorize reflection, or that
    /// authorization cannot be used here. Nothing was dialed.
    ReflectionNotAuthorized(&'static str),
    /// Reflecting path: the transport or destination decision the bound call would
    /// make refused the location. Nothing was dialed.
    Refused(Refusal),
    /// Reflecting path: reflection was dialed and did not yield the schema.
    Reflection(ReflectionFailure),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KindNotCovered(kind) => write!(f, "kind {kind:?} is not read by this prototype"),
            Self::SourceData(why) => write!(f, "source data: {why}"),
            Self::Location(why) => write!(f, "location: {why}"),
            Self::NotCovered(form) => write!(f, "not covered by this prototype: {form}"),
            Self::Descriptor(why) => write!(f, "content: {}", Shown(why)),
            Self::BindingData(why) => write!(f, "binding data: {why}"),
            Self::Selector(why) => write!(f, "selector: {why}"),
            Self::UnknownSelector(selector) => {
                write!(f, "selector {selector:?} matches no method in the schema")
            }
            Self::Slot(why) => write!(f, "member map: {}", Shown(why)),
            Self::SchemaRange(_, why) => write!(f, "schema range: {}", Shown(why)),
            Self::ReflectionNotAuthorized(why) => write!(f, "reflection not authorized: {why}"),
            Self::Refused(refusal) => write!(f, "refused before reflection: {refusal}"),
            Self::Reflection(failure) => write!(f, "reflection: {failure}"),
        }
    }
}
impl std::error::Error for ResolveError {}

impl ResolveError {
    /// The class of the refusal. `None` where the kind has none: for a source of another
    /// kind, and where no connection was made.
    pub fn class(&self) -> Option<Class> {
        Some(match self {
            Self::KindNotCovered(_) => return None,
            Self::SourceData(_)
            | Self::Location(_)
            | Self::Descriptor(_)
            | Self::BindingData(_)
            | Self::Selector(_) => Class::NotValid,
            Self::UnknownSelector(_) | Self::Slot(_) => Class::Unusable,
            Self::SchemaRange(class, _) => *class,
            Self::NotCovered(_) | Self::ReflectionNotAuthorized(_) => Class::NotSupported,
            Self::Refused(refusal) => return refusal.class(),
            Self::Reflection(failure) => return failure.class(),
        })
    }
}

impl From<ReflectionFailure> for ResolveError {
    fn from(failure: ReflectionFailure) -> Self {
        Self::Reflection(failure)
    }
}

/// A Server Reflection protocol version (GRPC-P-01).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReflectionVersion {
    /// `grpc.reflection.v1.ServerReflection`.
    V1,
    /// `grpc.reflection.v1alpha.ServerReflection`, tried only after `v1` failed with
    /// status `UNIMPLEMENTED`.
    V1Alpha,
}

/// Why dialed reflection did not yield the schema. The bound method was not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReflectionFailure {
    /// The server ended an info stream with this status, which it sent itself. On `v1`,
    /// any code but `UNIMPLEMENTED` lands here and never triggers `v1alpha`.
    Status {
        /// The stream's protocol version.
        version: ReflectionVersion,
        /// The status code only.
        code: tonic::Code,
    },
    /// An in-stream `ErrorResponse`. It is not a stream status, so never a version signal.
    ErrorResponse {
        /// The stream's protocol version.
        version: ReflectionVersion,
        /// The response's `error_code`.
        code: tonic::Code,
    },
    /// The server ended both `v1` and `v1alpha` with `UNIMPLEMENTED`.
    Unavailable,
    /// No connection was made, so no info stream was opened. Local, never a version signal.
    NotConnected(ConnectFailure),
    /// An info stream ended without a status from the server. HTTP 404, which gRPC maps to
    /// `UNIMPLEMENTED`, selects the next version instead (GRPC-P-01). Nothing else here does.
    NoStatus {
        /// The stream's protocol version.
        version: ReflectionVersion,
        /// What ended it.
        why: NoStatus,
    },
    /// The server broke the reflection exchange.
    Protocol(&'static str),
    /// The grant's deadline, one budget for the whole resolution, elapsed. Local.
    DeadlineElapsed,
    /// A request or an answer exceeds the grant's message bound. Local, never the
    /// source's status, and never a version signal. A request over the bound is not
    /// sent; a first one opens no stream.
    MessageBound(MessageBound),
    /// A file the server gave does not decode, or its files build no schema.
    Descriptor(String),
    /// Two different descriptors arrived under one file name.
    ConflictingFile(String),
    /// The reflected files import one another in a cycle.
    ImportCycle(String),
    /// The closure would exceed the implementation's bound on files.
    ClosureBound {
        /// The bound.
        limit: usize,
    },
    /// The closure would exceed the implementation's bound on the files' encoded size.
    ClosureBytes {
        /// The bound, in bytes.
        limit: usize,
    },
}

impl fmt::Display for ReflectionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status { version, code } => write!(f, "{version:?} stream status {code:?}"),
            Self::ErrorResponse { version, code } => {
                write!(f, "{version:?} error response {code:?}")
            }
            Self::Unavailable => f.write_str("the server implements neither v1 nor v1alpha"),
            Self::NotConnected(why) => write!(f, "not connected: {why}"),
            Self::NoStatus { version, why } => write!(f, "{version:?} stream: {why}"),
            Self::Protocol(why) => write!(f, "protocol: {why}"),
            Self::DeadlineElapsed => f.write_str("the grant's deadline elapsed"),
            Self::MessageBound(bound) => write!(f, "local bound: {bound}"),
            Self::Descriptor(why) => write!(f, "the server's schema: {}", Shown(why)),
            Self::ConflictingFile(name) => {
                write!(f, "two different descriptors for \"{}\"", Shown(name))
            }
            Self::ImportCycle(name) => write!(f, "import cycle through \"{}\"", Shown(name)),
            Self::ClosureBound { limit } => write!(f, "the closure exceeds {limit} files"),
            Self::ClosureBytes { limit } => write!(f, "the closure exceeds {limit} bytes"),
        }
    }
}
impl std::error::Error for ReflectionFailure {}

impl ReflectionFailure {
    fn class(&self) -> Option<Class> {
        Some(match self {
            Self::NotConnected(_) => return None,
            Self::DeadlineElapsed => Class::CannotBeSent,
            Self::MessageBound(_) | Self::ClosureBound { .. } | Self::ClosureBytes { .. } => {
                Class::NotSupported
            }
            Self::Status { .. }
            | Self::ErrorResponse { .. }
            | Self::Unavailable
            | Self::NoStatus { .. }
            | Self::Protocol(_)
            | Self::Descriptor(_)
            | Self::ConflictingFile(_)
            | Self::ImportCycle(_) => Class::Unusable,
        })
    }
}

/// A message over the grant's `max_message_bytes`. The host's own bound, decided
/// locally: never a status the server sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageBound {
    /// An outgoing message's encoded size, or the size an incoming length prefix announced.
    pub size: usize,
    /// The grant's bound.
    pub limit: usize,
}

impl fmt::Display for MessageBound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a {}-byte message exceeds the {}-byte bound",
            self.size, self.limit
        )
    }
}

/// Why no connection to the authorized destination was made. No RPC was sent, and a TLS
/// failure was not followed by a plaintext attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConnectFailure {
    /// The DNS name has no address here.
    NameLookup,
    /// No address accepted a TCP connection.
    Unreachable,
    /// The certificate does not name the host, or the server name the grant supplies.
    CertificateName,
    /// The certificate is not accepted for another reason: an issuer that is not trusted,
    /// or a certificate that is expired, revoked or unusable.
    Certificate,
    /// The TLS handshake failed for another reason, such as a server without TLS.
    Tls,
    /// The server did not select HTTP/2 in the TLS handshake.
    Http2NotSelected,
    /// The connection closed before the RPC could be sent.
    Closed,
}

impl fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NameLookup => "the name has no address here",
            Self::Unreachable => "no address accepted a connection",
            Self::CertificateName => "the server's certificate is for another name",
            Self::Certificate => "the server's certificate is not accepted",
            Self::Tls => "the TLS handshake failed",
            Self::Http2NotSelected => "the server did not select HTTP/2",
            Self::Closed => "the connection closed before the RPC was sent",
        })
    }
}
impl std::error::Error for ConnectFailure {}

/// Why an RPC that was sent ended without a status from the server. Whether the server
/// received or ran it is unknown, and it is not sent again. gRPC's client rules map some
/// of these to status codes; such a code is this side's reading, so none is reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NoStatus {
    /// The connection was lost, or the server closed it.
    ConnectionLost,
    /// The server reset the stream with this HTTP/2 error code.
    Reset {
        /// The error code (RFC 9113 §7).
        code: u32,
    },
    /// The server broke HTTP/2, does not speak it, or sent something else this side does not
    /// accept. Its HTTP/2 library says the same of metadata a little over 16 KiB.
    Protocol,
    /// This side closed the connection at a limit of its own. Its HTTP/2 library takes only so
    /// much metadata, and lets only so many small frames wait, such as those of small messages
    /// the caller has not taken yet. It does not say which it was.
    OwnLimit,
    /// The server gave an HTTP answer that is not gRPC.
    NotGrpc {
        /// The HTTP status.
        http_status: u16,
    },
    /// The server ended the response without a `grpc-status`. A reset with `NO_ERROR`, or a
    /// connection closed after a GOAWAY with it, arrives like this too.
    Missing,
}

impl fmt::Display for NoStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConnectionLost => f.write_str(
                "the connection was lost after the RPC was sent; its outcome is unknown",
            ),
            Self::Reset { code } => write!(f, "the server reset the stream, code {code}"),
            Self::Protocol => f.write_str(
                "the server sent something this side does not accept, such as more than 16 KiB of \
                 metadata; the RPC's outcome is unknown",
            ),
            Self::OwnLimit => f.write_str(
                "this side stopped at a limit of its own: the server sent more metadata, or more \
                 small frames, than it takes; the RPC's outcome is unknown",
            ),
            Self::NotGrpc { http_status } => {
                write!(f, "the answer, HTTP status {http_status}, is not gRPC")
            }
            Self::Missing => {
                f.write_str("the response ended without a status; the RPC's outcome is unknown")
            }
        }
    }
}
impl std::error::Error for NoStatus {}

/// How much of a server's text is shown, in characters.
const SHOWN: usize = 1024;

/// Text the server wrote: a local diagnostic, never part of an output value. It can
/// repeat what the call sent, credentials included, so `Debug` shows only its size. A
/// host masks the secrets it knows with [`Self::masked_by`], then shows it with
/// `Display`. In that order, because a cut or escaped secret no longer matches.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerText(String);

impl ServerText {
    /// `grpc-message` as it was sent: percent-encoded UTF-8. gRPC asks a reader to keep
    /// what does not decode rather than drop it. `None` when empty, as when absent.
    pub(crate) fn from_wire(sent: &[u8]) -> Option<Self> {
        let hex = |byte: Option<&u8>| char::from(*byte?).to_digit(16);
        let mut bytes = Vec::with_capacity(sent.len());
        let mut at = 0;
        while let Some(&byte) = sent.get(at) {
            let pair = hex(sent.get(at + 1)).zip(hex(sent.get(at + 2)));
            match pair.filter(|_| byte == b'%') {
                Some((high, low)) => {
                    bytes.push((high * 16 + low) as u8);
                    at += 3;
                }
                None => {
                    bytes.push(byte);
                    at += 1;
                }
            }
        }
        (!bytes.is_empty()).then(|| Self(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// The whole text, unmasked and unescaped. HTTP/2's header limit bounds it.
    pub fn as_untrusted_str(&self) -> &str {
        &self.0
    }

    /// The text after `mask` has replaced what must not be shown.
    #[must_use]
    pub fn masked_by(&self, mask: impl FnOnce(&str) -> String) -> Self {
        Self(mask(&self.0))
    }
}

/// Characters that would act on a terminal or reorder the text around them.
fn acts(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{61c}')
}

/// The first 1024 characters, on one line, with control and direction characters
/// escaped.
impl fmt::Display for ServerText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Shown(&self.0).fmt(f)
    }
}

/// Text that can hold what a server wrote, such as the names in its schema, as a
/// [`ServerText`] is shown.
struct Shown<'a>(&'a str);

impl fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.chars().take(SHOWN) {
            if acts(c) {
                write!(f, "{}", c.escape_unicode())?;
            } else {
                fmt::Write::write_char(f, c)?;
            }
        }
        if self.0.chars().nth(SHOWN).is_some() {
            write!(f, "... ({} bytes in all)", self.0.len())?;
        }
        Ok(())
    }
}

impl fmt::Debug for ServerText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ServerText({} bytes)", self.0.len())
    }
}

/// A refusal: the bound RPC was not opened, and no input was sent.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// A bare `host:port` makes no security claim and the host elected none.
    TransportElectionRequired,
    /// The grant contradicts the location or itself about TLS: it elects plaintext for a
    /// `grpcs://` location or beside its own election of TLS, or replaces a `grpcs://`
    /// location with a `grpc://` target without one.
    TransportConflict,
    /// The host's default trust, needed for TLS without a CA in the grant, cannot be used.
    TrustUnavailable(String),
    /// The target's host is not a name a certificate can be verified against.
    DestinationNotAuthorized(String),
    /// The location's dial address differs from the host's authorized destination.
    DestinationMismatch {
        /// The location as the source carries it.
        location: String,
        /// The destination the host authorized.
        authorized: Destination,
    },
    /// An input value does not unmarshal against the request message (GRPC-P-03), or the
    /// binding's `input` cannot be applied to it (GRPC-P-41). The RPC was not open.
    Input(ValueError),
    /// The first input value unmarshals, but its encoding exceeds the grant's message bound.
    InputBound(MessageBound),
    /// The first input value names a type or an extension that the reflected schema lacks,
    /// and asking the server for it failed.
    InputLookup(Box<ResolveError>),
    /// The binding's schema was reflected under another grant. A reflected schema is
    /// used only with the grant, or a clone of it, whose context fetched it.
    ReflectedUnderAnotherGrant,
    /// No connection was made.
    NotConnected(ConnectFailure),
    /// The deadline passed before the bound RPC was opened (GRPC-P-58).
    DeadlineElapsed,
    /// The binding has an expression, and the grant no evaluator.
    NoEvaluator,
    /// The evaluator does not take an expression of the binding.
    Expression {
        /// `input` or `output`.
        member: &'static str,
        /// [`EvaluationError::Syntax`] if the binding data is not valid. Otherwise what the
        /// evaluator does not do.
        why: EvaluationError,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TransportElectionRequired => {
                f.write_str("a bare host:port requires a transport election before dispatch")
            }
            Self::TransportConflict => f.write_str("the grant and the location disagree about TLS"),
            Self::TrustUnavailable(why) => write!(f, "the host's default trust: {why}"),
            Self::DestinationNotAuthorized(why) => write!(f, "destination not authorized: {why}"),
            Self::DestinationMismatch {
                location,
                authorized,
            } => {
                write!(
                    f,
                    "location {location:?} is not the authorized destination {authorized}"
                )
            }
            Self::Input(error) => write!(f, "input refused before dispatch: {error}"),
            Self::InputBound(bound) => write!(f, "input refused before dispatch: {bound}"),
            Self::InputLookup(error) => write!(f, "input refused before dispatch: {error}"),
            Self::ReflectedUnderAnotherGrant => {
                f.write_str("the schema was reflected under another grant; reflect under this one")
            }
            Self::NotConnected(why) => write!(f, "not connected: {why}"),
            Self::DeadlineElapsed => f.write_str("the deadline elapsed before the RPC was opened"),
            Self::NoEvaluator => {
                f.write_str("the binding has an expression, and this host evaluates none")
            }
            Self::Expression { member, why } => write!(f, "the binding's {member} {why}"),
        }
    }
}
impl std::error::Error for Refusal {}

impl Refusal {
    /// The class of the refusal. `None` where the kind has none: no connection was made, or
    /// the host has no trust to judge a server by.
    pub fn class(&self) -> Option<Class> {
        Some(match self {
            Self::NotConnected(_) | Self::TrustUnavailable(_) => return None,
            Self::Input(error) if error.beyond => Class::NotSupported,
            Self::TransportElectionRequired
            | Self::TransportConflict
            | Self::Input(_)
            | Self::InputLookup(_)
            | Self::DeadlineElapsed => Class::CannotBeSent,
            Self::Expression {
                why: EvaluationError::Syntax,
                ..
            } => Class::NotValid,
            // This host's own limits and policy.
            Self::InputBound(_)
            | Self::DestinationNotAuthorized(_)
            | Self::DestinationMismatch { .. }
            | Self::ReflectedUnderAnotherGrant
            | Self::NoEvaluator
            | Self::Expression { .. } => Class::NotSupported,
        })
    }
}

/// How an invocation ended without success. Emitted outputs stand.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Failure {
    /// The bound RPC was not opened.
    Refused(Refusal),
    /// A non-OK final status that the server itself sent (GRPC-P-06). The code decides;
    /// the message is a local diagnostic.
    Status {
        /// The status code.
        code: tonic::Code,
        /// The server's message, if it sent one.
        message: Option<ServerText>,
    },
    /// The RPC was sent and ended without a status from the server.
    NoStatus(NoStatus),
    /// Locally originated, distinct from any status the server may send.
    Local(LocalFailure),
}

/// A locally originated end of an invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LocalFailure {
    /// The caller cancelled; the RPC was cancelled.
    Cancelled,
    /// The input handle was dropped without being closed; the RPC was cancelled, not half-closed.
    InputAbandoned,
    /// A later input value did not unmarshal, or the binding's `input` could not be applied
    /// to it; the RPC was cancelled (GRPC-P-41).
    InputRejected(ValueError),
    /// A later input value exceeds the grant's message bound; it was not sent, and the
    /// RPC was cancelled.
    InputBound(MessageBound),
    /// A later input value names a type or an extension that the reflected schema lacks,
    /// and asking the server for it failed; the RPC was cancelled.
    InputLookup(Box<ResolveError>),
    /// The host's deadline elapsed once the RPC was open; it was cancelled, and what the
    /// server did is unknown.
    DeadlineElapsed,
    /// A response message did not unmarshal against its descriptor (GRPC-P-05), or the
    /// binding's `output` failed on it (GRPC-P-70).
    ResponseDecode(ValueError),
    /// A response message names a type or an extension that the reflected schema lacks, and
    /// asking the server for it failed, so the message cannot be read (GRPC-P-17).
    ResponseLookup(Box<ResolveError>),
    /// A response message's length prefix exceeds the grant's message bound; the
    /// message was not read and the RPC was ended locally.
    ResponseBound(MessageBound),
    /// A single-response method ended with this many response messages instead of one.
    ResponseCardinality {
        /// Response messages received when the failure was detected.
        received: usize,
    },
    /// A response message is compressed, which this side never offers to read. The
    /// message was not read and the RPC was ended locally.
    ResponseCompressed,
    /// The response does not follow gRPC's message framing; the RPC was ended locally.
    ResponseMalformed,
}

/// A value that has no image on the other side of the ProtoJSON correspondence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueError {
    message: String,
    /// Whether an evaluator did not go further, and nothing is wrong with the value.
    beyond: bool,
}

impl ValueError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            beyond: false,
        }
    }
    /// Why an expression gave no value.
    pub(crate) fn evaluation(message: String, why: EvaluationError) -> Self {
        Self {
            message,
            beyond: matches!(why, EvaluationError::Limit | EvaluationError::Unsupported),
        }
    }
    /// Diagnostic text. It can quote input or descriptor names; treat it as untrusted.
    pub fn message(&self) -> &str {
        &self.message
    }
}
impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Shown(&self.message).fmt(f)
    }
}
impl std::error::Error for ValueError {}

/// Why an input value was not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SendError {
    /// The first value did not unmarshal; nothing was dispatched.
    Refused(ValueError),
    /// A later value did not unmarshal; the RPC was cancelled.
    Rejected(ValueError),
    /// The first value exceeds the grant's message bound; nothing was dispatched.
    RefusedBound(MessageBound),
    /// A later value exceeds the grant's message bound; the RPC was cancelled.
    RejectedBound(MessageBound),
    /// The first value names something the reflected schema lacks, and asking for it
    /// failed; nothing was dispatched.
    RefusedLookup(Box<ResolveError>),
    /// As [`Self::RefusedLookup`], for a later value; the RPC was cancelled.
    RejectedLookup(Box<ResolveError>),
    /// Input was already closed or the invocation already ended.
    Closed,
    /// The RPC no longer accepts input.
    Ended,
}
impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(error) => write!(f, "first input refused before dispatch: {error}"),
            Self::Rejected(error) => write!(f, "input rejected; the RPC was cancelled: {error}"),
            Self::RefusedBound(bound) => write!(f, "first input refused before dispatch: {bound}"),
            Self::RejectedBound(bound) => {
                write!(f, "input not sent; the RPC was cancelled: {bound}")
            }
            Self::RefusedLookup(error) => {
                write!(f, "first input refused before dispatch: {error}")
            }
            Self::RejectedLookup(error) => {
                write!(f, "input not sent; the RPC was cancelled: {error}")
            }
            Self::Closed => f.write_str("input is closed"),
            Self::Ended => f.write_str("the RPC no longer accepts input"),
        }
    }
}
impl std::error::Error for SendError {}

/// Why host-supplied binding context was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GrantError {
    /// The destination is not a DNS name or address with a port.
    Destination(String),
    /// TLS material that cannot be used: a CA, a client identity or a server name.
    Tls(String),
    /// Outgoing metadata violates the gRPC metadata rules (GRPC-P-07).
    Metadata(String),
}
impl fmt::Display for GrantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Destination(why) => write!(f, "destination: {why}"),
            Self::Tls(why) => write!(f, "TLS material: {why}"),
            Self::Metadata(why) => write!(f, "metadata: {why}"),
        }
    }
}
impl std::error::Error for GrantError {}

#[cfg(test)]
mod tests {
    use super::{Class, ReflectionFailure, ResolveError, ServerText, ValueError};

    fn text(sent: &[u8]) -> ServerText {
        ServerText::from_wire(sent).expect("text")
    }

    #[test]
    fn a_status_message_is_decoded_and_what_does_not_decode_is_kept() {
        for (sent, want) in [
            (&b"plain"[..], "plain"),
            (b"caf%C3%A9 100%25", "caf\u{e9} 100%"),
            (b"50% off %zz %4", "50% off %zz %4"),
            (b"bad %FF end", "bad \u{fffd} end"),
        ] {
            assert_eq!(text(sent).as_untrusted_str(), want);
        }
        assert_eq!(ServerText::from_wire(b""), None);
    }

    #[test]
    fn a_status_message_is_shown_on_one_line_bounded_and_without_acting() {
        let hostile = text(b"a%1B[31m%0D%0Ab%E2%80%AEc");
        assert_eq!(hostile.to_string(), "a\\u{1b}[31m\\u{d}\\u{a}b\\u{202e}c");
        let long = text(&[b'x'; 5000]).to_string();
        assert_eq!(long, format!("{}... (5000 bytes in all)", "x".repeat(1024)));
        assert_eq!(text(&[b'x'; 1024]).to_string(), "x".repeat(1024));
    }

    /// Names from a schema or a message, whoever wrote it, stand in these.
    #[test]
    fn a_name_in_an_error_is_shown_like_a_servers_text() {
        let name = format!("a\u{1b}[31m\r\n{}", "x".repeat(5000));
        let (text, same) = (|| name.clone(), "a\\u{1b}[31m\\u{d}\\u{a}xxx");
        let reflected = |failure: ReflectionFailure| failure.to_string();
        for said in [
            ResolveError::Descriptor(text()).to_string(),
            ResolveError::SchemaRange(Class::Unusable, text()).to_string(),
            ResolveError::Slot(text()).to_string(),
            reflected(ReflectionFailure::Descriptor(text())),
            reflected(ReflectionFailure::ConflictingFile(text())),
            reflected(ReflectionFailure::ImportCycle(text())),
            ValueError::new(text()).to_string(),
        ] {
            assert!(said.contains(same), "{said:.100}");
            assert!(said.len() < 1200, "{} bytes", said.len());
        }
        // What is quoted already is not escaped twice.
        let quoted = ResolveError::Descriptor(r#"file "a\u{1b}""#.into()).to_string();
        assert_eq!(quoted, r#"content: file "a\u{1b}""#);
    }

    #[test]
    fn a_host_masks_the_whole_text_before_it_is_cut_and_debug_never_shows_it() {
        // The secret lies across the cut, where a mask applied to the shown text misses it.
        let sent = format!("{}token-abc", "x".repeat(1020));
        let text = text(sent.as_bytes());
        assert!(text.to_string().contains("toke"));
        let masked = text.masked_by(|text| text.replace("token-abc", "[masked]"));
        assert!(!masked.to_string().contains("toke"), "{masked}");
        assert_eq!(format!("{text:?}"), "ServerText(1029 bytes)");
    }
}
