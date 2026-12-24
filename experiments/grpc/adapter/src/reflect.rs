//! Opt-in Server Reflection for a location-only source (GRPC-P-01), reached only
//! through [`crate::GrpcBinding::resolve_reflecting`] and [`crate::GrpcBinding::attempt`].
//! It yields a descriptor pool and nothing else: selector matching, the range check,
//! shape and route are the embedded path's own (`resolve.rs`), so a reflected binding
//! is interpreted exactly as an embedded one.
//!
//! [`Access::authorize`] decides synchronously, before anything is dialed. Address,
//! transport, destination and metadata handling are the adapter's own. [`Access::run`]
//! is the one place where a protocol version is chosen, for any [`Work`] on a server's
//! reflection: `grpc.reflection.v1` is asked, and `v1alpha` if and only if the server
//! says that it does not implement `v1`: by status `UNIMPLEMENTED`, or by HTTP 404 with no
//! gRPC status, which gRPC maps to it. Each version gets one stream with one request at a
//! time. [`Schema`] is the work of one binding: the service
//! symbol first, then each import the answers leave missing, by name.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    panic::resume_unwind,
    pin::Pin,
    time::Duration,
};

use prost::Message as _;
use prost_reflect::DescriptorPool;
use tokio::{
    sync::mpsc,
    task::spawn_blocking,
    time::{Instant, timeout_at},
};
use tokio_stream::{Stream, StreamExt as _, wrappers::ReceiverStream};
use tonic::{Code, Request, Status};

use crate::{
    address::DialAddress,
    bound::{self, End, Observed},
    connect::{Connection, Dial},
    descriptor,
    editions::File,
    error::{NoStatus, ReflectionFailure, ReflectionVersion, ResolveError},
    host::{self, Grant, Metadata},
    limits::{self, Spent, Within},
    lookup::Lookup,
    named::{Names, Root},
};

/// Two bounds on everything held from one server, beside those on any schema
/// ([`crate::limits`]), so a hostile one cannot make this side ask or hold without end. They
/// are meant to stop nothing honest: the largest public service we know of, Google Ads, needs
/// some hundreds of files and a few megabytes, because it has a file for every resource and
/// enum. Files are bounded apart from bytes because each may cost a request: every request
/// after the first must add a file, so there are at most `MAX_FILES + 1` per stream.
pub(crate) const MAX_FILES: usize = 4096;
/// The files' encoded size, without the comments nobody reads. Four answers of the default
/// message bound.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// Reflection at one location, authorized and not yet dialed. It holds a copy of the
/// grant's context and nothing from any other.
pub(crate) struct Access {
    dial: Dial,
    metadata: Vec<Metadata>,
    max_message_bytes: usize,
}

/// What is asked of one server's reflection, whatever the protocol version. It runs
/// again from the start on `v1alpha`, so it keeps nothing between runs.
pub(crate) trait Work: Sync {
    type Found: Send;
    fn run(
        &self,
        session: &mut Session<'_>,
    ) -> impl Future<Output = Result<Self::Found, Stopped>> + Send;
}

/// Why a [`Work`] stopped on one version.
pub(crate) enum Stopped {
    /// The server does not implement this version. Only [`Access::run`] reads this.
    Unimplemented,
    Failed(ResolveError),
}

impl<E: Into<ResolveError>> From<E> for Stopped {
    fn from(error: E) -> Self {
        Self::Failed(error.into())
    }
}

impl Access {
    /// Every refusal here precedes dialing.
    pub(crate) fn authorize(location: &DialAddress, grant: &Grant) -> Result<Self, ResolveError> {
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
        // The bound call's own transport and destination decision, not a copy of it.
        let dial = host::authorize(location, grant).map_err(ResolveError::Refused)?;
        Ok(Self {
            dial,
            metadata: grant.metadata.clone(),
            max_message_bytes: grant.max_message_bytes,
        })
    }

