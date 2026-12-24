//! What the kind's rows leave out.
use std::{sync::Arc, time::Duration};

use grpc_kind_trial::{
    Class, EvaluationError, Event, Failure, Grant, GrpcBinding, Interaction, LocalFailure, Outputs,
    Refusal, ResolveError, SendError,
};
use openbindings::JsonValue;
use prost::Message as _;
use prost_types::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    MethodDescriptorProto, ServiceDescriptorProto,
    field_descriptor_proto::{Label, Type},
};
use tokio::{net::TcpListener, time::timeout};

use crate::{
    Jsonata, LONG, PATIENCE, content, document, evaluating, json,
    peer::{Peer, Step},
};

/// `t.v1.S` over `M { string s = 1; }`: `U` unary, `W` server-streaming, `B` bidirectional.
fn schema() -> JsonValue {
    let method = |name: &str, client, server| MethodDescriptorProto {
        name: Some(name.into()),
        input_type: Some(".t.v1.M".into()),
        output_type: Some(".t.v1.M".into()),
        client_streaming: Some(client),
        server_streaming: Some(server),
        ..MethodDescriptorProto::default()
    };
    let field = FieldDescriptorProto {
        name: Some("s".into()),
        number: Some(1),
        label: Some(Label::Optional.into()),
        r#type: Some(Type::String.into()),
        ..FieldDescriptorProto::default()
    };
    let file = FileDescriptorProto {
        name: Some("t.proto".into()),
        package: Some("t.v1".into()),
        syntax: Some("proto3".into()),
        message_type: vec![DescriptorProto {
            name: Some("M".into()),
            field: vec![field],
            ..DescriptorProto::default()
        }],
        service: vec![ServiceDescriptorProto {
            name: Some("S".into()),
            method: vec![
                method("U", false, false),
                method("W", false, true),
                method("B", true, true),
            ],
            ..ServiceDescriptorProto::default()
        }],
        ..FileDescriptorProto::default()
    };
    content(&FileDescriptorSet { file: vec![file] }.encode_to_vec())
}

