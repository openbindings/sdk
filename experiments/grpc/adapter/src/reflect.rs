//! Opt-in Server Reflection for a location-only source (GRPC-P-01), reached only
//! through [`crate::GrpcBinding::resolve_reflecting`] and [`crate::GrpcBinding::attempt`].
//! It yields a descriptor pool and nothing else: selector matching, the range check,
//! shape and route are the embedded path's own (`resolve.rs`), so a reflected binding
//! is interpreted exactly as an embedded one.
//!
//! [`Reflection::authorize`] decides synchronously, before anything is dialed. Then
//! `grpc.reflection.v1` is asked, and `v1alpha` if and only if the `v1` info stream
//! fails with status `UNIMPLEMENTED`. Each version gets one stream with one request at
//! a time: the service symbol first, then each import the answers leave missing, by
//! name. Address, transport, destination and metadata handling are the adapter's own.
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    pin::Pin,
    time::Duration,
};

use prost::Message as _;
use prost_reflect::DescriptorPool;
use prost_types::{FileDescriptorProto, FileDescriptorSet};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout_at},
};
use tokio_stream::{Stream, StreamExt as _, wrappers::ReceiverStream};
use tonic::{
    Code, Request, Status,
    transport::{Channel, Endpoint},
};

use crate::{
    address::DialAddress,
    bound::{self, Overflow},
    budget, descriptor,
    error::{ReflectionFailure, ReflectionVersion, ResolveError},
    host::{self, LoopbackGrant, Metadata},
};

/// Implementation bound on the reflected closure, in files. Every follow-up request
/// must add a file, so this also bounds requests at `MAX_FILES + 1` per stream.
const MAX_FILES: usize = 32;

/// Reflection authorized for one resolution and not yet dialed. It holds a copy of the
/// grant's context and nothing from any other.
pub(crate) struct Reflection {
    destination: SocketAddr,
    /// The selector's service: the one symbol asked for.
    symbol: String,
    selector: String,
    metadata: Vec<Metadata>,
    deadline: Duration,
    max_message_bytes: usize,
}

impl Reflection {
    /// Every refusal here precedes dialing.
    pub(crate) fn authorize(
        location: &DialAddress,
        selector: &str,
        grant: &LoopbackGrant,
    ) -> Result<Self, ResolveError> {
        let (service, _) = descriptor::split(selector)?;
        if service.starts_with('.') {
            // No declared full name begins with a dot, so the exact match `bind` applies
            // cannot succeed; nothing is dialed to learn that.
            return Err(ResolveError::UnknownSelector(selector.to_owned()));
        }
        let Some(covered) = grant.reflection else {
            return Err(ResolveError::ReflectionNotAuthorized(
                "the grant does not separately authorize Server Reflection",
            ));
        };
        if covered != grant.metadata.len() {
            // Sending the covered entries alone would be reflection without the call's
            // context; sending the rest would exceed the consent. Neither is done.
            return Err(ResolveError::ReflectionNotAuthorized(
                "metadata added after reflection was authorized is not covered by it",
            ));
        }
        // The bound call's own transport and destination decision, not a copy of it:
        // `grpcs://` is refused there whatever the grant elects.
        let destination = host::authorize(location, grant).map_err(ResolveError::Refused)?;
        Ok(Self {
            destination,
            symbol: service.to_owned(),
            selector: selector.to_owned(),
            metadata: grant.metadata.clone(),
            deadline: grant.deadline,
            max_message_bytes: grant.max_message_bytes,
        })
    }

    /// The descriptor closure of the selector's service, as a pool. One budget, the
    /// grant's deadline from the first poll, covers both versions.
    pub(crate) async fn pool(self) -> Result<DescriptorPool, ResolveError> {
        let deadline = Instant::now() + self.deadline;
        self.pool_until(deadline).await
    }

