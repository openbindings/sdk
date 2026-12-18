use super::*;
use crate::JsonLimits;

fn representation(text: &str) -> Resource {
    Resource::Representation(JsonValue::parse(text))
}

fn snapshot(consumer: &str, supplied: &[(&str, &str)]) -> Snapshot {
    Snapshot::new(
        Document::parse(consumer).unwrap(),
        supplied
            .iter()
            .map(|&(key, text)| (key, representation(text))),
    )
    .unwrap()
}

fn operation(reference: &str, supplied: &[(&str, &str)]) -> Snapshot {
    let reference = serde_json::to_string(reference).unwrap();
    snapshot(
        &format!(r#"{{"openbindings":"0.2.0","operations":{{"o":{{"$ref":{reference}}}}}}}"#),
        supplied,
    )
}

fn first(snapshot: &Snapshot) -> Entry<'_> {
    snapshot.entries().unwrap().next().unwrap()
}

fn resolve(entry: Entry<'_>) -> Trace<'_> {
    entry.resolve(&mut Budget {
        hops: 32,
        reference_bytes: 4096,
    })
}

#[test]
fn only_explicit_selection_gives_opaque_json_a_native_role() {
    let set = snapshot(
        r##"{
        "openbindings":"0.2.0",
        "operations":{"send":{"$ref":"#/sources/api/data/use","x-note":{"$ref":"unread"}}},
        "sources":{"api":{"kind":"k","data":{"$ref":"literal","use":{"$ref":"#/x-op"}}}},
        "x-op":{"input":{"$ref":"#anchor"},"x-note":"terminal"}
    }"##,
        &[],
    );
    let mut entries = set.entries().unwrap();
    let chain = resolve(entries.next().unwrap());
    let op = chain.result.unwrap();
    assert_eq!(op.role(), Role::Operation);
    assert_eq!(chain.path[0].pointer(), "/operations/send");
    assert_eq!(
        chain.path[0].value.get("x-note").unwrap().text(),
        r#"{"$ref":"unread"}"#
    );
    assert_eq!(chain.path[1].pointer(), "/sources/api/data/use");
    assert_eq!(op.origin().pointer(), "/x-op");
    assert_eq!(
        op.origin().value.get("x-note").unwrap().as_str().as_deref(),
        Some("terminal")
    );
    assert_eq!(
        op.origin()
            .value
            .at("/input/$ref")
            .unwrap()
            .as_str()
            .as_deref(),
        Some("#anchor")
    );

    let source = resolve(entries.next().unwrap()).result.unwrap();
    assert_eq!(source.role(), Role::Source);
    assert_eq!(
        source
            .origin()
            .value
            .at("/data/$ref")
            .unwrap()
            .as_str()
            .as_deref(),
        Some("literal")
    );
    assert!(entries.next().is_none());
}

#[test]
fn pointer_traversal_never_dereferences_an_intermediate_object() {
    let set = operation(
        "urn:catalog#/alias/op",
        &[(
            "urn:catalog",
            r##"{"alias":{"$ref":"#/real"},"real":{"op":{}}}"##,
        )],
    );
    assert_eq!(
        resolve(first(&set)).result.err(),
        Some(Stop::Invalid(Violation::Missing))
    );
}

#[test]
fn standalone_targets_keep_the_root_and_exact_bytes_with_or_without_fragment() {
    let raw = r#"  {"kind":"k","data":[null,-0.00e+30,9007199254740993,"\ud83d\ude00"]} "#;
    let set = snapshot(
        r#"{"openbindings":"0.2.0","operations":{},
        "sources":{"a":{"$ref":"urn:s"},"b":{"$ref":"urn:s#"}}}"#,
        &[("urn:s", raw)],
    );
    let entries: Vec<_> = set.entries().unwrap().collect();
    assert_eq!(entries.len(), 2);
    for entry in entries {
        let origin = resolve(entry).result.unwrap().origin();
        assert_eq!(origin.address(), Some("urn:s"));
        assert_eq!(origin.pointer(), "");
        assert_eq!(origin.document.original_source(), raw.as_bytes());
        assert_eq!(origin.value.text(), raw.trim());
    }
}

