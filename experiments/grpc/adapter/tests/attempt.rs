//! Two independent deadlines (reflection's from its first poll, then the bound call's
//! from its dispatch) against one shared attempt deadline, on one synthetic loopback
//! server at 127.0.0.1. The reference here is the two-step path, `resolve_reflecting`
//! then `authorize`; the attempt is `GrpcBinding::attempt`. Reflection answers after a
//! scripted delay, and every application call records the `grpc-timeout` it carried.
//!
//! Timing: the reference sends the grant's span, so its call timeout is asserted
//! exactly. Every upper bound on an attempt's call follows from tokio sleeps never
//! ending early, with `ROUNDING` covering only the header's unit. The single lower
//! bound leaves a second of slack.
//!
//! Expiry versus a peer's `CANCELLED`: a peer either holds its response headers past
//! every deadline here, or cancels at once with the message tonic gives its own timer.
//! Only typed provenance tells the two apart; code and message are identical.
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use grpc_kind_trial::{
    Event, Failure, Grant, GrpcBinding, Interaction, LocalFailure, Outputs, ReflectionFailure,
    ReflectionVersion, Refusal, ResolveError,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use prost::Message as _;
use tokio::{
    net::TcpListener,
    time::{Instant, sleep},
};
use tokio_stream::{Stream, wrappers::TcpListenerStream};
use tonic::{
    Code, Request, Response, Status, Streaming, TimeoutExpired,
    client::Grpc,
    codegen::http::uri::PathAndQuery,
    metadata::MetadataMap,
    transport::{Endpoint, Server},
};
use tonic_prost::ProstCodec;

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
const LOCATION_ONLY: &str = include_str!("fixtures/stock.reflect.obi.json");
/// Allowance for `grpc-timeout`'s unit rounding only, never for scheduling.
const ROUNDING: Duration = Duration::from_millis(1);
/// What connecting may take from a whole deadline before the RPC is sent.
const CONNECTING: Duration = Duration::from_millis(900);
/// How tonic words `CANCELLED` for its own client timer. A synthetic peer sends it too.
const PEER_MESSAGE: &str = "Timeout expired";
/// Longer than every deadline here. Never waited for: the client gives up first.
const HOLD: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Probes

/// The `grpc-timeout` each RPC carried, in arrival order.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<Option<Duration>>>>);

impl Log {
    fn record(&self, metadata: &MetadataMap) {
        let timeout = metadata
            .get("grpc-timeout")
            .map(|value| grpc_timeout(value.to_str().expect("an ASCII grpc-timeout")));
        self.0.lock().unwrap().push(timeout);
    }
    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    /// The `grpc-timeout` the `index`th RPC carried.
    fn timeout(&self, index: usize) -> Duration {
        self.0.lock().unwrap()[index].expect("grpc-timeout rode with the RPC")
    }
}

/// `TimeoutValue TimeoutUnit`, as the gRPC HTTP/2 protocol writes it.
fn grpc_timeout(text: &str) -> Duration {
    let (value, unit) = text.split_at(text.len() - 1);
    let value: u64 = value.parse().expect("grpc-timeout digits");
    match unit {
        "H" => Duration::from_secs(value * 3600),
        "M" => Duration::from_secs(value * 60),
        "S" => Duration::from_secs(value),
        "m" => Duration::from_millis(value),
        "u" => Duration::from_micros(value),
        "n" => Duration::from_nanos(value),
        other => panic!("grpc-timeout unit {other:?}"),
    }
}

/// Whether tonic's own client timer raised `status`: a [`TimeoutExpired`] in its
/// source chain. Read through tonic's public API only, as the adapter reads it.
fn raised_by_tonics_timer(status: &Status) -> bool {
    let mut source = std::error::Error::source(status);
    while let Some(error) = source {
        if error.is::<TimeoutExpired>() {
            return true;
        }
        source = error.source();
    }
    false
}

// ---------------------------------------------------------------------------
// Synthetic server: the stock service, plus delayed reflection on the same address

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

struct StockService {
    calls: Log,
}

#[tonic::async_trait]
impl Stock for StockService {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        self.calls.record(request.metadata());
        match request.into_inner().sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            // Response headers held past every deadline here.
            "held" => {
                sleep(HOLD).await;
                Ok(Response::new(StockLevel { count: 7 }))
            }
            // The peer's own CANCELLED, at once, worded as tonic words its timer.
            "cancelled" => Err(Status::cancelled(PEER_MESSAGE)),
            _ => Err(Status::not_found("unknown sku")),
        }
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        self.calls.record(request.metadata());
        Err(Status::unimplemented("not used here"))
    }

    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        self.calls.record(request.metadata());
        let mut notes = request.into_inner();
        let mut count = 0;
        while notes.message().await?.is_some() {
            count += 1;
        }
        Ok(Response::new(StockLevel { count }))
    }

    type ExchangeStream = Replies<Note>;

    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        self.calls.record(request.metadata());
        Err(Status::unimplemented("not used here"))
    }
}

