//! The connection goes away, or the peer's frames are not what gRPC promises. Always
//! one call, no value that was not sent, and never a success.
use grpc_kind_trial::{Code, ConnectFailure, LocalFailure, MessageBound, NoStatus, SendError};

use crate::peer::{
    MANY, ODD_ONE, ONE, Peer, bounded, item, local, no_status, output, rest, status,
};

/// Reset or closed in the middle: the values stand, the call fails, nothing is repeated.
/// The server sent no status, and the caller is told that and not a code (GRPC-P-06).
#[tokio::test]
async fn a_lost_connection_keeps_the_values_and_fails_once() {
    for how in ["cut", "fin"] {
        for (before, values) in [
            ("", vec![]),
            ("headers;sleep 100;", vec![]),
            ("send 2 0;sleep 100;", vec![1, 2]),
        ] {
            let peer = Peer::start(&[]).await;
            let script = format!("recv 1;{before}{how}");
            let got = rest(&mut peer.single(MANY, &script)).await;
            let lost = no_status(NoStatus::ConnectionLost);
            assert_eq!(got, (values, lost), "{script}");
            let log = peer.finish().await;
            assert_eq!(log.calls(), [MANY], "{script}");
            assert_eq!(log.events("conn").count(), 1, "{script}");
        }
    }
}

/// The server's process dies, while the caller only reads and while it could still send.
#[tokio::test]
async fn a_dead_server_is_a_lost_connection() {
    let mut peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 1 0;hold");
    assert_eq!(output(&mut outputs).await, 1);
    peer.kill();
    let lost = no_status(NoStatus::ConnectionLost);
    assert_eq!(rest(&mut outputs).await, (vec![], lost.clone()));

    let mut peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.talk("echo");
    inputs.send(&item(1, 0)).await.expect("accepted");
    assert_eq!(output(&mut outputs).await, 1);
    peer.kill();
    assert_eq!(rest(&mut outputs).await, (vec![], lost));
    let late = bounded("a late send", inputs.send(&item(2, 0))).await;
    assert_eq!(late, Err(SendError::Ended));
}

/// Nobody listens: there is no server that could have sent anything.
#[tokio::test]
async fn a_refused_connection_sent_nothing() {
    let peer = Peer::start(&[]).await;
    let call = peer.call(ONE, "recv 1");
    assert!(peer.finish().await.calls().is_empty());
    let got = rest(&mut crate::peer::start_single(call)).await;
    let unreachable = LocalFailure::NotConnected(ConnectFailure::Unreachable);
    assert_eq!(got, (vec![], local(unreachable)));
}

/// A server that shuts down in good order lets the call finish on its connection.
#[tokio::test]
async fn goaway_lets_the_call_in_flight_finish() {
    let peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 1 0;goaway;send 2 0");
    assert_eq!(rest(&mut outputs).await, (vec![1, 2, 3], Ok(())));
    peer.finish().await.assert_one(MANY, &[1], &[1, 2, 3], "OK");
}

