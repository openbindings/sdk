//! Where an answer is complete, and what follows it. A complete answer decides the
//! outcome, whatever comes after it; before that, the end of the stream or the connection
//! is a failure without a status (GRPC-P-52). A call is sent again only when the peer said
//! that it never processed it and nothing of an answer arrived (GRPC-P-59). The names
//! G-362 to G-379 are the kind's vectors for the same questions.
use std::time::{Duration, Instant};

use grpc_kind_trial::{Code, Failure, Inputs, LocalFailure, NoStatus, Outputs, SendError};
use openbindings::JsonValue;
use tokio::time::sleep;

use crate::peer::{
    DEADLINE, GATHER, Log, MANY, ODD_ONE, ONE, Peer, TALK, bounded, item, local, no_status, output,
    rest, start_gather, start_single, start_talk, status, timed_out,
};

const SHORT: Duration = Duration::from_millis(300);
/// What a call that is sent again would be answered with.
const ANSWERED: &str = "headers;message 1;trailers grpc-status=0";

async fn raw() -> Peer {
    Peer::start(&["-raw"]).await
}

/// One call with one item sent. A streamed input stays open.
async fn begin(
    peer: &Peer,
    method: &str,
    script: &str,
    deadline: Duration,
) -> (Option<Inputs>, Outputs) {
    let call = peer.call_with(method, &peer.grant(script, deadline));
    let (mut inputs, outputs) = match method {
        GATHER => start_gather(call),
        TALK => start_talk(call),
        _ => return (None, start_single(call)),
    };
    inputs.send(&item(1, 0)).await.expect("accepted");
    (Some(inputs), outputs)
}

/// Whether the message reaches a caller of this method as soon as it arrives.
fn streams(method: &str) -> bool {
    matches!(method, MANY | TALK)
}

/// The messages of each call in the peer's record, in the order the calls came.
fn received(log: &Log) -> Vec<Vec<u32>> {
    let messages = |call: &str| {
        log.events("in")
            .filter(|record| record["id"] == call)
            .map(|record| record["seq"].parse().expect("a number"))
            .collect()
    };
    log.events("call")
        .map(|record| messages(&record["id"]))
        .collect()
}

