//! The SDK's ordinary invocation, through the bridge, against the independent server:
//! the same questions the adapter's `go_peer` tests ask, with both ends compared.
//! A sending caller and a reading caller are polled together, as the SDK asks.
#[path = "../../../adapter/tests/go_peer/peer.rs"]
mod peer;

use std::{future::Future, time::Duration};

use grpc_kind_trial::{Code, Failure, NoStatus};
use grpc_sdk_bridge_trial::{AdapterOutcome, Bridge, Host, Reach};
use openbindings::JsonValue;
use openbindings_context::Context;
use openbindings_invocation::{
    CancellationToken, DefaultOperationInvoker, InvocationControl, InvocationError,
    InvocationInput, InvocationOutput, OperationRequest, OutputEvent,
};
use peer::{
    DEADLINE, GATHER, MANY, ODD_GATHER, ODD_ONE, ONE, Peer, TALK, bounded, item, name, seq,
    timed_out,
};

/// Every wait here polls the output, which alone drives the call.
type Ended = Result<(), InvocationError>;

async fn next<F: Future<Output = Ended>>(output: &mut InvocationOutput<F>) -> OutputEvent {
    loop {
        match bounded("an SDK event", output.next()).await {
            Some(OutputEvent::InputClosed) => {}
            Some(event) => return event,
            None => panic!("the call ended without a terminal event"),
        }
    }
}

async fn value<F: Future<Output = Ended>>(output: &mut InvocationOutput<F>) -> u32 {
    match next(output).await {
        OutputEvent::Output(value) => seq(&value),
        other => panic!("expected a value, got {other:?}"),
    }
}

/// Every value's number up to the terminal, then its code or `OK`.
async fn rest<F: Future<Output = Ended>>(output: &mut InvocationOutput<F>) -> (Vec<u32>, String) {
    let mut numbers = Vec::new();
    loop {
        match next(output).await {
            OutputEvent::Output(value) => numbers.push(seq(&value)),
            OutputEvent::Complete => return (numbers, "OK".into()),
            OutputEvent::Error(error) => return (numbers, error.code().to_owned()),
            other => panic!("unexpected {other:?}"),
        }
    }
}

fn failure(control: &InvocationControl) -> Option<Failure> {
    match control.diagnostic()?.downcast_ref::<AdapterOutcome>()? {
        AdapterOutcome::Failed(Failure::Status { code, .. }) => Some(server(*code)),
        AdapterOutcome::Failed(failure) => Some(failure.clone()),
        other => panic!("expected a failed call, got {other:?}"),
    }
}

/// The server's own status, without its message.
fn server(code: Code) -> Failure {
    Failure::Status {
        code,
        message: None,
    }
}

async fn send(input: &mut InvocationInput, numbers: impl IntoIterator<Item = u32>, size: usize) {
    for number in numbers {
        input.send(item(number, size)).await.expect("accepted");
    }
}

/// `$input`, `$output` and `$control` of one ordinary call by operation name.
macro_rules! call {
    ($peer:expr, $method:expr, $script:expr, $input:ident, $output:ident, $control:ident) => {
        call!($peer, $method, $script, DEADLINE, $input, $output, $control)
    };
    ($peer:expr, $method:expr, $script:expr, $deadline:expr, $input:ident, $output:ident, $control:ident) => {
        let host = Host::new(Reach::Only($peer.addr), $deadline);
        let invoker = DefaultOperationInvoker::new(Bridge::new(host));
        let request = OperationRequest::operation($peer.document(true), name($method))
            .with_context(context($script));
        let call = invoker
            .invoke(request, CancellationToken::new())
            .expect("admitted");
        #[allow(unused_variables)]
        let $control = call.control();
        #[allow(unused_mut)]
        let (mut $input, mut $output) = call.split();
    };
}

