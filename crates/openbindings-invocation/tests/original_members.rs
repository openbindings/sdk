use openbindings::JsonValue;
use openbindings_invocation::{BindingRequest, OperationRequest};

#[test]
fn a_source_or_binding_keeps_its_application_object_without_context() {
    let literal = r#","data":{"$serde_json::private::RawValue":"0"}"#;
    for (source, binding) in [(literal, ""), ("", literal)] {
        let text = format!(
            r#"{{"interface":{{"openbindings":"0.2.0","operations":{{"op":{{}}}},"sources":{{"s":{{"kind":"example.probe"{source}}}}},"bindings":{{"a":{{"source":"s","operation":"op"{binding}}}}}}},"binding":"a"}}"#
        );
        let input = JsonValue::parse(&text).unwrap();
        let bound = BindingRequest::from_json(&input).unwrap();
        let operation = OperationRequest::from_json(&input).unwrap();
        assert!(bound.context.is_none());
        assert!(operation.context.is_none());
        assert_eq!(bound.to_json().unwrap().text(), text);
        assert_eq!(operation.to_json().unwrap().text(), text);
        if let Ok(converted) = serde_json::to_value(&bound) {
            let expected = serde_json::json!({"$serde_json::private::RawValue":"0"});
            let data = if source.is_empty() {
                &converted["interface"]["bindings"]["a"]["data"]
            } else {
                &converted["interface"]["sources"]["s"]["data"]
            };
            assert!(data.is_object());
            assert_eq!(*data, expected);
        }
    }
}
