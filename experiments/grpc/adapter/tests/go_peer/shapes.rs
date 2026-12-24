//! All four shapes: one call each, the same messages in the same order at both ends.
use std::time::Duration;

use base64_free::encode;
use grpc_kind_trial::{Code, Outputs};

use crate::peer::{
    CERTIFICATES, DEADLINE, GATHER, MANY, ONE, Peer, TALK, bounded, item, next, output, rest,
    start_gather, start_single, start_talk, status,
};

const FIFTY: u32 = 50;

fn upto(last: u32) -> Vec<u32> {
    (1..=last).collect()
}

#[tokio::test]
async fn unary_is_one_call_with_one_message_each_way() {
    let peer = Peer::start(&[]).await;
    let mut outputs = peer.single(ONE, "recv 1;send 1 0");
    assert_eq!(rest(&mut outputs).await, (vec![1], Ok(())));
    peer.finish().await.assert_one(ONE, &[1], &[1], "OK");
}

#[tokio::test]
async fn server_streaming_delivers_every_message_in_order() {
    let peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "recv all;send 50 10");
    assert_eq!(rest(&mut outputs).await, (upto(FIFTY), Ok(())));
    peer.finish()
        .await
        .assert_one(MANY, &[1], &upto(FIFTY), "OK");
}

#[tokio::test]
async fn client_streaming_sends_every_message_in_order_and_half_closes_once() {
    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.gather(GATHER, "recv all;send 1 0");
    for number in upto(FIFTY) {
        bounded("a send", inputs.send(&item(number, 30)))
            .await
            .expect("accepted");
    }
    inputs.close().expect("closed");
    assert_eq!(rest(&mut outputs).await, (vec![1], Ok(())));
    let log = peer.finish().await;
    log.assert_one(GATHER, &upto(FIFTY), &[1], "OK");
    assert_eq!(log.events("eof").count(), 1);
}

#[tokio::test]
async fn bidirectional_answers_each_message_before_the_next() {
    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.talk("echo");
    for number in upto(FIFTY) {
        inputs.send(&item(number, 0)).await.expect("accepted");
        assert_eq!(output(&mut outputs).await, number);
    }
    inputs.close().expect("closed");
    assert_eq!(rest(&mut outputs).await, (vec![], Ok(())));
    let log = peer.finish().await;
    log.assert_one(TALK, &upto(FIFTY), &upto(FIFTY), "OK");
    assert_eq!(log.events("eof").count(), 1);
}

/// Both directions at once, neither waiting for the other.
#[tokio::test]
async fn bidirectional_streams_are_independent() {
    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.talk("duplex 60 3000");
    let sending = async {
        for number in upto(FIFTY) {
            inputs.send(&item(number, 3000)).await.expect("accepted");
        }
        inputs.close().expect("closed");
    };
    let ((), got) = bounded("both", async { tokio::join!(sending, rest(&mut outputs)) }).await;
    assert_eq!(got, (upto(60), Ok(())));
    peer.finish()
        .await
        .assert_one(TALK, &upto(FIFTY), &upto(60), "OK");
}

#[tokio::test]
async fn no_messages_is_still_one_call() {
    // The peer sends nothing: no value, and success.
    let peer = Peer::start(&[]).await;
    assert_eq!(
        rest(&mut peer.single(MANY, "recv all")).await,
        (vec![], Ok(()))
    );
    peer.finish().await.assert_one(MANY, &[1], &[], "OK");

    // The caller sends nothing: only the half-close.
    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.gather(GATHER, "recv all;send 1 0");
    inputs.close().expect("closed");
    assert_eq!(rest(&mut outputs).await, (vec![1], Ok(())));
    peer.finish().await.assert_one(GATHER, &[], &[1], "OK");

    let peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.talk("recv all");
    inputs.close().expect("closed");
    assert_eq!(rest(&mut outputs).await, (vec![], Ok(())));
    peer.finish().await.assert_one(TALK, &[], &[], "OK");
}

/// The server speaks first: three values with input open and nothing sent.
#[tokio::test]
async fn the_server_may_speak_first() {
    let mut peer = Peer::start(&[]).await;
    let (mut inputs, mut outputs) = peer.talk("send 3 0;gate more;recv all;send 1 0");
    for number in 1..=3 {
        assert_eq!(output(&mut outputs).await, number);
    }
    // No input message was made up to open the call.
    assert_eq!(peer.progress().await.received, 0);
    peer.command("open more");
    inputs.send(&item(1, 0)).await.expect("accepted");
    inputs.close().expect("closed");
    assert_eq!(rest(&mut outputs).await, (vec![4], Ok(())));
    peer.finish()
        .await
        .assert_one(TALK, &[1], &[1, 2, 3, 4], "OK");
}

/// UNAVAILABLE and RESOURCE_EXHAUSTED are what gRPC retry policies repeat, and a status
/// without response headers is the one case a gRPC library may repeat by itself. Here
/// one caller action stays one call, for every shape.
#[tokio::test]
async fn an_error_is_never_answered_with_a_second_call() {
    for (number, code) in [(14, Code::Unavailable), (8, Code::ResourceExhausted)] {
        for start in ["", "headers;"] {
            for method in [ONE, MANY, GATHER, TALK] {
                let peer = Peer::start(&[]).await;
                let script = format!("{start}recv all;fail {number} again?");
                let call = peer.call(method, &script);
                let (mut outputs, input) = begin(method, call).await;
                assert_eq!(
                    rest(&mut outputs).await,
                    (vec![], status(code)),
                    "{method} {script}"
                );
                drop(input);
                let name = format!("{code:?}");
                peer.finish().await.assert_one(method, &[1], &[], &name);
            }
        }
    }
}