    /// `work` on the first version the server implements, over one connection and within
    /// `deadline`. Falling back renews nothing.
    pub(crate) async fn run<W: Work>(
        &self,
        work: &W,
        deadline: Instant,
    ) -> Result<W::Found, ResolveError> {
        let mut connection = None;
        for version in [ReflectionVersion::V1, ReflectionVersion::V1Alpha] {
            let mut session = Session {
                access: self,
                version,
                deadline,
                connection: &mut connection,
                stream: None,
            };
            match work.run(&mut session).await {
                Ok(found) => return Ok(found),
                Err(Stopped::Unimplemented) => {}
                Err(Stopped::Failed(error)) => return Err(error),
            }
        }
        Err(ReflectionFailure::Unavailable.into())
    }

    /// The grant's bound on one request as `version` encodes it, checked as tonic's
    /// encoder would check it, but before the request is handed over.
    fn bounded(&self, version: ReflectionVersion, ask: &Ask) -> Result<(), ReflectionFailure> {
        let size = match version {
            ReflectionVersion::V1 => request_v1(ask.clone()).encoded_len(),
            ReflectionVersion::V1Alpha => request_v1alpha(ask.clone()).encoded_len(),
        };
        bound::check(size, self.max_message_bytes).map_err(ReflectionFailure::MessageBound)
    }

    /// One info stream's request: the remaining budget as `grpc-timeout` and the
    /// grant's metadata, applied as the bound call applies them.
    fn request<T>(&self, message: T, timeout: Duration) -> Request<T> {
        let mut request = Request::new(message);
        request.set_timeout(timeout);
        for entry in &self.metadata {
            entry.apply(request.metadata_mut());
        }
        request
    }
}

/// One info stream on one protocol version, opened by the first [`Self::ask`].
pub(crate) struct Session<'a> {
    access: &'a Access,
    version: ReflectionVersion,
    deadline: Instant,
    /// Shared by both versions, and dialed by whichever asks first.
    connection: &'a mut Option<Connection>,
    stream: Option<InfoStream>,
}

impl Session<'_> {
    /// Ask, and wait for the one answer. A request over the bound is not sent, and
    /// dials nothing when it is the first.
    pub(crate) async fn ask(&mut self, ask: Ask) -> Result<Answer, Stopped> {
        self.access.bounded(self.version, &ask)?;
        match timeout_at(self.deadline, self.exchange(ask)).await {
            Ok(answer) => answer,
            Err(_) => Err(ReflectionFailure::DeadlineElapsed.into()),
        }
    }

    async fn exchange(&mut self, ask: Ask) -> Result<Answer, Stopped> {
        let version = self.version;
        let stream = match &mut self.stream {
            Some(stream) => {
                // If the server has already ended the stream, its end is read below.
                let _ = stream.asks.send(ask).await;
                stream
            }
            None => {
                let connection = match &mut *self.connection {
                    Some(connection) => connection,
                    none => none.insert(
                        (self.access.dial.connect().await)
                            .map_err(ReflectionFailure::NotConnected)?,
                    ),
                };
                let left = self.deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(ReflectionFailure::DeadlineElapsed.into());
                }
                let opened = open(version, connection, self.access, left, ask).await;
                self.stream
                    .insert(opened.map_err(|end| ended(version, end))?)
            }
        };
        let answer = match stream.answers.next().await {
            None => return Err(ended(version, stream.observed.end(stream.answered))),
            Some(Err(_)) => return Err(ended(version, stream.observed.failure(stream.answered))),
            Some(Ok(answer)) => answer,
        };
        // Bounded by the requests, and saturating all the same: it could only stick past
        // `usize::MAX` answers, where the watch has stopped and records nothing.
        stream.answered = stream.answered.saturating_add(1);
        match answer {
            // An in-stream error response is not a stream status: never a version signal.
            Answer::Error(Code::NotFound) => Ok(Answer::NotFound),
            Answer::Error(code) => Err(ReflectionFailure::ErrorResponse { version, code }.into()),
            answer => Ok(answer),
        }
    }
}