/// The connection reached its age, and its grace ran out with the call still open.
#[tokio::test]
async fn goaway_then_a_close_fails_once_and_keeps_the_values() {
    let mut peer = Peer::start(&["-age", "300ms", "-grace", "300ms"]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 2 0;hold");
    let (values, ended) = rest(&mut outputs).await;
    assert_eq!(values, [1, 2]);
    assert_eq!(ended, no_status(NoStatus::ConnectionLost));
    peer.event("done", |_| true).await;
    peer.finish().await.assert_cancelled(MANY);
}

/// The peer says it processed nothing. grpc-go's own client repeats such a call by
/// itself; this kind allows one call at most (GRPC-P-08).
#[tokio::test]
async fn an_unprocessed_call_is_not_repeated() {
    let lost = NoStatus::ConnectionLost;
    for (script, why) in [
        ("request;goaway 0 0", lost),
        ("request;goaway 0 0;sleep 50;close", lost),
        ("request;goaway 0 11", lost),
        ("request;rst 7", NoStatus::Reset { code: 7 }),
    ] {
        let peer = Peer::start(&["-raw"]).await;
        let grant = peer.grant(script, std::time::Duration::from_secs(2));
        let mut outputs = crate::peer::start_single(peer.call_with(ONE, &grant));
        assert_eq!(
            rest(&mut outputs).await,
            (vec![], no_status(why)),
            "{script}"
        );
        let log = peer.finish().await;
        assert_eq!(log.calls(), [ONE], "{script}");
        assert_eq!(log.events("conn").count(), 1, "{script}");
    }
}

/// Answers that stop short of a status, or are no gRPC at all: no success, no value
/// beyond those sent, and never a status the peer did not send.
#[tokio::test]
async fn a_malformed_answer_is_named_for_what_it_is() {
    let missing = || no_status(NoStatus::Missing);
    let malformed = || local(LocalFailure::ResponseMalformed);
    let compressed = || local(LocalFailure::ResponseCompressed);
    let reset = |code| no_status(NoStatus::Reset { code });
    let not_grpc = |http_status| no_status(NoStatus::NotGrpc { http_status });
    let bound = MessageBound {
        size: 5_000_000,
        limit: 4 << 20,
    };
    let mut wrong = Vec::new();
    for (script, values, expected) in [
        ("headers;message 1;eos", 1, missing()),
        ("headers;message 1;trailers x-other=1", 1, missing()),
        // A status nobody can read is UNKNOWN, by gRPC's own rule.
        (
            "headers;message 1;trailers grpc-status=nonsense",
            1,
            status(Code::Unknown),
        ),
        // The HTTP library shows this as an ordinary end. No status either way.
        ("headers;message 1;rst 0", 1, missing()),
        ("headers;message 1;rst 2", 1, reset(2)),
        ("headers;message 1;rst 11", 1, reset(11)),
        ("rst 8", 0, reset(8)),
        ("headers;short;trailers grpc-status=0", 0, malformed()),
        ("headers;short;eos", 0, missing()),
        ("headers;zipped 1;trailers grpc-status=0", 0, compressed()),
        (
            "headers;message 1;zipped 2;trailers grpc-status=0",
            1,
            compressed(),
        ),
        (
            "headers grpc-encoding=gzip;zipped 1;trailers grpc-status=0",
            0,
            compressed(),
        ),
        (
            "headers;over 5000000;trailers grpc-status=0",
            0,
            local(LocalFailure::ResponseBound(bound)),
        ),
        ("headers :status=503;eos", 0, not_grpc(503)),
        ("headers content-type=text/html;eos", 0, not_grpc(200)),
    ] {
        let peer = Peer::start(&["-raw"]).await;
        let (got, ended) = rest(&mut peer.single(MANY, &format!("request;{script}"))).await;
        println!("caller: {script}: {got:?} {ended:?}");
        if got != (1..=values).collect::<Vec<_>>() || ended != expected {
            wrong.push((script, got, ended));
        }
        assert_eq!(peer.finish().await.calls(), [MANY], "{script}");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// CANCEL after a value, and a status in the headers of an answer that goes on: what
/// each is called is printed, and it is no success.
#[tokio::test]
async fn an_odd_end_is_never_a_success() {
    for script in [
        "headers;message 1;rst 8",
        "headers grpc-status=0;message 1;trailers grpc-status=14",
        "headers grpc-status=0;message 1;rst 2",
        "headers grpc-status=0;message 1;sleep 50;close",
        "headers grpc-status=0;message 1;eos",
    ] {
        let peer = Peer::start(&["-raw"]).await;
        let (got, ended) = rest(&mut peer.single(MANY, &format!("request;{script}"))).await;
        println!("caller: {script}: {got:?} {ended:?}");
        assert!(ended.is_err(), "{script}: {got:?}");
        assert_eq!(peer.finish().await.calls(), [MANY], "{script}");
    }
}

/// A status written by hand, with and without a body before it, is the server's.
#[tokio::test]
async fn a_status_by_hand_is_the_servers() {
    for script in [
        "request;trailers :status=200 content-type=application/grpc grpc-status=14",
        "request;headers;trailers grpc-status=14 grpc-message=100%25",
    ] {
        let peer = Peer::start(&["-raw"]).await;
        let (values, ended) = rest(&mut peer.single(ODD_ONE, script)).await;
        assert_eq!(
            (values, ended),
            (vec![], status(Code::Unavailable)),
            "{script}"
        );
        assert_eq!(peer.finish().await.calls(), [ODD_ONE]);
    }
}

/// A peer that writes past every flow-control window breaks HTTP/2. The call fails; it
/// is not read into memory without end.
#[tokio::test]
async fn a_flood_past_the_window_ends_the_call() {
    let mut peer = Peer::start(&["-raw"]).await;
    let mut outputs = peer.single(
        MANY,
        "request;headers;flood 67108864;trailers grpc-status=0",
    );
    // Nothing is read until the peer has finished or was cut off.
    let flooded = peer.event("flooded", |_| true).await;
    println!("the peer wrote {} bytes", flooded["wrote"]);
    let (values, ended) = rest(&mut outputs).await;
    println!("caller: {} values, {ended:?}", values.len());
    assert_eq!(ended, no_status(NoStatus::Protocol));
    assert!(values.len() < 64 << 20 >> 14, "everything was taken");
    assert_eq!(peer.finish().await.calls(), [MANY]);
}
