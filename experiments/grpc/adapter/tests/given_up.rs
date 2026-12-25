//! What a server gets when the caller ends a call whose input is still open, as the frames on
//! the wire have it: `RST_STREAM` with CANCEL, and never `END_STREAM`, by which a server would
//! take half an input for all of it. An HTTP/2 library may hide the one behind the other, so
//! the bytes are read before any library sees them.
//! Loopback 127.0.0.1 only, against a peer that answers as scripted.
use std::{
    io::{self, Write as _},
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
    time::Duration,
};

use grpc_kind_trial::{
    Event, Failure, Grant, GrpcBinding, Inputs, Interaction, LocalFailure, Outputs, SendError,
};
use openbindings::{JsonValue, validate_document};
use prost::bytes::Bytes;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};
use tonic::codegen::http::{HeaderMap, HeaderValue, Response};

#[path = "cut_off/mod.rs"]
mod cut_off;

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
/// The bound on every wait here, far below the long deadline.
const PATIENCE: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(60);
const SHORT: Duration = Duration::from_secs(1);
/// The note "a".
const NOTE: &[u8] = b"\0\0\0\0\x03\x0a\x01a";

/// How the input side of a stream ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// `END_STREAM`, on DATA or HEADERS: the input is complete.
    Finished,
    /// `RST_STREAM` with this code.
    Reset(u32),
}
const CANCEL: End = End::Reset(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Client,
    Server,
}

/// The ends of either side of the stream, in the order in which the server got and sent them.
#[derive(Default)]
struct Wire {
    from_client: Frames,
    from_server: Frames,
    ends: Vec<(Side, End)>,
}

/// The frames one side sends (RFC 9113, 4.1), of which only the ends are kept.
#[derive(Default)]
struct Frames {
    unread: Vec<u8>,
    greeted: bool,
}