    /// As [`Self::pool`], within an instant the caller fixed: an attempt's, which its
    /// bound call then draws on as well. Both versions draw on it; falling back
    /// renews nothing.
    pub(crate) async fn pool_until(
        self,
        deadline: Instant,
    ) -> Result<DescriptorPool, ResolveError> {
        // Dialed as `call::interaction` dials: plaintext HTTP/2 to exactly the
        // authorized socket address, lazily. Shared by this resolution's streams only.
        let channel = Endpoint::from_shared(format!("http://{}", self.destination))
            .expect("a socket address is a valid authority")
            .connect_timeout(self.deadline)
            .connect_lazy();
        for version in [ReflectionVersion::V1, ReflectionVersion::V1Alpha] {
            if let Some(closure) = self.attempt(version, &channel, deadline).await? {
                return closure.into_pool();
            }
        }
        Err(ReflectionFailure::Unavailable.into())
    }

    /// One info stream. `Ok(None)` means it failed with status `UNIMPLEMENTED`, the
    /// only version signal; every other failure ends resolution.
    async fn attempt(
        &self,
        version: ReflectionVersion,
        channel: &Channel,
        deadline: Instant,
    ) -> Result<Option<Closure>, ResolveError> {
        let mut asked = Ask::Symbol(self.symbol.clone());
        // Before the stream opens: a first request over the bound dials nothing.
        self.bounded(version, &asked)?;
        let opening = open(
            version,
            channel.clone(),
            self,
            remaining(deadline)?,
            asked.clone(),
        );
        let mut session = match timeout_at(deadline, opening).await {
            Err(_) => return Err(ReflectionFailure::DeadlineElapsed.into()),
            // No answer has passed the watch yet, so only the timer can be ours.
            Ok(Err(status)) => return self.failed(version, &status, &asked),
            Ok(Ok(session)) => session,
        };
        let mut closure = Closure::default();
        // Answers tonic has yielded on this stream: the position the watch's record is
        // read at. Bounded by the requests (`MAX_FILES + 1`), and saturating all the same:
        // it could only stick past `usize::MAX` answers, where the watch has stopped and
        // records nothing.
        let mut answered = 0_usize;
        loop {
            let answer = match timeout_at(deadline, session.answers.next()).await {
                Err(_) => return Err(ReflectionFailure::DeadlineElapsed.into()),
                Ok(None) => {
                    return Err(
                        ReflectionFailure::Protocol("the stream ended without an answer").into(),
                    );
                }
                Ok(Some(Err(status))) => {
                    // tonic refuses an answer over the bound with a status of its own;
                    // only the watch's record, at this position, tells it from the
                    // source's. A record further on means tonic failed on an earlier
                    // answer that arrived in the same frame: not the bound, so the
                    // status is reported as it would be with no record.
                    if let Some(bound) = session.overflow.cause(answered) {
                        return Err(ReflectionFailure::MessageBound(bound).into());
                    }
                    return self.failed(version, &status, &asked);
                }
                Ok(Some(Ok(answer))) => answer,
            };
            answered = answered.saturating_add(1);
            match answer {
                Answer::Files(files) => {
                    for bytes in files {
                        let file =
                            FileDescriptorProto::decode(bytes.as_slice()).map_err(|error| {
                                ResolveError::Descriptor(format!(
                                    "a reflected file does not decode: {error}"
                                ))
                            })?;
                        closure.add(file)?;
                    }
                }
                // An in-stream error response is not a stream status: never a version signal.
                Answer::Error(code) => {
                    return Err(match Code::from(code) {
                        Code::NotFound => self.not_found(&asked),
                        code => ReflectionFailure::ErrorResponse { version, code }.into(),
                    });
                }
                Answer::Other => {
                    return Err(ReflectionFailure::Protocol("an answer of another kind").into());
                }
            }
            if let Ask::File(name) = &asked
                && !closure.contains(name)
            {
                return Err(ReflectionFailure::MissingImport(name.clone()).into());
            }
            let Some(next) = closure.missing().map(str::to_owned) else {
                return Ok(Some(closure));
            };
            asked = Ask::File(next);
            // Never queued over the bound; returning drops the stream, cancelling it.
            self.bounded(version, &asked)?;
            match timeout_at(deadline, session.asks.send(asked.clone())).await {
                Err(_) => return Err(ReflectionFailure::DeadlineElapsed.into()),
                Ok(Err(_)) => {
                    return Err(ReflectionFailure::Protocol("the request stream closed").into());
                }
                Ok(Ok(())) => {}
            }
        }
    }

