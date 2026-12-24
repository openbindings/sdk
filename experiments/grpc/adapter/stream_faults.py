#!/usr/bin/env python3
"""Deliberate faults for the tests against the Go peer (tests/go_peer, tests/slow_reader.rs):
in the adapter as in faults.py, and in the peer, which then misbehaves. Each named test must
run and fail. One that does not pass without a fault is not tried, and its fault is not proven.

    python3 stream_faults.py [NAME ...]        all of them, or only those named

Ends with 0 only if every fault was caught.
"""
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

from faults import green

ADAPTER = Path(__file__).resolve().parent
CALL_RS = ADAPTER / "src/call.rs"
LIMIT = 300  # seconds for building and running one test

CALL = "    let mut terminal = exchange(\n"
CALLED = "    .await;\n    shared.stop_request();\n"
RECEIVED = "        received += 1;\n        if single {\n"
END = "    if !single || end != End::Completed {\n"
ABORT = "            driver.abort();"
STOP = "            let _ = stop.send(());\n        }\n        if let Some(driver)"


def before(place: str, code: str) -> list[tuple[str, str]]:
    return [(place, code + place)]


def again(failure: str) -> list[tuple[str, str]]:
    """After this failure the RPC is opened once more, without its messages."""
    return [
        (CALL, f"    let (again, path) = (target.dial.clone(), target.path.clone());\n{CALL}"),
        (
            CALLED,
            f"""{CALLED}    if matches!(&terminal, Event::Failed({failure}))
        && let Ok(connection) = again.connect().await
    {{
        let mut grpc = Grpc::with_origin(connection.requests(), again.origin());
        if grpc.ready().await.is_ok() {{
            let none = Request::new(tokio_stream::empty::<Outgoing>());
            let _ = grpc.streaming(none, path, WireCodec).await;
        }}
    }}
""",
        )
    ]


class Fault(NamedTuple):
    name: str
    tests: list[str]  # each must fail
    edits: list[tuple[str, str]] = []  # in src/call.rs; each text must occur exactly once
    target: str = "go_peer"
    lie: str = ""  # how the peer misbehaves


FAULTS = [
    Fault(
        "retry",
        ["shapes::an_error_is_never_answered_with_a_second_call"],
        again("Failure::Status { code: tonic::Code::Unavailable, .. }"),
    ),
    # without its messages, and whether or not an answer had begun
    Fault(
        "careless-resend",
        [
            "complete::an_answer_cut_short_is_a_failure_and_is_not_sent_again",
            "complete::an_unprocessed_call_fails_or_is_sent_again_whole",
        ],
        again("Failure::NoStatus(crate::error::NoStatus::Reset { code: 7 })"),
    ),
    Fault(
        "eager-single",
        ["outcomes::a_single_response_followed_by_a_failure_gives_no_output"],
        [(RECEIVED, RECEIVED.replace("if single", "if false"))],
    ),
    Fault(
        "lost-value",
        ["shapes::server_streaming_delivers_every_message_in_order"],
        [(RECEIVED, "        received += 1;\n        if !single && received == 2 {\n            continue;\n        }\n        if single {\n")],
    ),
    Fault(
        "late-status-lost",
        ["outcomes::a_late_failure_keeps_the_values_already_given"],
        before(END, "    if !single && received > 0 {\n        return Event::Completed;\n    }\n"),
    ),
    # what follows a complete answer may undo it
    Fault(
        "undone-answer",
        [
            "complete::a_complete_answer_stands_whatever_follows",
            "complete::unread_values_of_a_complete_answer_survive_the_connection",
        ],
        before(END, """                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                if grpc.ready().await.is_err() {
                    return ended(End::NoStatus(crate::error::NoStatus::ConnectionLost));
                }
"""),
    ),
    # an answer that arrived in time is lost to a caller who reads it later
    Fault(
        "one-step-late",
        ["complete::a_timeout_after_a_complete_answer_changes_nothing"],
        [("if size > UNREAD {", "if size > UNREAD.min(0) {")],
    ),
    # a second message in a single answer decides before the status
    Fault(
        "hidden-status",
        ["complete::a_status_outranks_a_single_answer_that_cannot_be_read"],
        [(RECEIVED, "        received += 1;\n        if single && received > 1 {\n            return local(LocalFailure::ResponseCardinality { received });\n        }\n        if single {\n")],
    ),
    # what this side concludes is told as the server's status
    Fault(
        "false-status",
        ["connection::a_lost_connection_keeps_the_values_and_fails_once"],
        [("Event::Failed(Failure::NoStatus(why)),", """{
            let _ = why;
            Event::Failed(Failure::Status { code: tonic::Code::Unavailable, message: None })
        }""")],
    ),
    Fault(
        "deaf-cancel",
        ["cancel::before_headers", "cancel::by_dropping_a_handle"],
        [
            (ABORT, "            drop(driver);"),
            (STOP, STOP.replace("let _ = stop.send(())", "std::mem::forget(stop)")),
        ],
    ),
    # a cancelled input side looks like one that was closed
    Fault(
        "half-close",
        ["cancel::an_open_input_never_looks_closed"],
        [
            (ABORT, "            drop(driver);"),
            (
                "            return Poll::Ready(Some(Outgoing::Abort));",
                "            return Poll::Ready(None);",
            ),
        ],
    ),
    Fault(
        "endless-output",
        ["a_still_reader_stops_a_peer_with_small_messages"],
        [("const OUTPUT_BUFFER: usize = 1;", "const OUTPUT_BUFFER: usize = 1 << 24;")],
        target="slow_reader",
    ),
    Fault(
        "endless-input",
        ["a_peer_that_does_not_read_stops_small_sends"],
        [("const INPUT_BUFFER: usize = 1;", "const INPUT_BUFFER: usize = 1 << 24;")],
        target="slow_reader",
    ),
    Fault("peer-drops", ["shapes::server_streaming_delivers_every_message_in_order"], lie="drop"),
    Fault("peer-repeats", ["shapes::bidirectional_streams_are_independent"], lie="dup"),
    Fault("peer-reorders", ["shapes::server_streaming_delivers_every_message_in_order"], lie="swap"),
    Fault("peer-hides-its-failure", ["outcomes::a_late_failure_keeps_the_values_already_given"], lie="ok"),
    Fault("peer-changes-the-code", ["outcomes::every_status_arrives_as_the_server_gave_it"], lie="recode"),
    Fault(
        "peer-keeps-no-record",
        ["shapes::client_streaming_sends_every_message_in_order_and_half_closes_once"],
        lie="mute",
    ),
]