/// What the end of an info stream means to the one waiting for an answer. No end is an
/// answer: a status, `NOT_FOUND` too, may come from something in front of the server
/// (GRPC-P-17). Only what was received can select the other version, never what a client
/// library makes of a failure. HTTP 404 is the server's own, and the only HTTP status that gRPC
/// maps to `UNIMPLEMENTED` (GRPC-P-01).
fn ended(version: ReflectionVersion, end: End) -> Stopped {
    match end {
        End::Status(Code::Unimplemented, _)
        | End::NoStatus(NoStatus::NotGrpc { http_status: 404 }) => {
            return Stopped::Unimplemented;
        }
        End::Status(code, _) => ReflectionFailure::Status { version, code },
        End::NoStatus(why) => ReflectionFailure::NoStatus { version, why },
        End::Bound(bound) => ReflectionFailure::MessageBound(bound),
        End::Completed => ReflectionFailure::Protocol("the stream ended without an answer"),
        End::Compressed => ReflectionFailure::Protocol("an answer is compressed"),
        End::Malformed => ReflectionFailure::Protocol("an answer cannot be read"),
    }
    .into()
}

/// One reflection request, in the two forms sent.
#[derive(Clone)]
pub(crate) enum Ask {
    /// The full names of the server's services.
    Services,
    Symbol(String),
    File(String),
    /// The file that declares the extension of `message` with this number.
    Extension {
        message: String,
        number: u32,
    },
}

/// One reflection response, version-neutral.
pub(crate) enum Answer {
    /// Encoded file descriptors.
    Files(Vec<Vec<u8>>),
    /// The full names of the services listed.
    Services(Vec<String>),
    /// The server's answer that it has nothing under the name asked for.
    NotFound,
    /// An error response. [`Session::ask`] never returns it.
    Error(Code),
    Other,
}

type Answers = Pin<Box<dyn Stream<Item = Result<Answer, Status>> + Send>>;

/// An open info stream. Dropping it before its end cancels the RPC.
struct InfoStream {
    asks: mpsc::Sender<Ask>,
    answers: Answers,
    /// Answers tonic has yielded: the position the watch's record is read at.
    answered: usize,
    observed: Observed,
}

/// Open one `ServerReflectionInfo` stream with `first` already queued. The two
/// protocol versions differ only in package, so one body serves both.
macro_rules! open_session {
    ($name:ident, $request:ident, $($pb:ident)::+) => {
        /// `ask` as this version's request message.
        fn $request(ask: Ask) -> $($pb)::+::ServerReflectionRequest {
            use $($pb)::+::{
                ExtensionRequest, ServerReflectionRequest,
                server_reflection_request::MessageRequest,
            };
            ServerReflectionRequest {
                host: String::new(),
                message_request: Some(match ask {
                    Ask::Services => MessageRequest::ListServices(String::new()),
                    Ask::Symbol(symbol) => MessageRequest::FileContainingSymbol(symbol),
                    Ask::File(name) => MessageRequest::FileByFilename(name),
                    Ask::Extension { message, number } => {
                        // Protobuf's largest field number is far below.
                        let extension_number = i32::try_from(number).unwrap_or(i32::MAX);
                        MessageRequest::FileContainingExtension(ExtensionRequest {
                            containing_type: message,
                            extension_number,
                        })
                    }
                }),
            }
        }

        async fn $name(
            connection: &Connection,
            access: &Access,
            timeout: Duration,
            first: Ask,
        ) -> Result<InfoStream, End> {
            use $($pb)::+::{
                server_reflection_client::ServerReflectionClient,
                server_reflection_response::MessageResponse,
            };
            let (asks, later) = mpsc::channel(1);
            let requests = tokio_stream::once(first)
                .chain(ReceiverStream::new(later))
                .map($request);
            // tonic still enforces the bound; the watch records what the server sent.
            let (transport, observed) =
                bound::watch(connection.requests(), access.max_message_bytes, false);
            let mut client = ServerReflectionClient::with_origin(transport, access.dial.origin())
                .max_decoding_message_size(access.max_message_bytes)
                .max_encoding_message_size(access.max_message_bytes);
            // One `Answer` per message tonic yields, so positions can be counted.
            let answers = client
                .server_reflection_info(access.request(requests, timeout))
                .await
                .map_err(|_| observed.failure(0))?
                .into_inner()
                .map(|response| {
                    response.map(|response| match response.message_response {
                        Some(MessageResponse::FileDescriptorResponse(files)) => {
                            Answer::Files(files.file_descriptor_proto)
                        }
                        Some(MessageResponse::ListServicesResponse(list)) => {
                            Answer::Services(list.service.into_iter().map(|s| s.name).collect())
                        }
                        Some(MessageResponse::ErrorResponse(error)) => {
                            Answer::Error(Code::from(error.error_code))
                        }
                        _ => Answer::Other,
                    })
                });
            Ok(InfoStream {
                asks,
                answers: Box::pin(answers),
                answered: 0,
                observed,
            })
        }
    };
}

