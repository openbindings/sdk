use super::*;
use openbindings_http_discovery as http;
use openbindings_invocation as inv;
use openbindings_kind_description as kind;
use openbindings_source_pull as pull;
use std::cell::RefCell;
use std::future::{Future, Ready, ready};
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::Duration;

fn completed<F: Future>(f: F) -> F::Output {
    let mut pinned = std::pin::pin!(f);
    match pinned
        .as_mut()
        .poll(&mut TaskContext::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("fixture only supplies immediately ready host operations"),
    }
}

struct LocalBody<'a>(&'a [u8]);

impl http::ResponseBody for LocalBody<'_> {
    async fn read(&mut self, dst: &mut [u8]) -> Result<usize, http::RequestError> {
        let n = self.0.len().min(dst.len()).min(256);
        dst[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

struct NoDeadline;
impl http::DiscoveryTimer for NoDeadline {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
    async fn sleep_until(&self, _: Duration) {
        std::future::pending().await
    }
}

fn discovery(id: &str, n: usize) -> Value {
    if id == "origin" {
        let origin = format!("https://example.invalid/{}", "a".repeat(n));
        return measured(
            origin.len(),
            None,
            || http::ClientOptions::default().endpoint(&origin),
            |r| Outcome::new(r.expect_err("a path is outside the origin grammar").code),
        );
    }
    if id == "publication-route" {
        let doc = proof(&serde_json::to_vec(&document(json!({}))).unwrap());
        let publication = http::Publication::new(&doc, Default::default()).unwrap();
        let path = format!("{}/{}", http::WELL_KNOWN_PATH, "x".repeat(n));
        return measured(
            path.len(),
            None,
            || publication.respond("GET", &path),
            |r| {
                assert_eq!(r.status, 404);
                Outcome::new("absent")
            },
        );
    }
    let bytes = crate::core::padded_document(n);
    if id == "publication" {
        return measured(
            n,
            None,
            || http::Publication::from_bytes(&bytes, Default::default()),
            |r| {
                let published = r.expect("conformant fixture");
                Outcome::new("published")
                    .count(published.respond("GET", http::WELL_KNOWN_PATH).body.len())
            },
        );
    }
    let opts = http::ClientOptions::default();
    let token = http::CancellationToken::new();
    measured(
        n,
        None,
        || {
            completed(http::discover(
                "https://example.invalid",
                &opts,
                &token,
                &NoDeadline,
                |_| {
                    ready(Ok(http::HttpResponse {
                        final_url: None,
                        status: 200,
                        headers: vec![],
                        body: LocalBody(&bytes),
                    }))
                },
            ))
        },
        |r| {
            let r = r.expect("fixed discovery options");
            match r.outcome {
                http::DiscoveryOutcome::Found { .. } => {
                    let bytes = r.body.unwrap().len();
                    Outcome::new("found").count(bytes).bound(
                        "decoded-body-bytes",
                        bytes,
                        opts.max_document_bytes,
                    )
                }
                http::DiscoveryOutcome::BodyLimit { limit } => {
                    assert!(r.body.is_none());
                    Outcome::new("body-limit").count(limit)
                }
                _ => Outcome::new("other-discovery-outcome"),
            }
        },
    )
}

fn admitted<T, E: std::fmt::Debug>(r: Result<T, E>) -> Outcome {
    match r {
        Ok(_) => Outcome::new("admitted"),
        Err(e) => Outcome::new(format!("refused-{e:?}")),
    }
}

fn source_document(ops: Value) -> Value {
    let mut value = document(ops);
    value["sources"] = json!({"s":{"kind":"example"}});
    value
}

fn pull_material(n: usize) -> (pull::PullRequest, pull::PullResult, usize) {
    let doc = serde_json::to_vec(&source_document(json!({}))).unwrap();
    let request = pull::PullRequest::new(proof(&doc), "s");
    let claims: Vec<_> = (0..n)
        .map(|i| json!({"binding":named(i),"operation":named(i),"uses":["schemas/Item"]}))
        .collect();
    let val = exact(&json!({
        "additions":{
            "operations":object(n, |_| json!({})),
            "bindings":object(n, |i| json!({"operation":named(i),"source":"s","data":{"needs":"Item"}})),
            "schemas":{"Item":true}
        },
        "report":{"exhaustive":true,"added":claims}
    }));
    let bytes = doc.len() + val.bytes().len();
    (request, pull::PullResult::from_json(val).unwrap(), bytes)
}

struct LocalPull(pull::PullResult);
impl pull::SourcePuller for LocalPull {
    type Error = ();
    type Pull<'a> = Ready<Result<pull::PullOutcome, pull::PullFailure<()>>>;
    fn handle_pull_source(
        &self,
        _: pull::PullRequest,
        _: pull::CancellationToken,
    ) -> Self::Pull<'_> {
        ready(Ok(pull::PullOutcome::Pulled(self.0.clone())))
    }
}

fn pull(id: &str, n: usize) -> Value {
    match id {
        "pull-report-rows" => {
            let added: Vec<_> = (0..n)
                .map(|i| {
                    json!({"binding":named(i),"operation":named(i),
                "lossy":[{"reasonCode":"detail","message":"one field"}]})
                })
                .collect();
            let existing: Vec<_> = (0..n).map(|i| match i%3 {
                0 => json!({"source":named(i),"status":"stale","change":"dangerous","proposal":{"data":null}}),
                1 => json!({"binding":named(i),"status":"stale","change":"dangerous","proposal":{"data":null}}),
                _ => json!({"schema":named(i),"status":"stale","change":"dangerous","proposal":{"schema":true}}),
            }).collect();
            let omitted: Vec<_> = (0..n).map(|i| json!({"status":"invalid","reasonCode":"shape","message":"","item":named(i)})).collect();
            let value = exact(
                &json!({"exhaustive":false,"limitation":{"code":"partial","message":"one page"},
                "added":added,"existing":existing,"omitted":omitted}),
            );
            measured(
                value.bytes().len(),
                None,
                || pull::PullReport::from_json(value),
                |r| {
                    let report = r.unwrap();
                    Outcome::new("admitted").count(
                        report.added().len()
                            + report.existing().unwrap().len()
                            + report.omitted().unwrap().len(),
                    )
                },
            )
        }
        "pull-request" => {
            let value =
                exact(&json!({"interface":source_document(object(n, |_| json!({}))),"source":"s"}));
            measured(
                value.bytes().len(),
                None,
                || pull::PullRequest::from_json(&value),
                admitted,
            )
        }
        "pull-carrier" => {
            let value = exact(
                &json!({"additions":{"schemas":object(n, |_| json!(true))},"report":{"exhaustive":true,"added":[]}}),
            );
            measured(
                value.bytes().len(),
                None,
                || pull::PullResult::from_json(value),
                admitted,
            )
        }
        _ => {
            use pull::SourcePullerExt;
            let (request, result, size) = pull_material(n);
            if id == "pull-checked" {
                let provider = LocalPull(result);
                let token = pull::CancellationToken::new();
                return measured(
                    size,
                    None,
                    || completed(provider.pull_source(request, token)),
                    |r| {
                        let (_, proof) = r
                            .expect("checked fixture")
                            .into_pulled()
                            .expect("source pulled");
                        Outcome::new("conformant").count(proof.operations().len())
                    },
                );
            }
            let polls = Polls::default();
            let mut limits = pull::PullLimits::default();
            if id == "pull-entry-limit" {
                limits.max_entries = 16;
            }
            measured(
                size,
                Some(&polls),
                || result.validate_for(&request, &limits, &polls),
                |r| match r {
                    Ok(proof) => Outcome::new("conformant").count(proof.operations().len()),
                    Err(pull::PullValidationError::LimitExceeded(code)) => Outcome::new(code),
                    Err(e) => Outcome::new(format!("refused-{e:?}")),
                },
            )
        }
    }
}

// Admit an ordinary scalar-padded carrier before measuring the public handoff.
// The +1 case must reach the handoff with a valid exact owner.
fn padded_carrier(head: &str, tail: &str, n: usize) -> JsonValue {
    assert!(head.len() + tail.len() <= n);
    let mut bytes = Vec::with_capacity(n);
    bytes.extend_from_slice(head.as_bytes());
    bytes.resize(n - tail.len(), b'a');
    bytes.extend_from_slice(tail.as_bytes());
    JsonValue::parse_owned_with_limits(bytes, {
        let mut limits = openbindings::JsonLimits::default();
        limits.max_bytes = n;
        limits
    })
    .unwrap()
}

fn pull_bytes(id: &str, n: usize) -> Value {
    use pull::SourcePullerExt;
    let request_head = r#"{"interface":{"openbindings":"0.2.0","operations":{},"sources":{"s":{"kind":"example"}}},"source":"s","context":{"text":""#;
    let request_tail = r#""}}"#;
    let result_head = r#"{"additions":{},"report":{"added":[],"exhaustive":false,"limitation":{"code":"partial","message":""#;
    let result_tail = r#""}}}"#;
    let small = 256;
    let (request_len, result_len) = if id == "pull-request-bytes" {
        (n, small)
    } else {
        (small, n)
    };
    let original = padded_carrier(request_head, request_tail, request_len);
    let request = pull::PullRequest::from_json(&original).unwrap();
    let value = padded_carrier(result_head, result_tail, result_len);
    let provider = LocalPull(pull::PullResult::from_json(value).unwrap());
    let token = pull::CancellationToken::new();
    measured(
        n,
        None,
        || completed(provider.pull_source_with_limits(request, token, Default::default())),
        |r| match r {
            Ok(_) => Outcome::new("conformant"),
            Err(pull::PullError::Validation(pull::PullValidationError::LimitExceeded(code))) => {
                Outcome::new(code)
            }
            Err(e) => panic!("unexpected checked pull result: {e:?}"),
        },
    )
}

fn kind_bytes(id: &str, n: usize) -> Value {
    use kind::SourceCheckerExt;
    let head = r#"{"kind":"example","data":{"text":""#;
    let tail = r#""}}"#;
    let (request_len, response_len) = if id == "kind-request-bytes" {
        (n, 256)
    } else {
        (256, n)
    };
    let request =
        kind::CheckSourceRequest::from_json(padded_carrier(head, tail, request_len)).unwrap();
    let response =
        kind::CheckedSource::from_json(padded_carrier(head, tail, response_len)).unwrap();
    let provider = LocalCheck(response);
    let token = kind::CancellationToken::new();
    measured(
        n,
        None,
        || completed(provider.check_source_with_limits(request, token, Default::default())),
        |r| match r {
            Ok(_) => Outcome::new("checked"),
            Err(kind::KindError::LimitExceeded(code)) => Outcome::new(code),
            Err(e) => panic!("unexpected checked kind result: {e:?}"),
        },
    )
}

struct LocalKinds {
    list: RefCell<Vec<kind::KindSummary>>,
    description: Option<kind::KindDescription>,
}
impl kind::KindDescriptor for LocalKinds {
    type Error = ();
    type List<'a> = Ready<Result<Vec<kind::KindSummary>, ()>>;
    type Describe<'a> = Ready<Result<kind::KindDescription, ()>>;
    fn handle_list_kinds(&self, _: kind::CancellationToken) -> Self::List<'_> {
        ready(Ok(self.list.take()))
    }
    fn handle_describe_kind(
        &self,
        _: kind::DescribeKindRequest,
        _: kind::CancellationToken,
    ) -> Self::Describe<'_> {
        ready(self.description.clone().ok_or(()))
    }
}