fn data(method: &str, members: &str) -> String {
    format!(r#"{{"selector":"t.v1.S/{method}",{members}}}"#)
}

async fn call(peer: &Peer, method: &str, members: &str, grant: &Grant) -> Interaction {
    let location = format!("grpc://{}", peer.addr);
    let document = document(&location, Some(&schema()), &data(method, members));
    let binding = document.binding("call.api").expect("the binding");
    let attempt = GrpcBinding::attempt(&binding, grant).await;
    attempt.expect("a call that can start").1
}

fn start(call: Interaction, input: &str) -> Result<Outputs, Refusal> {
    match call {
        Interaction::Unary(call) => call.start(Some(&json(input))),
        Interaction::ServerStreaming(call) => call.start(Some(&json(input))),
        other => panic!("takes an input stream: {other:?}"),
    }
}

async fn next(outputs: &mut Outputs) -> Event {
    timeout(PATIENCE, outputs.next()).await.expect("in time")
}

/// `M { s: "a" }`.
const A: &[u8] = b"\x0a\x01a";
/// Ends only at a limit of the evaluator: the first never returns, the second asks for a text
/// larger than its memory. JSONata itself ends one above 10 million characters with an error.
const ENDLESS: [&str; 2] = [
    "($again := function($n) { $again($n + 1) }; $again(0))",
    "$pad('secret', 9000000)",
];

/// GRPC-P-72: an evaluation that goes past a bound fails, and as any failure of `input` and
/// `output` does. What is said names neither the expression nor a value.
#[tokio::test]
async fn an_evaluation_without_end_is_stopped_and_fails() {
    for expression in ENDLESS {
        let peer = Peer::start().await;
        let (grant, _) = evaluating(peer.addr, LONG);
        let members = format!(r#""input":"{{'s': {expression}}}""#);
        let refused = start(call(&peer, "U", &members, &grant).await, "{}").err();
        let Some(Refusal::Input(why)) = refused else {
            panic!("{expression}: {refused:?}");
        };
        let class = Refusal::Input(why.clone()).class();
        assert_eq!(class, Some(Class::NotSupported), "{expression}");
        let said = why.to_string();
        assert!(said.contains("input") && said.contains("limit"), "{said}");
        assert!(
            !said.contains("again") && !said.contains("secret"),
            "{said}"
        );
        assert_eq!(peer.now().connections, 0, "{expression}: nothing was sent");

        let mut peer = Peer::start().await;
        let (grant, _) = evaluating(peer.addr, LONG);
        let members = format!(r#""output":"s = 'a' ? 'first' : {expression}""#);
        peer.does(Step::Message(A.to_vec()));
        peer.does(Step::Message(Vec::new()));
        peer.does(Step::Message(A.to_vec()));
        let mut outputs = start(call(&peer, "W", &members, &grant).await, "{}").expect("sent");
        let first = next(&mut outputs).await;
        assert!(
            matches!(&first, Event::Output(value) if value.text() == r#""first""#),
            "{first:?}"
        );
        let end = next(&mut outputs).await;
        let Event::Failed(Failure::Local(LocalFailure::ResponseDecode(why))) = &end else {
            panic!("{expression}: {end:?}");
        };
        let said = why.to_string();
        assert!(said.contains("output") && said.contains("limit"), "{said}");
        assert!(
            !said.contains("again") && !said.contains("secret"),
            "{said}"
        );
        peer.until("the reset", |seen| seen.reset.is_some()).await;
    }
}

/// A stream stays a stream: values that nobody takes are not adapted ahead, and the server is
/// held back.
#[tokio::test]
async fn a_slow_reader_still_slows_the_server() {
    let mut peer = Peer::start().await;
    let (grant, evaluator) = evaluating(peer.addr, LONG);
    let note = [b"\x0a\x80\x80\x01".as_slice(), &[b'n'; 16 * 1024]].concat();
    let frame = note.len();
    peer.does(Step::Endless(note));
    let call = call(&peer, "W", r#""output":"$length(s)""#, &grant).await;
    let mut outputs = start(call, "{}").expect("sent");
    let first = next(&mut outputs).await;
    assert!(matches!(&first, Event::Output(value) if value.text() == "16384"));
    // Still when half a second brings nothing more.
    let mut before = 0;
    let mut stood = peer.until("a message", |seen| seen.sent > 0).await.sent;
    while stood != before {
        before = stood;
        tokio::time::sleep(Duration::from_millis(500)).await;
        stood = peer.now().sent;
    }
    let bytes = stood * frame;
    assert!(
        bytes < 4 * 1024 * 1024,
        "{bytes} bytes for a reader that stands still"
    );
    // The value taken, the one that waits in the channel and the one that waits for it.
    assert!(evaluator.evaluations() <= 3, "{}", evaluator.evaluations());
    for _ in 0..200 {
        assert!(matches!(next(&mut outputs).await, Event::Output(_)));
    }
    let more = peer
        .until("the server goes on", |seen| seen.sent > stood)
        .await;
    assert_eq!(more.calls.len(), 1);
}

/// What had arrived when the time was over is still the caller's (GRPC-P-47), one value when
/// the one before it is taken. All of them at once would hold a caller who sees none of it
/// for as long as the server likes.
#[tokio::test]
async fn what_arrived_before_the_deadline_is_adapted_when_it_is_taken() {
    const SENT: usize = 100;
    let deadline = Duration::from_secs(2);
    let mut peer = Peer::start().await;
    let (grant, evaluator) = evaluating(peer.addr, deadline);
    for _ in 0..SENT {
        peer.does(Step::Message(A.to_vec()));
    }
    let call = call(&peer, "W", r#""output":"s""#, &grant).await;
    let mut outputs = start(call, "{}").expect("sent");
    peer.until("the end of the call", |seen| seen.reset.is_some())
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    for taken in 0..SENT {
        // One waits in the channel and one, from before the deadline, for its place there.
        let ahead = evaluator.evaluations() - taken;
        assert!(ahead <= 2, "{ahead} ahead of the {taken} taken");
        let event = next(&mut outputs).await;
        assert!(matches!(&event, Event::Output(value) if value.text() == r#""a""#));
    }
    let end = next(&mut outputs).await;
    assert!(
        matches!(
            end,
            Event::Failed(Failure::Local(LocalFailure::DeadlineElapsed))
        ),
        "{end:?}"
    );
}

/// A stream whose every message gives no value waits for nobody, and still ends in time or
/// when the caller says so.
#[tokio::test]
async fn an_endless_stream_without_a_value_ends_at_the_deadline_or_when_cancelled() {
    let short = Duration::from_millis(500);
    for (deadline, cancelled) in [(short, false), (LONG, true)] {
        let mut peer = Peer::start().await;
        let (grant, evaluator) = evaluating(peer.addr, deadline);
        peer.does(Step::Endless(A.to_vec()));
        let call = call(&peer, "W", r#""output":"()""#, &grant).await;
        let mut outputs = start(call, "{}").expect("sent");
        let want = if cancelled {
            let quiet = timeout(short, outputs.next()).await;
            assert!(quiet.is_err(), "no value, no end: {quiet:?}");
            outputs.cancel();
            LocalFailure::Cancelled
        } else {
            LocalFailure::DeadlineElapsed
        };
        let end = next(&mut outputs).await;
        assert!(
            matches!(&end, Event::Failed(Failure::Local(why)) if *why == want),
            "{end:?}"
        );
        assert!(evaluator.evaluations() > 1, "each message by itself");
        peer.until("the reset", |seen| seen.reset.is_some()).await;
    }
}

/// A host that evaluates nothing refuses an expression, and one that evaluates refuses a text
/// that is none (GRPC-D-05). Both come before anything is dialed, before the schema is asked
/// for and before the transport is settled (GRPC-P-53).
#[tokio::test]
async fn an_expression_the_host_cannot_evaluate_is_refused_before_anything_is_dialed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let schema = schema();
    let plain = Grant::new(addr, LONG)
        .expect("grant")
        .authorize_reflection();
    let evaluating = plain.clone().with_evaluator(Arc::new(Jsonata::default()));
    let syntax = |member| Refusal::Expression {
        member,
        why: EvaluationError::Syntax,
    };
    let rows = [
        (&plain, r#""input":"{'s': id}""#, Refusal::NoEvaluator),
        (&plain, r#""output":"s""#, Refusal::NoEvaluator),
        (&evaluating, r#""input":"{'s': ""#, syntax("input")),
        (&evaluating, r#""output":"s =""#, syntax("output")),
    ];
    for (grant, members, want) in rows {
        // The bare address elects no transport, which would be refused too.
        for location in [format!("grpc://{addr}"), addr.to_string()] {
            for content in [Some(&schema), None] {
                let document = document(&location, content, &data("U", members));
                let binding = document.binding("call.api").expect("the binding");
                let case = format!("{location}, {members}, content: {}", content.is_some());
                let error = GrpcBinding::attempt(&binding, grant).await.err();
                assert_eq!(error, Some(ResolveError::Refused(want.clone())), "{case}");
                let error = GrpcBinding::resolve_reflecting(&binding, grant).await.err();
                assert_eq!(error, Some(ResolveError::Refused(want.clone())), "{case}");
                if content.is_some() {
                    // The schema alone needs no host.
                    let resolved = GrpcBinding::resolve(&binding).expect("resolves");
                    let error = resolved.authorize(grant).err();
                    assert_eq!(error, Some(want.clone()), "{case}");
                }
            }
        }
    }
    let dialed = timeout(Duration::from_millis(100), listener.accept()).await;
    assert!(dialed.is_err(), "nothing was dialed");
}

/// G-311: whether an input can be sent is known before the transport is settled, so a host can
/// refuse it instead of asking for context (GRPC-P-53). The bare address elects none here.
#[tokio::test]
async fn an_input_is_judged_before_the_transport_is_settled() {
    let mut peer = Peer::start().await;
    let (grant, _) = evaluating(peer.addr, LONG);
    let grant = grant.with_max_message_bytes(8);
    let resolved = |method, members| {
        let location = peer.addr.to_string();
        let document = document(&location, Some(&schema()), &data(method, members));
        let binding = document.binding("call.api").expect("the binding");
        GrpcBinding::resolve(&binding).expect("resolves")
    };
    let (map, expression) = (
        r#""input":{"s":"id"}"#,
        r#""input":"{'s': $uppercase(id)}""#,
    );
    for members in [map, expression] {
        for method in ["U", "B"] {
            let binding = resolved(method, members);
            let check = |input: &str| binding.check_input(Some(&json(input)), &grant);
            assert_eq!(check(r#"{"id":"a"}"#), Ok(()), "{method} {members}");
            // No request value of the type, and one past the host's bound.
            let refused = check(r#"{"id":["a"]}"#);
            assert!(matches!(refused, Err(Refusal::Input(_))), "{refused:?}");
            let refused = check(r#"{"id":"abcdefgh"}"#);
            assert!(
                matches!(refused, Err(Refusal::InputBound(_))),
                "{refused:?}"
            );
            assert!(binding.authorize(&grant).is_err(), "no transport yet");
        }
    }
    // Without a value a unary call still applies `input`, and a stream never does.
    let fails = r#""input":"{'s': $error('no')}""#;
    let refused = resolved("U", fails).check_input(None, &grant);
    assert!(matches!(refused, Err(Refusal::Input(_))), "{refused:?}");
    assert_eq!(resolved("B", fails).check_input(None, &grant), Ok(()));
    assert_eq!(resolved("U", map).check_input(None, &grant), Ok(()));
    assert_eq!(peer.now().connections, 0);

    // The call says the same once it can start.
    let grant = grant.elect_plaintext();
    let Interaction::Unary(call) = resolved("U", map).authorize(&grant).expect("authorized") else {
        panic!("U is unary");
    };
    let _outputs = call.start(Some(&json(r#"{"id":"a"}"#))).expect("sent");
    let seen = peer.until("the message", |seen| seen.half_closed).await;
    assert_eq!(seen.messages, [A]);
}

/// `input` sees one value at a time and in order, also on a call whose server spoke first, and
/// a repeated member name is refused as it is without `input`.
#[tokio::test]
async fn a_map_never_chooses_between_two_members_of_one_name() {
    let mut peer = Peer::start().await;
    let grant = Grant::new(peer.addr, LONG).expect("grant");
    let map = r#""input":{"s":"id"}"#;
    let Interaction::Bidirectional(start) = call(&peer, "B", map, &grant).await else {
        panic!("B is bidirectional");
    };
    let (mut inputs, _outputs) = start.start();
    let twice = json(r#"{"id":"a","id":"b"}"#);
    let sent = inputs.send(&twice).await;
    assert!(matches!(sent, Err(SendError::Refused(_))), "{sent:?}");
    assert_eq!(peer.now().connections, 0);

    let Interaction::Bidirectional(start) = call(&peer, "B", map, &grant).await else {
        panic!("B is bidirectional");
    };
    let (mut inputs, _outputs) = start.start();
    for name in ["a", "b"] {
        let value = json(&format!(r#"{{"id":"{name}","other":[{{"x":1}}]}}"#));
        inputs.send(&value).await.expect("sent");
    }
    inputs.close().expect("closed");
    let seen = peer
        .until("the end of input", |seen| seen.half_closed)
        .await;
    assert_eq!(seen.messages, [b"\x0a\x01a", b"\x0a\x01b"]);
}