/// How one reflection version behaves. A delay runs before the stream's response
/// headers, so the client spends it waiting to open the stream.
#[derive(Clone, Copy)]
enum Version {
    /// Not registered: the router answers `UNIMPLEMENTED` at once.
    Absent,
    /// `UNIMPLEMENTED` after the delay.
    Unimplemented(Duration),
    /// The peer's own `CANCELLED` at once, worded as tonic words its timer.
    Cancelled,
    /// After the delay, every request is answered with the whole provided set.
    Serve(Duration),
}

/// One delayed reflection service per protocol version. The two differ only in package.
macro_rules! delayed_reflection {
    ($module:ident, $($pb:ident)::+) => {
        mod $module {
            use std::time::Duration;

            use tokio_stream::StreamExt as _;
            use tonic::{Request, Response, Status, Streaming};
            use $($pb)::+::{
                FileDescriptorResponse, ServerReflectionRequest, ServerReflectionResponse,
                server_reflection_response::MessageResponse,
                server_reflection_server::{ServerReflection, ServerReflectionServer},
            };

            use super::{Log, PEER_MESSAGE, Replies, Version};

            pub(super) struct Delayed {
                delay: Duration,
                /// The stream's status after the delay, or `None` to serve.
                refusal: Option<Status>,
                files: Vec<Vec<u8>>,
                streams: Log,
            }

            #[tonic::async_trait]
            impl ServerReflection for Delayed {
                type ServerReflectionInfoStream = Replies<ServerReflectionResponse>;

                async fn server_reflection_info(
                    &self,
                    request: Request<Streaming<ServerReflectionRequest>>,
                ) -> Result<Response<Self::ServerReflectionInfoStream>, Status> {
                    self.streams.record(request.metadata());
                    tokio::time::sleep(self.delay).await;
                    if let Some(status) = &self.refusal {
                        return Err(status.clone());
                    }
                    let files = self.files.clone();
                    let answers = request.into_inner().map(move |asked| {
                        asked.map(|_| ServerReflectionResponse {
                            valid_host: String::new(),
                            original_request: None,
                            message_response: Some(MessageResponse::FileDescriptorResponse(
                                FileDescriptorResponse { file_descriptor_proto: files.clone() },
                            )),
                        })
                    });
                    Ok(Response::new(Box::pin(answers)))
                }
            }

            /// `None` for an absent version, which the router then answers itself.
            pub(super) fn service(
                version: Version,
                files: Vec<Vec<u8>>,
                streams: Log,
            ) -> Option<ServerReflectionServer<Delayed>> {
                let (delay, refusal) = match version {
                    Version::Absent => return None,
                    Version::Unimplemented(delay) => (delay, Some(Status::unimplemented("synthetic"))),
                    Version::Cancelled => (Duration::ZERO, Some(Status::cancelled(PEER_MESSAGE))),
                    Version::Serve(delay) => (delay, None),
                };
                Some(ServerReflectionServer::new(Delayed { delay, refusal, files, streams }))
            }
        }
    };
}