fn kind_list(n: usize) -> Value {
    use kind::KindDescriptorExt;
    let rows: Vec<_> = (0..n)
        .map(|i| json!({"kind":named(i),"supports":[]}))
        .collect();
    let values = exact(&Value::Array(rows));
    let summaries = values
        .view()
        .elements()
        .unwrap()
        .map(|v| kind::KindSummary::from_json(v.to_owned()).unwrap())
        .collect();
    let provider = LocalKinds {
        list: RefCell::new(summaries),
        description: None,
    };
    let token = kind::CancellationToken::new();
    measured(
        values.bytes().len(),
        None,
        || completed(provider.list_kinds(token)),
        |r| match r {
            Ok(rows) => Outcome::new("listed").count(rows.len()).bound(
                "listed-kinds",
                rows.len(),
                kind::DescriptionLimits::default().max_listed_kinds,
            ),
            Err(kind::KindError::LimitExceeded(label)) => Outcome::new(label),
            Err(e) => Outcome::new(format!("refused-{e:?}")),
        },
    )
}

struct LocalCheck(kind::CheckedSource);
impl kind::SourceChecker for LocalCheck {
    type Error = ();
    type Check<'a> = Ready<Result<kind::CheckResult, kind::CheckFailure<()>>>;
    fn handle_check_source(
        &self,
        _: kind::CheckSourceRequest,
        _: kind::CancellationToken,
    ) -> Self::Check<'_> {
        ready(Ok(kind::CheckResult::Checked(self.0.clone())))
    }
}