open_session!(open_v1, request_v1, tonic_reflection::pb::v1);
open_session!(open_v1alpha, request_v1alpha, tonic_reflection::pb::v1alpha);

async fn open(
    version: ReflectionVersion,
    connection: &Connection,
    access: &Access,
    timeout: Duration,
    first: Ask,
) -> Result<InfoStream, End> {
    match version {
        ReflectionVersion::V1 => open_v1(connection, access, timeout, first).await,
        ReflectionVersion::V1Alpha => open_v1alpha(connection, access, timeout, first).await,
    }
}

/// The schema one selector needs, authorized for one resolution and not yet dialed.
pub(crate) struct Reflection {
    access: Access,
    schema: Schema,
}

/// The descriptor closure of one selector's service.
struct Schema {
    /// The selector's service: the one symbol asked for.
    symbol: String,
    selector: String,
}

impl Reflection {
    /// Every refusal here precedes dialing.
    pub(crate) fn authorize(
        location: &DialAddress,
        selector: &str,
        grant: &Grant,
    ) -> Result<Self, ResolveError> {
        let (service, _) = descriptor::split(selector)?;
        Ok(Self {
            access: Access::authorize(location, grant)?,
            schema: Schema {
                symbol: service.to_owned(),
                selector: selector.to_owned(),
            },
        })
    }

    /// The closure, and the way to more of the server's schema. The one instant covers both
    /// versions, and what the caller still does before it.
    pub(crate) async fn fetch_until(self, deadline: Instant) -> Result<Lookup, ResolveError> {
        let closure = self.access.run(&self.schema, deadline).await?;
        Lookup::new(self.access, closure, deadline).await
    }
}

impl Work for Schema {
    type Found = Closure;

    async fn run(&self, session: &mut Session<'_>) -> Result<Closure, Stopped> {
        let mut closure = Closure::default();
        if !closure
            .fetch(session, Ask::Symbol(self.symbol.clone()))
            .await?
        {
            // As the embedded path reports a service the schema does not have.
            return Err(ResolveError::UnknownSelector(self.selector.clone()).into());
        }
        let needs = [Root::Method(self.selector.clone())];
        closure.complete(session, &needs).await?;
        Ok(closure)
    }
}

/// Every service a server lists, with the files that declare them, for a tool that offers
/// them to an author.
pub(crate) struct Listing;

/// What a server says it has.
pub(crate) struct Listed {
    pub(crate) closure: Closure,
    /// Services it lists and describes, in order of name.
    pub(crate) described: Vec<String>,
    /// Services it lists and does not describe, in order of name.
    pub(crate) undescribed: Vec<String>,
}

impl Work for Listing {
    type Found = Listed;

