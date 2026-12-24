//! How a call ends: values already given stand, one response counts only with OK, and
//! the server's status is told as the server gave it.
use std::time::Duration;

use grpc_kind_trial::{Code, Event, Failure, LocalFailure, SendError};
use tokio::time::sleep;

use crate::peer::{
    GATHER, MANY, ODD_GATHER, ODD_ONE, ONE, Peer, TALK, bounded, item, local, output, rest, status,
};

#[tokio::test]
async fn a_late_failure_keeps_the_values_already_given() {
    let peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv all;send 3 0;fail 13 late");
    assert_eq!(
        rest(&mut outputs).await,
        (vec![1, 2, 3], status(Code::Internal))
    );
    peer.finish()
        .await
        .assert_one(MANY, &[1], &[1, 2, 3], "Internal");

    // The same with the caller's input still open.
    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.talk("recv 1;send 3 0;fail 13 late");
    inputs.send(&item(1, 0)).await.expect("accepted");
    assert_eq!(
        rest(&mut outputs).await,
        (vec![1, 2, 3], status(Code::Internal))
    );
    drop(inputs);
    peer.finish()
        .await
        .assert_one(TALK, &[1], &[1, 2, 3], "Internal");
}

/// The failure has long arrived when the caller reads the first value. Nothing is lost.
#[tokio::test]
async fn a_failure_never_overtakes_values_the_caller_has_not_read_yet() {
    let mut peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv all;send 40 3000;fail 13 late");
    peer.event("done", |_| true).await;
    sleep(Duration::from_millis(300)).await;
    let all: Vec<u32> = (1..=40).collect();
    assert_eq!(
        rest(&mut outputs).await,
        (all.clone(), status(Code::Internal))
    );
    peer.finish().await.assert_one(MANY, &[1], &all, "Internal");
}

/// grpc-go sends the response message and then a failure. The caller gets the failure
/// and never the value.
#[tokio::test]
async fn a_single_response_followed_by_a_failure_gives_no_output() {
    let peer = Peer::start(&[]).await;
    let mut outputs = peer.single(ODD_ONE, "recv 1;send 1 0;fail 13 late");
    assert_eq!(rest(&mut outputs).await, (vec![], status(Code::Internal)));
    peer.finish()
        .await
        .assert_one(ODD_ONE, &[1], &[1], "Internal");

    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.gather(ODD_GATHER, "recv all;send 1 0;fail 13 late");
    inputs.send(&item(1, 0)).await.expect("accepted");
    inputs.close().expect("closed");
    assert_eq!(rest(&mut outputs).await, (vec![], status(Code::Internal)));
    peer.finish()
        .await
        .assert_one(ODD_GATHER, &[1], &[1], "Internal");
}

/// While the status is outstanding the one value is held, not handed out.
#[tokio::test]
async fn a_single_response_waits_for_the_status() {
    let mut peer = Peer::start(&[]).await;
    let mut outputs = peer.single(ODD_ONE, "recv 1;send 1 0;gate status");
    peer.at("gate status").await;
    let early = tokio::time::timeout(Duration::from_millis(300), outputs.next()).await;
    assert!(early.is_err(), "{early:?} before the status");
    peer.command("open status");
    assert_eq!(rest(&mut outputs).await, (vec![1], Ok(())));
    peer.finish().await.assert_one(ODD_ONE, &[1], &[1], "OK");
}

#[tokio::test]
async fn a_single_response_method_with_none_or_two_fails() {
    for (script, sent, received) in [
        ("recv all", vec![], 0),
        ("recv all;send 2 0", vec![1, 2], 2),
    ] {
        let expected = || local(LocalFailure::ResponseCardinality { received });
        let peer = Peer::start(&[]).await;
        let mut outputs = peer.single(ODD_ONE, script);
        assert_eq!(rest(&mut outputs).await, (vec![], expected()), "{script}");
        let log = peer.finish().await;
        assert_eq!(log.calls(), [ODD_ONE]);
        assert_eq!(log.numbers("out"), sent);

        let peer = Peer::start(&[]).await;
        let (mut inputs, mut outputs) = peer.gather(ODD_GATHER, script);
        inputs.close().expect("closed");
        assert_eq!(rest(&mut outputs).await, (vec![], expected()), "{script}");
        assert_eq!(peer.finish().await.calls(), [ODD_GATHER]);
    }
}

