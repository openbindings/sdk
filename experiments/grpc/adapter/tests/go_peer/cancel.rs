//! Cancellation in every phase, and what the peer then sees: its context ends, and an
//! input side nobody closed never looks like a half-close.
use grpc_kind_trial::{Event, Failure, LocalFailure, Outputs, SendError};

use crate::peer::{GATHER, MANY, ONE, Peer, TALK, bounded, item, local, next, output, rest};

async fn assert_caller_cancelled(outputs: &mut Outputs) {
    let event = next(outputs).await;
    assert!(
        matches!(
            event,
            Event::Failed(Failure::Local(LocalFailure::Cancelled))
        ),
        "{event:?}"
    );
}

/// The peer has the call and has answered nothing, not even headers.
#[tokio::test]
async fn before_headers() {
    for method in [ONE, MANY] {
        let mut peer = Peer::start(&[]).await;
        let mut outputs = peer.single(method, "recv 1;hold");
        peer.at("hold").await;
        outputs.cancel();
        assert_caller_cancelled(&mut outputs).await;
        peer.given_up().await;
        peer.finish().await.assert_cancelled(method);
    }
    // Input open, one message read.
    for method in [GATHER, TALK] {
        let mut peer = Peer::start(&[]).await;
        let (mut inputs, mut outputs) = if method == GATHER {
            peer.gather(GATHER, "recv 1;hold")
        } else {
            peer.talk("recv 1;hold")
        };
        inputs.send(&item(1, 0)).await.expect("accepted");
        peer.at("hold").await;
        outputs.cancel();
        assert_caller_cancelled(&mut outputs).await;
        assert_eq!(
            bounded("a late send", inputs.send(&item(2, 0))).await,
            Err(SendError::Ended)
        );
        peer.given_up().await;
        let log = peer.finish().await;
        log.assert_cancelled(method);
        assert_eq!(log.events("eof").count(), 0);
        assert_eq!(log.numbers("in"), [1]);
    }
}

/// Values have arrived, more may come.
#[tokio::test]
async fn between_messages() {
    let mut peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 2 0;hold");
    assert_eq!(output(&mut outputs).await, 1);
    assert_eq!(output(&mut outputs).await, 2);
    outputs.cancel();
    assert_caller_cancelled(&mut outputs).await;
    peer.given_up().await;
    peer.finish().await.assert_cancelled(MANY);

    // The handler is reading when the caller goes away.
    let mut peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.talk("echo");
    inputs.send(&item(1, 0)).await.expect("accepted");
    assert_eq!(output(&mut outputs).await, 1);
    outputs.cancel();
    assert_caller_cancelled(&mut outputs).await;
    peer.given_up().await;
    let log = peer.finish().await;
    log.assert_cancelled(TALK);
    assert_eq!(log.events("eof").count(), 0);
    assert_eq!(log.done("code"), "Canceled");
}

#[tokio::test]
async fn after_the_half_close() {
    for method in [GATHER, TALK] {
        let mut peer = Peer::start(&[]).await;
        let (mut inputs, mut outputs) = if method == GATHER {
            peer.gather(GATHER, "recv all;hold")
        } else {
            peer.talk("recv all;hold")
        };
        inputs.send(&item(1, 0)).await.expect("accepted");
        inputs.close().expect("closed");
        peer.at("hold").await;
        outputs.cancel();
        assert_caller_cancelled(&mut outputs).await;
        peer.given_up().await;
        let log = peer.finish().await;
        log.assert_cancelled(method);
        assert_eq!(log.events("eof").count(), 1);
    }
}

/// The peer stands in a write, because the caller does not read.
#[tokio::test]
async fn while_the_peers_write_is_blocked() {
    let mut peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 100000 30000");
    assert_eq!(output(&mut outputs).await, 1);
    let stood = peer.standstill().await;
    assert!(stood.sent < 100_000);
    outputs.cancel();
    assert_caller_cancelled(&mut outputs).await;
    peer.given_up().await;
    let log = peer.finish().await;
    log.assert_cancelled(MANY);
    assert_eq!(log.done("step"), "send 100000 30000", "ended in the write");
    let sent: usize = log.done("out").parse().expect("a number");
    assert!(sent <= stood.sent + 1, "{sent} after {stood:?}");
}

/// The caller's own write is blocked, because the peer does not read. Cancelling frees
/// it at once.
#[tokio::test]
async fn while_the_callers_write_is_blocked() {
    for method in [GATHER, TALK] {
        let mut peer = Peer::start(&[]).await;
        let (mut inputs, mut outputs) = if method == GATHER {
            peer.gather(GATHER, "hold")
        } else {
            peer.talk("hold")
        };
        let big = item(1, 300_000);
        let mut accepted = 0;
        loop {
            let send = inputs.send(&big);
            match tokio::time::timeout(std::time::Duration::from_millis(500), send).await {
                Ok(sent) => sent.expect("accepted"),
                Err(_) => break,
            }
            accepted += 1;
            assert!(accepted < 200, "nothing holds the caller back");
        }
        let (blocked, ()) = bounded("the blocked send", async {
            tokio::join!(inputs.send(&big), async {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                outputs.cancel();
            })
        })
        .await;
        assert_eq!(blocked, Err(SendError::Ended));
        assert_caller_cancelled(&mut outputs).await;
        peer.given_up().await;
        let log = peer.finish().await;
        log.assert_cancelled(method);
        assert_eq!(log.events("eof").count(), 0);
    }
}

/// Dropping a handle is a cancellation too, and never a half-close.
#[tokio::test]
async fn by_dropping_a_handle() {
    let mut peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv 1;send 1 0;hold");
    assert_eq!(output(&mut outputs).await, 1);
    drop(outputs);
    peer.given_up().await;
    peer.finish().await.assert_cancelled(MANY);

    let mut peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.gather(GATHER, "recv all;send 1 0");
    inputs.send(&item(1, 0)).await.expect("accepted");
    peer.event("in", |_| true).await;
    drop(inputs);
    assert_eq!(
        rest(&mut outputs).await,
        (vec![], local(LocalFailure::InputAbandoned))
    );
    peer.given_up().await;
    let log = peer.finish().await;
    log.assert_cancelled(GATHER);
    assert_eq!(log.events("eof").count(), 0);
}

/// The peer reads until the input ends, and would say so. An input that was open when the
/// caller gave up must not end there.
#[tokio::test]
async fn an_open_input_never_looks_closed() {
    for method in [GATHER, TALK] {
        let mut peer = Peer::start(&[]).await;
        let (mut inputs, mut outputs) = if method == GATHER {
            peer.gather(GATHER, "recv all")
        } else {
            peer.talk("recv all")
        };
        inputs.send(&item(1, 0)).await.expect("accepted");
        peer.event("in", |_| true).await;
        outputs.cancel();
        assert_caller_cancelled(&mut outputs).await;
        peer.given_up().await;
        let log = peer.finish().await;
        assert_eq!(log.events("eof").count(), 0, "{method}: a half-close");
        log.assert_cancelled(method);
    }
}

/// Cancelling before anything is dispatched opens nothing at all.
#[tokio::test]
async fn before_dispatch() {
    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.gather(GATHER, "recv all;send 1 0");
    outputs.cancel();
    assert_caller_cancelled(&mut outputs).await;
    assert_eq!(inputs.send(&item(1, 0)).await, Err(SendError::Ended));
    let log = peer.finish().await;
    assert!(log.calls().is_empty());
    assert_eq!(log.events("conn").count(), 0);
}
