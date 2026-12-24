//! Whether a call that ended badly may have been sent, which decides if it is safe to make
//! again. `Sent` is compared with what the server got. Loopback 127.0.0.1 only.
use std::{net::SocketAddr, time::Duration};

use grpc_kind_trial::{
    Event, Failure, Grant, GrpcBinding, Interaction, LocalFailure, Outputs, Refusal, Sent,
};
use openbindings::{JsonValue, validate_document};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
const CA: &[u8] = include_bytes!("fixtures/tls/ca.pem");
/// One binding of each shape, those with a single input first.
const SHAPES: [&str; 4] = ["lookup.rpc", "watch.rpc", "collect.rpc", "exchange.rpc"];
/// The bound on every wait here.
const PATIENCE: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(60);
/// A deadline that is meant to pass.
const SHORT: Duration = Duration::from_millis(700);
/// Time in which a request that was on its way would arrive.
const ARRIVAL: Duration = Duration::from_millis(200);

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

fn authorized(key: &str, scheme: &str, addr: SocketAddr, deadline: Duration) -> Interaction {
    let text = (EMBEDDED.replace("PORT", &addr.port().to_string()))
        .replace("grpc://", &format!("{scheme}://"));
    let document = (validate_document(text.as_bytes()).expect("supported version"))
        .conformant()
        .expect("a conformant OBI");
    let binding = GrpcBinding::resolve(&document.binding(key).expect("binding")).expect("resolves");
    let mut grant = Grant::new(addr, deadline).expect("grant");
    if scheme == "grpcs" {
        grant = grant.with_tls_ca(CA).expect("the public test authority");
    }
    binding.authorize(&grant).expect("authorized")
}

/// Starts the call with no value and with its input closed.
fn start(call: Interaction) -> Outputs {
    match call {
        Interaction::Unary(call) => call.start(None).expect("started"),
        Interaction::ServerStreaming(call) => call.start(None).expect("started"),
        Interaction::ClientStreaming(call) => {
            let (mut inputs, outputs) = call.start();
            inputs.close().expect("closed");
            outputs
        }
        Interaction::Bidirectional(call) => {
            let (mut inputs, outputs) = call.start();
            inputs.close().expect("closed");
            outputs
        }
    }
}

async fn end(outputs: &mut Outputs) -> Event {
    timeout(PATIENCE, outputs.next()).await.expect("in time")
}

/// Takes connections and says nothing on them. Each is held as long as the receiver keeps it.
async fn silent() -> (SocketAddr, mpsc::UnboundedReceiver<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let (connected, connections) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let _ = connected.send(socket);
        }
    });
    (addr, connections)
}

/// Takes calls, says so, and never answers one.
async fn unanswering() -> (SocketAddr, mpsc::UnboundedReceiver<()>) {
    let (addr, mut connections) = silent().await;
    let (called, calls) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(socket) = connections.recv().await {
            let called = called.clone();
            tokio::spawn(async move {
                let mut connection = h2::server::handshake(socket).await.expect("HTTP/2");
                let mut held = Vec::new();
                while let Some(Ok(call)) = connection.accept().await {
                    held.push(call);
                    let _ = called.send(());
                }
            });
        }
    });
    (addr, calls)
}

fn not_sent(sent: &Sent, case: &str) {
    assert!(!sent.may_have_been_sent(), "{case}: it was not sent");
}