/// The server ends the call while the caller could still send. Its status is the
/// outcome, later input goes nowhere, and no half-close is made up.
#[tokio::test]
async fn the_server_may_end_the_call_before_input_ends() {
    for (end, outcome, code) in [
        ("", Ok(()), "OK"),
        (
            ";fail 9 enough",
            status(Code::FailedPrecondition),
            "FailedPrecondition",
        ),
    ] {
        let peer = Peer::start(&[]).await;
        let (mut inputs, mut outputs) = peer.talk(&format!("recv 1;send 1 0{end}"));
        inputs.send(&item(1, 0)).await.expect("accepted");
        assert_eq!(rest(&mut outputs).await, (vec![1], outcome));
        let late = bounded("a late send", inputs.send(&item(2, 0))).await;
        assert_eq!(late, Err(SendError::Ended));
        let log = peer.finish().await;
        log.assert_one(TALK, &[1], &[1], code);
        assert_eq!(log.events("eof").count(), 0);
    }

    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.gather(GATHER, "recv 1;send 1 0");
    inputs.send(&item(1, 0)).await.expect("accepted");
    assert_eq!(rest(&mut outputs).await, (vec![1], Ok(())));
    let late = bounded("a late send", inputs.send(&item(2, 0))).await;
    assert_eq!(late, Err(SendError::Ended));
    peer.finish().await.assert_one(GATHER, &[1], &[1], "OK");
}

/// Every code gRPC defines, and one it does not, with a message that needs percent
/// encoding, typed details and trailers. The caller learns the code.
#[tokio::test]
async fn every_status_arrives_as_the_server_gave_it() {
    let peer = Peer::start(&[]).await;
    for number in (1..=16).chain([99]) {
        let script = format!("recv 1;fail {number} 100% (details follow)");
        let mut outputs = peer.single(ONE, &script);
        let code = Code::from_i32(number);
        assert_eq!(rest(&mut outputs).await, (vec![], status(code)), "{number}");
    }
    assert_eq!(peer.finish().await.calls(), [ONE; 17]);
}

/// The server compresses although the caller offered nothing. This side does not read
/// that, and says so as its own finding: the server sent OK.
#[tokio::test]
async fn an_unreadable_compression_is_never_shown_as_the_servers_status() {
    let compressed = || local(LocalFailure::ResponseCompressed);
    let peer = Peer::start(&["-gzip-always"]).await;
    let got = rest(&mut peer.single(ONE, "recv 1;send 1 3000")).await;
    assert_eq!(got, (vec![], compressed()));
    peer.finish().await.assert_one(ONE, &[1], &[1], "OK");

    let mut peer = Peer::start(&["-gzip-always"]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 1 3000;hold");
    assert_eq!(rest(&mut outputs).await, (vec![], compressed()));
    // The server is told, before its own shutdown could end the call.
    peer.event("done", |_| true).await;
    peer.finish().await.assert_cancelled(MANY);
}

/// The message is a diagnostic beside the code, decoded as the server wrote it.
#[tokio::test]
async fn the_servers_message_arrives_as_it_was_written() {
    let peer = Peer::start(&[]).await;
    let mut outputs = peer.single(ONE, "recv 1;fail 9 100% (details follow)");
    match crate::peer::next(&mut outputs).await {
        Event::Failed(Failure::Status { code, message }) => {
            assert_eq!(code, Code::FailedPrecondition);
            let message = message.expect("a message");
            assert_eq!(message.as_untrusted_str(), "100% (details follow)");
        }
        other => panic!("{other:?}"),
    }
    peer.finish()
        .await
        .assert_one(ONE, &[1], &[], "FailedPrecondition");
}

/// Values given before the failure are the ones the peer sent, one at a time.
#[tokio::test]
async fn values_arrive_as_they_are_sent() {
    let mut peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "send 1 0;gate two;send 1 0;gate end");
    assert_eq!(output(&mut outputs).await, 1);
    let early = tokio::time::timeout(Duration::from_millis(200), outputs.next()).await;
    assert!(early.is_err(), "{early:?} before it was sent");
    peer.command("open two");
    assert_eq!(output(&mut outputs).await, 2);
    peer.command("open end");
    assert_eq!(rest(&mut outputs).await, (vec![], Ok(())));
    peer.finish().await.assert_one(MANY, &[], &[1, 2], "OK");
}