    /// tonic's own timer for this stream's `grpc-timeout` is the local deadline, never
    /// the source's status or a version signal. Every other status is reported as the
    /// stream's, code only. tonic can also synthesize one, for example when an answer
    /// does not decode; that origin is not known here (the adapter README's caveat).
    fn failed(
        &self,
        version: ReflectionVersion,
        status: &Status,
        asked: &Ask,
    ) -> Result<Option<Closure>, ResolveError> {
        if budget::expired_locally(status) {
            return Err(ReflectionFailure::DeadlineElapsed.into());
        }
        match status.code() {
            Code::Unimplemented => Ok(None),
            Code::NotFound => Err(self.not_found(asked)),
            code => Err(ReflectionFailure::Status { version, code }.into()),
        }
    }

    /// `NOT_FOUND` for the service symbol leaves the selector unresolvable, as the
    /// embedded path reports it; for a file name it leaves an import missing.
    fn not_found(&self, asked: &Ask) -> ResolveError {
        match asked {
            Ask::Symbol(_) => ResolveError::UnknownSelector(self.selector.clone()),
            Ask::File(name) => ReflectionFailure::MissingImport(name.clone()).into(),
        }
    }

    /// The grant's bound on one request as `version` encodes it, checked as tonic's
    /// encoder would check it, but before the request is handed over.
    fn bounded(&self, version: ReflectionVersion, ask: &Ask) -> Result<(), ResolveError> {
        let size = match version {
            ReflectionVersion::V1 => request_v1(ask.clone()).encoded_len(),
            ReflectionVersion::V1Alpha => request_v1alpha(ask.clone()).encoded_len(),
        };
        bound::check(size, self.max_message_bytes)
            .map_err(|bound| ReflectionFailure::MessageBound(bound).into())
    }

    /// One info stream's request: the remaining budget as `grpc-timeout` and the
    /// grant's metadata, applied as `call::drive` applies it to the bound call.
    fn request<T>(&self, message: T, timeout: Duration) -> Request<T> {
        let mut request = Request::new(message);
        request.set_timeout(timeout);
        for entry in &self.metadata {
            entry.apply(request.metadata_mut());
        }
        request
    }
}

fn remaining(deadline: Instant) -> Result<Duration, ResolveError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or(ResolveError::Reflection(ReflectionFailure::DeadlineElapsed))
}

/// One reflection request, in the two forms sent.
#[derive(Clone)]
enum Ask {
    Symbol(String),
    File(String),
}

/// One reflection response, version-neutral.
enum Answer {
    Files(Vec<Vec<u8>>),
    Error(i32),
    Other,
}

type Answers = Pin<Box<dyn Stream<Item = Result<Answer, Status>> + Send>>;

/// An open info stream. Dropping it before its end cancels the RPC.
struct Session {
    asks: mpsc::Sender<Ask>,
    answers: Answers,
    /// The first answer prefix over the grant's bound, if one arrived, and its position.
    overflow: Overflow,
}

/// Open one `ServerReflectionInfo` stream with `first` already queued. The two
/// protocol versions differ only in package, so one body serves both.
macro_rules! open_session {
    ($name:ident, $request:ident, $($pb:ident)::+) => {
        /// `ask` as this version's request message.
        fn $request(ask: Ask) -> $($pb)::+::ServerReflectionRequest {
            use $($pb)::+::{ServerReflectionRequest, server_reflection_request::MessageRequest};
            ServerReflectionRequest {
                host: String::new(),
                message_request: Some(match ask {
                    Ask::Symbol(symbol) => MessageRequest::FileContainingSymbol(symbol),
                    Ask::File(name) => MessageRequest::FileByFilename(name),
                }),
            }
        }

        async fn $name(
            channel: Channel,
            reflection: &Reflection,
            timeout: Duration,
            first: Ask,
        ) -> Result<Session, Status> {
            use $($pb)::+::{
                server_reflection_client::ServerReflectionClient,
                server_reflection_response::MessageResponse,
            };
            let (asks, later) = mpsc::channel(1);
            let requests = tokio_stream::once(first)
                .chain(ReceiverStream::new(later))
                .map($request);
            // tonic still enforces the bound; the watch only records an answer over it.
            let (transport, overflow) = bound::watch(channel, reflection.max_message_bytes);
            let mut client = ServerReflectionClient::new(transport)
                .max_decoding_message_size(reflection.max_message_bytes)
                .max_encoding_message_size(reflection.max_message_bytes);
            // One `Answer` per message tonic yields, so `attempt` can count positions.
            let answers = client
                .server_reflection_info(reflection.request(requests, timeout))
                .await?
                .into_inner()
                .map(|response| {
                    response.map(|response| match response.message_response {
                        Some(MessageResponse::FileDescriptorResponse(files)) => {
                            Answer::Files(files.file_descriptor_proto)
                        }
                        Some(MessageResponse::ErrorResponse(error)) => Answer::Error(error.error_code),
                        _ => Answer::Other,
                    })
                });
            Ok(Session { asks, answers: Box::pin(answers), overflow })
        }
    };
}