delayed_reflection!(reflect_v1, tonic_reflection::pb::v1);
delayed_reflection!(reflect_v1alpha, tonic_reflection::pb::v1alpha);

struct Loopback {
    addr: SocketAddr,
    calls: Log,
    v1: Log,
    v1alpha: Log,
}

impl Loopback {
    async fn start(v1: Version, v1alpha: Version) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let addr = listener.local_addr().expect("listener address");
        let server = Self {
            addr,
            calls: Log::default(),
            v1: Log::default(),
            v1alpha: Log::default(),
        };
        let files = provided_files();
        tokio::spawn(
            Server::builder()
                .add_service(StockServer::new(StockService {
                    calls: server.calls.clone(),
                }))
                .add_optional_service(reflect_v1::service(v1, files.clone(), server.v1.clone()))
                .add_optional_service(reflect_v1alpha::service(
                    v1alpha,
                    files,
                    server.v1alpha.clone(),
                ))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        server
    }

    /// Reflection streams opened, per version.
    fn streams(&self) -> (usize, usize) {
        (self.v1.count(), self.v1alpha.count())
    }

    fn location_only(&self) -> ConformantDocument {
        document(LOCATION_ONLY, self.addr.port())
    }

    fn embedded(&self) -> ConformantDocument {
        document(EMBEDDED, self.addr.port())
    }
}

/// The descriptor set the embedded fixture carries, read back through the adapter.
fn provided_files() -> Vec<Vec<u8>> {
    let fixture = document(EMBEDDED, 1);
    let binding = GrpcBinding::resolve(&fixture.binding("lookup.rpc").expect("binding key"))
        .expect("resolves");
    (binding.method().input().parent_pool().files())
        .map(|file| file.file_descriptor_proto().encode_to_vec())
        .collect()
}

// ---------------------------------------------------------------------------
// Documents, grants and invocations