/// Dispatch any shape with one item and end its input. The input handle is returned
/// so that the caller decides when it is dropped.
async fn begin(
    method: &str,
    call: grpc_kind_trial::Interaction,
) -> (Outputs, Option<grpc_kind_trial::Inputs>) {
    if method == ONE || method == MANY {
        return (start_single(call), None);
    }
    let (mut inputs, outputs) = if method == GATHER {
        start_gather(call)
    } else {
        start_talk(call)
    };
    inputs.send(&item(1, 0)).await.expect("accepted");
    inputs.close().expect("closed");
    (outputs, Some(inputs))
}

/// The schema comes from the peer's own reflection service, then every shape is called.
#[tokio::test]
async fn every_shape_works_over_either_reflection_version() {
    const V1: &str = "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo";
    const V1ALPHA: &str = "/grpc.reflection.v1alpha.ServerReflection/ServerReflectionInfo";
    for (mode, streams) in [
        ("v1", &[V1][..]),
        ("v1alpha", &[V1, V1ALPHA]),
        ("both", &[V1]),
    ] {
        for method in [ONE, MANY, GATHER, TALK] {
            let peer = Peer::start(&["-reflection", mode]).await;
            let call = peer.attempt(method, "recv all;send 1 0").await;
            let (mut outputs, _input) = begin(method, call).await;
            assert_eq!(
                rest(&mut outputs).await,
                (vec![1], Ok(())),
                "{mode} {method}"
            );
            let log = peer.finish().await;
            assert_eq!(log.calls(), [streams, &[method]].concat(), "{mode}");
            assert_eq!(log.numbers("in"), [1]);
            assert_eq!(log.numbers("out"), [1]);
            assert_eq!(log.done("code"), "OK");
        }
    }
}

#[tokio::test]
async fn metadata_and_deadline_arrive_as_granted_and_nothing_else_does() {
    let peer = Peer::start(&[]).await;
    let bytes = [0, 255, 10, 128, 61];
    let grant = peer
        .grant("recv 1;send 1 0", Duration::from_secs(20))
        .with_metadata("x-trial", "first, with a comma")
        .and_then(|grant| grant.with_metadata("x-trial", "second"))
        .and_then(|grant| grant.with_binary_metadata("x-trial-bin", &bytes))
        .expect("metadata");
    let mut outputs = start_single(peer.call_with(ONE, &grant));
    assert_eq!(rest(&mut outputs).await, (vec![1], Ok(())));
    let addr = peer.addr;
    let log = peer.finish().await;
    let call = log.events("call").next().expect("a call");
    assert_eq!(call["trial"], "first, with a comma,second");
    assert_eq!(call["bin"], encode(&bytes));
    assert_eq!(call["authority"], addr.to_string());
    let left: u64 = call["left_ms"].parse().expect("a deadline arrived");
    assert!((15_000..=20_000).contains(&left), "{left}");
    let mut extra: Vec<_> = call["keys"].split(',').collect();
    extra.retain(|key| !["x-script", "x-trial", "x-trial-bin"].contains(key));
    let protocol = [
        ":authority",
        "content-type",
        "grpc-accept-encoding",
        "grpc-timeout",
        "te",
        "user-agent",
    ];
    assert!(extra.iter().all(|key| protocol.contains(key)), "{extra:?}");
}

/// The same over TLS, with the certificate checked against the test authority.
#[tokio::test]
async fn every_shape_works_over_tls() {
    for method in [ONE, MANY, GATHER, TALK] {
        let peer = Peer::start(&["-tls", CERTIFICATES]).await;
        let call = peer.call(method, "recv all;send 1 0");
        let (mut outputs, _input) = begin(method, call).await;
        assert_eq!(rest(&mut outputs).await, (vec![1], Ok(())), "{method}");
        peer.finish().await.assert_one(method, &[1], &[1], "OK");
    }
}

/// The adapter offers no compression, so a server that asks what is accepted sends
/// plain messages.
#[tokio::test]
async fn a_server_that_wants_to_compress_sends_plain_messages() {
    let peer = Peer::start(&[]).await;
    let mut outputs = peer.single(MANY, "gzip;recv all;send 3 3000");
    assert_eq!(rest(&mut outputs).await, (vec![1, 2, 3], Ok(())));
    let log = peer.finish().await;
    log.assert_one(MANY, &[1], &[1, 2, 3], "OK");
    let refused = &log.events("gzip").next().expect("asked")["error"];
    assert!(
        refused.contains("unable to set send compressor"),
        "{refused}"
    );
}

/// A terminal repeats and opens nothing.
#[tokio::test]
async fn asking_again_after_the_end_opens_nothing() {
    let peer = Peer::start(&[]).await;
    let grant = peer.grant("recv 1;fail 5 gone", DEADLINE);
    let mut outputs = start_single(peer.call_with(ONE, &grant));
    for _ in 0..3 {
        let event = next(&mut outputs).await;
        assert!(
            matches!(
                event,
                grpc_kind_trial::Event::Failed(grpc_kind_trial::Failure::Status {
                    code: Code::NotFound,
                    ..
                })
            ),
            "{event:?}"
        );
    }
    peer.finish().await.assert_one(ONE, &[1], &[], "NotFound");
}

/// Base64 for the one comparison above, so no crate is added for it.
mod base64_free {
    pub fn encode(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for group in bytes.chunks(3) {
            let mut bits = 0;
            for at in 0..3 {
                bits = bits << 8 | usize::from(group.get(at).copied().unwrap_or(0));
            }
            for at in 0..4 {
                if at <= group.len() {
                    text.push(char::from(TABLE[bits >> (18 - 6 * at) & 63]));
                } else {
                    text.push('=');
                }
            }
        }
        text
    }
}