def run(target: str, test: str, lie: str) -> str | None:
    """Why the test did not run and fail, or None."""
    environment = {**os.environ, "TRAFFIC_PEER_LIE": lie}
    if not lie:
        del environment["TRAFFIC_PEER_LIE"]
    command = ["cargo", "test", "--locked", "--test", target, "--", "--exact", test]
    try:
        done = subprocess.run(
            command, cwd=ADAPTER, env=environment, capture_output=True, text=True, timeout=LIMIT
        )
    except subprocess.TimeoutExpired:
        return f"{test}: no result after {LIMIT} s"
    if done.returncode and re.search(rf"^test {test} .*FAILED$|^    {test}$", done.stdout, re.MULTILINE):
        return None
    output = (done.stdout + done.stderr).splitlines()
    return "\n".join([f"{test} did not run and fail", *output[-40:]])


def missed(fault: Fault, tests: list[str]) -> list[str]:
    """Why each of these tests that did not catch the fault did not."""
    original = CALL_RS.read_bytes()
    text = original.decode()
    for old, new in fault.edits:
        if text.count(old) != 1:
            return [f"its place occurs {text.count(old)} times: {old!r}"]
        text = text.replace(old, new)
    try:
        if fault.edits:
            CALL_RS.write_text(text, newline="")
        return [why for test in tests if (why := run(fault.target, test, fault.lie))]
    finally:
        if fault.edits:
            CALL_RS.write_bytes(original)


def main() -> int:
    wanted = sys.argv[1:]
    unknown = {*wanted} - {fault.name for fault in FAULTS}
    if unknown:
        sys.exit(f"no such fault: {', '.join(sorted(unknown))}")
    os.environ.pop("TRAFFIC_PEER_LIE", None)
    count = unproven = 0
    for fault in FAULTS:
        if wanted and fault.name not in wanted:
            continue
        tests = [test for test in fault.tests if green(["--test", fault.target], test)]
        red = [test for test in fault.tests if test not in tests]
        reasons = missed(fault, tests)
        count += bool(reasons)
        unproven += bool(red)
        state = "MISSED" if reasons else "NOT PROVEN" if red else "caught"
        caught = [f"{test} caught it" for test in tests] if red else tests
        said = ", ".join([*(reasons or caught), *(f"{test} does not pass without a fault" for test in red)])
        print(f"{state}  {fault.name}: {said}", flush=True)
    print(f"{count} missed, {unproven} not proven")
    return int(count + unproven > 0)


if __name__ == "__main__":
    sys.exit(main())
