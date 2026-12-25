//! What a server's schema may cost this side. A server on 127.0.0.1 answers reflection with
//! files that are small and ask for a lot. Memory is this process's live heap, the server's
//! share included, counted by the allocator, so these tests run one at a time.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use grpc_kind_trial::{Class, Grant, GrpcBinding, ReflectionFailure, ResolveError};
use openbindings::validate_document;
use prost::Message as _;
use prost_types::{
    DescriptorProto, FileDescriptorProto, MethodDescriptorProto, ServiceDescriptorProto,
};
use tokio::{net::TcpListener, sync::Mutex, time::sleep};
use tokio_stream::{Stream, StreamExt as _, wrappers::TcpListenerStream};
use tonic::{Request, Response, Status, Streaming, transport::Server};
use tonic_reflection::pb::v1::{
    FileDescriptorResponse, ServerReflectionRequest, ServerReflectionResponse,
    server_reflection_response::MessageResponse,
    server_reflection_server::{ServerReflection, ServerReflectionServer},
};

#[path = "text/hostile.rs"]
mod hostile;

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALONE: Mutex<()> = Mutex::const_new(());

// SAFETY: every call goes to the system allocator unchanged; only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static HEAP: Counting = Counting;

const MIB: usize = 1 << 20;
/// For what is refused: the answer in the buffers on both sides, and little more.
const SMALL: usize = 64 * MIB;
/// The deadline of a resolution that nothing here should reach.
const LONG: Duration = Duration::from_secs(120);
const LOCATION_ONLY: &str = include_str!("fixtures/stock.reflect.obi.json");

/// Answers every question with the same files.
struct Always(Vec<Vec<u8>>);

#[tonic::async_trait]
impl ServerReflection for Always {
    type ServerReflectionInfoStream =
        Pin<Box<dyn Stream<Item = Result<ServerReflectionResponse, Status>> + Send>>;

    async fn server_reflection_info(
        &self,
        request: Request<Streaming<ServerReflectionRequest>>,
    ) -> Result<Response<Self::ServerReflectionInfoStream>, Status> {
        let files = self.0.clone();
        let answers = request.into_inner().map(move |asked| {
            asked.map(|_| ServerReflectionResponse {
                message_response: Some(MessageResponse::FileDescriptorResponse(
                    FileDescriptorResponse {
                        file_descriptor_proto: files.clone(),
                    },
                )),
                ..ServerReflectionResponse::default()
            })
        });
        Ok(Response::new(Box::pin(answers)))
    }
}

/// `local.b1.Stock/Lookup`, resolved from a server that gives `files`, and how long it took.
async fn resolved(
    files: &[FileDescriptorProto],
    deadline: Duration,
) -> (Result<GrpcBinding, ResolveError>, Duration) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let files = files.iter().map(|file| file.encode_to_vec()).collect();
    let server = Server::builder().add_service(ServerReflectionServer::new(Always(files)));
    let server = tokio::spawn(server.serve_with_incoming(TcpListenerStream::new(listener)));
    let text = LOCATION_ONLY.replace("PORT", &addr.port().to_string());
    let document = validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI");
    let binding = document.binding("lookup.rpc").expect("the binding");
    let grant = Grant::new(addr, deadline)
        .expect("grant")
        .authorize_reflection();
    let begun = Instant::now();
    let resolved = GrpcBinding::resolve_reflecting(&binding, &grant).await;
    let took = begun.elapsed();
    server.abort();
    (resolved, took)
}

/// The refusal, and the most memory it took.
async fn refused(files: &[FileDescriptorProto]) -> (ResolveError, usize) {
    let live = LIVE.load(Ordering::Relaxed);
    PEAK.store(live, Ordering::Relaxed);
    let error = resolved(files, LONG).await.0.expect_err("refused");
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(live);
    println!("MEASURED {} KiB of heap: {error}", peak / 1024);
    (error, peak)
}

fn message(name: String) -> DescriptorProto {
    DescriptorProto {
        name: Some(name),
        ..DescriptorProto::default()
    }
}

/// `local.b1.Stock/Lookup` and `more` messages.
fn stock(more: impl IntoIterator<Item = DescriptorProto>) -> FileDescriptorProto {
    let lookup = MethodDescriptorProto {
        name: Some("Lookup".into()),
        input_type: Some(".local.b1.Item".into()),
        output_type: Some(".local.b1.Item".into()),
        ..MethodDescriptorProto::default()
    };
    FileDescriptorProto {
        name: Some("stock.proto".into()),
        package: Some("local.b1".into()),
        syntax: Some("proto3".into()),
        message_type: [message("Item".into())].into_iter().chain(more).collect(),
        service: vec![ServiceDescriptorProto {
            name: Some("Stock".into()),
            method: vec![lookup],
            ..ServiceDescriptorProto::default()
        }],
        ..FileDescriptorProto::default()
    }
}

fn numbered(count: usize) -> FileDescriptorProto {
    stock((0..count).map(|number| message(format!("M{number:x}"))))
}