fn checked_kind(id: &str, n: usize) -> Value {
    use kind::{KindDescriptorExt, SourceCheckerExt};
    let token = kind::CancellationToken::new();
    if id == "kind-check" {
        let value = exact(&json!({"kind":"example","data":object(n, |_| json!(true))}));
        let size = value.bytes().len();
        let request = kind::CheckSourceRequest::from_json(value.clone()).unwrap();
        let checker = LocalCheck(kind::CheckedSource::from_json(value).unwrap());
        return measured(
            size,
            None,
            || completed(checker.check_source(request, token)),
            admitted,
        );
    }
    let name = "k".repeat(n);
    let request = kind::DescribeKindRequest::new(name.clone()).unwrap();
    let response = exact(&json!({"kind":name,"description":"An example","supports":[]}));
    let size = request.value().value().bytes().len() + response.bytes().len();
    let descriptor = LocalKinds {
        list: RefCell::default(),
        description: Some(kind::KindDescription::from_json(response).unwrap()),
    };
    measured(
        size,
        None,
        || completed(descriptor.describe_kind(request, token)),
        admitted,
    )
}

fn kind_carriers(id: &str, n: usize) -> Value {
    if id == "kind-rejection" {
        let value =
            exact(&json!({"rejection":{"code":"example","message":"x".repeat(n),"data":true}}));
        return measured(
            value.bytes().len(),
            None,
            || kind::CheckRejection::from_json(value),
            admitted,
        );
    }
    if id == "kind-disclosures" {
        let info = json!({"description":"x".repeat(n),"executes":false});
        let value = exact(&json!({"kind":"example","description":"Example",
            "supports":[kind::CHECK_SOURCE, pull::PULL_SOURCE, inv::INVOKE_BINDING],
            "check":info,"pull":info,"invoke":info}));
        return measured(
            value.bytes().len(),
            None,
            || kind::KindDescription::from_json(value),
            admitted,
        );
    }
    let mut claims: Vec<_> = (0..n).map(named).collect();
    if id == "kind-duplicate" {
        claims[n - 1] = named(0);
    }
    let value = exact(&json!({"kind":"example","description":"A kind","supports":claims}));
    let extent = value.bytes().len();
    if id == "kind-description" {
        measured(
            extent,
            None,
            || kind::KindDescription::from_json(value),
            |r| Outcome::new("admitted").count(r.unwrap().supports().len()),
        )
    } else {
        measured(
            extent,
            None,
            || kind::KindSummary::from_json(value),
            |r| match r {
                Err(e) if e.kind() == kind::CarrierErrorKind::DuplicateSupport => {
                    Outcome::new("duplicate-support")
                }
                other => admitted(other),
            },
        )
    }
}