/// The script, as the metadata of this one call.
fn context(script: &str) -> Context {
    let text = format!(r#"{{"metadata":{{"x-script":{script:?}}}}}"#);
    Context::try_from(JsonValue::parse(&text).expect("test JSON")).expect("context")
}

fn upto(last: u32) -> Vec<u32> {
    (1..=last).collect()
}

const CANCELLED: &str = "ERR_CANCELLED";
const FAILED: &str = "ERR_EXECUTION_FAILED";
/// The server ended the call with a status other than OK (GRPC-P-51).
const STATUS: &str = "openbindings.grpc.status";

#[tokio::test]
async fn every_shape_is_one_call_with_the_same_messages_at_both_ends() {
    for (method, script, inputs, values) in [
        (ONE, "recv 1;send 1 0", 1, 1),
        (MANY, "recv all;send 50 30", 1, 50),
        (GATHER, "recv all;send 1 0", 50, 1),
        (GATHER, "recv all;send 1 0", 0, 1),
        (TALK, "echo", 50, 50),
        (TALK, "duplex 60 3000", 50, 60),
        (TALK, "recv all", 0, 0),
    ] {
        let peer = Peer::start(&[]).await;
        call!(peer, method, script, input, output, control);
        let sending = async {
            send(&mut input, 1..=inputs, 300).await;
            input.close();
        };
        let ((), got) = tokio::join!(sending, rest(&mut output));
        assert_eq!(got, (upto(values), "OK".into()), "{method} {script}");
        assert_eq!(control.undelivered_inputs(), Some(0));
        let log = peer.finish().await;
        log.assert_one(method, &upto(inputs), &upto(values), "OK");
    }
}

#[tokio::test]
async fn the_server_may_speak_first() {
    let mut peer = Peer::start(&[]).await;
    call!(
        peer,
        TALK,
        "send 3 0;gate more;recv all;send 1 0",
        input,
        output,
        control
    );
    for number in 1..=3 {
        assert_eq!(value(&mut output).await, number);
    }
    assert_eq!(peer.progress().await.received, 0);
    peer.command("open more");
    let sending = async {
        send(&mut input, [1], 0).await;
        input.close();
    };
    let ((), got) = tokio::join!(sending, rest(&mut output));
    assert_eq!(got, (vec![4], "OK".into()));
    let log = peer.finish().await;
    log.assert_one(TALK, &[1], &[1, 2, 3, 4], "OK");
}

#[tokio::test]
async fn a_late_failure_keeps_values_and_a_single_response_gives_none() {
    for (method, script, values, sent) in [
        (MANY, "recv 1;send 3 0;fail 13 late", 3, 3),
        (TALK, "recv 1;send 3 0;fail 13 late", 3, 3),
        (ODD_ONE, "recv 1;send 1 0;fail 13 late", 0, 1),
        (ODD_GATHER, "recv 1;send 1 0;fail 13 late", 0, 1),
    ] {
        let peer = Peer::start(&[]).await;
        call!(peer, method, script, input, output, control);
        let sending = async {
            send(&mut input, [1], 0).await;
            input.close();
        };
        let ((), got) = tokio::join!(sending, rest(&mut output));
        assert_eq!(got, (upto(values), STATUS.into()), "{method}");
        assert_eq!(failure(&control), Some(server(Code::Internal)));
        let log = peer.finish().await;
        log.assert_one(method, &[1], &upto(sent), "Internal");
    }
}

#[tokio::test]
async fn an_error_is_never_answered_with_a_second_call() {
    for method in [ONE, MANY, GATHER, TALK] {
        let peer = Peer::start(&[]).await;
        call!(
            peer,
            method,
            "recv 1;fail 14 again?",
            input,
            output,
            control
        );
        let sending = async {
            send(&mut input, [1], 0).await;
            input.close();
        };
        let ((), got) = tokio::join!(sending, rest(&mut output));
        assert_eq!(got, (vec![], STATUS.into()), "{method}");
        let log = peer.finish().await;
        log.assert_one(method, &[1], &[], "Unavailable");
    }
}

/// The portable outcome claims no cause. The adapter's own account beside it tells a
/// lost connection, whose outcome is unknown, from a status the server sent.
#[tokio::test]
async fn a_lost_connection_does_not_look_like_the_servers_answer() {
    let peer = Peer::start(&[]).await;
    call!(
        peer,
        MANY,
        "recv 1;send 2 0;sleep 100;cut",
        input,
        output,
        control
    );
    send(&mut input, [1], 0).await;
    input.close();
    assert_eq!(rest(&mut output).await, (vec![1, 2], FAILED.into()));
    let lost = Some(Failure::NoStatus(NoStatus::ConnectionLost));
    assert_eq!(failure(&control), lost);
    assert_eq!(peer.finish().await.calls(), [MANY]);
}

/// A dropped open input is a reset at the peer. A closed one is a normal end.
#[tokio::test]
async fn dropping_open_input_resets_and_closing_it_does_not() {
    for method in [GATHER, TALK] {
        for (script, answers) in [("recv all;send 1 0", 0), ("recv 1;send 1 0;recv all", 1)] {
            let mut peer = Peer::start(&[]).await;
            call!(peer, method, script, input, output, control);
            send(&mut input, [1], 0).await;
            // The call is under way: the peer has the first message.
            let arrived = peer.event("in", |_| true);
            if method == TALK && answers == 1 {
                assert_eq!(value(&mut output).await, 1);
                arrived.await;
            } else {
                tokio::select! {
                    _ = arrived => {}
                    event = next(&mut output) => panic!("nothing was to come yet: {event:?}"),
                }
            }
            drop(input);
            let (_, ended) = rest(&mut output).await;
            assert_eq!(ended, CANCELLED, "{method}");
            peer.event("done", |_| true).await;
            let log = peer.finish().await;
            log.assert_cancelled(method);
            assert_eq!(log.events("eof").count(), 0, "no half-close");
            assert_eq!(log.numbers("in"), [1]);
        }

        let peer = Peer::start(&[]).await;
        call!(peer, method, "recv all;send 1 0", input, output, control);
        let sending = async {
            send(&mut input, [1], 0).await;
            input.close();
            drop(input);
        };
        let ((), got) = tokio::join!(sending, rest(&mut output));
        assert_eq!(got, (vec![1], "OK".into()), "{method}");
        let log = peer.finish().await;
        log.assert_one(method, &[1], &[1], "OK");
        assert_eq!(log.events("eof").count(), 1, "one half-close");
    }
}

/// Cancelled by the control handle: before headers, between messages, half closed.
#[tokio::test]
async fn cancellation_reaches_the_peer_in_every_phase() {
    for (method, script, close, before) in [
        (ONE, "recv 1;hold", true, 0),
        (MANY, "recv 1;hold", true, 0),
        (MANY, "recv 1;send 2 0;hold", true, 2),
        (GATHER, "recv 1;hold", false, 0),
        (GATHER, "recv all;hold", true, 0),
        (TALK, "recv 1;hold", false, 0),
        (TALK, "recv 1;send 2 0;hold", false, 2),
        (TALK, "recv all;hold", true, 0),
    ] {
        let mut peer = Peer::start(&[]).await;
        call!(peer, method, script, input, output, control);
        send(&mut input, [1], 0).await;
        if close {
            input.close();
        }
        for number in 1..=before {
            assert_eq!(value(&mut output).await, number);
        }
        tokio::select! {
            () = peer.at("hold") => {}
            event = next(&mut output) => panic!("{method} {script}: {event:?}"),
        }
        control.cancel();
        assert_eq!(rest(&mut output).await, (vec![], CANCELLED.into()));
        peer.event("done", |_| true).await;
        let log = peer.finish().await;
        log.assert_cancelled(method);
        assert_eq!(
            log.events("eof").count(),
            usize::from(script.contains("all"))
        );
        drop(input);
    }
}

/// The reader takes one value and stands still: the peer stops within the window and
/// goes on when the reader does. Then the output is dropped, in a blocked write.
#[tokio::test]
async fn a_still_reader_holds_the_peer_back() {
    for size in [3 << 10, 1023 << 10] {
        let mut peer = Peer::start(&[]).await;
        call!(
            peer,
            MANY,
            &format!("recv 1;send 50000000 {size}"),
            input,
            output,
            control
        );
        send(&mut input, [1], 0).await;
        input.close();
        assert_eq!(value(&mut output).await, 1);
        let stood = peer.standstill().await;
        println!("MEASURED through the SDK, {size} byte pad: {stood:?}");
        assert!(stood.wrote <= (4 << 20) + 2 * size, "{stood:?}");
        let more = u32::try_from(stood.sent.min(3000)).expect("few") + 20;
        for number in 2..=more {
            assert_eq!(value(&mut output).await, number);
        }
        assert!(peer.standstill().await.sent > stood.sent);
        drop(output);
        peer.event("done", |_| true).await;
        peer.finish().await.assert_cancelled(MANY);
    }
}

/// The peer does not read: accepted input stays bounded, and arrives once it reads.
#[tokio::test]
async fn a_peer_that_does_not_read_holds_the_caller_back() {
    let mut peer = Peer::start(&[]).await;
    call!(
        peer,
        GATHER,
        "gate read;recv all;send 1 0",
        input,
        output,
        control
    );
    let mut accepted = 0;
    loop {
        let next = item(accepted + 1, 300_000);
        tokio::select! {
            sent = input.send(next) => sent.expect("accepted"),
            event = output.next() => panic!("nothing was to come yet: {event:?}"),
            () = tokio::time::sleep(Duration::from_millis(600)) => break,
        }
        accepted += 1;
        assert!(accepted < 200, "nothing holds the caller back");
    }
    println!("MEASURED through the SDK: {accepted} sends of 300 kB accepted");
    assert_eq!(peer.progress().await.received, 0);
    peer.command("open read");
    input.close();
    assert_eq!(rest(&mut output).await, (vec![1], "OK".into()));
    let log = peer.finish().await;
    log.assert_one(GATHER, &upto(accepted), &[1], "OK");
}

#[tokio::test]
async fn a_deadline_ends_the_call_and_the_peer_knows() {
    let mut peer = Peer::start(&[]).await;
    let (script, limit) = ("recv 1;send 1 0;hold", Duration::from_millis(700));
    call!(peer, MANY, script, limit, input, output, control);
    send(&mut input, [1], 0).await;
    input.close();
    let (values, code) = rest(&mut output).await;
    let why = failure(&control);
    // The server may see the timeout first, and its answer is then a status.
    let status = why == Some(server(Code::DeadlineExceeded));
    assert_eq!(values, [1]);
    assert_eq!(code, if status { STATUS } else { FAILED });
    assert!(
        why.clone().is_some_and(|why| timed_out(&Err(why))),
        "{why:?}"
    );
    peer.event("done", |_| true).await;
    let log = peer.finish().await;
    assert_eq!(log.calls(), [MANY]);
    assert_ne!(log.done("ctx"), "live");
}
