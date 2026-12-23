use invocation_consumer::Catalog;
use openbindings::{ConformantDocument, Document, Edit, JsonValue};
use openbindings_invocation::*;

use openbindings_source_pull::{PullRequest, SourcePullerExt};
use source_pull_consumer::Fixed;
use std::{future::Future, sync::Arc};

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
async fn authored() -> ConformantDocument {
    let original = Document::parse(r#"{"openbindings":"0.2.0","operations":{},"sources":{"fixed":{"kind":"example.fixed@1"}}}"#).unwrap().validate().unwrap().conformant().unwrap();
    let request = PullRequest::new(original.clone(), "fixed");
    let (_, prospective) = (Fixed)
        .pull_source(request.clone(), CancellationToken::new())
        .await
        .unwrap()
        .into_pulled()
        .expect("source pulled");
    assert!(original.value().get("bindings").is_none());
    // This caller deliberately chooses all additions. Pulling never adopts them.
    prospective
}

type Exchanged = (
    Vec<JsonValue>,
    Result<(), InvocationError>,
    Result<(), WriteError>,
);
async fn exchange<F: Future<Output = Result<(), InvocationError>>>(
    call: Invocation<F>,
    values: Vec<JsonValue>,
) -> Exchanged {
    exchange_until_rejected(call, values, false).await
}
/// `finish` says that the values accepted before a rejected one are the whole input.
async fn exchange_until_rejected<F: Future<Output = Result<(), InvocationError>>>(
    call: Invocation<F>,
    values: Vec<JsonValue>,
    finish: bool,
) -> Exchanged {
    let (mut input, mut output) = call.split();
    // Own the sender so that returning a write error drops it, which cancels the call.
    let sending = async move {
        for value in values {
            if let Err(error) = input.send(value).await {
                if finish {
                    input.close();
                }
                return Err(error);
            }
        }
        input.close();
        Ok(())
    };
    let receiving = async {
        let mut values = Vec::new();
        while let Some(event) = output.next().await {
            match event {
                OutputEvent::Output(value) => values.push(value),
                OutputEvent::Complete => return (values, Ok(())),
                OutputEvent::Error(error) => return (values, Err(error)),
                OutputEvent::InputClosed => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        (values, Err(InvocationError::transport_closed()))
    };
    let (sent, (values, terminal)) = tokio::join!(sending, receiving);
    (values, terminal, sent)
}

#[tokio::test]
async fn pull_adopt_then_explicit_binding_echo_preserves_exact_values_and_queue_progress() {
    let original = authored().await;
    let provider = Arc::new(Catalog::default());
    let client = provider.clone();
    let mut values = vec![
        json("9007199254740993"),
        json("1e99999"),
        json("null"),
        json(r#"{"id":"空.🚲"}"#),
    ];
    values.extend((0..64).map(|n| json(&n.to_string())));
    let expected = values
        .iter()
        .map(|v| v.text().into_owned())
        .collect::<Vec<_>>();
    let call = client
        .invoke(
            BindingRequest::new(original, "echo.fixed"),
            CancellationToken::new(),
        )
        .unwrap();
    fn send<T: Send>(_: &T) {}
    send(&call);
    let (output, terminal, sent) = exchange(call, values).await;
    terminal.unwrap();
    sent.unwrap();
    assert_eq!(
        output.iter().map(|v| v.text()).collect::<Vec<_>>(),
        expected
    );
    assert_eq!(provider.values(), 68);
}

#[tokio::test]
async fn operation_alias_and_explicit_binding_preserve_each_input() {
    let original = authored().await;
    let document = original
        .document()
        .edit(&[Edit::set(
            &["operations", "echo", "aliases"],
            json(r#"["say"]"#),
        )])
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
    let provider = Arc::new(Catalog::default());
    let client = DefaultOperationInvoker::new(provider.clone());
    let call = client
        .invoke(
            OperationRequest::operation(document.clone(), "say"),
            CancellationToken::new(),
        )
        .unwrap();
    let (values, terminal, sent) = exchange(call, vec![json(r#""hello""#)]).await;
    terminal.unwrap();
    sent.unwrap();
    assert_eq!(values[0].view().as_str().as_deref(), Some("hello"));
    let consumed = provider.values();
    let call = client
        .invoke(
            OperationRequest::binding(document, "echo.fixed"),
            CancellationToken::new(),
        )
        .unwrap();
    let (values, terminal, sent) = exchange(call, vec![json("42")]).await;
    sent.unwrap();
    terminal.unwrap();
    assert_eq!(values[0].text(), "42");
    assert_eq!(provider.values(), consumed + 1);
}

#[tokio::test]
async fn preflight_and_context_require_a_separate_explicit_attempt() {
    let document = authored().await;
    let provider = Arc::new(Catalog::requiring_context());
    let client = provider.clone();
    let request = BindingRequest::new(document, "echo.fixed");
    let prediction = client
        .preflight(request.clone(), CancellationToken::new())
        .unwrap()
        .await
        .unwrap();
    assert!((prediction).is_some());
    assert_eq!(provider.predictions(), 1);
    assert_eq!(provider.values(), 0);
    let call = client
        .invoke(request.clone(), CancellationToken::new())
        .unwrap();
    let (values, terminal, _) = exchange(call, vec![json(r#""hello""#)]).await;
    assert!(values.is_empty());
    assert_eq!(terminal.unwrap_err().code(), "CONTEXT_REQUIRED");
    assert_eq!(provider.values(), 0);
    let context =
        Context::try_from(json(r#"{"permit":"approved","opaque":9007199254740993}"#)).unwrap();
    let call = client
        .invoke(request.with_context(context), CancellationToken::new())
        .unwrap();
    let (_, terminal, sent) = exchange(call, vec![json(r#""hello""#)]).await;
    terminal.unwrap();
    sent.unwrap();
    assert_eq!(provider.values(), 1);
    assert_eq!(
        provider.predictions(),
        1,
        "invocation must not add a preflight call"
    );
}

#[tokio::test]
async fn invalid_selection_and_missing_binding_produce_no_operation_effects() {
    let original = authored().await;
    let provider = Arc::new(Catalog::default());
    let client = DefaultOperationInvoker::new(provider.clone());
    let requests = [
        OperationRequest::binding(original.clone(), "missing"),
        OperationRequest::selection(
            original,
            "echo",
            vec!["echo.fixed".into(), "missing".into()],
        ),
    ];
    for request in requests {
        let call = client.invoke(request, CancellationToken::new()).unwrap();
        let (values, terminal, _) = exchange(call, vec![json(r#""hello""#)]).await;
        assert!(values.is_empty());
        assert!(terminal.is_err());
    }
    assert_eq!(provider.values(), 0);
}

#[tokio::test]
async fn a_rejected_send_cancels_unless_the_caller_finishes_with_what_was_accepted() {
    // Reject the first write, then repeat after values below and at the byte limit.
    for (accepted, finish) in [
        (vec![], true),
        (vec!["123", "null"], true),
        (vec![], false),
        (vec!["123", "null"], false),
    ] {
        let call = Catalog::default();
        let mut limits = InvocationLimits::default();
        limits.max_value_bytes = Some(4);
        let invocation = call
            .invoke_with_limits(
                BindingRequest::new(authored().await, "echo.fixed"),
                CancellationToken::new(),
                limits,
            )
            .unwrap();
        let control = invocation.control();
        let inputs = accepted
            .iter()
            .copied()
            .chain(["12345"])
            .map(json)
            .collect();
        let (outputs, terminal, sent) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            exchange_until_rejected(invocation, inputs, finish),
        )
        .await
        .expect("a rejected write must not strand the provider waiting for EOF");
        assert!(matches!(sent, Err(WriteError::ValueTooLarge)));
        if !finish {
            assert_eq!(terminal.unwrap_err().code(), "ERR_CANCELLED");
            // The provider received a prefix at most, and every other value is counted.
            assert!(outputs.len() <= call.values());
            assert_eq!(
                call.values() + control.undelivered_inputs().unwrap(),
                accepted.len()
            );
            continue;
        }
        terminal.unwrap();
        assert_eq!(
            outputs.iter().map(JsonValue::text).collect::<Vec<_>>(),
            accepted
        );
        assert_eq!(call.values(), accepted.len());
        assert_eq!(control.undelivered_inputs(), Some(0));
    }
}
