//! An input that ends the call, because a value cannot be sent or because the input side is
//! dropped unclosed. What had arrived by then is still the caller's: every whole message
//! (GRPC-P-47), and the server's own end if the answer was complete (GRPC-P-52). Nothing is
//! waited for. Before the RPC is open, such a value refuses the call (GRPC-P-41).
//! Loopback 127.0.0.1 only, against a peer that answers as scripted.
use std::{future::poll_fn, net::SocketAddr, time::Duration};

use grpc_kind_trial::{
    Code, Event, Failure, Grant, GrpcBinding, Inputs, Interaction, LocalFailure, Outputs, Refusal,
    SendError,
};
use h2::Reason;
use openbindings::{JsonValue, validate_document};
use prost::bytes::Bytes;
use tokio::{io::AsyncReadExt, net::TcpListener, sync::oneshot, time::timeout};
use tonic::codegen::http::{HeaderMap, HeaderValue, Response};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
const CA: &[u8] = include_bytes!("fixtures/tls/ca.pem");
/// The bound on every wait here, far below any deadline.
const PATIENCE: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(60);
/// Time for what the peer sent to reach the adapter.
const ARRIVAL: Duration = Duration::from_millis(150);

/// The notes "a", "b" and "c", and the stock level 7.
const NOTES: &[u8] = b"\0\0\0\0\x03\x0a\x01a\0\0\0\0\x03\x0a\x01b\0\0\0\0\x03\x0a\x01c";
const SEVEN: &[u8] = &[0, 0, 0, 0, 2, 8, 7];

#[derive(Clone, Copy, Debug)]
enum Ending {
    /// A value that does not fit the request message.
    Unfit,
    Dropped,
}

/// The peer of one call: it reads one message, then answers with `body` and, with a status,
/// trailers. Without a body it does not answer at all.
struct Peer {
    addr: SocketAddr,
    /// Fires when the answer is sent.
    answered: oneshot::Receiver<()>,
    /// How the client ended its stream, once the whole connection is closed.
    closed: oneshot::Receiver<Option<Reason>>,
}

async fn peer(body: Option<&'static [u8]>, status: Option<&'static str>) -> Peer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let (sent, answered) = oneshot::channel();
    let (gone, closed) = oneshot::channel();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.expect("a connection");
        let mut connection = h2::server::handshake(socket).await.expect("HTTP/2");
        let (request, mut respond) = (connection.accept().await)
            .expect("a request")
            .expect("readable");
        let rpc = tokio::spawn(async move {
            let mut request = request.into_body();
            request.data().await.expect("a message").expect("readable");
            let Some(body) = body else {
                let _ = sent.send(());
                return poll_fn(|cx| respond.poll_reset(cx)).await.ok();
            };
            let mut head = Response::new(());
            let grpc = HeaderValue::from_static("application/grpc");
            head.headers_mut().insert("content-type", grpc);
            let mut stream = respond.send_response(head, false).expect("headers");
            stream
                .send_data(Bytes::from_static(body), false)
                .expect("data");
            if let Some(status) = status {
                let mut trailers = HeaderMap::new();
                trailers.insert("grpc-status", HeaderValue::from_static(status));
                stream.send_trailers(trailers).expect("trailers");
            }
            let _ = sent.send(());
            poll_fn(|cx| stream.poll_reset(cx)).await.ok()
        });
        // Runs the connection, until the client closes it.
        while let Some(Ok(_)) = connection.accept().await {}
        drop(connection);
        let _ = gone.send(rpc.await.expect("no panic"));
    });
    Peer {
        addr,
        answered,
        closed,
    }
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

/// A streaming call of the binding `key` with input still open. Nothing is dispatched yet.
fn start(key: &str, scheme: &str, addr: SocketAddr) -> (Inputs, Outputs) {
    let text = (EMBEDDED.replace("PORT", &addr.port().to_string()))
        .replace("grpc://", &format!("{scheme}://"));
    let document = (validate_document(text.as_bytes()).expect("supported version"))
        .conformant()
        .expect("a conformant OBI");
    let binding = GrpcBinding::resolve(&document.binding(key).expect("binding")).expect("resolves");
    let mut grant = Grant::new(addr, LONG).expect("grant");
    if scheme == "grpcs" {
        grant = grant.with_tls_ca(CA).expect("the public test authority");
    }
    match binding.authorize(&grant).expect("authorized") {
        Interaction::ClientStreaming(call) => call.start(),
        Interaction::Bidirectional(call) => call.start(),
        other => panic!("{key} takes no input stream: {other:?}"),
    }
}

