//! The kind's own rows, made by `rows.py` from `adaptation.json` at commit d687146 of the
//! draft of the kind's specification.
use std::time::Duration;

use grpc_kind_trial::{
    EvaluationError, Event, Failure, Grant, GrpcBinding, Inputs, Interaction, LocalFailure,
    Outputs, Refusal, ResolveError,
};
use openbindings::{JsonKind, JsonRef, JsonValue};
use tokio::{sync::watch, task::JoinHandle, time::timeout};
use tonic::codegen::http::HeaderValue;

use crate::{
    LONG, PATIENCE, content, document, evaluating,
    peer::{Peer, Step},
    unhex,
};

const ROWS: &str = include_str!("rows.json");
/// The rows whose expression openbindings-jsonata declines, as its own tests say it does. The
/// kind lets an evaluator fail what it cannot give (GRPC-P-72), so the call has to be refused
/// unsent. What these rows ask for is not shown here.
const DECLINED: [&str; 1] = ["G-309"];

fn text(value: JsonRef<'_>) -> String {
    value.as_str().expect("a text").into_owned()
}

fn elements<'v>(value: JsonRef<'v>, name: &str) -> Vec<JsonRef<'v>> {
    let found = value.get(name).and_then(JsonRef::elements);
    found.into_iter().flatten().collect()
}

/// `[[name, value], ...]`: a value as text, or as octets sent raw or in Base64.
fn fields(value: JsonRef<'_>) -> Vec<(String, Vec<u8>)> {
    elements(value, "metadata")
        .into_iter()
        .map(|field| {
            let [name, value]: [_; 2] = (field.elements().expect("a pair").collect::<Vec<_>>())
                .try_into()
                .expect("a pair");
            let octets = if let Some(raw) = value.get("raw") {
                unhex(&text(raw))
            } else if let Some(hex) = value.get("hex") {
                let octets = tonic::metadata::MetadataValue::from_bytes(&unhex(&text(hex)));
                octets.as_encoded_bytes().to_vec()
            } else {
                text(value).into_bytes()
            };
            (text(name), octets)
        })
        .collect()
}

/// Reads the outputs as they come, which also opens a bidirectional call.
struct Reader {
    /// Whether the caller takes nothing for now.
    held: watch::Sender<bool>,
    values: watch::Receiver<Vec<JsonValue>>,
    end: JoinHandle<Event>,
}

impl Reader {
    fn start(mut outputs: Outputs) -> Self {
        let (given, values) = watch::channel(Vec::new());
        let (held, mut hold) = watch::channel(false);
        let end = tokio::spawn(async move {
            loop {
                // A wait that began before the hold gives way to it.
                let event = tokio::select! {
                    biased;
                    Ok(_) = hold.wait_for(|held| *held) => None,
                    event = outputs.next() => Some(event),
                };
                match event {
                    None => drop(hold.wait_for(|held| !held).await),
                    Some(Event::Output(value)) => given.send_modify(|values| values.push(value)),
                    Some(end) => return end,
                }
            }
        });
        Self { held, values, end }
    }
}