    async fn run(&self, session: &mut Session<'_>) -> Result<Listed, Stopped> {
        let names = match session.ask(Ask::Services).await? {
            Answer::Services(names) => names,
            Answer::NotFound => Vec::new(),
            _ => return Err(ReflectionFailure::Protocol("an answer of another kind").into()),
        };
        // Each name may cost a request, as each file may.
        if names.len() > MAX_FILES {
            return Err(ReflectionFailure::ClosureBound { limit: MAX_FILES }.into());
        }
        // A source pull describes operations with the comments.
        let mut closure = Closure {
            comments: true,
            ..Closure::default()
        };
        let (mut described, mut undescribed) = (Vec::new(), Vec::new());
        for name in names.into_iter().collect::<BTreeSet<_>>() {
            // One file can declare several services.
            if !closure.services.contains(&name) {
                match closure.fetch(session, Ask::Symbol(name.clone())).await {
                    Ok(_) => {}
                    // tonic's server ends the stream instead of answering. For a call that
                    // is no answer (GRPC-P-17). For a list it is a gap to name, and the
                    // other services are still worth asking about.
                    Err(Stopped::Failed(ResolveError::Reflection(ReflectionFailure::Status {
                        code: Code::NotFound,
                        ..
                    }))) => session.stream = None,
                    Err(stopped) => return Err(stopped),
                }
            }
            let known = closure.services.contains(&name);
            let names = if known {
                &mut described
            } else {
                &mut undescribed
            };
            names.push(name);
        }
        let needs: Vec<_> = described.iter().cloned().map(Root::Service).collect();
        closure.complete(session, &needs).await?;
        Ok(Listed {
            closure,
            described,
            undescribed,
        })
    }
}

/// A file-import closure keyed by file name, within [`MAX_FILES`] and [`MAX_BYTES`]. A
/// name seen again must carry an equal descriptor; a different one is a conflict, never
/// a replacement.
#[derive(Clone, Default)]
pub(crate) struct Closure {
    files: BTreeMap<String, File>,
    /// Their names, in the order they came.
    order: Vec<String>,
    /// The encoded size of what is kept of the files.
    bytes: usize,
    spent: Spent,
    /// Whether comments are kept.
    comments: bool,
    /// Imports that no held file supplies, still to be asked for.
    missing: BTreeSet<String>,
    /// Imports the server did not give when asked by name. They are no fault by themselves
    /// (GRPC-P-15, GRPC-P-17), and are not asked for again.
    absent: BTreeSet<String>,
    /// Types it did not give when asked by full name, likewise.
    unknown: BTreeSet<String>,
    /// The full names of the services the files declare.
    services: BTreeSet<String>,
}

impl Closure {
    /// Add the files `ask` is answered with. `false` if the server has none.
    pub(crate) async fn fetch(
        &mut self,
        session: &mut Session<'_>,
        ask: Ask,
    ) -> Result<bool, Stopped> {
        match session.ask(ask).await? {
            Answer::Files(files) => {
                for bytes in files {
                    self.add(&bytes)?;
                }
                Ok(true)
            }
            Answer::NotFound => Ok(false),
            _ => Err(ReflectionFailure::Protocol("an answer of another kind").into()),
        }
    }

    /// Ask for every import still missing, by name, and then for every type `needs` lead to
    /// that no file declares, each once. What the server does not give, for whatever reason,
    /// stays out (GRPC-P-17). This side's own limits still end the work.
    pub(crate) async fn complete(
        &mut self,
        session: &mut Session<'_>,
        needs: &[Root],
    ) -> Result<(), Stopped> {
        self.complete_imports(session).await?;
        let mut names = Names::default();
        let mut known = self.tell(&mut names, 0)?;
        for need in needs {
            names.want(need)?;
        }
        while let Some(undeclared) = names.undeclared()? {
            for name in undeclared.names() {
                if self.unknown.contains(name) {
                    continue;
                }
                self.try_fetch(session, Ask::Symbol(name.to_owned()))
                    .await?;
                self.complete_imports(session).await?;
                known = self.tell(&mut names, known)?;
                if names.declared_now(&undeclared) {
                    break;
                }
                self.check_absent()?;
                self.unknown.insert(name.to_owned());
            }
        }
        Ok(())
    }

