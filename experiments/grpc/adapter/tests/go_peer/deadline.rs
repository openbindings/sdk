//! Deadlines: the caller's, which rides to the server, and a server that gives up by
//! itself. Also a server that never ends.
use std::time::{Duration, Instant};

use grpc_kind_trial::{Code, Failure, LocalFailure};

use crate::peer::{MANY, ONE, Peer, TALK, local, output, rest, start_single, start_talk, status};

const SHORT: Duration = Duration::from_millis(700);

/// grpc-go keeps the same deadline and answers when it falls, so either side may be
/// first. A failure, in time, and the values before it stand.
#[tokio::test]
async fn the_callers_deadline_ends_a_server_that_never_does() {
    for (method, script, values) in [
        (ONE, "recv 1;hold", vec![]),
        (MANY, "recv 1;hold", vec![]),
        (MANY, "recv 1;send 2 0;hold", vec![1, 2]),
    ] {
        let mut peer = Peer::start(&[]).await;
        let began = Instant::now();
        let mut outputs = start_single(peer.call_with(method, &peer.grant(script, SHORT)));
        let (got, ended) = rest(&mut outputs).await;
        let took = began.elapsed();
        println!("caller: {ended:?} after {took:?}");
        assert_eq!(got, values);
        assert!(
            ended == local(LocalFailure::DeadlineElapsed)
                || ended == status(Code::DeadlineExceeded),
            "{ended:?}"
        );
        assert!(took >= SHORT && took < 3 * SHORT, "{took:?}");
        peer.event("done", |_| true).await;
        let log = peer.finish().await;
        assert_eq!(log.calls(), [method]);
        assert_ne!(log.done("ctx"), "live", "the server was told");
        let call = log.events("call").next().expect("a call");
        let left: u128 = call["left_ms"].parse().expect("a deadline arrived");
        assert!(left <= SHORT.as_millis());
    }
}

/// Values that keep coming do not extend it.
#[tokio::test]
async fn a_server_that_never_ends_is_ended_while_it_sends() {
    let mut peer = Peer::start(&[]).await;
    let script = "send 1 0;sleep 50;".repeat(200);
    let began = Instant::now();
    let mut outputs = start_single(peer.call_with(MANY, &peer.grant(&script, SHORT)));
    let (got, ended) = rest(&mut outputs).await;
    let took = began.elapsed();
    assert!(ended.is_err() && took < 3 * SHORT, "{ended:?} {took:?}");
    let count = u32::try_from(got.len()).expect("few");
    assert!((3..=15).contains(&count), "{got:?}");
    assert_eq!(got, (1..=count).collect::<Vec<_>>());
    peer.event("done", |_| true).await;
    let log = peer.finish().await;
    assert_eq!(log.calls(), [MANY]);
    assert_ne!(log.done("ctx"), "live");
}

#[tokio::test]
async fn an_open_exchange_ends_at_the_deadline() {
    let mut peer = Peer::start(&[]).await;
    let (inputs, mut outputs) =
        start_talk(peer.call_with(TALK, &peer.grant("send 1 0;recv all", SHORT)));
    assert_eq!(output(&mut outputs).await, 1);
    let (got, ended) = rest(&mut outputs).await;
    assert!(got.is_empty() && ended.is_err(), "{ended:?}");
    peer.event("done", |_| true).await;
    drop(inputs);
    let log = peer.finish().await;
    assert_eq!(log.calls(), [TALK]);
    assert_eq!(log.events("eof").count(), 0);
}

/// The server gives up by itself, long before the caller's deadline.
#[tokio::test]
async fn the_servers_own_deadline_is_the_servers_status() {
    let peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 1 0;sleep 100;fail 4 my own limit");
    assert_eq!(
        rest(&mut outputs).await,
        (vec![1], status(Code::DeadlineExceeded))
    );
    peer.finish()
        .await
        .assert_one(MANY, &[1], &[1], "DeadlineExceeded");
}

/// This peer reads the call and never answers, so only the caller's clock can end it.
#[tokio::test]
async fn silence_ends_as_the_callers_own_deadline() {
    for script in ["request", "request;headers", "request;headers;message 1"] {
        let mut peer = Peer::start(&["-raw"]).await;
        let mut outputs = start_single(peer.call_with(MANY, &peer.grant(script, SHORT)));
        let (_, ended) = rest(&mut outputs).await;
        assert_eq!(
            ended,
            Err(Failure::Local(LocalFailure::DeadlineElapsed)),
            "{script}"
        );
        // The peer is told, by a reset of this stream or the end of its connection.
        peer.event("rst", |record| record["code"] == "CANCEL").await;
        assert_eq!(peer.finish().await.calls(), [MANY]);
    }
}
