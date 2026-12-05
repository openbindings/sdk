//! Pinned selection cases through selection, lazy/prepared invocation and preflight.
use openbindings::{Document, ExternalSchemas, JsonValue};
use openbindings_invocation::ContextChallenge;
use openbindings_invocation::{
    BindingChoice, BindingInvoker, BindingRequest, CancellationToken, DefaultOperationInvoker,
    InvocationError, InvocationSupport, OperationRequest, OutputEvent, ProviderIo,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use serde_json::Value;
use std::{
    collections::HashSet,
    future::{Future, Ready, ready},
    pin::Pin,
};
const SELECTION: [(&str, &str); 4] = [
    (
        "automatic-resolution",
        include_str!("fixtures/conformance/selection/automatic-resolution.json"),
    ),
    (
        "default-supported",
        include_str!("fixtures/conformance/selection/default-supported.json"),
    ),
    (
        "explicit-binding",
        include_str!("fixtures/conformance/selection/explicit-binding.json"),
    ),
    (
        "override-selection",
        include_str!("fixtures/conformance/selection/override-selection.json"),
    ),
];

struct Corpus {
    supported: HashSet<String>,
}
impl InvocationSupport for Corpus {
    fn can_invoke(&self, kind: &str) -> bool {
        self.supported.contains(kind)
    }
}
impl BindingInvoker for Corpus {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        mut io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(async move { io.send(JsonValue::string(&request.binding).unwrap()).await })
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(Ok(None))
    }
}
fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}
async fn outcome<F: Future<Output = Result<(), InvocationError>>>(
    call: openbindings_invocation::Invocation<F>,
    expected: &Value,
) -> Result<String, String> {
    let (mut input, mut output) = call.split();
    input.close();
    let frame = output.next_frame().await.unwrap();
    assert_eq!(frame.binding.as_deref(), expected["binding"].as_str());
    let result = match frame.event {
        OutputEvent::Output(value) => Ok(value.view().as_str().unwrap().to_owned()),
        OutputEvent::Error(error) => Err(selection_failure(error, expected)),
        other => panic!("{other:?}"),
    };
    if result.is_ok() {
        let terminal = output.next_frame().await.unwrap();
        assert!(terminal.binding.is_none());
        assert!(matches!(terminal.event, OutputEvent::Complete));
    }
    assert!(output.next().await.is_none());
    result
}
fn selection_failure(error: InvocationError, expected: &Value) -> String {
    if let Some(candidates) = expected.get("candidates") {
        let actual: Value = serde_json::from_str(error.data().unwrap().text()).unwrap();
        let actual = strings(&actual["candidates"]);
        let want = strings(candidates);
        assert_eq!(actual.len(), want.len());
        assert_eq!(
            actual.into_iter().collect::<HashSet<_>>(),
            want.into_iter().collect()
        );
    } else {
        assert!(error.data().is_none());
    }
    error.code().to_owned()
}

#[tokio::test]
async fn published_selection_cases_resolve_through_invocation_preparation_and_preflight() {
    let mut total = 0;
    for (cluster, text) in SELECTION {
        let fixture: Value = serde_json::from_str(text).unwrap();
        assert_eq!(fixture["cluster"], cluster);
        for case in fixture["tests"].as_array().unwrap() {
            total += 1;
            let description = case["description"].as_str().unwrap();
            let interface = Document::parse(case["document"].to_string())
                .unwrap()
                .validate()
                .unwrap()
                .conformant()
                .unwrap();
            let provider = Corpus {
                supported: strings(&case["supported"]).into_iter().collect(),
            };
            let client = DefaultOperationInvoker::new(
                &provider,
                DefaultEvaluator::default(),
                ExternalSchemas::default(),
            );
            let name = case["operation"].as_str().unwrap();
            let (request, choice) = if let Some(key) = case.get("binding").and_then(Value::as_str) {
                (
                    OperationRequest::binding(interface.clone(), key),
                    BindingChoice::Binding(key.into()),
                )
            } else if let Some(keys) = case.get("selection") {
                let keys = strings(keys);
                (
                    OperationRequest::ordered(interface.clone(), name, keys.clone()),
                    BindingChoice::Ordered(keys),
                )
            } else {
                (
                    OperationRequest::operation(interface.clone(), name),
                    BindingChoice::Sole,
                )
            };
            let expected = &case["expected"];
            let want = match expected.get("binding") {
                Some(key) => Ok(key.as_str().unwrap().to_owned()),
                None => Err(match expected["kind"].as_str().unwrap() {
                    "ambiguous" => "ERR_BINDING_SELECTION_REQUIRED",
                    "unknown-binding" | "no-candidate" => "ERR_BINDING_NOT_FOUND",
                    kind => panic!("{kind}"),
                }
                .to_owned()),
            };
            let selected = client.select(&interface, &request.address);
            if let Ok(binding) = &selected {
                assert_eq!(
                    binding.operation().key(),
                    interface.operation_identified_by(name).unwrap().key()
                );
                assert_eq!(
                    binding.source().key(),
                    case["document"]["bindings"][binding.key()]["source"]
                        .as_str()
                        .unwrap(),
                );
            }
            assert_eq!(
                selected
                    .map(|binding| binding.key().to_owned())
                    .map_err(|error| error.code().to_owned()),
                want,
                "{cluster} select: {description}"
            );
            assert_eq!(
                outcome(
                    client
                        .invoke(request.clone(), CancellationToken::new())
                        .unwrap(),
                    expected,
                )
                .await,
                want,
                "{cluster}: {description}"
            );
            let prepared = client
                .prepare(interface, name, &CancellationToken::new())
                .unwrap();
            assert_eq!(
                prepared
                    .select(&provider, &choice)
                    .map(|binding| binding.key().to_owned())
                    .map_err(|error| error.code().to_owned()),
                want,
                "{cluster} prepared select: {description}"
            );
            assert_eq!(
                outcome(
                    prepared
                        .invoke(&provider, choice, None, CancellationToken::new())
                        .unwrap(),
                    expected,
                )
                .await,
                want,
                "{cluster} prepared: {description}"
            );
            let prediction = client
                .preflight(request, CancellationToken::new())
                .unwrap()
                .await
                .map(|answer| {
                    assert!(answer.challenge.is_none());
                    answer.binding
                })
                .map_err(|error| selection_failure(error, expected));
            assert_eq!(prediction, want, "{cluster} preflight: {description}");
        }
    }
    assert_eq!(total, 20);
}