fn equal(values: &[JsonValue], want: &[JsonRef<'_>]) -> bool {
    values.len() == want.len()
        && values.iter().zip(want).all(|(value, want)| {
            let want = JsonValue::parse(text(*want)).expect("JSON");
            value.semantic_eq(&want) == Some(true)
        })
}

fn octets(messages: &[JsonRef<'_>]) -> Vec<Vec<u8>> {
    let hex = |message: &JsonRef<'_>| text(message.get("hex").expect("octets"));
    messages
        .iter()
        .map(|message| unhex(&hex(message)))
        .collect()
}

/// How the invocation ended, in the corpus's words, with the refusal's class or the code.
fn outcome(end: &Result<Event, ResolveError>) -> (&'static str, &'static str) {
    let refusal = |refusal: &Refusal| match refusal {
        Refusal::Expression { why, .. } if *why == EvaluationError::Syntax => "notValid",
        Refusal::Expression { why, .. } if *why == EvaluationError::Unsupported => "declined",
        Refusal::Input(_) => "cannotBeSent",
        _ => "another",
    };
    match end {
        Err(ResolveError::BindingData(_)) => ("refused", "notValid"),
        Err(ResolveError::Slot(_)) => ("refused", "unusable"),
        Err(ResolveError::Refused(why)) => ("refused", refusal(why)),
        Err(_) => ("refused", "another"),
        Ok(Event::Completed) => ("success", ""),
        Ok(Event::Failed(Failure::Refused(why))) => ("refused", refusal(why)),
        Ok(Event::Failed(Failure::Status { .. })) => ("unsuccessful", "openbindings.grpc.status"),
        Ok(Event::Failed(Failure::Local(LocalFailure::ResponseDecode(_)))) => {
            ("unsuccessful", "openbindings.grpc.response")
        }
        Ok(Event::Failed(_)) => ("exchangeFailure", ""),
        Ok(Event::Output(_)) => unreachable!("no end"),
    }
}

/// The two sides of one call. A single input stays here until the row gives or closes it.
enum Call {
    Single(Option<Interaction>),
    Stream(Inputs),
}

async fn run(row: JsonRef<'_>, set: &JsonValue) {
    let id = text(row.get("id").expect("an id"));
    let (data, expected) = (
        row.get("data").expect("data"),
        row.get("expected").expect("an end"),
    );
    let mut peer = Peer::start().await;
    let location = text(row.get("location").expect("a location"));
    let scheme = if location.contains("://") {
        "grpc://"
    } else {
        ""
    };
    let document = document(&format!("{scheme}{}", peer.addr), Some(set), &data.text());
    // Only an expression needs an evaluator.
    let expression = |name| (data.get(name)).is_some_and(|value| value.kind() == JsonKind::String);
    let mut grant = if expression("input") || expression("output") {
        evaluating(peer.addr, LONG).0
    } else {
        Grant::new(peer.addr, LONG).expect("grant")
    };
    // The kind asks for the election only after the input was found fit (GRPC-P-53). Here the
    // host's grant has to hold it before (G-311).
    grant = grant.elect_plaintext();
    let context = row
        .get("context")
        .and_then(|context| context.get("metadata"));
    let context: Vec<_> = (context.and_then(JsonRef::members).into_iter().flatten())
        .map(|member| {
            (
                member.name.as_str().expect("a name").into_owned(),
                text(member.value),
            )
        })
        .collect();
    for (name, value) in &context {
        grant = grant.with_metadata(name, value).expect("metadata");
    }

    let mut reader = None;
    let mut refused = None;
    let mut call = None;
    let binding = document.binding("call.api").expect("the binding");
    match GrpcBinding::attempt(&binding, &grant).await {
        Err(error) => refused = Some(error),
        Ok((_, Interaction::ClientStreaming(start))) => {
            let (inputs, outputs) = start.start();
            (call, reader) = (Some(Call::Stream(inputs)), Some(Reader::start(outputs)));
        }
        Ok((_, Interaction::Bidirectional(start))) => {
            let (inputs, outputs) = start.start();
            (call, reader) = (Some(Call::Stream(inputs)), Some(Reader::start(outputs)));
        }
        Ok((_, single)) => call = Some(Call::Single(Some(single))),
    }

    for step in elements(row, "steps") {
        let input = step.get("input").map(|input| text(input));
        if input.is_some() || step.get("close").is_some() {
            let value = input.map(|input| JsonValue::parse(input).expect("JSON"));
            match (&mut call, value) {
                (Some(Call::Stream(inputs)), Some(value)) => drop(inputs.send(&value).await),
                (Some(Call::Stream(inputs)), None) => drop(inputs.close()),
                (Some(Call::Single(single)), value) => {
                    let started = match single.take() {
                        Some(Interaction::Unary(call)) => call.start(value.as_ref()),
                        Some(Interaction::ServerStreaming(call)) => call.start(value.as_ref()),
                        // The close after its one value.
                        _ => continue,
                    };
                    match started {
                        Ok(outputs) => reader = Some(Reader::start(outputs)),
                        Err(refusal) => refused = Some(ResolveError::Refused(refusal)),
                    }
                }
                (None, _) => {}
            }
        } else if let Some(server) = step.get("server") {
            peer.does(if let Some(message) = server.get("message") {
                Step::Message(unhex(&text(message)))
            } else if let Some(status) = server.get("status") {
                let status = status
                    .number_text()
                    .expect("a number")
                    .parse()
                    .expect("a code");
                Step::Status(status, fields(server))
            } else {
                Step::Headers(fields(server))
            });
        } else if let Some(observe) = step.get("observe") {
            if observe.get("opened").is_some() {
                peer.until(&id, |seen| seen.calls.len() == 1).await;
            }
            if observe.get("messages").is_some() {
                let want = octets(&elements(observe, "messages"));
                peer.until(&id, |seen| seen.messages == want).await;
            }
            if observe.get("valuesJson").is_some() {
                let want = elements(observe, "valuesJson");
                let values = &mut reader.as_mut().expect("started").values;
                let given = values.wait_for(|values| equal(values, &want));
                let given = timeout(PATIENCE, given).await;
                assert!(given.is_ok(), "{id}: not given in time");
            }
        } else if let Some(hold) = step.get("hold") {
            let reader = reader.as_ref().expect("started");
            if hold.text() == "false" {
                // Such a row is about an answer that is there, status and all.
                peer.until(&id, |seen| seen.ended).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            reader.held.send_replace(hold.text() == "true");
        } else {
            panic!("{id}: a step this runner does not know: {}", step.text());
        }
    }

    let (values, end) = match (refused, reader) {
        (Some(error), _) => (Vec::new(), Err(error)),
        (None, Some(reader)) => {
            let end = timeout(PATIENCE, reader.end).await;
            let end = end
                .unwrap_or_else(|_| panic!("{id}: no end"))
                .expect("no panic");
            (reader.values.borrow().clone(), Ok(end))
        }
        (None, None) => panic!("{id}: never started"),
    };
    if DECLINED.contains(&id.as_str()) {
        assert_eq!(outcome(&end), ("refused", "declined"), "{id}: {end:?}");
        assert_eq!(
            peer.now().connections,
            0,
            "{id}: refused, and nothing was sent"
        );
        return;
    }
    let detail = (expected.get("class").or(expected.get("code"))).map_or(String::new(), text);
    let want = text(expected.get("outcome").expect("an outcome"));
    let got = outcome(&end);
    assert_eq!(got, (want.as_str(), detail.as_str()), "{id}: {end:?}");
    let shown: Vec<_> = values.iter().map(JsonValue::text).collect();
    let want = elements(expected, "valuesJson");
    assert!(equal(&values, &want), "{id}: {shown:?}");

    let rpc = expected.get("rpc").expect("a member");
    if rpc.kind() == JsonKind::Null {
        assert_eq!(
            peer.now().connections,
            0,
            "{id}: refused, and nothing was sent"
        );
        return;
    }
    let says = |name| rpc.get(name).map(|value| value.text() == "true");
    let sent = octets(&elements(rpc, "messages"));
    let seen = peer
        .until(&id, |seen| {
            seen.messages.len() >= sent.len()
                && (says("halfClose") != Some(true) || seen.half_closed)
                && (says("cancelled") != Some(true) || seen.reset.is_some())
        })
        .await;
    assert_eq!(seen.calls, [text(rpc.get("path").expect("a path"))], "{id}");
    assert_eq!(seen.messages, sent, "{id}");
    assert_eq!(Some(seen.half_closed), says("halfClose"), "{id}");
    if says("cancelled") == Some(true) {
        assert_eq!(seen.reset, Some(h2::Reason::CANCEL), "{id}");
    }
    for (name, value) in &context {
        let got = seen.headers.get(name).map(HeaderValue::as_bytes);
        assert_eq!(got, Some(value.as_bytes()), "{id}");
    }
}

/// All of them, so that one that fails does not hide another.
#[tokio::test]
async fn the_kinds_rows_hold() {
    let rows = JsonValue::parse(ROWS).expect("the rows");
    let sets = rows.view().get("sets").expect("the sets");
    let (mut count, mut wrong) = (0, Vec::new());
    for row in elements(rows.view(), "rows") {
        let set = sets
            .get(&text(row.get("set").expect("a set")))
            .expect("the set");
        let set = match set.as_str() {
            Some(hex) => content(&unhex(&hex)),
            None => set.to_owned(),
        };
        let row = row.to_owned();
        let id = text(row.view().get("id").expect("an id"));
        count += 1;
        if tokio::spawn(async move { run(row.view(), &set).await })
            .await
            .is_err()
        {
            wrong.push(id);
        }
    }
    assert_eq!(count, 74);
    assert!(wrong.is_empty(), "{wrong:?}, each said above");
}