    /// Tell `names` of the files after the first `known`, and return how many there are.
    fn tell(&self, names: &mut Names, known: usize) -> Result<usize, ResolveError> {
        for name in &self.order[known..] {
            names.add(&self.files[name])?;
        }
        Ok(self.order.len())
    }

    async fn complete_imports(&mut self, session: &mut Session<'_>) -> Result<(), Stopped> {
        while let Some(name) = self.missing.first().cloned() {
            self.try_fetch(session, Ask::File(name.clone())).await?;
            if self.missing.remove(&name) {
                self.check_absent()?;
                self.absent.insert(name);
            }
        }
        Ok(())
    }

    /// As [`Self::fetch`], where every answer without a file only means that none is given.
    async fn try_fetch(&mut self, session: &mut Session<'_>, ask: Ask) -> Result<(), Stopped> {
        match self.fetch(session, ask).await {
            Ok(_) => {}
            Err(Stopped::Failed(ResolveError::Reflection(ReflectionFailure::ErrorResponse {
                ..
            }))) => {}
            // The stream ended. What is asked for next opens a new one.
            Err(Stopped::Failed(ResolveError::Reflection(
                ReflectionFailure::Status { .. }
                | ReflectionFailure::NoStatus { .. }
                | ReflectionFailure::Protocol(_),
            ))) => session.stream = None,
            Err(stopped) => return Err(stopped),
        }
        Ok(())
    }

    /// Whether one more may be absent. Each costs a request, as each file may.
    fn check_absent(&self) -> Result<(), ReflectionFailure> {
        if self.absent.len() + self.unknown.len() >= MAX_FILES {
            return Err(ReflectionFailure::ClosureBound { limit: MAX_FILES });
        }
        Ok(())
    }

    fn add(&mut self, encoded: &[u8]) -> Result<(), ResolveError> {
        let encoded = limits::without_places(encoded, self.comments);
        let entries = limits::entries(&encoded, Within::File)?;
        let file = File::decode(encoded.as_slice()).map_err(|error| {
            ReflectionFailure::Descriptor(format!("a file does not decode: {error}"))
        })?;
        let name = file.name().to_owned();
        if name.is_empty() {
            return Err(ReflectionFailure::Descriptor("a file has no name".into()).into());
        }
        match self.files.get(&name) {
            Some(known) if *known == file => return Ok(()),
            Some(_) => return Err(ReflectionFailure::ConflictingFile(name).into()),
            None => {}
        }
        if self.files.len() >= MAX_FILES {
            return Err(ReflectionFailure::ClosureBound { limit: MAX_FILES }.into());
        }
        self.bytes = self.bytes.saturating_add(encoded.len());
        if self.bytes > MAX_BYTES {
            return Err(ReflectionFailure::ClosureBytes { limit: MAX_BYTES }.into());
        }
        self.spent.add(entries, &file)?;
        self.missing.remove(&name);
        self.absent.remove(&name);
        for import in &file.dependency {
            let held = self.files.contains_key(import) || self.absent.contains(import);
            if *import != name && !held {
                self.missing.insert(import.clone());
            }
        }
        for service in &file.service {
            self.services.insert(match file.package() {
                "" => service.name().to_owned(),
                package => format!("{package}.{}", service.name()),
            });
        }
        self.order.push(name.clone());
        self.files.insert(name, file);
        Ok(())
    }

    /// [`Self::pool`], with the closure itself. It is one long piece of work, so it has a thread
    /// of its own, and nobody waits for it past `deadline`. What it goes on to cost then is
    /// bounded by [`crate::limits`].
    pub(crate) async fn built(
        self,
        deadline: Instant,
    ) -> Result<(Self, DescriptorPool), ResolveError> {
        let work = spawn_blocking(move || self.pool().map(|pool| (self, pool)));
        match timeout_at(deadline, work).await {
            Ok(Ok(built)) => built,
            Ok(Err(error)) if error.is_panic() => resume_unwind(error.into_panic()),
            // Too late, or the runtime is shutting down.
            _ => Err(ReflectionFailure::DeadlineElapsed.into()),
        }
    }

