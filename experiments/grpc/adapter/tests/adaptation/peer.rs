//! The server: it does what it is told and records what really arrived.
use std::{future::poll_fn, io, net::SocketAddr};

use h2::{Reason, SendStream};
use prost::bytes::Bytes;
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
    time::timeout,
};
use tonic::codegen::http::{HeaderMap, HeaderValue, Request, Response};

use crate::{PATIENCE, cut_off::dropped};

/// What the server does next on the RPC.
pub enum Step {
    Message(Vec<u8>),
    /// This message again and again, for as long as somebody takes them.
    Endless(Vec<u8>),
}

#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub connections: usize,
    pub calls: Vec<String>,
    pub headers: HeaderMap,
    /// The request messages' octets.
    pub messages: Vec<Vec<u8>>,
    pub half_closed: bool,
    pub reset: Option<Reason>,
    /// The connection ended so that a reset may have been dropped (`cut_off`).
    dropped: bool,
    /// Response messages handed to HTTP/2.
    pub sent: usize,
}

impl Seen {
    fn ended(&mut self, reset: Result<Reason, h2::Error>) {
        match reset {
            Ok(reason) => self.reset = Some(reason),
            Err(end) => self.dropped = dropped("a reset", end.get_io().map(io::Error::kind)),
        }
    }

    /// The client gave the call up while this server was still sending.
    pub fn given_up(&self) -> bool {
        self.reset.is_some() || self.dropped
    }
}

pub struct Peer {
    pub addr: SocketAddr,
    pub steps: mpsc::UnboundedSender<Step>,
    seen: watch::Receiver<Seen>,
}

impl Peer {
    /// A server for one call.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let addr = listener.local_addr().expect("address");
        let (steps, todo) = mpsc::unbounded_channel();
        let (log, seen) = watch::channel(Seen::default());
        tokio::spawn(async move {
            let mut todo = Some(todo);
            while let Ok((socket, _)) = listener.accept().await {
                log.send_modify(|seen| seen.connections += 1);
                let mut connection = h2::server::handshake(socket).await.expect("HTTP/2");
                while let Some(Ok((request, respond))) = connection.accept().await {
                    log.send_modify(|seen| seen.calls.push(request.uri().path().to_owned()));
                    // A second call is recorded and gets no answer.
                    if let Some(todo) = todo.take() {
                        tokio::spawn(answer(respond, todo, log.clone()));
                        tokio::spawn(receive(request, log.clone()));
                    }
                }
            }
        });
        Self { addr, steps, seen }
    }

    pub fn does(&self, step: Step) {
        self.steps.send(step).expect("the server runs");
    }

    pub fn now(&self) -> Seen {
        self.seen.borrow().clone()
    }

    /// What was seen, once it is as `right` says.
    pub async fn until(&mut self, what: &str, right: impl FnMut(&Seen) -> bool) -> Seen {
        let seen = timeout(PATIENCE, self.seen.wait_for(right)).await;
        let seen = seen.map(|seen| seen.expect("the server runs").clone());
        seen.unwrap_or_else(|_| panic!("not in time: {what}: {:?}", self.now()))
    }
}

async fn receive(request: Request<h2::RecvStream>, log: watch::Sender<Seen>) {
    log.send_modify(|seen| seen.headers = request.headers().clone());
    let mut body = request.into_body();
    let mut held = Vec::new();
    while let Some(data) = body.data().await {
        // A reset: `answer` records it.
        let Ok(data) = data else { return };
        let _ = body.flow_control().release_capacity(data.len());
        held.extend_from_slice(&data);
        while let Some(size) = held.get(1..5) {
            let size = u32::from_be_bytes(size.try_into().expect("four octets"));
            let end = 5 + usize::try_from(size).expect("a size");
            if held.len() < end {
                break;
            }
            let message = held.drain(..end).skip(5).collect();
            log.send_modify(|seen| seen.messages.push(message));
        }
    }
    log.send_modify(|seen| seen.half_closed = true);
}

async fn answer(
    mut respond: h2::server::SendResponse<Bytes>,
    mut todo: mpsc::UnboundedReceiver<Step>,
    log: watch::Sender<Seen>,
) {
    let mut stream: Option<SendStream<Bytes>> = None;
    loop {
        let step = tokio::select! {
            step = todo.recv() => step,
            reset = poll_fn(|cx| match &mut stream {
                Some(stream) => stream.poll_reset(cx),
                None => respond.poll_reset(cx),
            }) => {
                log.send_modify(|seen| seen.ended(reset));
                return;
            }
        };
        let Some(step) = step else { return };
        let stream = stream.get_or_insert_with(|| {
            let mut head = Response::new(());
            let grpc = HeaderValue::from_static("application/grpc");
            head.headers_mut().insert("content-type", grpc);
            respond.send_response(head, false).expect("headers")
        });
        // Whatever fails from here on fails because the client is gone, which is recorded.
        match step {
            Step::Message(message) => {
                let _ = stream.send_data(framed(&message), false);
                log.send_modify(|seen| seen.sent += 1);
            }
            Step::Endless(message) => {
                let frame = framed(&message);
                loop {
                    stream.reserve_capacity(frame.len());
                    while stream.capacity() < frame.len() {
                        let more = poll_fn(|cx| stream.poll_capacity(cx)).await;
                        if !matches!(more, Some(Ok(_))) {
                            let reset = poll_fn(|cx| stream.poll_reset(cx)).await;
                            log.send_modify(|seen| seen.ended(reset));
                            return;
                        }
                    }
                    let _ = stream.send_data(frame.clone(), false);
                    log.send_modify(|seen| seen.sent += 1);
                    tokio::task::yield_now().await;
                }
            }
        }
    }
}

pub fn framed(message: &[u8]) -> Bytes {
    let size = u32::try_from(message.len()).expect("a small message");
    [&[0][..], &size.to_be_bytes(), message].concat().into()
}
