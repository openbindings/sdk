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

#[test]
fn shared_boundary_and_carrier_shape_kinds_use_the_same_words() {
    use openbindings_invocation::{BoundaryFailureKind as Boundary, CarrierErrorKind as Carrier};

    for (boundary, carrier) in [
        (Boundary::ExpectedObject, Carrier::ExpectedObject),
        (Boundary::DuplicateMember, Carrier::DuplicateMember),
        (Boundary::UnexpectedMember, Carrier::UnexpectedMember),
        (Boundary::EmptyString, Carrier::EmptyString("field")),
    ] {
        let carrier = format!("{carrier:?}");
        assert_eq!(
            format!("{boundary:?}"),
            carrier.split_whitespace().next().unwrap()
        );
    }
}