fn context(id: &str, n: usize) -> Value {
    let contents = object(n, |_| json!([{"a":1}]));
    let value = exact(&match id {
        "context" => contents,
        "challenge" => json!({"message":"supply context","schema":{"properties":contents}}),
        "kind-request" => json!({"kind":"example","context":contents}),
        "binding-request" => {
            json!({"interface":document(json!({"run":{}})),"binding":"b","context":contents})
        }
        "operation-request" => {
            json!({"interface":document(json!({"run":{}})),"operation":"run","context":contents})
        }
        "invocation-error" => json!({"code":"application-error","data":contents}),
        _ => unreachable!(),
    });
    let size = value.bytes().len();
    match id {
        "context" => measured(size, None, || kind::Context::try_from(value), admitted),
        "challenge" => measured(
            size,
            None,
            || kind::ContextChallenge::try_from(value),
            admitted,
        ),
        "kind-request" => measured(
            size,
            None,
            || kind::CheckSourceRequest::from_json(value),
            admitted,
        ),
        "binding-request" => measured(
            size,
            None,
            || inv::BindingRequest::from_json(&value),
            admitted,
        ),
        "operation-request" => measured(
            size,
            None,
            || inv::OperationRequest::from_json(&value),
            admitted,
        ),
        "invocation-error" => measured(
            size,
            None,
            || inv::InvocationError::from_json(&value),
            admitted,
        ),
        _ => unreachable!(),
    }
}

