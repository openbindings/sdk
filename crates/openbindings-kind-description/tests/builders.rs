//! Typed builders produce the carriers their published JSON decodes to.
use openbindings::{JsonLimits, JsonValue};
use openbindings_kind_description::*;

fn exact(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
const PULL_SOURCE: &str = "openbindings.source-puller.pullSource";

#[test]
fn built_carriers_equal_the_carriers_their_json_decodes_to() {
    let summary = KindSummary::builder("example.k@1")
        .description("Kept in memory.")
        .supports([CHECK_SOURCE])
        .build()
        .unwrap();
    let described = KindDescription::builder("example.k@1", "Kept in memory.")
        .supports([CHECK_SOURCE, PULL_SOURCE])
        .check(CheckDescription::new("Reads the entry.", false).unwrap())
        .pull(PullDescription::new("Runs the named tool.", true).unwrap())
        .source_data(exact(r#"{"type":"object"}"#))
        .binding_data(exact("true"))
        .build()
        .unwrap();
    let checked = SourceEntry::new("example.k@1", Some(exact("null"))).unwrap();
    let rejected = CheckRejection::new("bad-entry", "No such entry.", Some(exact("1.0"))).unwrap();
    let pairs = [
        (
            summary.value().value().clone(),
            KindSummary::from_json(exact(
                r#"{"kind":"example.k@1","description":"Kept in memory.","supports":["openbindings.kind-descriptor.checkSource"]}"#,
            ))
            .unwrap()
            .value()
            .value()
            .clone(),
        ),
        (
            described.value().value().clone(),
            KindDescription::from_json(exact(
                r#"{"kind":"example.k@1","description":"Kept in memory.","supports":["openbindings.kind-descriptor.checkSource","openbindings.source-puller.pullSource"],"check":{"description":"Reads the entry.","executes":false},"pull":{"description":"Runs the named tool.","executes":true},"sourceData":{"type":"object"},"bindingData":true}"#,
            ))
            .unwrap()
            .value()
            .value()
            .clone(),
        ),
        (
            checked.value().value().clone(),
            SourceEntry::from_json(exact(r#"{"kind":"example.k@1","data":null}"#))
                .unwrap()
                .value()
                .value()
                .clone(),
        ),
        (
            rejected.value().value().clone(),
            CheckRejection::from_json(exact(
                r#"{"rejection":{"code":"bad-entry","message":"No such entry.","data":1.0}}"#,
            ))
            .unwrap()
            .value()
            .value()
            .clone(),
        ),
    ];
    for (built, decoded) in pairs {
        assert_eq!(built.text(), decoded.text());
    }
}

#[test]
fn builders_refuse_what_decoding_refuses_at_the_same_location() {
    let repeated = KindSummary::builder("example.k@1")
        .supports([CHECK_SOURCE, CHECK_SOURCE])
        .build()
        .unwrap_err();
    let undisclosed = KindDescription::builder("example.k@1", "d")
        .supports([PULL_SOURCE])
        .build()
        .unwrap_err();
    let empty = CheckDescription::new("", false).unwrap_err();
    let missing_code = CheckRejection::new("", "sign in", None).unwrap_err();
    let failures = [repeated, undisclosed, empty, missing_code].map(|error| {
        (
            error.kind(),
            error.pointer().map(|pointer| pointer.to_string()),
        )
    });
    assert_eq!(
        failures,
        [
            (
                CarrierErrorKind::DuplicateSupport,
                Some("/supports/1".into())
            ),
            (
                CarrierErrorKind::InconsistentPullSupport,
                Some("/pull".into())
            ),
            (
                CarrierErrorKind::EmptyString("check/description"),
                Some("/description".into())
            ),
            (
                CarrierErrorKind::EmptyString("code"),
                Some("/rejection/code".into())
            ),
        ]
    );
    let decoded = KindSummary::from_json(exact(&format!(
        r#"{{"kind":"example.k@1","supports":["{CHECK_SOURCE}","{CHECK_SOURCE}"]}}"#
    )))
    .unwrap_err();
    assert_eq!(
        (decoded.kind(), decoded.pointer().map(ToString::to_string)),
        failures[0]
    );
}

#[test]
fn source_entries_and_check_requests_count_their_envelope_in_host_limits() {
    let data = exact("[null]");
    let mut limits = JsonLimits::default();
    limits.max_nodes = 6;
    assert!(SourceEntry::new_with_limits("k", Some(data.clone()), limits).is_ok());
    assert!(CheckSourceRequest::new_with_limits("k", Some(data.clone()), None, limits).is_ok());
    limits.max_nodes -= 1;
    assert_eq!(
        SourceEntry::new_with_limits("k", Some(data.clone()), limits)
            .unwrap_err()
            .kind(),
        CarrierErrorKind::InputLimit
    );
    assert_eq!(
        CheckSourceRequest::new_with_limits("k", Some(data), None, limits)
            .unwrap_err()
            .kind(),
        CarrierErrorKind::InputLimit
    );
}

#[test]
fn a_carrier_beyond_the_default_admission_limits_is_an_input_limit() {
    let description = "d".repeat(JsonLimits::default().max_bytes);
    let refused = PullDescription::new(description, false).unwrap_err();
    assert_eq!(refused.kind(), CarrierErrorKind::InputLimit);
    assert!(refused.pointer().is_none());
}