impl Wire {
    fn read(&mut self, from: Side, bytes: &[u8]) {
        let ends = match from {
            Side::Client => self
                .from_client
                .read(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n", bytes),
            Side::Server => self.from_server.read(b"", bytes),
        };
        self.ends.extend(ends.into_iter().map(|end| (from, end)));
    }
}

impl Frames {
    fn read(&mut self, preface: &[u8], bytes: &[u8]) -> Vec<End> {
        let mut ends = Vec::new();
        self.unread.extend_from_slice(bytes);
        if !self.greeted {
            if self.unread.len() < preface.len() {
                return ends;
            }
            assert!(self.unread.starts_with(preface), "HTTP/2");
            self.unread.drain(..preface.len());
            self.greeted = true;
        }
        while let [a, b, c, kind, flags, _, _, _, _, rest @ ..] = self.unread.as_slice() {
            let length = u32::from_be_bytes([0, *a, *b, *c]) as usize;
            let Some(payload) = rest.get(..length) else {
                break;
            };
            match kind {
                0 | 1 if flags & 1 == 1 => ends.push(End::Finished),
                3 => {
                    let code = payload.try_into().expect("four bytes");
                    ends.push(End::Reset(u32::from_be_bytes(code)));
                }
                _ => {}
            }
            self.unread.drain(..9 + length);
        }
        ends
    }
}

/// The peer's socket. What it reads and writes is recorded here.
struct Tap {
    socket: TcpStream,
    wire: Arc<Mutex<Wire>>,
}

impl AsyncRead for Tap {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        ready!(Pin::new(&mut self.socket).poll_read(cx, buffer))?;
        let mut wire = self.wire.lock().expect("no panic");
        wire.read(Side::Client, &buffer.filled()[before..]);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Tap {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        // Held over the write, so that nothing is read in between.
        let wire = self.wire.clone();
        let mut wire = wire.lock().expect("no panic");
        let written = ready!(Pin::new(&mut self.socket).poll_write(cx, bytes))?;
        wire.read(Side::Server, &bytes[..written]);
        Poll::Ready(Ok(written))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

/// How far the peer answers. It never ends the input side itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Nothing,
    Headers,
    /// Headers and one note.
    Note,
    /// The whole answer, with status OK.
    Whole,
    /// A reset instead of an answer, by which a server says that it did nothing.
    Refused,
}

struct Peer {
    addr: SocketAddr,
    /// Fires when the answer is sent.
    answered: oneshot::Receiver<()>,
    /// What was seen, once the connection is closed.
    seen: oneshot::Receiver<Seen>,
}

struct Seen {
    /// Every end of either side.
    ends: Vec<(Side, End)>,
    /// How reading from the client ended, `None` for a plain end.
    cut: Option<io::ErrorKind>,
}

impl Seen {
    /// Every end of the input side.
    fn input(&self) -> Vec<End> {
        let input = self.ends.iter().filter(|(side, _)| *side == Side::Client);
        input.map(|(_, end)| *end).collect()
    }
    /// The input side ended with one reset, or nothing of it was seen because the client gave
    /// up while the answer was on its way ([`cut_off`]).
    fn given_up(&self) -> bool {
        let input = self.input();
        input == [CANCEL] || input.is_empty() && cut_off::dropped("a reset", self.cut)
    }
}

impl Peer {
    async fn seen(self) -> Seen {
        (timeout(PATIENCE, self.seen).await)
            .expect("the connection is given up")
            .expect("the peer runs")
    }
}

/// The peer of one call: it reads one message and answers.
async fn peer(answer: Answer) -> Peer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let (sent, answered) = oneshot::channel();
    let (gone, seen) = oneshot::channel();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.expect("a connection");
        let wire = Arc::new(Mutex::new(Wire::default()));
        let tap = Tap {
            socket,
            wire: wire.clone(),
        };
        let mut connection = h2::server::handshake(tap).await.expect("HTTP/2");
        let (request, mut respond) = (connection.accept().await)
            .expect("a request")
            .expect("readable");
        let (over, mut hold) = oneshot::channel::<()>();
        let rpc = tokio::spawn(async move {
            let mut request = request.into_body();
            request.data().await.expect("a message").expect("readable");
            if answer == Answer::Refused {
                respond.send_reset(h2::Reason::REFUSED_STREAM);
            }
            let answers = !matches!(answer, Answer::Nothing | Answer::Refused);
            let mut stream = answers.then(|| {
                let mut head = Response::new(());
                let grpc = HeaderValue::from_static("application/grpc");
                head.headers_mut().insert("content-type", grpc);
                respond.send_response(head, false).expect("headers")
            });
            if let Some(stream) = &mut stream {
                if matches!(answer, Answer::Note | Answer::Whole) {
                    (stream.send_data(Bytes::from_static(NOTE), false)).expect("data");
                }
                if answer == Answer::Whole {
                    let mut trailers = HeaderMap::new();
                    trailers.insert("grpc-status", HeaderValue::from_static("0"));
                    stream.send_trailers(trailers).expect("trailers");
                }
            }
            let _ = sent.send(());
            // Dropped earlier, any of these could end the stream from this side.
            let _ = (&mut hold).await;
            drop((request, respond, stream));
        });
        // Runs the connection, until the client closes it.
        let cut = loop {
            match connection.accept().await {
                Some(Ok(_)) => {}
                Some(Err(end)) => break end.get_io().map(io::Error::kind),
                None => break None,
            }
        };
        drop(over);
        rpc.await.expect("no panic");
        let ends = std::mem::take(&mut wire.lock().expect("no panic").ends);
        let _ = gone.send(Seen { ends, cut });
    });
    Peer {
        addr,
        answered,
        seen,
    }
}

/// What the caller does to give the call up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Cancel,
    DropOutputs,
    DropInputs,
    /// A later value that does not fit the request message.
    Unfit,
    /// Nothing: the time is over.
    Deadline,
}
const WAYS: [Way; 5] = [
    Way::Cancel,
    Way::DropOutputs,
    Way::DropInputs,
    Way::Unfit,
    Way::Deadline,
];

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