pub fn sample(id: &str, n: usize) -> Value {
    match id {
        "kind-request-bytes" | "kind-response-bytes" => kind_bytes(id, n),
        "pull-request-bytes" | "pull-response-bytes" => pull_bytes(id, n),
        "discovery-body" | "publication" | "publication-route" | "origin" => discovery(id, n),
        id if id.starts_with("pull-") => pull(id, n),
        "kind-description" | "kind-duplicate" | "kind-disclosures" | "kind-rejection" => {
            kind_carriers(id, n)
        }
        "kind-list" => kind_list(n),
        "binding-encode" | "operation-encode" | "terminal-encode" => encode(id, n),
        "invoke-frame" | "invoke-terminal" | "operation-prepare" | "operation-preflight" => {
            invocation(id, n)
        }
        "kind-check" | "kind-describe" => checked_kind(id, n),
        _ => context(id, n),
    }
}

pub(crate) fn pull_work_trial(n: usize, cap: usize) -> bool {
    let (request, result, _) = pull_material(n);
    let mut limits = pull::PullLimits::default();
    limits.max_relationship_work = Some(cap);
    match result.validate_for(
        &request,
        &limits,
        &std::sync::atomic::AtomicBool::new(false),
    ) {
        Ok(_) => true,
        Err(pull::PullValidationError::LimitExceeded("relationship-work")) => false,
        Err(e) => panic!("unexpected relationship ledger outcome: {e:?}"),
    }
}

