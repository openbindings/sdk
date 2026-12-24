//! A stock service on 127.0.0.1 with reflection, for trying tools against. It writes
//! its address and then one line for everything it sees: calls with their credential,
//! each message, and how each call's input or output ended.
//!
//! `stock_peer [v1alpha] [silent]`: reflection as v1alpha only, or none.
//!
//! What a sku does: "tea" has 7 and then 8. "slow" gives 1 to 100, one each 50 ms.
//! "burst" gives 1 to 20000 without a pause. "fail" gives 7 and then fails. Anything
//! else is not found. Exchange greets before it reads anything, then echoes each note.
use std::{io::Write as _, pin::Pin, time::Duration};

use prost::Message as _;
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::{
    Stream,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{Request, Response, Status, Streaming, metadata::MetadataMap, transport::Server};
use tonic_reflection::server::Builder;

#[path = "../../adapter/tests/input_end/mod.rs"]
mod input_end;
use input_end::{Telling, reset};

mod b1 {
    include!(concat!(env!("OUT_DIR"), "/local.b1.rs"));
}
use b1::{
    Item, Note, StockLevel,
    stock_server::{Stock, StockServer},
};

type Replies<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send>>;

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}
fn credential(metadata: &MetadataMap) -> String {
    let values = metadata.get_all("authorization").iter();
    let values: Vec<_> = values.map(|v| v.to_str().unwrap_or("?")).collect();
    format!("[{}]", values.join(","))
}

struct Service;

#[tonic::async_trait]
impl Stock for Service {
    async fn lookup(&self, request: Request<Item>) -> Result<Response<StockLevel>, Status> {
        let who = credential(request.metadata());
        let sku = request.into_inner().sku;
        say(&format!("Lookup {who} sku={sku:?}"));
        match sku.as_str() {
            "tea" => Ok(Response::new(StockLevel { count: 7 })),
            _ => Err(Status::not_found(format!("no sku {sku:?} here"))),
        }
    }

    type WatchStream = Replies<StockLevel>;
    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        let who = credential(request.metadata());
        let sku = request.into_inner().sku;
        say(&format!("Watch {who} sku={sku:?}"));
        let (counts, pause, fails) = match sku.as_str() {
            "tea" => (7..=8, 0, false),
            "slow" => (1..=100, 50, false),
            "burst" => (1..=20_000, 0, false),
            "fail" => (7..=7, 0, true),
            _ => return Err(Status::not_found(format!("no sku {sku:?} here"))),
        };
        let (send, receive) = mpsc::channel(1);
        tokio::spawn(async move {
            for count in counts {
                if send.send(Ok(StockLevel { count })).await.is_err() {
                    return say(&format!("Watch stopped by the caller at count={count}"));
                }
                if pause > 0 {
                    tokio::time::sleep(Duration::from_millis(pause)).await;
                }
            }
            if fails {
                let _ = send.send(Err(Status::aborted("the shelf fell over"))).await;
            }
            say("Watch sent everything");
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(receive))))
    }

    async fn collect(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<StockLevel>, Status> {
        say(&format!("Collect {}", credential(request.metadata())));
        let mut notes = request.into_inner();
        let mut count = 0;
        while let Some(note) = heard("Collect", &mut notes).await? {
            say(&format!("Collect note={:?}", note.text));
            count += 1;
        }
        Ok(Response::new(StockLevel { count }))
    }

    type ExchangeStream = Replies<Note>;
    async fn exchange(
        &self,
        request: Request<Streaming<Note>>,
    ) -> Result<Response<Self::ExchangeStream>, Status> {
        say(&format!("Exchange {}", credential(request.metadata())));
        let mut notes = request.into_inner();
        let (send, receive) = mpsc::channel(1);
        tokio::spawn(async move {
            let text = "hello from the server".to_owned();
            if send.send(Ok(Note { text })).await.is_err() {
                return;
            }
            while let Ok(Some(note)) = heard("Exchange", &mut notes).await {
                say(&format!("Exchange note={:?}", note.text));
                if note.text == "fail" {
                    let _ = send.send(Err(Status::aborted("asked to fail"))).await;
                    return;
                }
                // 32 MB, more than any window holds, in messages too large to count as tiny.
                if note.text == "flood" {
                    let text = "x".repeat(16 * 1024);
                    for made in 1..=2_000 {
                        if send.send(Ok(Note { text: text.clone() })).await.is_err() {
                            return say(&format!("Exchange stopped by the caller at note={made}"));
                        }
                    }
                    say("Exchange sent everything");
                    continue;
                }
                if send.send(Ok(note)).await.is_err() {
                    return say("Exchange stopped by the caller");
                }
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(receive))))
    }
}

/// The next note, and one line for how the input ended.
async fn heard(method: &str, notes: &mut Streaming<Note>) -> Result<Option<Note>, Status> {
    let next = notes.message().await;
    match &next {
        Ok(Some(_)) => {}
        Ok(None) => say(&format!("{method} input finished")),
        Err(status) => say(&format!("{method} input broke off: {:?}", reset(status))),
    }
    next
}

/// Logs a reflection stream and its credential, and passes it on.
fn asked(
    version: &'static str,
) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone + Send + Sync + 'static {
    move |request: Request<()>| {
        say(&format!(
            "Reflection {version} {}",
            credential(request.metadata())
        ));
        Ok(request)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let has = |word: &str| words.iter().any(|given| given == word);
    let set = prost_types::FileDescriptorSet::decode(DESCRIPTORS)?;
    let builder = || Builder::configure().register_file_descriptor_set(set.clone());
    let v1 = (!has("silent") && !has("v1alpha")).then(|| builder().build_v1());
    let v1 = v1
        .transpose()?
        .map(|service| tonic::codegen::InterceptedService::new(service, asked("v1")));
    let v1alpha = (!has("silent")).then(|| builder().build_v1alpha());
    let v1alpha = v1alpha
        .transpose()?
        .map(|service| tonic::codegen::InterceptedService::new(service, asked("v1alpha")));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    say(&listener.local_addr()?.to_string());
    Server::builder()
        .add_service(Telling(StockServer::new(Service)))
        .add_optional_service(v1)
        .add_optional_service(v1alpha)
        .serve_with_incoming(TcpListenerStream::new(listener))
        .await?;
    Ok(())
}

const DESCRIPTORS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stock.binpb"));