/// `fixture` with its location pointed at `port`.
fn document(fixture: &str, port: u16) -> ConformantDocument {
    validate_document(fixture.replace("PORT", &port.to_string()).as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

/// A grant that also authorizes reflection, with no metadata.
fn consent(addr: SocketAddr, deadline: Duration) -> Grant {
    Grant::new(addr, deadline)
        .expect("loopback grant")
        .authorize_reflection()
}

/// The reference's first step: reflection under its own budget.
async fn reflect(
    document: &ConformantDocument,
    key: &str,
    grant: &Grant,
) -> Result<GrpcBinding, ResolveError> {
    let pending =
        GrpcBinding::resolve_reflecting(&document.binding(key).expect("binding key"), grant);
    pending.await
}

async fn attempt(
    document: &ConformantDocument,
    key: &str,
    grant: &Grant,
) -> Result<(GrpcBinding, Interaction), ResolveError> {
    let pending = GrpcBinding::attempt(&document.binding(key).expect("binding key"), grant);
    pending.await
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

/// One `Lookup` of `tea` through `interaction`, to its terminal event.
async fn lookup(interaction: Interaction) -> Event {
    lookup_sku(interaction, "tea").await
}

/// One `Lookup` of `sku` through `interaction`, to its terminal event.
async fn lookup_sku(interaction: Interaction, sku: &str) -> Event {
    let Interaction::Unary(call) = interaction else {
        panic!("Lookup is unary");
    };
    terminal(
        call.start(Some(&json(&format!(r#"{{"sku":"{sku}"}}"#))))
            .expect("dispatched"),
    )
    .await
}

/// One `Lookup` of `sku` straight through tonic, with `timeout` as `grpc-timeout` and no
/// other timer: tonic's channel alone enforces it.
async fn raw_lookup(addr: SocketAddr, sku: &str, timeout: Duration) -> Status {
    let channel = Endpoint::from_shared(format!("http://{addr}"))
        .expect("authority")
        .connect_lazy();
    let mut grpc = Grpc::new(channel);
    grpc.ready().await.expect("ready");
    let mut request = Request::new(Item {
        sku: sku.to_owned(),
    });
    request.set_timeout(timeout);
    let path = PathAndQuery::from_static("/local.b1.Stock/Lookup");
    let codec = ProstCodec::<Item, StockLevel>::default();
    grpc.unary(request, path, codec).await.expect_err("not OK")
}

async fn terminal(mut outputs: Outputs) -> Event {
    loop {
        let event = outputs.next().await;
        if !matches!(event, Event::Output(_)) {
            return event;
        }
    }
}

/// Whether `sent` is all of `deadline` but the time spent connecting.
fn whole(sent: Duration, deadline: Duration) -> bool {
    sent <= deadline && sent > deadline - CONNECTING
}

fn completed(event: &Event) -> bool {
    matches!(event, Event::Completed)
}

/// The deadline passed before the call was opened.
fn refused_late(event: &Event) -> bool {
    matches!(
        event,
        Event::Failed(Failure::Refused(Refusal::DeadlineElapsed))
    )
}

fn deadline_elapsed(event: &Event) -> bool {
    matches!(
        event,
        Event::Failed(Failure::Local(LocalFailure::DeadlineElapsed))
    )
}

fn peer_cancelled(event: &Event) -> bool {
    matches!(
        event,
        Event::Failed(Failure::Status {
            code: Code::Cancelled,
            ..
        })
    )
}

// ---------------------------------------------------------------------------
// The comparison

#[tokio::test]
async fn reflection_time_is_charged_to_the_call_only_under_an_attempt() {
    const DEADLINE: Duration = Duration::from_secs(4);
    const REFLECTION: Duration = Duration::from_secs(1);
    let server = Loopback::start(Version::Serve(REFLECTION), Version::Absent).await;
    let (document, grant) = (server.location_only(), consent(server.addr, DEADLINE));

    // Reference: reflection spends its own budget, then the call gets a whole one.
    let reflected = reflect(&document, "lookup.rpc", &grant)
        .await
        .expect("reflected");
    let outcome = lookup(reflected.authorize(&grant).expect("authorized")).await;
    assert!(completed(&outcome), "{outcome:?}");
    assert!(whole(server.calls.timeout(0), DEADLINE));

    // Attempt: the call gets only what reflection left.
    let (_, call) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    let outcome = lookup(call).await;
    assert!(completed(&outcome), "{outcome:?}");
    let left = server.calls.timeout(1);
    assert!(left <= DEADLINE - REFLECTION + ROUNDING, "{left:?}");
    assert_eq!((server.streams(), server.calls.count()), ((2, 0), 2));
}

#[tokio::test]
async fn a_fallback_spends_the_same_budget_and_never_renews_it() {
    const SHORT: Duration = Duration::from_secs(2);
    const DEADLINE: Duration = Duration::from_secs(4);
    const STEP: Duration = Duration::from_millis(500);
    // v1 refuses after 1 s, then v1alpha answers after 1.5 s more. Either one alone
    // would fit in SHORT; both together do not.
    let server = Loopback::start(
        Version::Unimplemented(Duration::from_secs(1)),
        Version::Serve(Duration::from_millis(1500)),
    )
    .await;
    let (document, grant) = (server.location_only(), consent(server.addr, SHORT));
    let expired = ResolveError::Reflection(ReflectionFailure::DeadlineElapsed);
    // Inside reflection the two models already agree: one budget across both versions.
    assert_eq!(
        reflect(&document, "lookup.rpc", &grant)
            .await
            .expect_err("expired"),
        expired
    );
    assert_eq!(
        attempt(&document, "lookup.rpc", &grant)
            .await
            .expect_err("expired"),
        expired
    );
    assert_eq!((server.streams(), server.calls.count()), ((2, 2), 0));

    // After reflection they differ: the reference renews the budget for the call, and
    // the attempt does not.
    let server = Loopback::start(Version::Unimplemented(STEP), Version::Serve(STEP)).await;
    let (document, grant) = (server.location_only(), consent(server.addr, DEADLINE));
    let reflected = reflect(&document, "lookup.rpc", &grant)
        .await
        .expect("reflected");
    let outcome = lookup(reflected.authorize(&grant).expect("authorized")).await;
    assert!(completed(&outcome), "{outcome:?}");
    assert!(whole(server.calls.timeout(0), DEADLINE));
    let (_, call) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    let outcome = lookup(call).await;
    assert!(completed(&outcome), "{outcome:?}");
    let left = server.calls.timeout(1);
    assert!(left <= DEADLINE - 2 * STEP + ROUNDING, "{left:?}");
    assert_eq!((server.streams(), server.calls.count()), ((2, 2), 2));
}

#[tokio::test]
async fn a_spent_attempt_is_never_dispatched_and_never_extended() {
    const DEADLINE: Duration = Duration::from_secs(2);
    let server = Loopback::start(Version::Serve(Duration::ZERO), Version::Absent).await;
    let (document, grant) = (server.location_only(), consent(server.addr, DEADLINE));
    let (reflected, lookup_call) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    let (_, collect_call) = attempt(&document, "collect.rpc", &grant)
        .await
        .expect("attempted");
    // This ends no earlier than either attempt's instant.
    sleep(DEADLINE).await;
    let outcome = lookup(lookup_call).await;
    assert!(refused_late(&outcome), "{outcome:?}");
    // Lazy dispatch at the first input draws on the same instant: waiting for input counts.
    let Interaction::ClientStreaming(call) = collect_call else {
        panic!("Collect is client-streaming");
    };
    let (mut inputs, outputs) = call.start();
    inputs.send(&json(r#"{"text":"a"}"#)).await.expect("queued");
    inputs.close().expect("closed");
    let outcome = terminal(outputs).await;
    assert!(refused_late(&outcome), "{outcome:?}");
    assert_eq!(server.calls.count(), 0, "neither call was dispatched");

    // Authorizing the same binding again is another invocation, with a whole deadline from dispatch.
    let outcome = lookup(reflected.authorize(&grant).expect("authorized")).await;
    assert!(completed(&outcome), "{outcome:?}");
    assert_eq!(server.calls.count(), 1);
    assert!(whole(server.calls.timeout(0), DEADLINE));
}

/// A host that resolves and authorizes separately bounds both with one instant, whatever
/// the grant's own deadline is (GRPC-P-58).
#[tokio::test]
async fn one_instant_bounds_a_separate_resolution_and_call() {
    const REFLECTION: Duration = Duration::from_millis(500);
    const SPAN: Duration = Duration::from_secs(3);
    let server = Loopback::start(Version::Serve(REFLECTION), Version::Absent).await;
    let (document, grant) = (
        server.location_only(),
        consent(server.addr, Duration::from_secs(60)),
    );
    let binding = document.binding("lookup.rpc").expect("binding key");

    let deadline = Instant::now() + SPAN;
    let resolved = GrpcBinding::resolve_reflecting_until(&binding, &grant, deadline)
        .await
        .expect("reflected");
    let call = resolved.authorize_until(&grant, deadline);
    let outcome = lookup(call.expect("authorized")).await;
    assert!(completed(&outcome), "{outcome:?}");
    let left = server.calls.timeout(0);
    assert!(left <= SPAN - REFLECTION + ROUNDING, "{left:?}");

    // Once it has passed, the call is refused unsent.
    let spent = resolved.authorize_until(&grant, Instant::now());
    let outcome = lookup(spent.expect("authorized")).await;
    assert!(refused_late(&outcome), "{outcome:?}");
    assert_eq!(server.calls.count(), 1);

    // It bounds reflection as well.
    let soon = Instant::now() + REFLECTION / 2;
    let late = GrpcBinding::resolve_reflecting_until(&binding, &grant, soon).await;
    assert_eq!(
        late.expect_err("expired"),
        ResolveError::Reflection(ReflectionFailure::DeadlineElapsed)
    );
}

#[tokio::test]
async fn each_attempt_starts_its_own_instant_at_its_first_poll() {
    const DEADLINE: Duration = Duration::from_secs(6);
    const REFLECTION: Duration = Duration::from_millis(500);
    const GAP: Duration = Duration::from_secs(3);
    let server = Loopback::start(Version::Serve(REFLECTION), Version::Absent).await;
    let (document, grant) = (server.location_only(), consent(server.addr, DEADLINE));
    let (_, first) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    // Prepared now, polled only after the gap. The grant is read here; the clock starts later.
    let pending = GrpcBinding::attempt(
        &document.binding("lookup.rpc").expect("binding key"),
        &grant,
    );
    sleep(GAP).await;
    let (_, second) = pending.await.expect("attempted");
    let outcome = lookup(second).await;
    assert!(completed(&outcome), "{outcome:?}");
    let outcome = lookup(first).await;
    assert!(completed(&outcome), "{outcome:?}");
    // Second: charged with its own reflection only, not the gap or the first attempt.
    let left = server.calls.timeout(0);
    assert!(
        left > DEADLINE - REFLECTION - Duration::from_secs(1),
        "{left:?}"
    );
    // First: its own reflection, the gap and the second reflection all elapsed against it.
    let left = server.calls.timeout(1);
    assert!(
        left <= DEADLINE - (REFLECTION + GAP + REFLECTION) + ROUNDING,
        "{left:?}"
    );
    assert_eq!((server.streams(), server.calls.count()), ((2, 0), 2));
}

#[tokio::test]
async fn supplied_content_and_consent_checks_stay_as_in_the_reference() {
    const DEADLINE: Duration = Duration::from_secs(4);
    let server = Loopback::start(Version::Serve(Duration::ZERO), Version::Absent).await;
    // Content present: no reflection consent is needed, and none is consulted.
    let plain = Grant::new(server.addr, DEADLINE).expect("loopback grant");
    let (binding, call) = attempt(&server.embedded(), "lookup.rpc", &plain)
        .await
        .expect("attempted");
    assert_eq!(binding.path(), "/local.b1.Stock/Lookup");
    let outcome = lookup(call).await;
    assert!(completed(&outcome), "{outcome:?}");
    // The grant's span: counted from dispatch, as `authorize` counts it.
    assert!(whole(server.calls.timeout(0), DEADLINE));
    // The call's own destination check refuses before anything is dialed.
    let elsewhere = SocketAddr::from(([127, 0, 0, 1], server.addr.port().wrapping_add(1)));
    let elsewhere = Grant::new(elsewhere, DEADLINE).expect("loopback grant");
    let refused = attempt(&server.embedded(), "lookup.rpc", &elsewhere)
        .await
        .expect_err("refused");
    assert!(
        matches!(
            refused,
            ResolveError::Refused(Refusal::DestinationMismatch { .. })
        ),
        "{refused}"
    );
    // Location-only: without separate consent, nothing is dialed.
    let refused = attempt(&server.location_only(), "lookup.rpc", &plain)
        .await
        .expect_err("refused");
    assert!(
        matches!(refused, ResolveError::ReflectionNotAuthorized(_)),
        "{refused}"
    );
    assert_eq!((server.streams(), server.calls.count()), ((0, 0), 1));
}

// ---------------------------------------------------------------------------
// Expiry versus a peer's CANCELLED

#[tokio::test]
async fn tonic_tells_its_own_timer_apart_only_by_typed_provenance() {
    const SHORT: Duration = Duration::from_millis(300);
    const DEADLINE: Duration = Duration::from_secs(4);
    let server = Loopback::start(Version::Absent, Version::Absent).await;
    // The peer holds its headers, so tonic's timer for SHORT ends the call, never earlier.
    let started = Instant::now();
    let timer = raw_lookup(server.addr, "held", SHORT).await;
    assert!(started.elapsed() >= SHORT, "{:?}", started.elapsed());
    // The peer cancels at once, well inside its own grpc-timeout.
    let peer = raw_lookup(server.addr, "cancelled", DEADLINE).await;
    // Code and message are identical, so neither can classify; only the source chain does.
    assert_eq!(
        (timer.code(), timer.message()),
        (Code::Cancelled, PEER_MESSAGE)
    );
    assert_eq!(
        (peer.code(), peer.message()),
        (timer.code(), timer.message())
    );
    assert!(raised_by_tonics_timer(&timer), "{timer:?}");
    assert!(!raised_by_tonics_timer(&peer), "{peer:?}");
    assert_eq!(server.calls.count(), 2);
}

#[tokio::test]
async fn held_response_headers_expire_locally_at_both_stages() {
    const DEADLINE: Duration = Duration::from_millis(300);
    // Reflection: v1 holds its headers. tonic's timer for the stream's grpc-timeout and
    // the local instant then fall in one timer tick.
    let server = Loopback::start(Version::Serve(HOLD), Version::Absent).await;
    let (document, grant) = (server.location_only(), consent(server.addr, DEADLINE));
    let expired = ResolveError::Reflection(ReflectionFailure::DeadlineElapsed);
    let started = Instant::now();
    assert_eq!(
        reflect(&document, "lookup.rpc", &grant)
            .await
            .expect_err("expired"),
        expired
    );
    assert_eq!(
        attempt(&document, "lookup.rpc", &grant)
            .await
            .expect_err("expired"),
        expired
    );
    // Each ran out its whole budget in turn.
    assert!(started.elapsed() >= 2 * DEADLINE, "{:?}", started.elapsed());
    assert_eq!((server.streams(), server.calls.count()), ((2, 0), 0));

    // Application: Lookup holds its headers, under both models.
    let server = Loopback::start(Version::Serve(Duration::ZERO), Version::Absent).await;
    let (document, grant) = (server.location_only(), consent(server.addr, DEADLINE));
    let started = Instant::now();
    let reflected = reflect(&document, "lookup.rpc", &grant)
        .await
        .expect("reflected");
    let outcome = lookup_sku(reflected.authorize(&grant).expect("authorized"), "held").await;
    assert!(deadline_elapsed(&outcome), "{outcome:?}");
    let (_, call) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    let outcome = lookup_sku(call, "held").await;
    assert!(deadline_elapsed(&outcome), "{outcome:?}");
    assert!(started.elapsed() >= 2 * DEADLINE, "{:?}", started.elapsed());
    assert_eq!((server.streams(), server.calls.count()), ((2, 0), 2));
}

#[tokio::test]
async fn a_timely_peer_cancelled_with_the_same_message_stays_the_peers() {
    const DEADLINE: Duration = Duration::from_secs(4);
    // Reflection: v1 cancels at once. That is the source's status, not a deadline and
    // not a version signal, so the v1alpha that would serve is never asked.
    let server = Loopback::start(Version::Cancelled, Version::Serve(Duration::ZERO)).await;
    let (document, grant) = (server.location_only(), consent(server.addr, DEADLINE));
    let peer = ResolveError::Reflection(ReflectionFailure::Status {
        version: ReflectionVersion::V1,
        code: Code::Cancelled,
    });
    assert_eq!(
        reflect(&document, "lookup.rpc", &grant)
            .await
            .expect_err("cancelled"),
        peer
    );
    assert_eq!(
        attempt(&document, "lookup.rpc", &grant)
            .await
            .expect_err("cancelled"),
        peer
    );
    assert_eq!((server.streams(), server.calls.count()), ((2, 0), 0));

    // Application: Lookup cancels at once, under both models.
    let server = Loopback::start(Version::Serve(Duration::ZERO), Version::Absent).await;
    let (document, grant) = (server.location_only(), consent(server.addr, DEADLINE));
    let reflected = reflect(&document, "lookup.rpc", &grant)
        .await
        .expect("reflected");
    let outcome = lookup_sku(
        reflected.authorize(&grant).expect("authorized"),
        "cancelled",
    )
    .await;
    assert!(peer_cancelled(&outcome), "{outcome:?}");
    let (_, call) = attempt(&document, "lookup.rpc", &grant)
        .await
        .expect("attempted");
    let outcome = lookup_sku(call, "cancelled").await;
    assert!(peer_cancelled(&outcome), "{outcome:?}");
    assert_eq!((server.streams(), server.calls.count()), ((2, 0), 2));
}