struct Echo;
impl inv::InvocationSupport for Echo {
    fn can_invoke(&self, kind: &str) -> bool {
        kind == "example"
    }
}
impl inv::BindingInvoker for Echo {
    type Invoke<'a> =
        std::pin::Pin<Box<dyn Future<Output = Result<(), inv::InvocationError>> + 'a>>;
    type Preflight<'a> = Ready<Result<Option<inv::ContextChallenge>, inv::InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        _: inv::BindingRequest,
        mut io: inv::ProviderIo,
        _: inv::CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(async move {
            while let Some(value) = io.next().await {
                io.send(value).await?;
            }
            Ok(())
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        _: inv::BindingRequest,
        _: inv::CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(Ok(None))
    }
}

fn invocation(id: &str, n: usize) -> Value {
    let token = inv::CancellationToken::new();
    if id == "invoke-terminal" {
        let error =
            inv::InvocationError::new("example-error", Some(JsonValue::string("").unwrap()))
                .unwrap();
        let envelope_bytes = error.to_json().unwrap().bytes().len();
        let text = JsonValue::string(&"a".repeat(n - envelope_bytes)).unwrap();
        let error = inv::InvocationError::new("example-error", Some(text)).unwrap();
        assert_eq!(error.to_json().unwrap().bytes().len(), n);
        let attempt =
            inv::Invocation::new(Default::default(), token, |_, _| ready(Err(error))).unwrap();
        let (mut input, mut output) = attempt.split();
        input.close();
        return measured(
            n,
            None,
            || {
                completed(async {
                    while let Some(event) = output.next().await {
                        if let inv::OutputEvent::Error(error) = event {
                            return error;
                        }
                    }
                    panic!("terminal fixture returned no error");
                })
            },
            |error| {
                let len = error.to_json().unwrap().bytes().len();
                Outcome::new(error.code()).count(len).bound(
                    "terminal-bytes",
                    len,
                    inv::InvocationLimits::default().max_error_bytes,
                )
            },
        );
    }
    let schema = if id == "operation-prepare" {
        json!({"properties":object(n, |_| json!({"type":"integer"}))})
    } else {
        json!({"type":"string"})
    };
    let mut doc = source_document(json!({"run":{"input":schema,"output":{"type":"string"}}}));
    let bindings = if id == "operation-preflight" { n } else { 1 };
    doc["bindings"] = object(bindings, |_| json!({"operation":"run","source":"s"}));
    let bytes = serde_json::to_vec(&doc).unwrap();
    let doc = proof(&bytes);
    let invoker = inv::DefaultOperationInvoker::new(
        Echo,
        openbindings_json_schema_evaluator::DefaultEvaluator::new(),
        Default::default(),
    );
    if id == "operation-prepare" {
        return measured(
            bytes.len(),
            None,
            || invoker.prepare(doc, "run", &token),
            |r| {
                let result = r.unwrap();
                assert!(result.input().is_some() && result.output().is_some());
                Outcome::new("ready")
            },
        );
    }
    if id == "operation-preflight" {
        let request = inv::OperationRequest::ordered(doc, "run", (0..n).rev().map(named).collect());
        return measured(
            bytes.len(),
            None,
            || completed(invoker.preflight(request, token).unwrap()),
            |r| {
                assert!(r.unwrap().challenge.is_none());
                Outcome::new("no-prediction")
            },
        );
    }
    let request = inv::OperationRequest::operation(doc, "run");
    let value = JsonValue::string(&"a".repeat(n)).unwrap();
    measured(
        value.bytes().len(),
        None,
        || {
            let (mut input, mut output) = invoker.invoke(request, token).unwrap().split();
            completed(async {
                input.send(value).await.unwrap();
                input.close();
                let mut received = 0;
                while let Some(event) = output.next().await {
                    match event {
                        inv::OutputEvent::Output(value) => received += value.bytes().len(),
                        inv::OutputEvent::InputClosed => {}
                        inv::OutputEvent::Complete => return Ok(received),
                        inv::OutputEvent::Error(e) => return Err(e),
                        _ => panic!("unknown invocation event"),
                    }
                }
                panic!("invocation did not produce a terminal");
            })
        },
        |r| match r {
            Ok(size) => Outcome::new("complete").count(size),
            Err(e) => Outcome::new(e.code()),
        },
    )
}

fn encode(id: &str, n: usize) -> Value {
    let text = |r: Result<JsonValue, inv::BoundaryFailure>| {
        Outcome::new("encoded").count(r.unwrap().bytes().len())
    };
    if id == "terminal-encode" {
        let data = exact(&json!((0..n).map(named).collect::<Vec<_>>()));
        let size = data.bytes().len();
        let error = inv::InvocationError::new("example-error", Some(data)).unwrap();
        return measured(
            size,
            None,
            || error.to_json_with_limits(Default::default()),
            text,
        );
    }
    let bytes = serde_json::to_vec(&document(json!({"run":{}}))).unwrap();
    let doc = proof(&bytes);
    if id == "operation-encode" {
        let keys: Vec<_> = (0..n).map(named).collect();
        let size = bytes.len() + serde_json::to_vec(&keys).unwrap().len();
        let request = inv::OperationRequest::ordered(doc, "run", keys);
        return measured(
            size,
            None,
            || request.to_json_with_limits(Default::default()),
            text,
        );
    }
    let value = exact(&object(n, |_| json!({"a":1})));
    let size = bytes.len() + value.bytes().len();
    let request =
        inv::BindingRequest::new(doc, "b").with_context(inv::Context::try_from(value).unwrap());
    measured(size, None, || request.to_json(), text)
}