open_session!(open_v1, request_v1, tonic_reflection::pb::v1);
open_session!(open_v1alpha, request_v1alpha, tonic_reflection::pb::v1alpha);

async fn open(
    version: ReflectionVersion,
    channel: Channel,
    reflection: &Reflection,
    timeout: Duration,
    first: Ask,
) -> Result<Session, Status> {
    match version {
        ReflectionVersion::V1 => open_v1(channel, reflection, timeout, first).await,
        ReflectionVersion::V1Alpha => open_v1alpha(channel, reflection, timeout, first).await,
    }
}

/// A file-import closure keyed by file name and bounded by [`MAX_FILES`]. A name seen
/// again must carry an equal descriptor; a different one is a conflict, never a
/// replacement.
#[derive(Default)]
struct Closure {
    files: BTreeMap<String, FileDescriptorProto>,
}

impl Closure {
    fn add(&mut self, file: FileDescriptorProto) -> Result<(), ResolveError> {
        let name = file.name().to_owned();
        if name.is_empty() {
            return Err(ResolveError::Descriptor(
                "a reflected file descriptor has no name".into(),
            ));
        }
        match self.files.get(&name) {
            Some(known) if *known == file => Ok(()),
            Some(_) => Err(ReflectionFailure::ConflictingFile(name).into()),
            None if self.files.len() >= MAX_FILES => {
                Err(ReflectionFailure::ClosureBound { limit: MAX_FILES }.into())
            }
            None => {
                self.files.insert(name, file);
                Ok(())
            }
        }
    }

    fn contains(&self, name: &str) -> bool {
        self.files.contains_key(name)
    }

    /// The first import, in file-name order, that no held file supplies.
    fn missing(&self) -> Option<&str> {
        self.files
            .values()
            .flat_map(|file| &file.dependency)
            .find(|dependency| !self.files.contains_key(dependency.as_str()))
            .map(String::as_str)
    }

    /// Every file after its imports, then the embedded path's pool builder. Missing
    /// imports and import cycles are refused here; the builder refuses symbols
    /// declared twice across files.
    fn into_pool(self) -> Result<DescriptorPool, ResolveError> {
        let mut marks = HashMap::new();
        let mut ordered = Vec::with_capacity(self.files.len());
        for name in self.files.keys() {
            order(&self.files, name, &mut marks, &mut ordered)?;
        }
        let file = ordered.into_iter().cloned().collect();
        descriptor::build(FileDescriptorSet { file })
    }
}

/// Depth-first, imports first. A mark of `false` is a file on the current path, so
/// meeting it again is a cycle. Depth is bounded by the closure's file count.
fn order<'a>(
    files: &'a BTreeMap<String, FileDescriptorProto>,
    name: &'a str,
    marks: &mut HashMap<&'a str, bool>,
    ordered: &mut Vec<&'a FileDescriptorProto>,
) -> Result<(), ResolveError> {
    match marks.get(name) {
        Some(true) => return Ok(()),
        Some(false) => return Err(ReflectionFailure::ImportCycle(name.to_owned()).into()),
        None => {}
    }
    let file = files
        .get(name)
        .ok_or_else(|| ReflectionFailure::MissingImport(name.to_owned()))?;
    marks.insert(name, false);
    for dependency in &file.dependency {
        order(files, dependency, marks, ordered)?;
    }
    marks.insert(name, true);
    ordered.push(file);
    Ok(())
}