fn start(addr: SocketAddr, deadline: Duration) -> (Inputs, Outputs) {
    let text = EMBEDDED.replace("PORT", &addr.port().to_string());
    let document = (validate_document(text.as_bytes()).expect("supported version"))
        .conformant()
        .expect("a conformant OBI");
    let binding = GrpcBinding::resolve(&document.binding("exchange.rpc").expect("binding"))
        .expect("resolves");
    let grant = Grant::new(addr, deadline).expect("grant");
    match binding.authorize(&grant).expect("authorized") {
        Interaction::Bidirectional(call) => call.start(),
        other => panic!("not bidirectional: {other:?}"),
    }
}

async fn last(outputs: &mut Outputs) -> Event {
    loop {
        match timeout(PATIENCE, outputs.next()).await.expect("in time") {
            Event::Output(_) => {}
            end => return end,
        }
    }
}

/// What the peer sees of a call that is given up when it has answered so far.
async fn given_up(answer: Answer, way: Way) -> Seen {
    let mut peer = peer(answer).await;
    let deadline = if way == Way::Deadline { SHORT } else { LONG };
    let (mut inputs, mut outputs) = start(peer.addr, deadline);
    let first = json(r#"{"text":"x"}"#);
    inputs.send(&first).await.expect("sent");
    (timeout(PATIENCE, &mut peer.answered).await)
        .expect("in time")
        .expect("the peer runs");
    if answer == Answer::Note {
        let note = timeout(PATIENCE, outputs.next()).await.expect("in time");
        assert!(matches!(note, Event::Output(_)), "{note:?}");
    }
    // The input side stays with the caller, unclosed, unless dropping it is the way.
    let mut held = Some(inputs);
    match way {
        Way::Cancel => outputs.cancel(),
        Way::DropInputs => held = None,
        Way::Unfit => {
            let inputs = held.as_mut().expect("held");
            let sent = inputs.send(&json(r#"{"nobody declares this":1}"#)).await;
            assert!(matches!(sent, Err(SendError::Rejected(_))), "{sent:?}");
        }
        Way::DropOutputs | Way::Deadline => {}
    }
    if way != Way::DropOutputs {
        let end = last(&mut outputs).await;
        let right = match (way, &end) {
            (_, Event::Failed(Failure::Local(why))) => match way {
                Way::Cancel => *why == LocalFailure::Cancelled,
                Way::DropInputs => *why == LocalFailure::InputAbandoned,
                Way::Unfit => matches!(why, LocalFailure::InputRejected(_)),
                Way::Deadline => *why == LocalFailure::DeadlineElapsed,
                Way::DropOutputs => false,
            },
            _ => false,
        };
        assert!(right, "{answer:?}, {way:?}: {end:?}");
    }
    drop(outputs);
    let seen = peer.seen().await;
    drop(held);
    seen
}

async fn every_way(ways: &[Way]) {
    for answer in [Answer::Nothing, Answer::Headers, Answer::Note] {
        for &way in ways {
            let seen = given_up(answer, way).await;
            let (input, cut) = (seen.input(), seen.cut);
            // The caller has the note, so the peer is silent by then.
            let right = match answer {
                Answer::Note => input == [CANCEL],
                _ => seen.given_up(),
            };
            assert!(right, "{answer:?}, {way:?}: {input:?}, {cut:?}");
        }
    }
}

#[tokio::test]
async fn a_call_given_up_is_one_reset_on_the_wire_and_never_a_finished_input() {
    every_way(&WAYS).await;
}

/// The same with the connection on another thread than the call, where it may send at any
/// moment what the call has queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_given_up_is_never_a_finished_input_on_several_threads_either() {
    every_way(&WAYS).await;
    for _ in 0..20 {
        // Without the one that waits for its time.
        every_way(&WAYS[..4]).await;
    }
}

/// A server may answer in full and still read. What the caller did not finish is not finished
/// by that either.
#[tokio::test]
async fn an_answer_does_not_finish_an_input_that_is_still_open() {
    let peer = peer(Answer::Whole).await;
    let (mut inputs, mut outputs) = start(peer.addr, LONG);
    let first = json(r#"{"text":"x"}"#);
    inputs.send(&first).await.expect("sent");
    let end = last(&mut outputs).await;
    assert!(matches!(end, Event::Completed), "{end:?}");
    assert_eq!(peer.seen().await.input(), [CANCEL]);
}

/// A stream the server has reset takes no more frames, no reset either (RFC 9113, 5.1). So a
/// server that refuses a call just before the caller gives it up sees no CANCEL, but the end of
/// the connection. The caller's end is the same, and nothing looks finished.
#[tokio::test]
async fn a_call_the_server_refused_first_gets_no_reset_of_ours() {
    for dropped in [false, true] {
        let mut peer = peer(Answer::Refused).await;
        let (mut inputs, mut outputs) = start(peer.addr, LONG);
        let first = json(r#"{"text":"x"}"#);
        inputs.send(&first).await.expect("sent");
        (timeout(PATIENCE, &mut peer.answered).await)
            .expect("in time")
            .expect("the peer runs");
        // For the reset to arrive, on a connection of this computer.
        tokio::time::sleep(Duration::from_millis(300)).await;
        if !dropped {
            outputs.cancel();
            let end = last(&mut outputs).await;
            assert!(
                matches!(end, Event::Failed(Failure::Local(LocalFailure::Cancelled))),
                "{end:?}"
            );
        }
        drop(outputs);
        assert_eq!(peer.seen().await.input(), [], "dropped: {dropped}");
    }
}

/// The server refuses the call while the caller gives it up. Either reset can be first, and
/// ours is lost if the server's arrives before it is sent. So a server that sees no CANCEL has
/// itself reset the stream; in no order is a call given up and left as it was, or finished.
async fn both_at_once(rounds: u32, runtime: &str) {
    let (mut with, mut without) = (0, 0);
    for round in 0..rounds {
        let mut peer = peer(Answer::Refused).await;
        let (mut inputs, mut outputs) = start(peer.addr, LONG);
        let first = json(r#"{"text":"x"}"#);
        inputs.send(&first).await.expect("sent");
        // Its reset is queued by now, and on its way or not.
        (timeout(PATIENCE, &mut peer.answered).await)
            .expect("in time")
            .expect("the peer runs");
        for _ in 0..round % 8 {
            tokio::task::yield_now().await;
        }
        outputs.cancel();
        let end = last(&mut outputs).await;
        assert!(
            matches!(end, Event::Failed(Failure::Local(LocalFailure::Cancelled))),
            "{end:?}"
        );
        drop(outputs);
        let both = peer.seen().await.ends;
        let refused = (Side::Server, End::Reset(h2::Reason::REFUSED_STREAM.into()));
        let ours = (Side::Client, CANCEL);
        match both.as_slice() {
            [one] if *one == ours => with += 1,
            [one, other] if [*one, *other] == [refused, ours] => with += 1,
            [one, other] if [*one, *other] == [ours, refused] => with += 1,
            [one] if *one == refused => without += 1,
            _ => panic!("round {round}: {both:?}"),
        }
    }
    // Past the test's captured output, for the log of a run that passes.
    let mut log = io::stderr();
    let _ = writeln!(
        log,
        "MEASURED both reset at once, {runtime}: CANCEL seen {with}, not seen {without}"
    );
}

#[tokio::test]
async fn a_server_that_sees_no_cancel_has_reset_the_call_itself() {
    both_at_once(200, "one thread").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_sees_no_cancel_has_reset_the_call_itself_on_several_threads_too() {
    both_at_once(200, "four threads").await;
}

/// The other side of it: this record does see an input that the caller finished.
#[tokio::test]
async fn an_input_the_caller_closed_is_finished_on_the_wire() {
    let peer = peer(Answer::Note).await;
    let (mut inputs, mut outputs) = start(peer.addr, LONG);
    let first = json(r#"{"text":"x"}"#);
    inputs.send(&first).await.expect("sent");
    inputs.close().expect("closed");
    let note = timeout(PATIENCE, outputs.next()).await.expect("in time");
    assert!(matches!(note, Event::Output(_)), "{note:?}");
    // Nothing ends the call but its caller, so that the end of the input is on its way.
    let quiet = timeout(SHORT, outputs.next()).await;
    assert!(quiet.is_err(), "{quiet:?}");
    drop(outputs);
    let ends = peer.seen().await.input();
    assert_eq!(ends.first(), Some(&End::Finished), "{ends:?}");
}
