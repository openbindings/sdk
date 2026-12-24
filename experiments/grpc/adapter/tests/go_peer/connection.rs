//! The connection goes away, or the peer's frames are not what gRPC promises. Always
//! one call, no value that was not sent, and never a success.
use grpc_kind_trial::{Code, Failure, LocalFailure};

use crate::peer::{MANY, ODD_ONE, ONE, Peer, is_local, local, output, rest, status};

/// Reset or closed in the middle: the values stand, the call fails, nothing is repeated.
#[tokio::test]
async fn a_lost_connection_keeps_the_values_and_fails_once() {
    for how in ["cut", "fin"] {
        for (before, values) in [("", vec![]), ("send 2 0;sleep 100;", vec![1, 2])] {
            let peer = Peer::start(&[]).await;
            let script = format!("recv 1;{before}{how}");
            let (got, ended) = rest(&mut peer.single(MANY, &script)).await;
            println!("caller: {script}: {ended:?}");
            assert_eq!(got, values, "{script}");
            assert!(ended.is_err(), "{script}");
            let log = peer.finish().await;
            assert_eq!(log.calls(), [MANY], "{script}");
            assert_eq!(log.events("conn").count(), 1, "{script}");
        }
    }
}

/// A server that sent no status sent none (GRPC-P-06).
#[tokio::test]
#[ignore = "defect S1: reported as a status of the server's"]
async fn a_lost_connection_is_never_shown_as_the_servers_status() {
    let mut wrong = Vec::new();
    for script in ["recv 1;cut", "recv 1;fin", "recv 1;send 1 0;sleep 100;cut"] {
        let peer = Peer::start(&[]).await;
        let (_, ended) = rest(&mut peer.single(MANY, script)).await;
        if !is_local(&ended) {
            wrong.push((script, ended));
        }
    }
    let mut peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 1 0;hold");
    assert_eq!(output(&mut outputs).await, 1);
    peer.kill();
    let (_, ended) = rest(&mut outputs).await;
    if !is_local(&ended) {
        wrong.push(("killed", ended));
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// Nobody listens: there is no server that could have sent anything.
#[tokio::test]
#[ignore = "defect S1: reported as a status of the server's"]
async fn a_refused_connection_is_the_adapters_transport_failure() {
    let peer = Peer::start(&[]).await;
    let call = peer.call(ONE, "recv 1");
    let log = peer.finish().await;
    assert!(log.calls().is_empty());
    let (values, ended) = rest(&mut crate::peer::start_single(call)).await;
    assert!(values.is_empty());
    assert_eq!(ended, local(LocalFailure::Transport));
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
    println!("caller: {ended:?}");
    assert_eq!(values, [1, 2]);
    assert!(ended.is_err());
    peer.event("done", |_| true).await;
    peer.finish().await.assert_cancelled(MANY);
}

/// The peer says it processed nothing. A gRPC library may repeat such a call by itself;
/// this kind allows one call at most (GRPC-P-08).
#[tokio::test]
async fn an_unprocessed_call_is_not_repeated() {
    for script in [
        "request;goaway 0 0",
        "request;goaway 0 0;sleep 50;close",
        "request;goaway 0 11",
        "request;rst 7",
    ] {
        let peer = Peer::start(&["-raw"]).await;
        let grant = peer.grant(script, std::time::Duration::from_secs(2));
        let mut outputs = crate::peer::start_single(peer.call_with(ONE, &grant));
        let (values, ended) = rest(&mut outputs).await;
        println!("caller: {script}: {ended:?}");
        assert!(values.is_empty() && ended.is_err(), "{script}");
        let log = peer.finish().await;
        assert_eq!(log.calls(), [ONE], "{script}");
        assert_eq!(log.events("conn").count(), 1, "{script}");
    }
}

/// Answers that stop short of a status, or are no gRPC at all. What each is called is
/// printed; that it is no success, and gives no value beyond those sent, is required.
#[tokio::test]
async fn a_malformed_answer_is_never_a_success() {
    for (script, values) in [
        ("request;headers;message 1;eos", vec![1]),
        ("request;headers;message 1;trailers x-other=1", vec![1]),
        (
            "request;headers;message 1;trailers grpc-status=nonsense",
            vec![1],
        ),
        ("request;headers;message 1;rst 0", vec![1]),
        ("request;headers;message 1;rst 2", vec![1]),
        ("request;headers;message 1;rst 8", vec![1]),
        ("request;headers;short;trailers grpc-status=0", vec![]),
        ("request;headers;short;eos", vec![]),
        ("request;headers;zipped 1;trailers grpc-status=0", vec![]),
        (
            "request;headers grpc-encoding=gzip;zipped 1;trailers grpc-status=0",
            vec![],
        ),
        (
            "request;headers;over 5000000;trailers grpc-status=0",
            vec![],
        ),
        ("request;headers :status=503;eos", vec![]),
        ("request;headers content-type=text/html;eos", vec![]),
    ] {
        let peer = Peer::start(&["-raw"]).await;
        let (got, ended) = rest(&mut peer.single(MANY, script)).await;
        println!("caller: {script}: {got:?} {ended:?}");
        assert_eq!(got, values, "{script}");
        assert!(ended.is_err(), "{script}");
        assert_eq!(peer.finish().await.calls(), [MANY], "{script}");
    }
}

/// Of those answers, the ones in which the peer plainly sent no status, or sent OK, may
/// not be told as a status it sent.
#[tokio::test]
#[ignore = "defect S1: reported as a status of the server's"]
async fn a_missing_status_is_never_shown_as_the_servers() {
    let mut wrong = Vec::new();
    for script in [
        "request;headers;message 1;eos",
        "request;headers;message 1;trailers x-other=1",
        "request;headers;short;trailers grpc-status=0",
        "request;headers;zipped 1;trailers grpc-status=0",
    ] {
        let peer = Peer::start(&["-raw"]).await;
        let (_, ended) = rest(&mut peer.single(MANY, script)).await;
        if !is_local(&ended) {
            wrong.push((script, ended));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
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
    assert!(matches!(ended, Err(Failure::Local(_) | Failure::Status(_))));
    assert!(values.len() < 64 << 20 >> 14, "everything was taken");
    assert_eq!(peer.finish().await.calls(), [MANY]);
}
