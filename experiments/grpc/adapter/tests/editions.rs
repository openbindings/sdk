//! Descriptor sets in every syntax, as protoc writes them and as it never would.
//!
//! `tests/editions` holds descriptor sets in canonical JSON, compiled by protoc 33.4 from the
//! schemas in `matrix.py` (`matrix.py make --protoc $(command -v protoc) --out DIR`, which also
//! checks named facts in protoc's bytes and that protoc rejects the 16 schemas it must). Each
//! declares `Probe/Call`, whose request is the subject, and `Probe/Plain`, which reaches one
//! empty message.
use std::time::Duration;

use grpc_kind_trial::{Catalog, Class, Grant, GrpcBinding, Interaction, Refusal, ResolveError};
use openbindings::{JsonValue, validate_document};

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
        "edition2023_file_features",
        include_str!("editions/edition2023_file_features.json"),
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

/// Each says too little to be read (GRPC-D-09), and then what only a compiler minds.
#[test]
fn a_set_is_invalid_only_where_it_has_no_single_meaning() {
    let features =
        r#""label":"LABEL_OPTIONAL","options":{"features":{"fieldPresence":"EXPLICIT"}}"#;
    for (why, content) in [
        ("no edition", set(r#""syntax":"editions","#, PLAIN)),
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
    for content in [
        set(EDITION, PLAIN),
        // Features outside an Editions file, and what Editions says in features.
        set("", features),
        set(r#""syntax":"proto3","#, features),
        set(EDITION, r#""label":"LABEL_REQUIRED""#),
        set(
            EDITION,
            r#""label":"LABEL_REPEATED","options":{"packed":true}"#,
        ),
    ] {
        let ranges = ranges(&content).expect("valid");
        assert_eq!(ranges[0].1, Ok(()), "{content}");
    }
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
            matches!(&range, Err(ResolveError::SchemaRange(Class::Excluded, text)) if text.contains("edition")),
            "{method}: {range:?}"
        );
    }
}

/// An extension number that only a message set can have is not covered. That refuses the method
/// reaching the set and no other.
#[test]
fn one_message_out_of_range_leaves_the_other_methods() {
    let set = set(
        "",
        r#""label":"LABEL_OPTIONAL"}]},{"name":"Bag","options":{"messageSetWireFormat":true},"field":[],"extension":[{"name":"far","extendee":".matrix.Bag","number":536870912,"type":"TYPE_MESSAGE","typeName":".matrix.Bag","label":"LABEL_OPTIONAL""#,
    )
    .replace(
        r#""inputType":".matrix.Ask""#,
        r#""inputType":".matrix.Bag""#,
    );
    let ranges = ranges(&set).expect("the set builds");
    assert!(
        matches!(&ranges[0].1, Err(ResolveError::SchemaRange(Class::NotSupported, text)) if text.contains("message set")),
        "{ranges:?}"
    );
    assert_eq!(ranges[1].1, Ok(()));
}

/// Two fields with one JSON name, which protoc allows in proto2 and with `LEGACY_BEST_EFFORT`,
/// and a finished set may have in any syntax (GRPC-D-09).
#[test]
fn a_shared_json_name_refuses_no_set() {
    let both = r#""label":"LABEL_OPTIONAL"},{"name":"i_d","number":2,"type":"TYPE_STRING","jsonName":"id","label":"LABEL_OPTIONAL""#;
    let legacy =
        format!(r#"{EDITION}"options":{{"features":{{"jsonFormat":"LEGACY_BEST_EFFORT"}}}},"#);
    for head in ["", &legacy, EDITION, r#""syntax":"proto3","#] {
        let ranges = ranges(&set(head, both));
        assert!(ranges.is_ok(), "{head} {ranges:?}");
    }
}

/// A method called without a value sends a message with no field set. Where such a message
/// is not valid the call is refused, and nothing is sent (G-147, G-165).
#[tokio::test]
async fn no_value_is_refused_where_an_empty_message_is_not_valid() {
    let named = |name: &str| SETS.iter().find(|set| set.0 == name).expect("a set").1;
    let of_value = r#"{"file":[{"name":"case.proto","package":"matrix","syntax":"proto3",
        "dependency":["google/protobuf/struct.proto"],
        "service":[{"name":"Probe","method":[{"name":"Call",
         "inputType":".google.protobuf.Value","outputType":".google.protobuf.Value"}]}]}]}"#;
    for (content, valid) in [
        (named("proto2_plain"), true),
        (named("proto2_required"), false),
        (named("edition2023_required"), false),
        (of_value, false),
    ] {
        // Port 9 is never dialed: a valid call is dropped before its driver runs.
        let document = format!(
            r#"{{"openbindings":"0.2.0","operations":{{"o":{{}}}},"sources":{{"s":{{"kind":"local.grpc.ac13","data":{{"location":"grpc://127.0.0.1:9","content":{content}}}}}}},"bindings":{{"b":{{"operation":"o","source":"s","data":{{"selector":"matrix.Probe/Call"}}}}}}}}"#
        );
        let document = validate_document(document.as_bytes())
            .expect("a supported version")
            .conformant()
            .expect("a conformant OBI");
        let binding = GrpcBinding::resolve(&document.binding("b").expect("the binding"));
        let destination: std::net::SocketAddr = "127.0.0.1:9".parse().expect("an address");
        let grant = Grant::new(destination, Duration::from_secs(1)).expect("a grant");
        let Interaction::Unary(call) =
            (binding.expect("resolved").authorize(&grant)).expect("authorized")
        else {
            panic!("Call is unary");
        };
        let started = call.start(None).map(drop);
        assert_eq!(started.is_ok(), valid, "{content}: {started:?}");
        assert!(
            valid || matches!(started, Err(Refusal::Input(_))),
            "{started:?}"
        );
    }
}
