use openbindings::JsonValue;
use openbindings_invocation::*;

#[test]
fn operation_keys_match_every_pinned_interface_operation() {
    let document = JsonValue::parse(include_str!("fixtures/binding-invoker-0.1.json")).unwrap();
    let operations = document.get("operations").unwrap();
    let keys = [INVOKE_BINDING, PREFLIGHT_BINDING];
    assert_eq!(operations.members().unwrap().len(), keys.len());
    for key in keys {
        assert!(
            operations.get(key).is_some(),
            "operation constant must name a pinned operation"
        );
    }
}

#[test]
fn context_shape_errors_are_available_from_the_role_crate() {
    let context: CarrierError = Context::try_from(JsonValue::parse("null").unwrap()).unwrap_err();
    assert_eq!(context.kind(), CarrierErrorKind::ExpectedObject);
    let challenge: CarrierError =
        ContextChallenge::try_from(JsonValue::parse("{}").unwrap()).unwrap_err();
    assert_eq!(challenge.kind(), CarrierErrorKind::MissingField("message"));
}

/// The TypeScript package runs the same table.
#[test]
fn a_refused_challenge_is_located_from_its_own_root() {
    use std::error::Error;
    let table = JsonValue::parse(include_str!("support/challenge_places.json")).unwrap();
    let cases = table.get("cases").unwrap();
    assert_eq!(cases.elements().unwrap().len(), 8);
    for case in cases.elements().unwrap() {
        let challenge = case.get("challenge").unwrap().to_owned();
        let place = case.get("place").unwrap().as_str().unwrap().into_owned();
        let alone = ContextChallenge::try_from(challenge.clone()).unwrap_err();
        assert_eq!(alone.pointer().unwrap(), place.as_str());
        let error = InvocationError::new("CONTEXT_REQUIRED", Some(challenge)).unwrap_err();
        let cause = error.source().unwrap().downcast_ref::<CarrierError>();
        let nested = format!("/data{place}");
        assert_eq!(cause.unwrap().pointer().unwrap(), nested.as_str());
    }
}

#[test]
fn invocation_preserves_the_challenge_shape_error() {
    use std::error::Error;
    let failure = InvocationError::new("CONTEXT_REQUIRED", Some(JsonValue::parse("{}").unwrap()))
        .unwrap_err();
    let cause = failure
        .source()
        .unwrap()
        .downcast_ref::<CarrierError>()
        .unwrap();
    assert_eq!(cause.kind(), CarrierErrorKind::MissingField("message"));
    assert_eq!(cause.pointer().unwrap(), "/data/message");
}
