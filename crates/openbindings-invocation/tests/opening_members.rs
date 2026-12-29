use openbindings::{JsonLimits, JsonValue};
use openbindings_invocation::{BindingRequest, OperationRequest};

#[test]
fn original_context_and_order_survive_ordinary_opening_export() {
    let interface = r#"{"openbindings":"0.2.0","operations":{"op":{}},"sources":{"s":{"kind":"example.probe"}},"bindings":{"a":{"source":"s","operation":"op"},"b":{"source":"s","operation":"op"}}}"#;
    for context in [
        r#"{"$serde_json::private::RawValue":"0"}"#,
        r#"{"inner":{"$serde_json::private::RawValue":"0"}}"#,
        r#"{"$serde_json::private::RawValue":0,"other":1}"#,
        r#"{"number":9007199254740993,"present":null}"#,
    ] {
        for address in [
            r#""binding":"b""#,
            r#""operation":"op""#,
            r#""operation":"op","selection":["b","a"]"#,
        ] {
            let text = format!(r#"{{"interface":{interface},{address},"context":{context}}}"#);
            let input = JsonValue::parse(&text).unwrap();
            let mut limits = JsonLimits::default();
            limits.max_bytes = text.len();
            let mut short = limits;
            short.max_bytes -= 1;
            let operation = OperationRequest::from_json(&input).unwrap();
            assert_eq!(operation.to_json_with_limits(limits).unwrap().text(), text);
            assert!(operation.to_json_with_limits(short).is_err());
            if address.starts_with(r#""binding""#) {
                let binding = BindingRequest::from_json(&input).unwrap();
                assert_eq!(binding.to_json_with_limits(limits).unwrap().text(), text);
                assert!(binding.to_json_with_limits(short).is_err());
            }
        }
    }
}
