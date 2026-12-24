//! Every syntax protoc emits, by the bound method's own closure.
//!
//! `tests/editions` holds descriptor sets in canonical JSON, compiled by protoc 33.4 from the
//! schemas in `matrix.py` (`matrix.py make --protoc $(command -v protoc) --out DIR`, which also
//! checks named facts in protoc's bytes and that protoc rejects the 16 schemas it must). Each
//! declares `Probe/Call`, whose request is the subject, and `Probe/Plain`, which reaches one
//! empty message and stays in range whatever `Call` does.
use grpc_kind_trial::{Catalog, ResolveError};
use openbindings::JsonValue;

/// `None`: `Call` is in range. Otherwise what its refusal says.
const SETS: &[(&str, &str, Option<&str>)] = &[
    (
        "proto2_plain",
        include_str!("editions/proto2_plain.json"),
        None,
    ),
    (
        "proto2_required",
        include_str!("editions/proto2_required.json"),
        Some("required presence"),
    ),
    (
        "proto2_group",
        include_str!("editions/proto2_group.json"),
        Some("is a group"),
    ),
    (
        "proto2_outside",
        include_str!("editions/proto2_outside.json"),
        None,
    ),
    (
        "proto2_extension",
        include_str!("editions/proto2_extension.json"),
        None,
    ),
    (
        "proto3_optional",
        include_str!("editions/proto3_optional.json"),
        None,
    ),
    // Custom options stripped, with protoc's own descriptor.proto still in the set.
    (
        "proto3_options",
        include_str!("editions/proto3_options.json"),
        None,
    ),
    (
        "edition2023_default",
        include_str!("editions/edition2023_default.json"),
        None,
    ),
    (
        "edition2023_features",
        include_str!("editions/edition2023_features.json"),
        None,
    ),
    (
        "edition2023_required",
        include_str!("editions/edition2023_required.json"),
        Some("required presence"),
    ),
    (
        "edition2023_delimited",
        include_str!("editions/edition2023_delimited.json"),
        Some("is a group"),
    ),
    (
        "edition2023_json_legacy",
        include_str!("editions/edition2023_json_legacy.json"),
        Some("JSON form"),
    ),
    (
        "edition2024_default",
        include_str!("editions/edition2024_default.json"),
        None,
    ),
    (
        "edition2024_visibility",
        include_str!("editions/edition2024_visibility.json"),
        None,
    ),
    (
        "mixed_proto3_proto2",
        include_str!("editions/mixed_proto3_proto2.json"),
        Some("required presence"),
    ),
    (
        "mixed_2023_rider",
        include_str!("editions/mixed_2023_rider.json"),
        None,
    ),
    (
        "mixed_2024_rider",
        include_str!("editions/mixed_2024_rider.json"),
        None,
    ),
    (
        "mixed_2023_root",
        include_str!("editions/mixed_2023_root.json"),
        Some("required presence"),
    ),
    (
        "public_one_hop",
        include_str!("editions/public_one_hop.json"),
        None,
    ),
    (
        "public_two_hop",
        include_str!("editions/public_two_hop.json"),
        None,
    ),
];

type Ranges = Vec<(String, Result<(), ResolveError>)>;

fn ranges(content: &str) -> Result<Ranges, ResolveError> {
    let content = JsonValue::parse(content).expect("test JSON");
    Ok(
        (Catalog::from_content(content.view())?.methods().into_iter())
            .map(|method| (method.selector, method.range))
            .collect(),
    )
}

#[test]
fn a_set_builds_and_only_the_bound_closure_is_judged() {
    let mut wrong = Vec::new();
    for (name, content, refused) in SETS {
        let ranges = match ranges(content) {
            Ok(ranges) => ranges,
            Err(error) => {
                wrong.push(format!("{name}: the set is refused: {error}"));
                continue;
            }
        };
        let [(call, call_range), (plain, plain_range)] = ranges.as_slice() else {
            panic!("{name}: {ranges:?}");
        };
        assert_eq!(
            (call.as_str(), plain.as_str()),
            ("matrix.Probe/Call", "matrix.Probe/Plain")
        );
        assert_eq!(plain_range, &Ok(()), "{name}");
        let as_expected = match (refused, call_range) {
            (None, Ok(())) => true,
            (Some(why), Err(ResolveError::SchemaRange(text))) => text.contains(why),
            _ => false,
        };
        if !as_expected {
            wrong.push(format!("{name}: {call_range:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// One file with `head` among its members, `field` among those of `Ask.id`.
fn set(head: &str, field: &str) -> String {
    format!(
        r#"{{"file":[{{"name":"case.proto","package":"matrix",{head}
         "messageType":[
          {{"name":"Ask","field":[{{"name":"id","number":1,"type":"TYPE_STRING","jsonName":"id",{field}}}]}},
          {{"name":"Reply"}}],
         "service":[{{"name":"Probe","method":[
          {{"name":"Call","inputType":".matrix.Ask","outputType":".matrix.Reply"}},
          {{"name":"Plain","inputType":".matrix.Reply","outputType":".matrix.Reply"}}]}}]}}]}}"#
    )
}

const EDITION: &str = r#""syntax":"editions","edition":"EDITION_2023","#;
const PLAIN: &str = r#""label":"LABEL_OPTIONAL""#;

/// What protobuf's C++ library says of each: `tests/oracle/oracle.cc --build`.
#[test]
fn content_no_compiler_emits_is_invalid() {
    let features =
        r#""label":"LABEL_OPTIONAL","options":{"features":{"fieldPresence":"EXPLICIT"}}"#;
    for (why, content) in [
        ("no edition", set(r#""syntax":"editions","#, PLAIN)),
        ("outside an Editions file", set("", features)),
        (
            "outside an Editions file",
            set(r#""syntax":"proto3","#, features),
        ),
        (
            "replaced with a feature",
            set(EDITION, r#""label":"LABEL_REQUIRED""#),
        ),
        (
            "replaced with a feature",
            set(
                EDITION,
                r#""label":"LABEL_REPEATED","options":{"packed":true}"#,
            ),
        ),
        (
            "unknown value",
            set(
                EDITION,
                r#""label":"LABEL_OPTIONAL","options":{"features":{"fieldPresence":"FIELD_PRESENCE_UNKNOWN"}}"#,
            ),
        ),
    ] {
        let error = ranges(&content).expect_err("refused");
        assert!(
            matches!(&error, ResolveError::Descriptor(text) if text.contains(why)),
            "{error:?}\n{content}"
        );
    }
    ranges(&set(EDITION, PLAIN)).expect("the same set, valid");
}

/// Its features are not known here, so nothing that reaches it is called.
#[test]
fn a_later_edition_is_out_of_range_and_does_not_withhold_the_set() {
    let later = set(
        r#""syntax":"editions","edition":"EDITION_UNSTABLE","#,
        PLAIN,
    );
    let ranges = ranges(&later).expect("the set builds");
    for (method, range) in ranges {
        assert!(
            matches!(&range, Err(ResolveError::SchemaRange(text)) if text.contains("JSON form")),
            "{method}: {range:?}"
        );
    }
}
