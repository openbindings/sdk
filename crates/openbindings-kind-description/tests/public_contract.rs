use openbindings::JsonValue;
use openbindings_kind_description::*;

#[test]
fn interface_version_and_operation_keys_match_the_pinned_contract() {
    let document = JsonValue::parse(include_str!("fixtures/kind-descriptor-0.1.json")).unwrap();
    assert_eq!(
        document.get("version").unwrap().as_str().as_deref(),
        Some(INTERFACE_VERSION)
    );
    let operations = document.get("operations").unwrap();
    let keys = [LIST_KINDS, DESCRIBE_KIND, CHECK_SOURCE];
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
