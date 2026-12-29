use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, CancellationToken, ContextChallenge,
    InvocationError, OutputEvent, ProviderIo,
};
use std::{
    cell::Cell,
    future::{Ready, ready},
};
struct Provider {
    notice: ContextChallenge,
    error: InvocationError,
    starts: Cell<u32>,
    advice: Cell<u32>,
}
impl BindingInvoker for Provider {
    type Invoke<'a> = Ready<Result<(), InvocationError>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        self.advice.set(self.advice.get() + 1);
        ready(Ok(Some(self.notice.clone())))
    }
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        _: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        self.starts.set(self.starts.get() + 1);
        ready(Err(self.error.clone()))
    }
}
fn request() -> BindingRequest {
    let req=JsonValue::parse(r#"{"interface":{"openbindings":"0.2.0","operations":{"op":{}},"sources":{"s":{"kind":"example.probe"}},"bindings":{"b":{"source":"s","operation":"op"}}},"binding":"b"}"#).unwrap();
    BindingRequest::from_json(&req).unwrap()
}
#[tokio::test(flavor = "current_thread")]
async fn application_member_order_preserves_preflight_and_error_data() {
    for name in [
        "ordinary",
        "$serde_json::private::RawValue",
        "$serde_json::private::Number",
        "$serde_json::private::RawValuf",
    ] {
        for first in [true, false] {
            let data = if first {
                format!(r#"{{"{name}":0,"other":1}}"#)
            } else {
                format!(r#"{{"other":1,"{name}":0}}"#)
            };
            let value = JsonValue::parse(&data).unwrap();
            let encoded = serde_json::to_string(&value);
            if let Ok(text) = &encoded {
                assert_eq!(text, &data);
            }
            let error = InvocationError::new("probe.failure", Some(value)).unwrap();
            let envelope = error.to_json();
            if let Ok(v) = &envelope {
                assert_eq!(
                    InvocationError::from_json(v)
                        .unwrap()
                        .data()
                        .unwrap()
                        .text(),
                    data
                );
            }
            let message = format!(r#"{{"message":"Name","schema":{data}}}"#);
            let notice = ContextChallenge::try_from(JsonValue::parse(message).unwrap()).unwrap();
            let p = Provider {
                notice,
                error,
                starts: Cell::new(0),
                advice: Cell::new(0),
            };
            let advisory = p
                .preflight(request(), CancellationToken::new())
                .unwrap()
                .await;
            if let Ok(Some(answer)) = &advisory {
                assert_eq!(answer.schema().value().text(), data);
            }
            assert_eq!(p.starts.get(), 0);
            let call = p.invoke(request(), CancellationToken::new()).unwrap();
            let ctrl = call.control();
            let (mut input, mut output) = call.split();
            input.close();
            let Some(OutputEvent::Error(result)) = output.next().await else {
                panic!("expected terminal")
            };
            assert_eq!((p.advice.get(), p.starts.get()), (1, 1));
            assert!(output.next().await.is_none());
            if result.code() == "probe.failure" {
                assert_eq!(result.data().unwrap().text(), data);
            }

            assert!(envelope.is_ok(), "envelope, {name}, first={first}");
            assert!(
                matches!(advisory, Ok(Some(_))),
                "preflight, {name}, first={first}"
            );
            assert_eq!(result.code(), "probe.failure");
            assert!(ctrl.boundary_failure().is_none());
        }
    }
}

#[test]
fn a_literal_application_object_never_becomes_its_member() {
    for data in [
        r#"{"$serde_json::private::RawValue":"0"}"#,
        r#"{"inner":{"$serde_json::private::RawValue":"0"}}"#,
        r#"{"$serde_json::private::RawValue":0,"other":1}"#,
        r#"{"number":9007199254740993,"present":null}"#,
    ] {
        let value = JsonValue::parse(data).unwrap();
        if let Ok(converted) = serde_json::to_value(&value) {
            assert_eq!(serde_json::to_string(&converted).unwrap(), data);
        }
        let error = InvocationError::new("probe.failure", Some(value)).unwrap();
        let envelope = error.to_json().unwrap();
        let exact = format!(r#"{{"code":"probe.failure","data":{data}}}"#);
        assert_eq!(envelope.text(), exact);
        if let Ok(converted) = serde_json::to_value(&error) {
            assert_eq!(serde_json::to_string(&converted).unwrap(), exact);
        }
        let mut limits = openbindings::JsonLimits::default();
        limits.max_bytes = exact.len();
        assert_eq!(error.to_json_with_limits(limits).unwrap().text(), exact);
        limits.max_bytes -= 1;
        assert!(error.to_json_with_limits(limits).is_err());
    }
}
