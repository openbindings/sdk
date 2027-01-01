//! Both the inherent and Stream receivers exercise these paths.
use super::*;
use openbindings::native_references as nd;

const CONSUMER: &str = r#"{
    "openbindings":"0.2.0",
    "operations":{"local":{"$ref":"urn:carrier#/operations/remote"}},
    "schemas":{"Value":false},
    "sources":{"s":{"$ref":"urn:carrier#/sources/remote"}},
    "bindings":{"a":{"$ref":"urn:carrier#/bindings/remote"},"b":{"$ref":"urn:carrier#/bindings/remote"}}
}"#;

fn proof(consumer: &str, n: u8) -> ConformantDocument {
    let carrier = r##"{
        "openbindings":"0.2.0",
        "bare":{},
        "operations":{"remote":{"aliases":["alias"],"input":{"$ref":"#/schemas/Value"},"output":{"$ref":"#/schemas/Value"}}},
        "schemas":{"Value":{"const":N}},
        "sources":{"remote":{"kind":"fixture","data":N}},
        "bindings":{"remote":{"operation":"local","source":"s","data":1e9999}}
    }"##.replace('N', &n.to_string());
    nd::assess(
        consumer.as_bytes(),
        vec![nd::NativeResource::Present {
            uri: "urn:carrier".into(),
            bytes: carrier.into_bytes(),
        }],
        nd::Limits::default(),
    )
    .unwrap()
    .conformant()
    .unwrap()
}