    /// Every file after its imports, then the embedded path's pool builder. Import cycles
    /// are refused here. The builder sets absent imports aside, and refuses symbols declared
    /// twice across files.
    fn pool(&self) -> Result<DescriptorPool, ResolveError> {
        let file = ordered(&self.files)?.into_iter().cloned().collect();
        descriptor::build_files(file).map_err(|error| match error {
            // Of a server's files, not of the source's data.
            ResolveError::Descriptor(why) => ReflectionFailure::Descriptor(why).into(),
            error => error,
        })
    }
}

/// Depth-first, imports first. The path is held here and not on the stack, because a
/// server chooses its length.
fn ordered(files: &BTreeMap<String, File>) -> Result<Vec<&File>, ResolveError> {
    let mut ordered = Vec::with_capacity(files.len());
    // `false` marks a file on the current path, so meeting it again is a cycle.
    let mut done = HashMap::new();
    // Each file on the path, with the position of its next import.
    let mut path: Vec<(&str, &File, usize)> = Vec::new();
    for (name, file) in files {
        if !done.contains_key(name.as_str()) {
            done.insert(name.as_str(), false);
            path.push((name, file, 0));
        }
        while let Some((name, file, next)) = path.last_mut() {
            let Some(import) = file.dependency.get(*next) else {
                done.insert(*name, true);
                ordered.push(*file);
                path.pop();
                continue;
            };
            *next += 1;
            match done.get(import.as_str()) {
                Some(true) => {}
                Some(false) => return Err(ReflectionFailure::ImportCycle(import.clone()).into()),
                None => {
                    // One that is absent has no place in the order.
                    if let Some(file) = files.get(import) {
                        done.insert(import, false);
                        path.push((import, file, 0));
                    }
                }
            }
        }
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Class;

    fn file(name: &str, imports: &[&str], padding: usize) -> Vec<u8> {
        File {
            name: Some(name.to_owned()),
            syntax: Some("proto3".to_owned()),
            package: (padding > 0).then(|| "p".repeat(padding)),
            dependency: imports.iter().map(ToString::to_string).collect(),
            ..File::default()
        }
        .encode_to_vec()
    }

    fn name(index: usize) -> String {
        format!("f{index}.proto")
    }

    /// Every file imports the next, as long as the bound allows, in a small stack.
    #[test]
    fn a_chain_as_long_as_the_bound_becomes_a_pool_and_one_more_file_is_refused() {
        let work = || {
            let mut closure = Closure::default();
            for index in 0..MAX_FILES {
                let next = name(index + 1);
                let imports = [next.as_str()];
                let last = index + 1 == MAX_FILES;
                closure
                    .add(&file(&name(index), if last { &[] } else { &imports }, 0))
                    .expect("within the bounds");
            }
            assert!(closure.missing.is_empty(), "{:?}", closure.missing);
            assert_eq!(
                closure.add(&file("more.proto", &[], 0)),
                Err(ReflectionFailure::ClosureBound { limit: MAX_FILES }.into())
            );
            let pool = closure.pool().expect("a pool");
            // The bundled files are in every pool.
            let bundled =
                |file: &prost_reflect::FileDescriptor| file.name().starts_with("google/protobuf/");
            assert_eq!(
                pool.files().filter(|file| !bundled(file)).count(),
                MAX_FILES
            );
        };
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(work)
            .expect("thread")
            .join()
            .expect("no overflow");
    }

    #[test]
    fn the_files_encoded_size_is_bounded_and_a_repeated_file_costs_nothing() {
        let mut closure = Closure::default();
        let half = |name| file(name, &[], MAX_BYTES / 2 - 64);
        closure.add(&half("a.proto")).expect("half");
        for _ in 0..3 {
            closure.add(&half("a.proto")).expect("the same file again");
        }
        closure.add(&half("b.proto")).expect("the other half");
        assert_eq!(
            closure.add(&file("c.proto", &[], 256)),
            Err(ReflectionFailure::ClosureBytes { limit: MAX_BYTES }.into())
        );
    }

    /// A server may send the comments of its files, often the larger part of them. A call reads
    /// none, so they count for a source pull only.
    #[test]
    fn comments_count_only_where_they_are_read() {
        let mut commented = File::decode(file("a.proto", &[], 1).as_slice()).expect("a file");
        commented.source_code_info = Some(prost_types::SourceCodeInfo {
            location: vec![prost_types::source_code_info::Location {
                leading_comments: Some("c".repeat(MAX_BYTES)),
                ..Default::default()
            }],
        });
        let commented = commented.encode_to_vec();
        assert_eq!(Closure::default().add(&commented), Ok(()));
        let mut pulled = Closure {
            comments: true,
            ..Closure::default()
        };
        assert_eq!(
            pulled.add(&commented),
            Err(ReflectionFailure::ClosureBytes { limit: MAX_BYTES }.into())
        );
    }

    /// What protoc wrote in every syntax and edition reads the same from a server as from
    /// `content`, features included: the two schemas are equal, and so is every rule for
    /// values that rests on them.
    #[test]
    fn a_reflected_schema_is_the_one_the_same_content_gives() {
        let sets = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/editions");
        let mut read = 0;
        for entry in std::fs::read_dir(sets).expect("the sets") {
            let path = entry.expect("an entry").path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let content = std::fs::read_to_string(&path).expect("a set");
            let content = openbindings::JsonValue::parse(&content).expect("JSON");
            let mut closure = Closure::default();
            for file in descriptor::encoded_files(content.view()).expect("files") {
                closure.add(&file).expect("a file");
            }
            let embedded = descriptor::pool(content.view()).expect("the set builds");
            let reflected = closure.pool().expect("the closure builds");
            for name in closure.files.keys() {
                let file = |pool: &DescriptorPool| {
                    let file = pool.get_file_by_name(name).expect("the file");
                    let mut file = file.file_descriptor_proto().clone();
                    // The order of the imports added follows the order of the files.
                    file.dependency.sort();
                    file
                };
                assert_eq!(file(&reflected), file(&embedded), "{name} of {path:?}");
            }
            read += 1;
        }
        assert!(read >= 20, "{read} sets");
    }

    /// GRPC-P-15: of a server's files, a name declared twice makes the service's methods
    /// unusable. In `content` it is the source's data that is not valid.
    #[test]
    fn a_name_a_server_declares_twice_is_no_fault_of_the_source() {
        let declares = |name: &str, imports: &[&str]| {
            let mut file = File::decode(file(name, imports, 1).as_slice()).expect("a file");
            file.message_type = vec![crate::editions::Message {
                name: Some("Twice".to_owned()),
                ..Default::default()
            }];
            file
        };
        let files = [declares("a.proto", &["b.proto"]), declares("b.proto", &[])];
        let mut closure = Closure::default();
        for file in &files {
            closure.add(&file.encode_to_vec()).expect("a file");
        }
        let reflected = closure.pool().expect_err("declared twice");
        assert_eq!(reflected.class(), Some(Class::Unusable), "{reflected}");
        let embedded = descriptor::build_files(files.into()).expect_err("declared twice");
        assert_eq!(embedded.class(), Some(Class::NotValid), "{embedded}");
    }

    #[test]
    fn missing_imports_are_those_no_held_file_supplies() {
        let mut closure = Closure::default();
        closure
            .add(&file("a.proto", &["b.proto", "c.proto"], 0))
            .expect("a");
        assert_eq!(closure.missing.first().map(String::as_str), Some("b.proto"));
        closure.add(&file("b.proto", &["a.proto"], 0)).expect("b");
        assert_eq!(closure.missing.iter().collect::<Vec<_>>(), ["c.proto"]);
        closure.add(&file("c.proto", &[], 0)).expect("c");
        assert!(closure.missing.is_empty());
        assert!(matches!(
            closure.pool(),
            Err(ResolveError::Reflection(ReflectionFailure::ImportCycle(_)))
        ));
    }
}