#[test]
fn empty_local_fragment_identifies_the_supplied_root_even_for_a_retained_subtree() {
    let original = JsonValue::parse(r##"{"part":{"x-alias":{"$ref":"#"}}}"##).unwrap();
    let part = original.get("part").unwrap().to_owned();
    let consumer = operation("urn:item#/x-alias", &[]).consumer;
    let set = Snapshot::new(consumer, [("urn:item", Resource::Representation(Ok(part)))]).unwrap();
    let trace = resolve(first(&set));
    assert_eq!(trace.path[1].pointer(), "/x-alias");
    let root = trace.result.unwrap().origin();
    assert_eq!(root.address(), Some("urn:item"));
    assert_eq!(root.pointer(), "");
    assert_eq!(root.value.text(), r##"{"x-alias":{"$ref":"#"}}"##);
}

#[test]
fn nested_examples_resolve_in_the_last_defining_document() {
    let set = snapshot(
        r#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:a"}},
        "x-sample":{"input":"consumer"}}"#,
        &[
            (
                "urn:a",
                r#"{"$ref":"urn:b#/ops/0","x-sample":{"input":"intermediate"}}"#,
            ),
            (
                "urn:b",
                r##"{"ops":[{"examples":{"tiny":{"$ref":"#/x-sample"}}}],
            "x-sample":{"input":{"$ref":"literal"}}}"##,
            ),
        ],
    );
    let op = resolve(first(&set)).result.unwrap();
    assert_eq!(op.origin().address(), Some("urn:b"));
    assert_eq!(op.origin().pointer(), "/ops/0");
    let example = resolve(op.examples().next().unwrap());
    assert_eq!(example.path[0].pointer(), "/ops/0/examples/tiny");
    let target = example.result.unwrap();
    assert_eq!(target.role(), Role::Example);
    assert_eq!(target.origin().address(), Some("urn:b"));
    assert_eq!(target.origin().pointer(), "/x-sample");
    assert_eq!(
        target.origin().value.get("input").unwrap().text(),
        r#"{"$ref":"literal"}"#
    );
}

#[test]
fn completed_chains_can_be_reused_under_distinct_consumer_roles() {
    let set = snapshot(
        r##"{"openbindings":"0.2.0","operations":{
        "a":{"$ref":"#/x-common"},"b":{"$ref":"#/x-common"}},
        "bindings":{"b":{"$ref":"#/x-common"}},
        "dependencies":{"d":{"$ref":"#/x-common"}},
        "x-common":{"$ref":"urn:item"}}"##,
        &[("urn:item", r#"{"description":"shared"}"#)],
    );
    // The same candidate still needs independent by-value checks (e.g. a
    // binding requires operation and source). No shared proof is implied.
    let roles: Vec<_> = set
        .entries()
        .unwrap()
        .map(|entry| {
            let target = resolve(entry).result.unwrap();
            assert_eq!(target.origin().address(), Some("urn:item"));
            target.role()
        })
        .collect();
    assert_eq!(
        roles,
        [
            Role::Operation,
            Role::Operation,
            Role::Binding,
            Role::Dependency
        ]
    );
}

#[test]
fn example_reuse_of_an_operation_location_never_recurses_into_its_examples() {
    let set = snapshot(
        r##"{"openbindings":"0.2.0","operations":{
        "a":{"examples":{"again":{"$ref":"#/operations/a"}}}}}"##,
        &[],
    );
    let op = resolve(first(&set)).result.unwrap();
    let example = resolve(op.examples().next().unwrap()).result.unwrap();
    assert_eq!(example.origin().pointer(), op.origin().pointer());
    assert_eq!(example.schema_scope(), None);
    assert!(example.examples().next().is_none());
}

#[test]
fn reference_siblings_are_closed_even_at_selected_chain_hops() {
    for text in [
        r#"{"$ref":"urn:absent","description":"overlay"}"#,
        r#"{"$ref":"urn:absent","$context":null}"#,
        r#"{"$ref":"urn:absent","X-note":true}"#,
        r#"{"$ref":42}"#,
    ] {
        let set = operation("urn:item", &[("urn:item", text)]);
        let trace = resolve(first(&set));
        assert_eq!(
            trace.result.err(),
            Some(Stop::Invalid(Violation::ReferenceShape))
        );
        assert_eq!(trace.path.last().unwrap().address(), Some("urn:item"));
    }
}