#[test]
fn authored_bytes_alone_do_not_identify_the_request_snapshot() {
    let one = proof(CONSUMER, 1);
    let two = proof(CONSUMER, 2);
    assert_eq!(one.as_bytes(), two.as_bytes());
    assert_ne!(
        one.source("s").unwrap().data().unwrap().text(),
        two.source("s").unwrap().data().unwrap().text()
    );
    let missing = nd::assess(&one.as_bytes(), vec![], nd::Limits::default()).unwrap();
    assert!(missing.conformant().is_none());
    assert_eq!(
        missing.report().conclusion,
        openbindings::Conformance::Undetermined
    );

    // Reconstruct what a sender that only copied the consumer used to send.
    let binding = json(&format!(r#"{{"interface":{CONSUMER},"binding":"a"}}"#));
    let operation = json(&format!(
        r#"{{"interface":{CONSUMER},"operation":"alias"}}"#
    ));
    for failure in [
        BindingRequest::from_json(&binding).unwrap_err(),
        OperationRequest::from_json(&operation).unwrap_err(),
    ] {
        assert_eq!(failure.kind(), BoundaryFailureKind::InvalidDocument);
        assert_eq!(failure.path(), "/interface");
    }
}

#[test]
fn local_hops_roundtrip_including_nested_examples_and_unused_registrations() {
    for consumer in [
        r##"{"openbindings":"0.2.0","operations":{"local":{}},"dependencies":{"d":{"$ref":"#/x-dep"}},"x-dep":{"operation":"local"}}"##,
        r##"{"openbindings":"0.2.0","operations":{"local":{"$ref":"#/x-op"}},"x-op":{"examples":{"e":{"$ref":"#/x-e"}}},"x-e":{"input":1e9999}}"##,
        r##"{"openbindings":"0.2.0","operations":{"local":{"examples":{"e":{"$ref":"#/x-e"}}}},"x-e":{"input":1}}"##,
    ] {
        let interface = proof(consumer, 1);
        let binding = BindingRequest::new(interface.clone(), "a");
        let value = binding.to_json().unwrap();
        assert_eq!(serde_json::to_string(&binding).unwrap(), value.text());
        assert_eq!(
            BindingRequest::from_json(&value)
                .unwrap()
                .interface
                .as_bytes(),
            consumer.as_bytes()
        );
        for op in [
            OperationRequest::binding(interface.clone(), "a"),
            OperationRequest::operation(interface, "local"),
        ] {
            assert_eq!(
                OperationRequest::from_json(&op.to_json().unwrap())
                    .unwrap()
                    .interface
                    .as_bytes(),
                consumer.as_bytes()
            );
        }
    }
}
#[test]
fn transport_refuses_before_writing_even_if_only_an_example_needs_resolution() {
    for consumer in [
        CONSUMER,
        r##"{"openbindings":"0.2.0","operations":{"local":{"$ref":"#/x-op"}},"x-op":{"examples":{"e":{"$ref":"urn:carrier#/bare"}}}}"##,
    ] {
        let interface = proof(consumer, 1);
        let binding = BindingRequest::new(interface.clone(), "a");
        let mut encoded = Vec::new();
        let error = serde_json::to_writer(&mut encoded, &binding).unwrap_err();
        assert!(encoded.is_empty());
        assert!(error.to_string().contains("UnsupportedNativeReferences"));
        for error in [
            binding.to_json().unwrap_err(),
            OperationRequest::binding(interface.clone(), "a")
                .to_json()
                .unwrap_err(),
            OperationRequest::operation(interface, "local")
                .to_json()
                .unwrap_err(),
        ] {
            assert_eq!(
                error.kind(),
                BoundaryFailureKind::UnsupportedNativeReferences
            );
            assert_eq!(error.path(), "/interface");
        }
    }
}

#[test]
fn by_value_draft_with_unused_resources_roundtrips_both_openings() {
    let bytes = r##"{"openbindings":"0.2.0","operations":{"local":{"input":{"$ref":"#/schemas/X"}}},"schemas":{"X":true},"sources":{"s":{"kind":"fixture","data":{"$ref":"urn:carrier"}}},"bindings":{"a":{"operation":"local","source":"s"}}}"##;
    let interface = proof(bytes, 1);
    let binding = BindingRequest::new(interface.clone(), "a");
    let operation = OperationRequest::operation(interface, "local");
    let wire = binding.to_json().unwrap();
    assert_eq!(serde_json::to_string(&binding).unwrap(), wire.text());
    for received in [
        BindingRequest::from_json(&wire).unwrap().interface,
        OperationRequest::from_json(&operation.to_json().unwrap())
            .unwrap()
            .interface,
    ] {
        assert_eq!(received.as_bytes(), bytes.as_bytes());
        assert!(!received.retains_native_chains());
    }
}

#[test]
fn retained_estimate_includes_the_snapshot() {
    let interface = proof(
        r#"{"openbindings":"0.2.0","operations":{"local":{"$ref":"urn:carrier#/bare"}}}"#,
        1,
    );
    assert!(interface.retained_bytes() > interface.document().retained_bytes());
}
#[tokio::test]
async fn call_keeps_scope_context_and_exactly_one_selected_attempt() {
    let provider = Provider::new(Mode::Echo);
    let client = DefaultOperationInvoker::new(&provider);
    let req = OperationRequest::operation(proof(CONSUMER, 1), "alias");
    let changed = proof(CONSUMER, 2);
    // Same root bytes, distinct external resources. The caller checks the
    // matching snapshot even though the provider echoes both values.
    let assess = |interface: &ConformantDocument| {
        interface
            .operation_identified_by("alias")
            .unwrap()
            .input()
            .unwrap()
            .prepare(
                &openbindings_json_schema_evaluator::DefaultEvaluator::new(),
                &openbindings::ExternalSchemas::default(),
            )
            .unwrap()
            .evaluate(&json("1"))
    };
    assert!(matches!(
        assess(&req.interface),
        openbindings::ValueOutcome::Satisfies
    ));
    assert!(matches!(
        assess(&changed),
        openbindings::ValueOutcome::Fails { .. }
    ));
    assert_eq!(
        client
            .select(&req.interface, &req.address)
            .unwrap_err()
            .code(),
        "ERR_BINDING_SELECTION_REQUIRED"
    );
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    let context = Context::try_from(json(r#"{"opaque":1e9999}"#)).unwrap();
    let (mut input, mut output) = client
        .invoke(
            OperationRequest::selection(req.interface, "alias", vec!["b".into(), "a".into()])
                .with_context(context),
            control(),
        )
        .unwrap()
        .split();
    let writer = async {
        for _ in 0..2 {
            input.send(json("1")).await.unwrap();
        }
        input.close();
    };
    let reader = async {
        for _ in 0..2 {
            assert!(
                matches!(output.next().await, Some(OutputEvent::Output(value)) if value.text() == "1")
            );
        }
        assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
        assert!(output.next().await.is_none());
    };
    tokio::join!(writer, reader);
    assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
    let seen = provider.seen.lock().unwrap().take().unwrap();
    assert_eq!(seen.binding, "b");
    assert_eq!(
        seen.context.unwrap().value().value().text(),
        r#"{"opaque":1e9999}"#
    );
    assert_eq!(seen.interface.as_bytes(), CONSUMER.as_bytes());
    let binding = seen.interface.binding("b").unwrap();
    assert_eq!(binding.source().data().unwrap().text(), "1");
    assert_eq!(binding.data().unwrap().text(), "1e9999");

    let (mut input, mut output) = client
        .invoke(OperationRequest::binding(changed, "a"), control())
        .unwrap()
        .split();
    input.send(json("1")).await.unwrap();
    input.close();
    assert!(matches!(output.next().await, Some(OutputEvent::Output(value)) if value.text() == "1"));
    assert!(matches!(output.next().await, Some(OutputEvent::Complete)));
    assert_eq!(provider.reads.load(Ordering::Relaxed), 3);
}
#[tokio::test]
async fn challenge_never_replays_the_other_binding() {
    let provider = Provider::new(Mode::Challenge);
    let client = DefaultOperationInvoker::new(&provider);
    let request =
        OperationRequest::selection(proof(CONSUMER, 1), "alias", vec!["a".into(), "b".into()]);
    client
        .preflight(request.clone(), control())
        .unwrap()
        .await
        .unwrap();
    assert_eq!(provider.preflights.load(Ordering::Relaxed), 1);
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
    let (mut input, mut output) = client.invoke(request, control()).unwrap().split();
    input.close();
    assert!(
        matches!(output.next().await, Some(OutputEvent::Error(error)) if error.context_required().is_some())
    );
    assert!(output.next().await.is_none());
    assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
}

#[test]
fn shared_examples_spend_the_same_budget_as_the_proof() {
    let mut chain: Vec<_> = (1..256)
        .map(|i| serde_json::json!({"$ref":format!("#/x-e/{i}")}))
        .collect();
    chain.push(serde_json::json!({"input":1}));
    for count in [255, 256] {
        let mut operations = serde_json::Map::new();
        for i in 0..count {
            operations.insert(format!("op{i}"), serde_json::json!({"$ref":"#/x-op"}));
        }
        let text = serde_json::json!({
            "openbindings":"0.2.0","operations":operations,
            "x-op":{"input":true,"examples":{"e":{"$ref":"#/x-e/0"}}},"x-e":chain
        })
        .to_string();
        let proof = proof(&text, 1);
        let value = OperationRequest::operation(proof, "op0").to_json().unwrap();
        assert!(OperationRequest::from_json(&value).is_ok());
    }
    let mut examples = serde_json::Map::new();
    for i in 0..257 {
        examples.insert(format!("e{i}"), serde_json::json!({"$ref":"#/x-e/0"}));
    }
    let text = serde_json::json!({
        "openbindings":"0.2.0","operations":{"go":{"input":true,"examples":examples}},"x-e":chain
    })
    .to_string();
    let mut limits = nd::Limits::default();
    limits.max_hops = 257 * 256;
    let wire =
        openbindings::JsonValue::parse(&format!(r#"{{"interface":{text},"operation":"go"}}"#))
            .unwrap();
    assert_eq!(
        OperationRequest::from_json(&wire).unwrap_err().kind(),
        BoundaryFailureKind::EncodingLimit
    );
    let proof = nd::assess(text.as_bytes(), vec![], limits)
        .unwrap()
        .conformant()
        .unwrap();
    let request = OperationRequest::operation(proof, "go");
    request.admit().unwrap();
    assert_eq!(
        request.to_json().unwrap_err().kind(),
        BoundaryFailureKind::EncodingLimit
    );
}