#[tokio::test]
async fn a_call_refused_before_it_leaves_was_not_sent() {
    // Nobody listens where the listener was.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let nobody = listener.local_addr().expect("address");
    drop(listener);
    let (addr, mut calls) = unanswering().await;
    let unfit = json(r#"{"nobody declares this":1}"#);
    for key in SHAPES {
        let call = authorized(key, "grpc", nobody, LONG);
        let sent = call.sent();
        let last = end(&mut start(call)).await;
        assert!(
            matches!(
                last,
                Event::Failed(Failure::Refused(Refusal::NotConnected(_)))
            ),
            "{key}: {last:?}"
        );
        not_sent(&sent, key);

        let call = authorized(key, "grpc", addr, LONG);
        let sent = call.sent();
        match call {
            Interaction::Unary(call) => assert!(call.start(Some(&unfit)).is_err()),
            Interaction::ServerStreaming(call) => assert!(call.start(Some(&unfit)).is_err()),
            Interaction::ClientStreaming(call) => {
                let (mut inputs, _outputs) = call.start();
                assert!(inputs.send(&unfit).await.is_err());
            }
            Interaction::Bidirectional(call) => {
                let (mut inputs, _outputs) = call.start();
                assert!(inputs.send(&unfit).await.is_err());
            }
        }
        not_sent(&sent, key);
    }
    tokio::time::sleep(ARRIVAL).await;
    assert!(calls.try_recv().is_err(), "the server got no call");
}

#[tokio::test]
async fn a_call_that_ends_while_it_connects_was_not_sent() {
    for key in SHAPES {
        // The server never answers the TLS handshake.
        let (addr, mut connections) = silent().await;
        let call = authorized(key, "grpcs", addr, SHORT);
        let sent = call.sent();
        let last = end(&mut start(call)).await;
        assert!(
            matches!(
                last,
                Event::Failed(Failure::Refused(Refusal::DeadlineElapsed))
            ),
            "{key}: {last:?}"
        );
        not_sent(&sent, key);

        let call = authorized(key, "grpcs", addr, LONG);
        let sent = call.sent();
        let outputs = start(call);
        for _ in 0..2 {
            let connection = timeout(PATIENCE, connections.recv()).await;
            connection.expect("in time").expect("a connection");
        }
        drop(outputs);
        not_sent(&sent, key);
    }
}

#[tokio::test]
async fn a_call_the_server_never_answers_may_have_been_sent() {
    for key in SHAPES {
        for dropped in [false, true] {
            let case = format!("{key}, dropped: {dropped}");
            let (addr, mut calls) = unanswering().await;
            let deadline = if dropped { LONG } else { SHORT };
            let call = authorized(key, "grpc", addr, deadline);
            let sent = call.sent();
            not_sent(&sent, &case);
            let mut outputs = start(call);
            let got = timeout(PATIENCE, calls.recv()).await;
            got.expect("in time").expect("a call");
            // Whoever gives the call up now has to know.
            assert!(sent.may_have_been_sent(), "{case}");
            if dropped {
                drop(outputs);
            } else {
                let last = end(&mut outputs).await;
                assert!(
                    matches!(
                        last,
                        Event::Failed(Failure::Local(LocalFailure::DeadlineElapsed))
                    ),
                    "{case}: {last:?}"
                );
            }
            assert!(sent.may_have_been_sent(), "{case}, over");
        }
    }
}

/// A streaming call is sent by its first value, by the end of its input, or, if the server
/// may speak first, by asking for an output.
#[tokio::test]
async fn a_streaming_call_is_sent_when_something_opens_it() {
    let (addr, mut calls) = unanswering().await;
    let call = authorized("collect.rpc", "grpc", addr, LONG);
    let sent = call.sent();
    let Interaction::ClientStreaming(call) = call else {
        panic!("a client-streaming method");
    };
    let (inputs, mut outputs) = call.start();
    assert!(timeout(ARRIVAL, outputs.next()).await.is_err());
    not_sent(&sent, "an output asked for");
    drop((inputs, outputs));
    not_sent(&sent, "dropped unused");
    assert!(calls.try_recv().is_err());

    let call = authorized("exchange.rpc", "grpc", addr, LONG);
    let sent = call.sent();
    let Interaction::Bidirectional(call) = call else {
        panic!("a bidirectional method");
    };
    let (_inputs, mut outputs) = call.start();
    tokio::time::sleep(ARRIVAL).await;
    not_sent(&sent, "nothing asked for");
    assert!(timeout(ARRIVAL, outputs.next()).await.is_err());
    let got = timeout(PATIENCE, calls.recv()).await;
    got.expect("in time").expect("a call");
    assert!(sent.may_have_been_sent());
}
