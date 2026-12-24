//! Takes the steps of one case, as a caller of the SDK, and hands what was seen to `judge`.
use std::{
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use grpc_kind_trial::{EvaluationError, Evaluator};
use grpc_sdk_bridge_trial::{AdapterOutcome, Bridge, Host, Reach, Reflection};
use openbindings::JsonValue;
use openbindings_context::Context;
use openbindings_invocation::{
    CancellationToken, DefaultOperationInvoker, InvocationError, InvocationOutput,
    OperationRequest, OutputEvent,
};
use openbindings_jsonata as jsonata;
use serde_json::json;
use tokio::time::{Instant, sleep_until};

use crate::{
    case::{Case, Step},
    judge::{self, Seen},
    server::Server,
};

/// The host's own limit on a call. No case comes near it.
const DEADLINE: Duration = Duration::from_secs(60);
/// How long something expected may take.
const PATIENCE: Duration = Duration::from_secs(20);
/// How long a step waits for the ones before it to have arrived, where they may never do.
const BEFORE: Duration = Duration::from_secs(3);
/// How long something unexpected gets to show itself. On the way to a local server, what a
/// case expects takes a few milliseconds.
const SETTLE: Duration = Duration::from_millis(300);
/// By how much more than a time limit is let pass.
const MARGIN: Duration = Duration::from_millis(500);

type Ended = Result<(), InvocationError>;

/// The caller's reading side, and the server's record.
struct Watch<F: Future<Output = Ended>> {
    output: InvocationOutput<F>,
    server: Server,
    values: Vec<JsonValue>,
    end: Option<Ended>,
    holding: bool,
}

impl<F: Future<Output = Ended>> Watch<F> {
    /// Takes output, unless the caller holds, and reads the server's record until `enough` or
    /// for `limit`. Whether it was enough.
    async fn until(&mut self, limit: Duration, enough: impl Fn(&Self) -> bool) -> bool {
        let last = Instant::now() + limit;
        while !enough(self) {
            tokio::select! {
                biased;
                () = self.server.read() => {}
                event = self.output.next(), if !self.holding && self.end.is_none() => match event {
                    Some(OutputEvent::Output(value)) => self.values.push(value),
                    Some(OutputEvent::InputClosed) => {}
                    Some(OutputEvent::Complete) => self.end = Some(Ok(())),
                    Some(OutputEvent::Error(error)) => self.end = Some(Err(error)),
                    other => panic!("the SDK gave {other:?}"),
                },
                () = sleep_until(last) => return enough(self),
            }
        }
        true
    }

    /// Whether the server has everything the caller gave so far.
    fn arrived(&self, given: usize, closed: bool) -> bool {
        self.server
            .rpcs()
            .last()
            .is_some_and(|rpc| rpc.messages.len() >= given && (rpc.half_closed || !closed))
    }

    /// Whether the server has the client's reset.
    fn given_up(&self) -> bool {
        let open = self.server.rpcs();
        open.last().is_some_and(|rpc| rpc.reset.is_some())
    }
}

/// What was not as the case expects, nothing if it is met, and whether the evaluator was
/// called under another name.
pub async fn run(case: &Case) -> (Vec<String>, bool) {
    let evaluator = Arc::new(Jsonata::default());
    let wrong = take_steps(case, &evaluator).await;
    (wrong, evaluator.renamed.load(Ordering::Relaxed))
}

async fn take_steps(case: &Case, evaluator: &Arc<Jsonata>) -> Vec<String> {
    let (server, ready) = Server::start(case).await;
    let document = match case.document() {
        Ok(document) => document,
        Err(why) => return vec![why],
    };
    let mut request = OperationRequest::binding(document, case.binding.clone());
    if let Some(context) = &case.context {
        let context = JsonValue::parse(context.to_string()).expect("JSON");
        request = request.with_context(Context::try_from(context).expect("context is an object"));
    }
    let invoker = DefaultOperationInvoker::new(Bridge::new(host(case, &ready, evaluator.clone())));
    let call = match invoker.invoke(request, CancellationToken::new()) {
        Ok(call) => call,
        Err(failure) => return vec![format!("the SDK does not take the request: {failure:?}")],
    };
    let control = call.control();
    let (input, output) = call.split();
    let mut input = Some(input);
    let mut watch = Watch {
        output,
        server,
        values: Vec::new(),
        end: None,
        holding: false,
    };
    let mut wrong = Vec::new();
    let (mut given, mut closed, mut early) = (0, false, None);
    let (mut together, mut gone) = (false, false);
    for (at, step) in case.steps.iter().enumerate() {
        match step {
            Step::Input(text) => {
                given += 1;
                let value = JsonValue::parse(text.as_str()).expect("an input value is JSON");
                let input = input.as_mut().expect("open input");
                tokio::select! {
                    biased;
                    // An error says that the call takes no more, which its end explains.
                    _ = input.send(value) => {}
                    _ = watch.until(PATIENCE, |_| false) => {
                        wrong.push(format!("step {at}: the input was not taken"));
                    }
                }
            }
            Step::Close(done) => {
                assert!(done);
                closed = true;
                input.as_mut().expect("open input").close();
            }
            Step::BreakOff(done) => {
                assert!(done);
                input = None;
                gone = true;
            }
            Step::Abandon(done) => {
                assert!(done);
                control.cancel();
                gone = true;
            }
            Step::ElapseMs(time) => {
                let time = Duration::from_millis(*time) + MARGIN;
                watch.until(time, |_| false).await;
            }
            Step::Hold(true) => {
                // The caller drives the call until the server has it. No value can come yet.
                watch
                    .until(BEFORE, |it| it.end.is_some() || it.arrived(given, closed))
                    .await;
                watch.holding = true;
            }
            Step::Hold(false) => watch.holding = false,
            Step::MayEnd(outcome) => {
                watch.server.tell(&json!({"again": true}));
                let opened = watch.server.rpcs().len();
                let decided = |it: &Watch<_>| it.end.is_some() || it.server.rpcs().len() > opened;
                if !watch.until(PATIENCE, decided).await {
                    wrong.push(format!("step {at}: neither an end nor another RPC"));
                }
                if watch.end.is_some() {
                    early = Some(outcome.as_str());
                    break;
                }
            }
            Step::Observe(observe) => {
                if observe.opened == Some(false) {
                    watch.until(SETTLE, |_| false).await;
                    if !watch.server.rpcs().is_empty() {
                        wrong.push(format!("step {at}: the RPC is open"));
                    }
                }
                if observe.opened == Some(true) {
                    let open = |it: &Watch<_>| !it.server.rpcs().is_empty();
                    if !watch.until(PATIENCE, open).await {
                        wrong.push(format!("step {at}: the RPC is not open"));
                    }
                }
                if let Some(messages) = &observe.messages {
                    let count = messages.len();
                    watch.until(PATIENCE, |it| it.arrived(count, false)).await;
                    let path = case
                        .expected
                        .rpc
                        .as_ref()
                        .map_or("", |rpc| rpc.path.as_str());
                    let found = judge::messages(&mut watch.server, path, messages, false).await;
                    wrong.extend(found.into_iter().map(|what| format!("step {at}: {what}")));
                }
                if let Some(values) = &observe.values_json {
                    watch
                        .until(PATIENCE, |it| it.values.len() >= values.len())
                        .await;
                    let found = judge::values(case, values, &watch.values, false);
                    wrong.extend(found.map(|what| format!("step {at}: {what}")));
                }
            }
            Step::Server(does) => {
                // Steps happen in order, so the server first gets what the caller gave.
                watch
                    .until(BEFORE, |it| it.end.is_some() || it.arrived(given, closed))
                    .await;
                if case.host.response_received && !together {
                    // Whole, so that no part of it is acted on before the rest is there.
                    watch.server.tell(&json!({"together": true}));
                    together = true;
                }
                // The call may have ended here before its reset is out, so that is no sign.
                if gone
                    && !watch.server.rpcs().is_empty()
                    && !watch.until(BEFORE, Watch::given_up).await
                {
                    wrong.push(format!(
                        "step {at}: the server got no reset from a caller that has gone"
                    ));
                }
                watch.server.tell(&json!({"server": does}));
                if case.host.response_received && does.get("status").is_some() {
                    watch.server.tell(&json!({"received": true}));
                    let received = |it: &Watch<_>| it.server.events("received").count() > 0;
                    let read = watch.until(PATIENCE, received).await
                        && watch
                            .server
                            .events("received")
                            .all(|it| it["received"] == true);
                    if !read {
                        wrong.push(format!("step {at}: the client did not read the response"));
                    }
                }
            }
        }
    }
    if case.expected.outcome.is_some() && !watch.until(PATIENCE, |it| it.end.is_some()).await {
        wrong.push("the call did not end".into());
    }
    // What the server is still to see of a call that has ended, then what it is not to see.
    if let Some(rpc) = &case.expected.rpc {
        let seen = |it: &Watch<_>| {
            it.server.rpcs().last().is_some_and(|open| {
                (open.half_closed || !rpc.half_close)
                    && (open.reset.is_some() || rpc.cancelled != Some(true))
            })
        };
        watch.until(BEFORE, seen).await;
    }
    watch.until(SETTLE, |_| false).await;
    let diagnostic = control.diagnostic();
    let seen = Seen {
        end: watch.end.take(),
        diagnostic: diagnostic
            .as_ref()
            .and_then(|told| told.downcast_ref::<AdapterOutcome>())
            .cloned(),
        values: std::mem::take(&mut watch.values),
        early,
    };
    wrong.extend(judge::judge(case, &seen, &mut watch.server).await);
    if !wrong.is_empty() {
        wrong.push(format!("seen: {:?}, {:?}", seen.end, seen.diagnostic));
        let record: Vec<String> = watch
            .server
            .record
            .iter()
            .map(|it| it.to_string())
            .collect();
        wrong.push(format!("server: {}", record.join(" ")));
    }
    drop(input);
    let Watch { output, server, .. } = watch;
    drop(output);
    server.finish().await;
    wrong
}

/// The host the format's `use` and the case's `host` describe: it reaches every destination
/// of the case, lets each be asked for its schema, trusts the server's authority and has an
/// evaluator.
fn host(case: &Case, ready: &serde_json::Value, evaluator: Arc<Jsonata>) -> Host {
    let ports: HashMap<String, u16> =
        serde_json::from_value(ready["ports"].clone()).expect("ports by destination");
    let text = |member: &str| ready[member].as_str().expect("PEM").to_owned();
    let mut host = Host::new(Reach::AnyLoopback, DEADLINE)
        .with_reflection(Reflection::SameServer)
        .asking(|_| Box::pin(async { true }))
        .with_evaluator(evaluator)
        .with_trust(text("ca").as_bytes())
        .expect("the server's authority");
    if case.host.holds_client_certificate {
        for destination in ports.keys() {
            let (chain, key) = (text("clientChain"), text("clientKey"));
            host = host
                .with_client_certificate(destination, chain.as_bytes(), key.as_bytes())
                .expect("a client certificate");
        }
    }
    if let Some(limit) = case.host.max_response_message_bytes {
        host = host.with_max_message_bytes(limit);
    }
    host.with_addresses(move |to| {
        let port = ports.get(&to.to_string().to_lowercase())?;
        Some(SocketAddr::from(([127, 0, 0, 1], *port)))
    })
}

/// The project's JSONata evaluator, as a host supplies it. It notes whether it had to be
/// called with the metadata under another name.
#[derive(Default)]
pub struct Jsonata {
    renamed: AtomicBool,
}

impl Evaluator for Jsonata {
    fn check(&self, expression: &str) -> Result<(), EvaluationError> {
        jsonata::check(expression).map_err(reason)
    }

    fn evaluate(
        &self,
        expression: &str,
        value: Option<&JsonValue>,
        metadata: Option<&JsonValue>,
    ) -> Result<Option<JsonValue>, EvaluationError> {
        match metadata {
            None => jsonata::evaluate(expression, value, &[]),
            // This evaluator binds no name but `status` and `headers`, so the metadata comes
            // under the second and is renamed before the expression sees anything.
            Some(metadata) => {
                self.renamed.store(true, Ordering::Relaxed);
                let renamed =
                    format!("($metadata := $headers; $headers := (); (\n{expression}\n))");
                jsonata::evaluate(&renamed, value, &[("headers", metadata)])
            }
        }
        .map_err(reason)
    }
}

fn reason(error: jsonata::Error) -> EvaluationError {
    match error {
        jsonata::Error::Syntax => EvaluationError::Syntax,
        jsonata::Error::Limit(_) => EvaluationError::Limit,
        jsonata::Error::Declined(_) => EvaluationError::Unsupported,
        _ => EvaluationError::Failed,
    }
}