/// G-365 to G-369: the connection closes, or the stream is reset with any code, after the
/// status. The answer stands, for all four shapes, with input still open, and also when
/// the caller reads it only later.
#[tokio::test]
async fn a_complete_answer_stands_whatever_follows() {
    let mut wrong = Vec::new();
    for method in [ONE, MANY, GATHER, TALK] {
        let peer = raw().await;
        let mut calls = 0;
        for after in [
            "fin",
            "sleep 50;close",
            "goaway 1 0;fin",
            "goaway 0 2;fin",
            "rst 0",
            "rst 8",
            "rst 2",
            "rst 7",
            "sleep 50;rst 0",
            "sleep 50;rst 8",
        ] {
            for (code, pause) in [(0, 0), (0, 150), (5, 0), (5, 150)] {
                let script =
                    format!("recv 1;headers;message 1;trailers grpc-status={code};{after}");
                let (inputs, mut outputs) = begin(&peer, method, &script, DEADLINE).await;
                calls += 1;
                sleep(Duration::from_millis(pause)).await;
                let got = rest(&mut outputs).await;
                let values = if code == 0 || streams(method) {
                    vec![1]
                } else {
                    vec![]
                };
                let ended = if code == 0 {
                    Ok(())
                } else {
                    status(Code::NotFound)
                };
                if got != (values, ended) {
                    println!("caller: {method} {script}, read after {pause} ms: {got:?}");
                    wrong.push((method, script, pause, got));
                }
                if let Some(mut inputs) = inputs {
                    let late = bounded("a late send", inputs.send(&item(2, 0))).await;
                    assert_eq!(late, Err(SendError::Ended));
                }
            }
        }
        assert_eq!(peer.finish().await.calls(), vec![method; calls]);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Several values and the status have arrived, the connection is gone, and only then does
/// the caller start to read.
#[tokio::test]
async fn unread_values_of_a_complete_answer_survive_the_connection() {
    for method in [MANY, TALK] {
        let mut peer = raw().await;
        let script =
            "recv 1;headers;message 1;message 2;message 3;message 4;trailers grpc-status=0;fin";
        let (_inputs, mut outputs) = begin(&peer, method, script, DEADLINE).await;
        peer.event("done", |_| true).await;
        sleep(Duration::from_millis(200)).await;
        assert_eq!(rest(&mut outputs).await, (vec![1, 2, 3, 4], Ok(())));
        assert_eq!(peer.finish().await.calls(), [method]);
    }
}

/// G-370: the answer is complete long before the timeout, and the caller reads it after.
/// The timeout is about the RPC, which is over.
#[tokio::test]
async fn a_timeout_after_a_complete_answer_changes_nothing() {
    let mut wrong = Vec::new();
    for (method, count) in [
        (ONE, 1),
        (GATHER, 1),
        (MANY, 1),
        (MANY, 2),
        (MANY, 3),
        (MANY, 20),
        (TALK, 3),
    ] {
        for (code, ended) in [(0, Ok(())), (5, status(Code::NotFound))] {
            let mut peer = raw().await;
            let messages: String = (1..=count).map(|seq| format!("message {seq};")).collect();
            let script = format!("recv 1;headers;{messages}trailers grpc-status={code}");
            let (_inputs, mut outputs) = begin(&peer, method, &script, SHORT).await;
            peer.event("done", |_| true).await;
            sleep(2 * SHORT).await;
            let got = rest(&mut outputs).await;
            let values = if code == 0 || streams(method) {
                (1..=count).collect()
            } else {
                vec![]
            };
            if got != (values, ended) {
                println!("caller: {method} with {count}, status {code}: {got:?}");
                wrong.push((method, count, code, got));
            }
            assert_eq!(peer.finish().await.calls(), [method]);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A message that has arrived is a value, whether or not the caller has taken it yet. When
/// the call then ends without a complete answer, and not because the caller gave it up, the
/// caller gets every value and then the failure (GRPC-P-47). The client answers a PING that
/// follows the messages, so it had them.
#[tokio::test]
async fn unread_values_survive_an_end_without_a_status() {
    let arrived = "headers;message 1;message 2;message 3;message 4;ping";
    let mut wrong = Vec::new();
    for (end, deadline, failure) in [
        ("gone", SHORT, local(LocalFailure::DeadlineElapsed)),
        ("fin", DEADLINE, no_status(NoStatus::ConnectionLost)),
        ("rst 2", DEADLINE, no_status(NoStatus::Reset { code: 2 })),
        ("rst 8", DEADLINE, no_status(NoStatus::Reset { code: 8 })),
        ("goaway 0 0", DEADLINE, no_status(NoStatus::ConnectionLost)),
    ] {
        for method in [MANY, TALK] {
            let mut peer = raw().await;
            let script = format!("recv 1;{arrived};{end}");
            let (_inputs, mut outputs) = begin(&peer, method, &script, deadline).await;
            peer.at("ping").await;
            sleep(3 * SHORT).await;
            let got = rest(&mut outputs).await;
            println!("caller: {method} {end}: {got:?}");
            if got != (vec![1, 2, 3, 4], failure.clone()) {
                wrong.push((method, end, got));
            }
            assert_eq!(peer.finish().await.calls(), [method]);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Messages of a few bytes, each in a frame of its own and all within the window, while the
/// caller stands still. h2 lets some 10600 of them wait and then closes the connection, a
/// guard against a server that makes its reader hold far more than it sends. That limit is
/// kept by decision (README, "Unsupported forms and limitations"). What had come is the
/// caller's, in order, and the end says why there is no more, although the server's OK was
/// on its way.
#[tokio::test]
async fn too_many_tiny_messages_end_the_call_of_a_slow_caller_and_say_why() {
    let peer = raw().await;
    let script = "request;headers;tiny 20000;trailers grpc-status=0";
    let mut outputs = peer.single(MANY, script);
    assert_eq!(output(&mut outputs).await, 1);
    sleep(Duration::from_millis(1500)).await;
    let (values, ended) = rest(&mut outputs).await;
    let log = peer.finish().await;
    println!("caller: {} more values, {ended:?}", values.len());
    assert_eq!(ended, no_status(NoStatus::OwnLimit));
    log.assert_last_word("goaway", "ENHANCE_YOUR_CALM");
    let last = u32::try_from(values.len()).expect("few") + 1;
    assert!((10_000..12_000).contains(&last), "{last}");
    assert!(values.into_iter().eq(2..=last));
    assert_eq!(log.calls(), [MANY]);
}

/// What the test above lets pass: no GOAWAY, only on Windows and only with a connection that
/// was cut off. 10053 and 10054 are WSAECONNABORTED and WSAECONNRESET, 10060 is a timeout.
#[test]
fn only_windows_may_drop_a_last_word_and_only_with_the_connection() {
    const CALM: &str = "ENHANCE_YOUR_CALM";
    let record = |event: &str, key: &str, value: &str| {
        let fields = [("event", event), (key, value)];
        (fields.map(|(key, value)| (key.to_owned(), value.to_owned()))).into()
    };
    for (codes, errno, elsewhere, on_windows) in [
        (&[CALM][..], "0", true, true),
        (&[CALM], "10053", true, true),
        (&[], "10053", false, true),
        (&[], "10054", false, true),
        (&[], "10060", false, false),
        (&[], "0", false, false),
        (&["NO_ERROR"], "10053", false, false),
        (&["NO_ERROR", CALM], "10053", false, false),
        (&[CALM, CALM], "0", false, false),
    ] {
        let goaways = codes.iter().map(|code| record("goaway", "code", code));
        let log = Log(goaways.chain([record("connend", "errno", errno)]).collect());
        let passes = [false, true].map(|windows| log.last_word(windows, "goaway", CALM));
        assert_eq!(passes, [elsewhere, on_windows], "{codes:?}, {errno}");
    }
}

/// The same when this side ends the call over an input it cannot send.
#[tokio::test]
async fn unread_values_survive_a_rejected_input() {
    let mut peer = raw().await;
    let script = "recv 1;headers;message 1;message 2;message 3;message 4;ping;gone";
    let (inputs, mut outputs) = begin(&peer, TALK, script, DEADLINE).await;
    peer.at("ping").await;
    let unfit = JsonValue::parse(r#"{"nobody declares this":1}"#).expect("JSON");
    let refused = bounded("a refusal", inputs.expect("open").send(&unfit)).await;
    assert!(
        matches!(refused, Err(SendError::Rejected(_))),
        "{refused:?}"
    );
    let (values, ended) = rest(&mut outputs).await;
    assert!(
        matches!(ended, Err(Failure::Local(LocalFailure::InputRejected(_)))),
        "{ended:?}"
    );
    assert_eq!(values, [1, 2, 3, 4]);
    peer.event("done", |_| true).await;
    assert_eq!(peer.finish().await.calls(), [TALK]);
}

/// G-362 to G-364: a GOAWAY that covers the call ends nothing, before the answer, between
/// two values, and while the caller still sends.
#[tokio::test]
async fn goaway_that_covers_the_call_ends_nothing() {
    let after = "sleep 100;message 2;trailers grpc-status=0";
    for (method, script, values) in [
        (
            ONE,
            "request;goaway 1 0;sleep 100;headers;message 1;trailers grpc-status=0".to_owned(),
            vec![1],
        ),
        (
            MANY,
            format!("request;headers;message 1;goaway 1 0;{after}"),
            vec![1, 2],
        ),
        // The last stream identifier a server gives before it knows which will be the last.
        (
            MANY,
            format!("request;headers;message 1;goaway 2147483647 0;{after}"),
            vec![1, 2],
        ),
    ] {
        let peer = raw().await;
        let got = rest(&mut peer.single(method, &script)).await;
        assert_eq!(got, (values, Ok(())), "{script}");
        assert_eq!(peer.finish().await.calls(), [method], "{script}");
    }

    let mut peer = raw().await;
    let script = "recv 1;goaway 1 0;recv 1;headers;message 1;request;trailers grpc-status=0";
    let (mut inputs, mut outputs) = peer.talk(script);
    inputs.send(&item(1, 0)).await.expect("accepted");
    peer.at("goaway 1 0").await;
    sleep(Duration::from_millis(100)).await;
    inputs.send(&item(2, 0)).await.expect("still open");
    assert_eq!(output(&mut outputs).await, 1);
    inputs.close().expect("closed");
    assert_eq!(rest(&mut outputs).await, (vec![], Ok(())));
    assert_eq!(received(&peer.finish().await), [[1, 2]]);
}

/// G-371 to G-373, G-376 and G-377: the answer is not complete, and nothing says that the
/// call was never processed, or something of the answer had arrived. A failure without a
/// status, and one call, although a second one would be answered well.
#[tokio::test]
async fn an_answer_cut_short_is_a_failure_and_is_not_sent_again() {
    let lost = NoStatus::ConnectionLost;
    let reset = |code| NoStatus::Reset { code };
    let mut wrong = Vec::new();
    for (method, script, values, why) in [
        // NO_ERROR does not make the answer a complete one.
        (ONE, "headers;message 1;rst 0", vec![], reset(0)),
        (ONE, "goaway 1 0;fin", vec![], lost),
        (ONE, "goaway 1 0;sleep 50;fin", vec![], lost),
        (ONE, "fin", vec![], lost),
        (ONE, "headers x-request-id=r-1;rst 7", vec![], reset(7)),
        (MANY, "headers;message 1;rst 7", vec![1], reset(7)),
        (MANY, "headers;message 1;goaway 0 0;fin", vec![1], lost),
    ] {
        let peer = raw().await;
        let script = format!("request;{script}|request;{ANSWERED}");
        let got = rest(&mut peer.single(method, &script)).await;
        println!("caller: {script}: {got:?}");
        let calls = received(&peer.finish().await);
        if got != (values, no_status(why)) || calls != [[1]] {
            wrong.push((script, got, calls));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// G-378 and G-379: the peer refuses the call after the caller has gone, or after its
/// timeout. Nobody waits for a second one, so there is none.
#[tokio::test]
async fn a_refusal_after_the_callers_own_end_is_not_sent_again() {
    let mut peer = raw().await;
    let script = format!("recv 1;gone;rst 7|recv 1;{ANSWERED}");
    let (_inputs, mut outputs) = begin(&peer, GATHER, &script, DEADLINE).await;
    peer.event("in", |_| true).await;
    outputs.cancel();
    let cancelled = local(LocalFailure::Cancelled);
    assert_eq!(rest(&mut outputs).await, (vec![], cancelled));
    peer.event("done", |_| true).await;
    let log = peer.finish().await;
    assert_eq!(received(&log), [[1]]);
    // A cancellation, in HTTP/2's own word for it (gRPC over HTTP/2, "Errors").
    let reset = log.events("rst").next().expect("a reset");
    assert_eq!(reset["code"], "CANCEL");
    // Its input was never closed, and does not look as if it was.
    assert!(log.events("data").all(|record| record["eos"] == "false"));

    let mut peer = raw().await;
    let script = format!("request;sleep 600;rst 7|request;{ANSWERED}");
    let (_, mut outputs) = begin(&peer, ONE, &script, SHORT).await;
    let elapsed = local(LocalFailure::DeadlineElapsed);
    assert_eq!(rest(&mut outputs).await, (vec![], elapsed));
    peer.event("done", |_| true).await;
    assert_eq!(received(&peer.finish().await), [[1]]);
}

/// G-374 and G-375: the peer says it never processed the call, and nothing of an answer
/// arrived. Ending there and sending again are both right. What is sent again starts with
/// every message already sent, unchanged and in order, and its answer is the outcome.
#[tokio::test]
async fn an_unprocessed_call_fails_or_is_sent_again_whole() {
    let lost = NoStatus::ConnectionLost;
    for (method, script, why) in [
        (ONE, "request;goaway 0 0", lost),
        (ONE, "request;goaway 0 0;sleep 50;close", lost),
        (ONE, "request;goaway 0 11", lost),
        (ONE, "request;rst 7", NoStatus::Reset { code: 7 }),
        (GATHER, "recv 2;rst 7", NoStatus::Reset { code: 7 }),
        (GATHER, "recv 2;goaway 0 0", lost),
    ] {
        let mut peer = raw().await;
        let script = format!("{script}|request;{ANSWERED}");
        let (inputs, mut outputs) = begin(&peer, method, &script, Duration::from_secs(3)).await;
        let mut sent = vec![1];
        if let Some(mut inputs) = inputs {
            inputs.send(&item(2, 0)).await.expect("accepted");
            sent.push(2);
            // The refusal has arrived by now, so a further value belongs to a second call.
            peer.event("done", |_| true).await;
            sleep(Duration::from_millis(100)).await;
            if bounded("a third send", inputs.send(&item(3, 0)))
                .await
                .is_ok()
            {
                sent.push(3);
            }
            let _ = inputs.close();
        }
        let (values, ended) = rest(&mut outputs).await;
        println!("caller: {script}: {values:?} {ended:?}");
        let calls = received(&peer.finish().await);
        let first = if method == GATHER { &sent[..2] } else { &sent };
        assert_eq!(calls[0], first, "{script}");
        match &calls[1..] {
            [] => assert_eq!((values, ended), (vec![], no_status(why)), "{script}"),
            [again] => {
                assert_eq!(again, &sent, "{script}: sent again");
                assert_eq!((values, ended), (vec![1], Ok(())), "{script}");
            }
            more => panic!("{script}: {} further calls", more.len()),
        }
    }
}

/// A single answer nobody can read is judged only once its call has ended OK. Another
/// status leaves it without a use and is the outcome (GRPC-P-46).
#[tokio::test]
async fn a_status_outranks_a_single_answer_that_cannot_be_read() {
    let mut wrong = Vec::new();
    for method in [ONE, GATHER] {
        for answer in ["junk", "zipped 1", "message 1;message 2", "message 1;junk"] {
            for wait in ["", "sleep 100;"] {
                for code in [14, 0] {
                    let peer = raw().await;
                    let script =
                        format!("recv 1;headers;{answer};{wait}trailers grpc-status={code}");
                    let (_inputs, mut outputs) = begin(&peer, method, &script, DEADLINE).await;
                    let (values, ended) = rest(&mut outputs).await;
                    println!("caller: {method} {script}: {values:?} {ended:?}");
                    let right = if code == 14 {
                        ended == status(Code::Unavailable)
                    } else {
                        unusable(&ended)
                    };
                    if !values.is_empty() || !right {
                        wrong.push((method, script, values, ended));
                    }
                    assert_eq!(peer.finish().await.calls(), [method]);
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The failure that is this side's own judgment of what the server sent.
fn unusable(ended: &Result<(), Failure>) -> bool {
    matches!(
        ended,
        Err(Failure::Local(
            LocalFailure::ResponseDecode(_)
                | LocalFailure::ResponseCompressed
                | LocalFailure::ResponseCardinality { .. }
        ))
    )
}

/// Waiting for that status does not outlast the timeout, also when the messages nobody can
/// use never stop.
#[tokio::test]
async fn a_single_answer_that_never_ends_stops_at_the_timeout() {
    for args in [&[][..], &["-gzip-always"]] {
        let mut peer = Peer::start(args).await;
        let grant = peer.grant("recv 1;send 1000000 3000", 2 * SHORT);
        let began = Instant::now();
        let mut outputs = start_single(peer.call_with(ODD_ONE, &grant));
        let (values, ended) = rest(&mut outputs).await;
        let took = began.elapsed();
        println!("caller: {args:?}: {ended:?} after {took:?}");
        assert!(values.is_empty(), "{values:?}");
        assert!(timed_out(&ended), "{ended:?}");
        assert!(took >= 2 * SHORT && took < 6 * SHORT, "{took:?}");
        peer.event("done", |_| true).await;
        assert_eq!(peer.finish().await.calls(), [ODD_ONE]);
    }
}

/// In a stream the first message nobody can read ends the call when it arrives, and the
/// peer, which would wait for ever, is told (GRPC-P-46).
#[tokio::test]
async fn a_streamed_message_that_cannot_be_read_ends_the_call_at_once() {
    for method in [MANY, TALK] {
        for unread in ["junk", "zipped 2"] {
            let mut peer = raw().await;
            let script = format!("recv 1;headers;message 1;{unread};gone");
            let (_inputs, mut outputs) = begin(&peer, method, &script, DEADLINE).await;
            let (values, ended) = rest(&mut outputs).await;
            assert_eq!(values, [1], "{script}");
            assert!(unusable(&ended), "{script}: {ended:?}");
            let reset = peer.event("rst", |_| true).await;
            assert_eq!(reset["code"], "CANCEL", "{script}");
            assert_eq!(peer.finish().await.calls(), [method]);

            // A status right behind it comes too late to decide.
            let peer = raw().await;
            let script = format!("recv 1;headers;message 1;{unread};trailers grpc-status=14");
            let (_inputs, mut outputs) = begin(&peer, method, &script, DEADLINE).await;
            let (values, ended) = rest(&mut outputs).await;
            assert_eq!(values, [1], "{script}");
            assert!(unusable(&ended), "{script}: {ended:?}");
            assert_eq!(peer.finish().await.calls(), [method]);
        }
    }
}
