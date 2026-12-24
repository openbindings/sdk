//! Descriptor sets in every syntax, as protoc writes them and as it never would.
//!
//! `tests/editions` holds descriptor sets in canonical JSON, compiled by protoc 33.4 from the
//! schemas in `matrix.py` (`matrix.py make --protoc $(command -v protoc) --out DIR`, which also
//! checks named facts in protoc's bytes and that protoc rejects the 16 schemas it must). Each
//! declares `Probe/Call`, whose request is the subject, and `Probe/Plain`, which reaches one
//! empty message.
use grpc_kind_trial::{Catalog, ResolveError};
use openbindings::JsonValue;

const SETS: &[(&str, &str)] = &[
    ("proto2_plain", include_str!("editions/proto2_plain.json")),
    (
        "proto2_required",
        include_str!("editions/proto2_required.json"),
    ),
    ("proto2_group", include_str!("editions/proto2_group.json")),
    (
        "proto2_outside",
        include_str!("editions/proto2_outside.json"),
    ),
    (
        "proto2_extension",
        include_str!("editions/proto2_extension.json"),
    ),
    (
        "proto3_optional",
        include_str!("editions/proto3_optional.json"),
    ),
    // Custom options stripped, with protoc's own descriptor.proto still in the set.
    (
        "proto3_options",
        include_str!("editions/proto3_options.json"),
    ),
    (
        "edition2023_default",
        include_str!("editions/edition2023_default.json"),
    ),
    (
        "edition2023_features",
        include_str!("editions/edition2023_features.json"),
    ),
    (
        "edition2023_required",
        include_str!("editions/edition2023_required.json"),
    ),
    (
        "edition2023_delimited",
        include_str!("editions/edition2023_delimited.json"),
    ),
    (
        "edition2023_json_legacy",
        include_str!("editions/edition2023_json_legacy.json"),
    ),
    (
        "edition2024_default",
        include_str!("editions/edition2024_default.json"),
    ),
    (
        "edition2024_visibility",
        include_str!("editions/edition2024_visibility.json"),
    ),
    (
        "mixed_proto3_proto2",
        include_str!("editions/mixed_proto3_proto2.json"),
    ),
    (
        "mixed_2023_rider",
        include_str!("editions/mixed_2023_rider.json"),
    ),
    (
        "mixed_2024_rider",
        include_str!("editions/mixed_2024_rider.json"),
    ),
    (
        "mixed_2023_root",
        include_str!("editions/mixed_2023_root.json"),
    ),
    (
        "public_one_hop",
        include_str!("editions/public_one_hop.json"),
    ),
    (
        "public_two_hop",
        include_str!("editions/public_two_hop.json"),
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

/// Required fields, groups and `LEGACY_BEST_EFFORT` are in range (GRPC-P-16).
#[test]
fn every_set_protoc_makes_builds_with_both_methods_in_range() {
    let in_range = |name: &str| (format!("matrix.Probe/{name}"), Ok(()));
    let mut wrong = Vec::new();
    for (name, content) in SETS {
        let ranges = ranges(content);
        if ranges != Ok(vec![in_range("Call"), in_range("Plain")]) {
            wrong.push(format!("{name}: {ranges:?}"));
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
            matches!(&range, Err(ResolveError::SchemaRange(text)) if text.contains("edition")),
            "{method}: {range:?}"
        );
    }
}

/// Message sets are not covered yet. That refuses the method reaching one and no other.
#[test]
fn one_message_out_of_range_leaves_the_other_methods() {
    let set = set(
        "",
        r#""label":"LABEL_OPTIONAL"}]},{"name":"Bag","options":{"messageSetWireFormat":true},"field":[{"name":"n","number":1,"type":"TYPE_INT32","label":"LABEL_OPTIONAL""#,
    )
    .replace(
        r#""inputType":".matrix.Ask""#,
        r#""inputType":".matrix.Bag""#,
    );
    let ranges = ranges(&set).expect("the set builds");
    assert!(
        matches!(&ranges[0].1, Err(ResolveError::SchemaRange(text)) if text.contains("message set")),
        "{ranges:?}"
    );
    assert_eq!(ranges[1].1, Ok(()));
}

/// Two fields with one JSON name, which protoc allows in proto2 and with `LEGACY_BEST_EFFORT`.
#[test]
fn a_shared_json_name_is_valid_where_protoc_allows_it() {
    let both = r#""label":"LABEL_OPTIONAL"},{"name":"i_d","number":2,"type":"TYPE_STRING","jsonName":"id","label":"LABEL_OPTIONAL""#;
    let legacy =
        format!(r#"{EDITION}"options":{{"features":{{"jsonFormat":"LEGACY_BEST_EFFORT"}}}},"#);
    for (head, valid) in [
        ("", true),
        (&legacy, true),
        (EDITION, false),
        (r#""syntax":"proto3","#, false),
    ] {
        let ranges = ranges(&set(head, both));
        assert_eq!(ranges.is_ok(), valid, "{head} {ranges:?}");
    }
}