/// Ends the call by its input. A value that cannot be sent says so at once.
async fn end(mut inputs: Inputs, ending: Ending) {
    match ending {
        Ending::Unfit => {
            let unfit = json(r#"{"nobody declares this":1}"#);
            let sent = timeout(PATIENCE, inputs.send(&unfit)).await;
            let sent = sent.expect("at once");
            assert!(matches!(sent, Err(SendError::Rejected(_))), "{sent:?}");
        }
        Ending::Dropped => drop(inputs),
    }
}

/// The output values as text, and the terminal.
async fn all(mut outputs: Outputs) -> (Vec<String>, Event) {
    let mut values = Vec::new();
    loop {
        match timeout(PATIENCE, outputs.next()).await.expect("in time") {
            Event::Output(value) => values.push(value.text().into_owned()),
            end => return (values, end),
        }
    }
}

fn is_the_inputs(end: &Event, ending: Ending) -> bool {
    let Event::Failed(Failure::Local(failure)) = end else {
        return false;
    };
    match ending {
        Ending::Unfit => matches!(failure, LocalFailure::InputRejected(_)),
        Ending::Dropped => *failure == LocalFailure::InputAbandoned,
    }
}

/// What each streaming shape is answered with, and the values that are then the caller's.
fn answers() -> [(&'static str, &'static [u8], &'static [&'static str]); 2] {
    let notes = &[r#"{"text":"a"}"#, r#"{"text":"b"}"#, r#"{"text":"c"}"#];
    [
        ("exchange.rpc", NOTES, notes),
        ("collect.rpc", SEVEN, &[r#"{"count":7}"#]),
    ]
}

/// The call `key`, whose first value the peer has answered with `body`, none of it read,
/// when `ending` ends the input.
async fn ended_unread(
    key: &str,
    body: Option<&'static [u8]>,
    status: Option<&'static str>,
    ending: Ending,
) -> (Vec<String>, Event, Option<Reason>) {
    let peer = peer(body, status).await;
    let (mut inputs, outputs) = start(key, "grpc", peer.addr);
    inputs.send(&json(r#"{"text":"x"}"#)).await.expect("sent");
    (timeout(PATIENCE, peer.answered).await)
        .expect("in time")
        .expect("the peer runs");
    tokio::time::sleep(ARRIVAL).await;
    end(inputs, ending).await;
    let (values, last) = all(outputs).await;
    let reset = (timeout(PATIENCE, peer.closed).await)
        .expect("the connection is given up at once")
        .expect("the peer runs");
    (values, last, reset)
}

#[tokio::test]
async fn a_complete_answer_stands_when_the_input_then_ends_the_call() {
    for ending in [Ending::Unfit, Ending::Dropped] {
        for (key, body, want) in answers() {
            let case = format!("{key}, {ending:?}");
            let (values, last, _) = ended_unread(key, Some(body), Some("0"), ending).await;
            assert_eq!(values, want, "{case}");
            assert!(matches!(last, Event::Completed), "{case}: {last:?}");

            let (values, last, _) = ended_unread(key, Some(body), Some("5"), ending).await;
            // The one value of a client-streaming call needs the server's OK.
            let want = if key == "collect.rpc" { &[] } else { want };
            assert_eq!(values, want, "{case}");
            let code = Code::NotFound;
            assert!(
                matches!(&last, Event::Failed(Failure::Status { code: got, .. }) if *got == code),
                "{case}: {last:?}"
            );
        }
    }
}

#[tokio::test]
async fn values_of_an_incomplete_answer_stand_and_nothing_more_is_waited_for() {
    for ending in [Ending::Unfit, Ending::Dropped] {
        for (key, body, want) in answers() {
            let case = format!("{key}, {ending:?}");
            let (values, last, reset) = ended_unread(key, Some(body), None, ending).await;
            let want = if key == "collect.rpc" { &[] } else { want };
            assert_eq!(values, want, "{case}");
            assert!(is_the_inputs(&last, ending), "{case}: {last:?}");
            assert_eq!(reset, Some(Reason::CANCEL), "{case}: not a half-close");
        }
    }
}

#[tokio::test]
async fn a_silent_server_does_not_hold_a_call_its_input_has_ended() {
    for ending in [Ending::Unfit, Ending::Dropped] {
        for (key, ..) in answers() {
            let case = format!("{key}, {ending:?}");
            let (values, last, reset) = ended_unread(key, None, None, ending).await;
            assert!(values.is_empty(), "{case}: {values:?}");
            assert!(is_the_inputs(&last, ending), "{case}: {last:?}");
            assert_eq!(reset, Some(Reason::CANCEL), "{case}: not a half-close");
        }
    }
}

/// The TLS handshake is never answered, so no RPC is open when the second value comes.
#[tokio::test]
async fn a_value_that_cannot_be_sent_refuses_a_call_that_is_not_open_yet() {
    for ending in [Ending::Unfit, Ending::Dropped] {
        for (key, ..) in answers() {
            let case = format!("{key}, {ending:?}");
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
            let addr = listener.local_addr().expect("address");
            let (mut inputs, outputs) = start(key, "grpcs", addr);
            inputs.send(&json(r#"{"text":"x"}"#)).await.expect("queued");
            let accepted = timeout(PATIENCE, listener.accept()).await;
            let (mut socket, _) = accepted.expect("in time").expect("a connection");
            end(inputs, ending).await;
            let (values, last) = all(outputs).await;
            assert!(values.is_empty(), "{case}: {values:?}");
            let right = match ending {
                Ending::Unfit => {
                    matches!(last, Event::Failed(Failure::Refused(Refusal::Input(_))))
                }
                Ending::Dropped => is_the_inputs(&last, ending),
            };
            assert!(right, "{case}: {last:?}");
            let closed =
                async { while !matches!(socket.read(&mut [0; 512]).await, Ok(0) | Err(_)) {} };
            (timeout(PATIENCE, closed).await).expect("the connection is given up at once");
        }
    }
}