#[test]
fn fragments_decode_once_before_pointer_escapes_and_indices() {
    let set = operation(
        "urn:catalog#%2F%CE%BB~1%7E0%20+%252F/0//01/~01",
        &[("urn:catalog", r#"{"λ/~ +%2F":[{"":{"01":{"~1":{}}}}]}"#)],
    );
    let target = resolve(first(&set)).result.unwrap();
    assert_eq!(target.origin().pointer(), "/λ~1~0 +%2F/0//01/~01");
    for index in ["01", "+0", "-", "1", "9999999999999999999999999"] {
        let set = operation(&format!("urn:a#/{index}"), &[("urn:a", "[{}]")]);
        assert_eq!(
            resolve(first(&set)).result.err(),
            Some(Stop::Invalid(Violation::Missing))
        );
    }
}

#[test]
fn invalid_expressions_fail_even_without_the_named_resource() {
    for reference in [
        "",
        "dir/file#/x",
        "//host",
        "?query",
        "https://x/é",
        "#/%",
        "urn:a#/x#y",
    ] {
        let set = operation(reference, &[]);
        assert_eq!(
            resolve(first(&set)).result.err(),
            Some(Stop::Invalid(Violation::Uri)),
            "{reference}"
        );
    }
    for reference in ["#anchor", "urn:a#%FF", "urn:a#/x~", "urn:a#/~2"] {
        let set = operation(reference, &[]);
        assert_eq!(
            resolve(first(&set)).result.err(),
            Some(Stop::Invalid(Violation::Pointer)),
            "{reference}"
        );
    }
}

#[test]
fn external_keys_preserve_spelling_and_require_unique_absolute_identities() {
    let key = "HTTPS://EXAMPLE/a/../%62?";
    let set = operation(key, &[(key, "{}"), ("https://example/b", "null")]);
    assert_eq!(
        resolve(first(&set)).result.unwrap().origin().address(),
        Some(key)
    );
    let consumer = Document::parse("{}").unwrap();
    for invalid in ["relative", "urn:a#", "urn:a#/x", "https://x/%"] {
        assert_eq!(
            Snapshot::new(consumer.clone(), [(invalid, representation("{}"))]).err(),
            Some(RegistrationError::InvalidKey)
        );
    }
    assert_eq!(
        Snapshot::new(
            consumer,
            [(key, representation("{}")), (key, representation("{}"))]
        )
        .err(),
        Some(RegistrationError::RepeatedKey)
    );
}

#[test]
fn replacing_one_representation_never_changes_prior_evidence() {
    let old = operation(
        "urn:catalog#/a",
        &[("urn:catalog", r#"{"a":{"description":"old"}}"#)],
    );
    let retained = resolve(first(&old)).result.unwrap();
    let replacement = |value| {
        Snapshot::new(
            old.consumer.clone(),
            [("urn:catalog", representation(value))],
        )
        .unwrap()
    };
    let missing = replacement("{}");
    let wrong = replacement(r#"{"a":null}"#);
    let unavailable = Snapshot::new(old.consumer.clone(), []).unwrap();
    assert_eq!(
        resolve(first(&missing)).result.err(),
        Some(Stop::Invalid(Violation::Missing))
    );
    assert_eq!(
        resolve(first(&wrong)).result.err(),
        Some(Stop::Invalid(Violation::ExpectedObject))
    );
    assert_eq!(
        resolve(first(&unavailable)).result.err(),
        Some(Stop::Incomplete(Gap::Unavailable))
    );
    assert_eq!(retained.origin().value.text(), r#"{"description":"old"}"#);
}

#[test]
fn only_reached_representations_must_be_unambiguous_throughout() {
    let supplied = [
        ("urn:ok", "{}"),
        ("urn:dup", r#"{"a":{},"unused":{"a":1,"\u0061":2}}"#),
        ("urn:unit", r#"{"a":{},"unused":"\ud800"}"#),
        ("urn:bad", "{"),
    ];
    assert!(
        resolve(first(&operation("urn:ok", &supplied)))
            .result
            .is_ok()
    );
    for (reference, violation) in [
        ("urn:dup#/a", Violation::DuplicateMember),
        ("urn:unit#/a", Violation::UnpairedSurrogate),
        (
            "urn:bad",
            Violation::Input(JsonValue::parse("{").unwrap_err()),
        ),
    ] {
        let set = operation(reference, &supplied);
        assert_eq!(
            resolve(first(&set)).result.err(),
            Some(Stop::Invalid(violation))
        );
    }
    let set = snapshot(r#"{"operations":{"a":{},"a":{}}}"#, &[]);
    assert_eq!(set.entries().err(), Some(Violation::DuplicateMember));
}

#[test]
fn cycles_use_physical_positions_across_different_reference_spellings() {
    let set = operation(
        "urn:a#/x",
        &[
            ("urn:a", r#"{"x":{"$ref":"urn:b"}}"#),
            ("urn:b", r#"{"$ref":"urn:a#/%78"}"#),
        ],
    );
    let mut budget = Budget {
        hops: 3,
        reference_bytes: 100,
    };
    let cycle = first(&set).resolve(&mut budget);
    assert_eq!(cycle.result.err(), Some(Stop::Invalid(Violation::Cycle)));
    let repeated = cycle.path.last().unwrap();
    assert_eq!(repeated.address(), Some("urn:a"));
    assert_eq!(repeated.pointer(), "/x");

    let set = operation("#/operations/o", &[]);
    assert_eq!(
        resolve(first(&set)).result.err(),
        Some(Stop::Invalid(Violation::Cycle))
    );
}

#[test]
fn traversal_limits_leave_evidence_incomplete_without_hiding_other_failures() {
    let set = snapshot(
        r##"{"openbindings":"0.2.0","operations":{
        "a":{"$ref":"urn:a"},"b":{"$ref":"#"},"c":null}}"##,
        &[("urn:a", "{}")],
    );
    let mut entries = set.entries().unwrap();
    let mut budget = Budget {
        hops: 1,
        reference_bytes: 5,
    };
    let initial = entries.next().unwrap();
    let mut short = Budget {
        hops: 1,
        reference_bytes: 4,
    };
    assert_eq!(
        initial.resolve(&mut short).result.err(),
        Some(Stop::Incomplete(Gap::ByteLimit))
    );
    assert!(initial.resolve(&mut budget).result.is_ok());
    assert_eq!(
        entries.next().unwrap().resolve(&mut budget).result.err(),
        Some(Stop::Incomplete(Gap::HopLimit))
    );
    assert_eq!(
        entries.next().unwrap().resolve(&mut budget).result.err(),
        Some(Stop::Invalid(Violation::ExpectedObject))
    );

    let mut limits = JsonLimits::default();
    limits.max_bytes = 1;
    let limited = Snapshot::new(
        set.consumer.clone(),
        [(
            "urn:a",
            Resource::Representation(JsonValue::parse_with_limits("{}", limits)),
        )],
    )
    .unwrap();
    assert_eq!(
        resolve(first(&limited)).result.err(),
        Some(Stop::Incomplete(Gap::AdmissionLimit))
    );
}

#[test]
fn long_chains_stop_at_the_last_allowed_hop_or_reach_the_terminal() {
    use std::fmt::Write;
    let mut catalog = String::from("[");
    for index in 1..=10_000 {
        write!(catalog, r##"{{"$ref":"#/{index}"}}, "##).unwrap();
    }
    catalog.push_str("{}]");
    let set = operation("urn:chain#/0", &[("urn:chain", &catalog)]);
    let entry = first(&set);
    let mut budget = Budget {
        hops: 10_000,
        reference_bytes: 100_000,
    };
    let trace = entry.resolve(&mut budget);
    assert_eq!(trace.result.err(), Some(Stop::Incomplete(Gap::HopLimit)));
    assert_eq!(trace.path.last().unwrap().pointer(), "/9999");
    let mut budget = Budget {
        hops: 10_001,
        reference_bytes: 100_000,
    };
    assert_eq!(
        entry
            .resolve(&mut budget)
            .result
            .unwrap()
            .origin()
            .pointer(),
        "/10000"
    );
}

#[test]
fn only_a_physical_operation_entry_of_the_same_model_uses_carrier_scope() {
    use SchemaScope::{Carrier, Operation};
    for (reference, document, expected) in [
        (
            "urn:op",
            r##"{"input":{"$ref":"#/output"},"output":true}"##,
            Operation,
        ),
        (
            "urn:op#/operations/a",
            r#"{"operations":{"a":{}}}"#,
            Operation,
        ),
        (
            "urn:op#/operations/a",
            r#"{"openbindings":"0.3.0","operations":{"a":{}}}"#,
            Operation,
        ),
        (
            "urn:op#/operations/0",
            r#"{"openbindings":"0.2.0","operations":[{}]}"#,
            Operation,
        ),
        (
            "urn:op#/operations/a",
            r##"{"openbindings":"0.2.0","operations":{"a":{"$ref":"#/x-op"}},"x-op":{}}"##,
            Operation,
        ),
        (
            "urn:op#/operations/a",
            r#"{"openbindings":"0.2.17+build","operations":{"a":{}},"bindings":42}"#,
            Carrier,
        ),
    ] {
        let set = operation(reference, &[("urn:op", document)]);
        let target = resolve(first(&set)).result.unwrap();
        assert_eq!(target.schema_scope(), Some(expected), "{document}");
    }
}

#[test]
fn absence_is_explicit_and_only_counts_on_reach() {
    // Same OBI and exact address as OBI-16 case 22.
    let uri = "https://example.test/a";
    let original = snapshot(
        r#"{"openbindings":"0.2.0","operations":{"run":{"$ref":"https://example.test/a#/target"}}}"#,
        &[],
    );
    let assess = |resource| {
        let set = Snapshot::new(original.consumer.clone(), [(uri, resource)]).unwrap();
        resolve(first(&set)).result.err()
    };
    assert_eq!(
        resolve(first(&original)).result.err(),
        Some(Stop::Incomplete(Gap::Unavailable))
    );
    assert_eq!(
        assess(Resource::Absent),
        Some(Stop::Invalid(Violation::AbsentResource))
    );
    assert_eq!(
        assess(representation("{}")),
        Some(Stop::Invalid(Violation::Missing))
    );
    assert_eq!(assess(representation(r#"{"target":{}}"#)), None);
    let unused = Snapshot::new(
        original.consumer.clone(),
        [("https://example.test/A", Resource::Absent)],
    )
    .unwrap();
    assert_eq!(
        resolve(first(&unused)).result.err(),
        Some(Stop::Incomplete(Gap::Unavailable))
    );
    assert_eq!(
        Snapshot::new(
            original.consumer,
            [(uri, Resource::Absent), (uri, representation("{}"))]
        )
        .err(),
        Some(RegistrationError::RepeatedKey)
    );
}

#[test]
fn absence_in_a_chain_preserves_the_defining_occurrence() {
    let set = Snapshot::new(
        Document::parse(r#"{"operations":{"a":{"$ref":"urn:start"},"b":{"$ref":"urn:unknown"}}}"#)
            .unwrap(),
        [
            ("urn:start", representation(r#"{"$ref":"urn:missing"}"#)),
            ("urn:missing", Resource::Absent),
        ],
    )
    .unwrap();
    let mut entries = set.entries().unwrap();
    let trace = resolve(entries.next().unwrap());
    assert_eq!(trace.path.len(), 2);
    assert_eq!(trace.path[1].address(), Some("urn:start"));
    assert_eq!(
        trace.result.err(),
        Some(Stop::Invalid(Violation::AbsentResource))
    );
    assert_eq!(
        resolve(entries.next().unwrap()).result.err(),
        Some(Stop::Incomplete(Gap::Unavailable))
    );
}

#[test]
fn malformed_syntax_is_decisive_even_when_lookup_is_exhausted() {
    for (text, violation) in [
        ("relative/path", Violation::Uri),
        ("#task", Violation::Pointer),
    ] {
        let set = operation(text, &[]);
        for mut budget in [
            Budget {
                hops: 0,
                reference_bytes: 99,
            },
            Budget {
                hops: 1,
                reference_bytes: 0,
            },
        ] {
            let before = (budget.hops, budget.reference_bytes);
            let Err(Stop::Invalid(reason)) = first(&set).resolve(&mut budget).result else {
                panic!("syntax masked for {text}");
            };
            assert_eq!(reason, violation);
            assert_eq!(before, (budget.hops, budget.reference_bytes));
        }
    }
}

#[test]
fn consumer_inventory_does_not_require_a_version_for_inline_entries() {
    let set = snapshot(
        r##"{"operations":{"a":{"input":{"$ref":"#/schemas/S"}},"b":{"$ref":"#/operations/a"}},"schemas":{"S":true}}"##,
        &[],
    );
    let mut entries = set.entries().unwrap();
    let inline = resolve(entries.next().unwrap()).result.unwrap();
    let adopted = resolve(entries.next().unwrap()).result.unwrap();
    assert_eq!(inline.origin().pointer(), adopted.origin().pointer());
    assert_eq!(inline.schema_scope(), Some(SchemaScope::Carrier));
    assert_eq!(adopted.schema_scope(), Some(SchemaScope::Operation));
    let pre = operation(
        "urn:catalog#/operations/a",
        &[(
            "urn:catalog",
            r#"{"openbindings":"0.2.0-rc.1","operations":{"a":{}}}"#,
        )],
    );
    assert_eq!(
        resolve(first(&pre)).result.unwrap().schema_scope(),
        Some(SchemaScope::Operation)
    );
}
