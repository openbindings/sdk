use openbindings::JsonValue;
use openbindings_kind_description::{CheckFailure, KindError};
use std::{error::Error, rc::Rc};

#[test]
fn check_mapping_consumes_only_the_native_error_without_clone_or_static_bounds() {
    let text = String::from("borrowed error");
    let native = Rc::new(text.as_str());
    let captured = Box::new(7);
    let mapped =
        CheckFailure::Operational(native.clone()).map_error(move |error| (error, captured));
    let CheckFailure::Operational((error, captured)) = mapped else {
        panic!("operational failure")
    };
    assert!(Rc::ptr_eq(&native, &error));
    assert_eq!(*captured, 7);
}

#[test]
fn check_mapping_preserves_cancellation() {
    assert!(matches!(
        CheckFailure::<()>::Cancelled.map_error(|_| -> String { panic!("native errors only") }),
        CheckFailure::Cancelled
    ));
}

#[test]
fn kind_mapping_preserves_local_failures_and_composes_with_source_check_mapping() {
    for error in [
        KindError::<()>::Cancelled,
        KindError::KindMismatch,
        KindError::LimitExceeded("response-bytes"),
    ] {
        let before = format!("{error:?}");
        let mapped = error.map_error(|_| -> String { panic!("provider failures only") });
        assert_eq!(format!("{mapped:?}"), before);
    }
    let error = KindError::Provider(CheckFailure::Operational(std::io::Error::other("private")));
    let mapped = error.map_error(|failure| failure.map_error(Box::new));
    assert!(
        mapped
            .source()
            .unwrap()
            .source()
            .unwrap()
            .downcast_ref::<Box<std::io::Error>>()
            .is_some()
    );
    assert!(!format!("{mapped:?}: {mapped}").contains("private"));
}

#[test]
fn carrier_locations_survive_both_kind_failure_mapping_layers() {
    use openbindings_kind_description::{CarrierErrorKind, KindDescription};
    let carrier = KindDescription::from_json(JsonValue::parse(r#"{"kind":"k","description":"d","supports":["openbindings.source-puller.pullSource"],"pull":{"description":"d"}}"#).unwrap()).unwrap_err();
    let before = carrier.clone();
    let mapped = KindError::Provider(CheckFailure::Operational(carrier))
        .map_error(|failure| failure.map_error(Box::new));
    let KindError::Provider(CheckFailure::Operational(carrier)) = mapped else {
        panic!("carrier failure")
    };
    assert_eq!(*carrier, before);
    assert_eq!(
        carrier.kind(),
        CarrierErrorKind::MissingField("pull/executes")
    );
    assert_eq!(
        carrier.pointer().and_then(openbindings::Pointer::as_str),
        Some("/pull/executes")
    );
}
