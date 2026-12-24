//! Many small messages, each in an HTTP/2 frame of its own, for a caller that stands still.
//! h2 0.4.21 counts what waiting frames cost beyond their bytes: 256 less its size for each
//! one below 256 bytes. The most it lets wait is half the connection's receive window, which
//! hyper opens at 5 MiB, so 2621440 bytes, or some 10600 messages of 9 bytes with their
//! prefix. One more, and h2 closes the connection with ENHANCE_YOUR_CALM, long before the
//! stream's window is full. The first test shows it with tonic's own client and server alone.
//! Loopback 127.0.0.1 only.
use std::{error::Error, net::SocketAddr, pin::Pin, time::Duration};

use grpc_kind_trial::{Event, Failure, Grant, GrpcBinding, Interaction, NoStatus};
use openbindings::{JsonValue, validate_document};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};
use tokio_stream::{Stream, StreamExt as _, wrappers::TcpListenerStream};
use tonic::{
    Request, Response, Status, Streaming,
    client::Grpc,
    codegen::http::uri::PathAndQuery,
    transport::{Endpoint, Server},
};
use tonic_prost::ProstCodec;

mod pb {
    tonic::include_proto!("local.b1");
}
use pb::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
/// Three times what may wait.
const MANY: i32 = 30_000;
const STILL: Duration = Duration::from_millis(1500);
const PATIENCE: Duration = Duration::from_secs(30);

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

/// Watch gives the counts 1 to [`MANY`]. A pause after each keeps tonic from putting several
/// in one frame.
struct Counting;

#[tonic::async_trait]
impl Stock for Counting {
    async fn lookup(&self, _: Request<Item>) -> Result<Response<StockLevel>, Status> {
        Err(Status::unimplemented("not here"))
    }

    type WatchStream = Replies<StockLevel>;

    async fn watch(&self, _: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        let levels = tokio_stream::iter(1..=MANY).then(|count| async move {
            tokio::task::yield_now().await;
            Ok(StockLevel { count })
        });
        Ok(Response::new(Box::pin(levels)))
    }

    async fn collect(&self, _: Request<Streaming<Note>>) -> Result<Response<StockLevel>, Status> {
        Err(Status::unimplemented("not here"))
    }

    type ExchangeStream = Replies<Note>;

    async fn exchange(
        &self,
        _: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        Err(Status::unimplemented("not here"))
    }
}

async fn serve() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(
        Server::builder()
            .add_service(StockServer::new(Counting))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    addr
}

/// Watch through tonic's own channel. The caller takes one value, stands still for `still`
/// and takes the rest: how many came in order, and the end.
async fn plain(window: Option<u32>, still: Duration) -> (i32, Result<(), Status>) {
    let addr = serve().await;
    let channel = Endpoint::from_shared(format!("http://{addr}"))
        .expect("authority")
        .initial_connection_window_size(window)
        .connect_lazy();
    let mut grpc = Grpc::new(channel);
    grpc.ready().await.expect("ready");
    let path = PathAndQuery::from_static("/local.b1.Stock/Watch");
    let codec = ProstCodec::<Item, StockLevel>::default();
    let answer = grpc.server_streaming(Request::new(Item::default()), path, codec);
    let mut levels = answer.await.expect("an answer").into_inner();
    let mut taken = 0;
    loop {
        match timeout(PATIENCE, levels.message()).await.expect("in time") {
            Ok(Some(level)) => {
                taken += 1;
                assert_eq!(level.count, taken);
            }
            Ok(None) => return (taken, Ok(())),
            Err(status) => return (taken, Err(status)),
        }
        if taken == 1 {
            sleep(still).await;
        }
    }
}

/// The HTTP/2 error among the causes of `status`.
fn cause(status: &Status) -> Option<&h2::Error> {
    let mut cause = status.source();
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref() {
            return Some(error);
        }
        cause = error.source();
    }
    None
}

/// No part of the adapter is involved. If this fails after an update of h2 or hyper, the
/// limit has moved, and what the adapter says of it needs another look.
#[tokio::test]
async fn tonic_alone_loses_the_call_of_a_caller_that_stands_still() {
    let (taken, ended) = plain(None, STILL).await;
    println!("tonic alone, still: {taken} values, {ended:?}");
    let status = ended.expect_err("h2 lets no more wait");
    let error = cause(&status).expect("an HTTP/2 error");
    assert_eq!(error.reason(), Some(h2::Reason::ENHANCE_YOUR_CALM));
    assert!(error.is_library(), "not the server's: {error:?}");
    assert!(taken < MANY);

    // The limit follows the connection's window, although not one byte more may wait: that
    // is up to the stream's window.
    let (taken, ended) = plain(Some(64 * 1024 * 1024), STILL).await;
    println!("tonic alone, still, a wider connection: {taken} values, {ended:?}");
    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(taken, MANY);
}

/// The adapter's caller learns why, after every value that had come. It never looks like a
/// short answer that is complete, nor like the server's doing.
#[tokio::test]
async fn the_adapter_says_why_such_a_call_is_lost() {
    let addr = serve().await;
    let text = EMBEDDED.replace("PORT", &addr.port().to_string());
    let document = (validate_document(text.as_bytes()).expect("supported version"))
        .conformant()
        .expect("a conformant OBI");
    let binding =
        GrpcBinding::resolve(&document.binding("watch.rpc").expect("binding")).expect("resolves");
    let grant = Grant::new(addr, PATIENCE).expect("grant");
    let Interaction::ServerStreaming(call) = binding.authorize(&grant).expect("authorized") else {
        panic!("Watch is server streaming");
    };
    let input = JsonValue::parse(r#"{"sku":"tea"}"#).expect("test JSON");
    let mut outputs = call.start(Some(&input)).expect("dispatched");
    let mut taken = 0;
    let end = loop {
        match timeout(PATIENCE, outputs.next()).await.expect("in time") {
            Event::Output(value) => {
                taken += 1;
                assert_eq!(value.text(), format!(r#"{{"count":{taken}}}"#));
            }
            end => break end,
        }
        if taken == 1 {
            sleep(STILL).await;
        }
    };
    println!("the adapter, still: {taken} values, {end:?}");
    assert!(
        matches!(end, Event::Failed(Failure::NoStatus(NoStatus::SmallFrames))),
        "{end:?}"
    );
    assert!((1..MANY).contains(&taken));
}
