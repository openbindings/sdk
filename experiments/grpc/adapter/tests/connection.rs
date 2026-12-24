//! Who ends a connection: whatever ends a call or a resolution, at whatever point, the
//! server sees its connection close soon after, well before any deadline that has not
//! passed. Loopback 127.0.0.1 only, against peers that stop at a chosen point.
use std::{net::SocketAddr, time::Duration};

use grpc_kind_trial::{
    Event, Failure, Grant, GrpcBinding, Interaction, LocalFailure, Outputs, ReflectionFailure,
    Refusal, ResolveError,
};
use openbindings::{ConformantDocument, JsonValue, validate_document};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

const EMBEDDED: &str = include_str!("fixtures/stock.obi.json");
const LOCATION_ONLY: &str = include_str!("fixtures/stock.reflect.obi.json");
const CA: &[u8] = include_bytes!("fixtures/tls/ca.pem");
/// The bound on every wait here.
const PATIENCE: Duration = Duration::from_secs(5);
/// Far past `PATIENCE`, so no deadline can be what released a connection.
const LONG: Duration = Duration::from_secs(60);
const SHORT: Duration = Duration::from_millis(400);

/// An empty SETTINGS frame.
const SETTINGS: &[u8] = &[0, 0, 0, 4, 0, 0, 0, 0, 0];
/// HEADERS on stream 1, not ending it: `:status: 200`, `content-type: application/grpc`.
const RESPONSE_HEADERS: &[u8] =
    b"\x00\x00\x14\x01\x04\x00\x00\x00\x01\x88\x0f\x10\x10application/grpc";

/// Where the peer stops answering: (scheme, what it sends before that).
const POINTS: [(&str, &[&[u8]]); 4] = [
    // After TCP: a ClientHello is never answered.
    ("grpcs", &[]),
    // Not even HTTP/2's SETTINGS.
    ("grpc", &[]),
    // The RPC is open, its response headers are held.
    ("grpc", &[SETTINGS]),
    // The response has begun and never ends.
    ("grpc", &[SETTINGS, RESPONSE_HEADERS]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    Cancel,
    Drop,
    Deadline,
}

fn grant(addr: SocketAddr, scheme: &str, deadline: Duration) -> Grant {
    let grant = Grant::new(addr, deadline)
        .expect("grant")
        .authorize_reflection();
    if scheme == "grpcs" {
        grant.with_tls_ca(CA).expect("the public test authority")
    } else {
        grant
    }
}

fn document(fixture: &str, scheme: &str, addr: SocketAddr) -> ConformantDocument {
    let text = fixture
        .replace("PORT", &addr.port().to_string())
        .replace("grpc://", &format!("{scheme}://"));
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

/// Start the unary fixture call.
fn lookup(scheme: &str, addr: SocketAddr, grant: &Grant) -> Outputs {
    let document = document(EMBEDDED, scheme, addr);
    let binding =
        GrpcBinding::resolve(&document.binding("lookup.rpc").expect("binding")).expect("resolves");
    let input = JsonValue::parse(r#"{"sku":"tea"}"#).expect("test JSON");
    match binding.authorize(grant).expect("authorized") {
        Interaction::Unary(call) => call.start(Some(&input)).expect("dispatched"),
        other => panic!("expected unary, got {other:?}"),
    }
}

async fn until_closed(stream: &mut TcpStream) {
    let mut buffer = [0; 4096];
    while !matches!(stream.read(&mut buffer).await, Ok(0) | Err(_)) {}
}

/// A peer that answers with `frames` and then only reads. The first receiver fires once
/// the client has sent something and paused, the second once it has closed.
async fn stopping(frames: Vec<u8>) -> (SocketAddr, oneshot::Receiver<()>, oneshot::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let (reached, waiting) = oneshot::channel();
    let (released, closed) = oneshot::channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accepted");
        let mut buffer = [0; 4096];
        stream.read_exact(&mut [0; 1]).await.expect("a first byte");
        // Response headers must follow the request, so answer in the client's pause.
        let pause = Duration::from_millis(50);
        while let Ok(Ok(1..)) = timeout(pause, stream.read(&mut buffer)).await {}
        stream.write_all(&frames).await.expect("answered");
        while let Ok(Ok(1..)) = timeout(pause, stream.read(&mut buffer)).await {}
        let _ = reached.send(());
        until_closed(&mut stream).await;
        let _ = released.send(());
    });
    (addr, waiting, closed)
}

async fn within<T>(what: &str, signal: oneshot::Receiver<T>) -> T {
    timeout(PATIENCE, signal)
        .await
        .unwrap_or_else(|_| panic!("not in time: {what}"))
        .expect("peer running")
}

#[tokio::test]
async fn a_call_that_ends_leaves_no_connection_whatever_ends_it() {
    for (scheme, frames) in POINTS {
        for ending in [Ending::Cancel, Ending::Drop, Ending::Deadline] {
            let case = format!("{scheme} after {} frames, {ending:?}", frames.len());
            let (addr, waiting, closed) = stopping(frames.concat()).await;
            let deadline = if ending == Ending::Deadline {
                SHORT
            } else {
                LONG
            };
            let mut outputs = lookup(scheme, addr, &grant(addr, scheme, deadline));
            within(&format!("{case}: the peer's stop"), waiting).await;
            let want = match ending {
                Ending::Cancel => {
                    outputs.cancel();
                    Some(Failure::Local(LocalFailure::Cancelled))
                }
                Ending::Drop => None,
                // Before the handshake is over, no RPC is open.
                Ending::Deadline if scheme == "grpcs" => {
                    Some(Failure::Refused(Refusal::DeadlineElapsed))
                }
                Ending::Deadline => Some(Failure::Local(LocalFailure::DeadlineElapsed)),
            };
            if let Some(want) = want {
                let event = timeout(PATIENCE, outputs.next()).await.expect("in time");
                assert!(
                    matches!(&event, Event::Failed(got) if *got == want),
                    "{case}: {event:?}"
                );
            } else {
                drop(outputs);
            }
            within(&format!("{case}: the connection's release"), closed).await;
        }
    }
}

#[tokio::test]
async fn a_resolution_that_ends_leaves_no_connection_whatever_ends_it() {
    for (scheme, frames) in POINTS {
        for ending in [Ending::Drop, Ending::Deadline] {
            let case = format!("{scheme} after {} frames, {ending:?}", frames.len());
            let (addr, waiting, closed) = stopping(frames.concat()).await;
            let deadline = if ending == Ending::Deadline {
                SHORT
            } else {
                LONG
            };
            let document = document(LOCATION_ONLY, scheme, addr);
            let resolution = tokio::spawn(GrpcBinding::resolve_reflecting(
                &document.binding("lookup.rpc").expect("binding"),
                &grant(addr, scheme, deadline),
            ));
            within(&format!("{case}: the peer's stop"), waiting).await;
            if ending == Ending::Drop {
                resolution.abort();
            } else {
                let ended = timeout(PATIENCE, resolution).await.expect("in time");
                let error = ended.expect("not aborted").expect_err("no schema");
                assert_eq!(
                    error,
                    ResolveError::Reflection(ReflectionFailure::DeadlineElapsed),
                    "{case}"
                );
            }
            within(&format!("{case}: the connection's release"), closed).await;
        }
    }
}