/// Each full name repeats the package, so 100 KB can ask for hundreds of megabytes.
#[tokio::test]
async fn names_that_repeat_a_long_package_are_refused_before_they_are_made() {
    let _alone = ALONE.lock().await;
    let mut file = stock([]);
    file.package = Some("p".repeat(60_000));
    file.service = (0..5_000)
        .map(|number| ServiceDescriptorProto {
            name: Some(format!("S{number}")),
            ..ServiceDescriptorProto::default()
        })
        .collect();
    let (error, peak) = refused(&[file]).await;
    assert_eq!(error.class(), Some(Class::NotSupported), "{error}");
    assert!(peak < SMALL, "{} MiB of heap", peak / MIB);
}

/// A message without a member is a few bytes on the wire and some hundreds in a schema.
#[tokio::test]
async fn more_declarations_than_a_schema_has_are_refused_before_they_are_read() {
    let _alone = ALONE.lock().await;
    let (error, peak) = refused(&[numbered(400_000)]).await;
    assert_eq!(error.class(), Some(Class::NotSupported), "{error}");
    assert!(peak < SMALL, "{} MiB of heap", peak / MIB);
}

/// Building the schema is one long piece of work. The deadline does not wait for it, and
/// neither does anything else that runs on the caller's thread.
#[tokio::test]
async fn a_schema_that_takes_too_long_to_build_ends_at_the_deadline() {
    let _alone = ALONE.lock().await;
    let file = [numbered(60_000)];
    let (mut held, mut last) = (Duration::ZERO, Instant::now());
    let watch = async {
        loop {
            sleep(Duration::from_millis(5)).await;
            held = held.max(last.elapsed());
            last = Instant::now();
        }
    };
    let (resolution, whole) = tokio::select! {
        done = resolved(&file, LONG) => done,
        () = watch => unreachable!("it goes on"),
    };
    // The thread may have been held to the very end.
    held = held.max(last.elapsed());
    resolution.expect("a schema");
    println!("MEASURED {whole:?}, of which the thread was held {held:?} at once");
    assert!(held < whole / 2, "{held:?} of {whole:?}");

    let (resolution, took) = resolved(&file, whole / 2).await;
    let elapsed = ResolveError::Reflection(ReflectionFailure::DeadlineElapsed);
    assert_eq!(resolution.expect_err("too late"), elapsed);
    assert!(took < whole * 3 / 4, "{took:?} of {whole:?}");
    // The building goes on for a while. What it takes is not the next test's.
    sleep(whole).await;
}

/// A server chooses the names in its files, and they stand in the errors about them.
#[tokio::test]
async fn a_name_from_a_server_is_escaped_and_cut_in_an_error() {
    let _alone = ALONE.lock().await;
    let name = format!("\u{1b}[31mred\u{202e}{}", "x".repeat(100_000));
    let twice = stock([message(name.clone()), message(name.clone())]);
    let mut one = stock([]);
    one.name = Some(name.clone());
    let mut other = one.clone();
    other.package = Some("other".into());
    let mut cycle = [one.clone(), stock([])];
    cycle[0].service.clear();
    cycle[0].message_type.clear();
    cycle[0].dependency = vec!["stock.proto".into()];
    cycle[1].dependency = vec![name];
    for files in [&[twice][..], &[one, other], &cycle] {
        let said = resolved(files, LONG)
            .await
            .0
            .expect_err("a defect")
            .to_string();
        assert!(!said.contains(['\u{1b}', '\u{202e}']), "acts on a terminal");
        assert!(said.contains(r"\u{1b}[31mred"), "{}", &said[..200]);
        assert!(said.len() < 1500, "{} bytes", said.len());
    }
}

/// `.proto` text that asks for much, a tenth as long as it may be. Two of them are nothing but
/// names that are formed again and again.
#[tokio::test]
async fn a_text_that_asks_for_much_is_read_or_refused_in_little_memory_and_time() {
    let _alone = ALONE.lock().await;
    for (name, text) in hostile::texts(100_000) {
        // ASCII, so Rust's quoted form is JSON's.
        let document = LOCATION_ONLY.replace(":PORT\"", &format!(":1\", \"content\": {text:?}"));
        let document = validate_document(document.as_bytes())
            .expect("supported version")
            .conformant()
            .expect("a conformant OBI");
        let binding = document.binding("lookup.rpc").expect("the binding");
        let live = LIVE.load(Ordering::Relaxed);
        PEAK.store(live, Ordering::Relaxed);
        let begun = Instant::now();
        let error = GrpcBinding::resolve(&binding).expect_err("no such method");
        let took = begun.elapsed();
        let peak = PEAK.load(Ordering::Relaxed).saturating_sub(live) / MIB;
        let said = error.to_string();
        assert!(said.len() < 1500, "{name}: {} bytes", said.len());
        println!("MEASURED {name}: {took:?}, {peak} MiB of heap, {said:.100}");
        assert!(peak < 128, "{name}: {peak} MiB of heap");
        assert!(took < Duration::from_secs(10), "{name}: {took:?}");
        if name.starts_with("long") {
            assert_ne!(error.class(), Some(Class::Unusable), "{name}: {error}");
        }
    }
}
