use openbindings::JsonValue;
use openbindings_schema_comparison::*;
use std::sync::atomic::AtomicBool;
fn input(schema: &str, target: &str) -> SchemaInput {
    ComparisonContext::new(JsonValue::parse(format!(r#"{{"$defs":{{"S":{target}}}}}"#)).unwrap())
        .schema(JsonValue::parse(schema).unwrap())
}
#[test]
fn recursive_self_comparison_needs_a_guard_and_no_merge_through_the_cycle() {
    let limits = ComparisonLimits::default();
    for (text, compatible) in [
        (r#"{"properties":{"a":{"$ref":""}}}"#, true),
        (r##"{"items":{"$ref":"#","title":"next"}}"##, true),
        // The member moves intact through the allOf merge.
        (
            r##"{"allOf":[{"properties":{"child":{"$ref":"#"}}},{"required":["child"]}]}"##,
            true,
        ),
        // A merge at a recursive target would change what its marked references mean.
        (
            r##"{"$defs":{"node":{"items":{"$ref":"#/$defs/node"}}},"$ref":"#/$defs/node","type":"array"}"##,
            false,
        ),
        (r##"{"$ref":"#"}"##, false),
        (r##"{"properties":{"a":{"$ref":"#/properties/a"}}}"##, false),
        (r##"{"items":{"$ref":"#","type":"array"}}"##, false),
        (
            r##"{"items":{"allOf":[{"$ref":"#"},{"type":"array"}]}}"##,
            false,
        ),
    ] {
        let root = JsonValue::parse(text).unwrap();
        let schema = ComparisonContext::new(root.clone()).schema(root);
        let expected = if compatible {
            Ok(true)
        } else {
            Err(ComparisonFailureKind::ReferenceCycle)
        };
        for answer in [
            identical(Some(&schema), Some(&schema), &limits),
            identical_with_references(Some(&schema), Some(&schema), &|_| false, &limits),
        ] {
            assert_eq!(answer.map_err(|failure| failure.kind()), expected, "{text}");
        }
        for direction in [Direction::Input, Direction::Output] {
            assert_eq!(
                compare(direction, &schema, &schema, &limits)
                    .unwrap()
                    .verdict(),
                if compatible {
                    Verdict::Compatible
                } else {
                    Verdict::Indeterminate
                },
                "{text}"
            );
        }
    }
}
#[test]
fn accounted_leaves_keep_siblings_and_containing_conjunctions_unmerged() {
    let a = input(
        r##"{"allOf":[{"$ref":"#/$defs/S","minLength":1},{"type":"string"}]}"##,
        r#"{"type":"integer"}"#,
    );
    let b = input(
        r##"{"allOf":[{"$ref":"#/$defs/S","minLength":1,"description":"author"},{"type":"string"}]}"##,
        r#"{"type":"string"}"#,
    );
    assert_eq!(
        (identical(Some(&a), Some(&b), &ComparisonLimits::default()))
            .map_err(|failure| failure.kind()),
        Ok(false)
    );
    assert_eq!(
        identical_with_references(
            Some(&a),
            Some(&b),
            &|r| r.spelling() == "#/$defs/S",
            &ComparisonLimits::default()
        ),
        Ok(true)
    );
    let reordered = input(
        r##"{"allOf":[{"type":"string"},{"$ref":"#/$defs/S","minLength":1}]}"##,
        r#"{"type":"string"}"#,
    );
    assert_eq!(
        identical_with_references(
            Some(&a),
            Some(&reordered),
            &|_| true,
            &ComparisonLimits::default()
        ),
        Ok(false)
    );
    let changed = input(
        r##"{"allOf":[{"$ref":"#/$defs/S","minLength":2},{"type":"string"}]}"##,
        r#"{"type":"string"}"#,
    );
    assert_eq!(
        identical_with_references(
            Some(&b),
            Some(&changed),
            &|_| true,
            &ComparisonLimits::default()
        ),
        Ok(false)
    );
}
#[test]
fn unaccounted_target_drift_has_a_second_identity_question() {
    let a = input(r##"{"$ref":"#/$defs/S"}"##, r#"{"type":"string"}"#);
    let b = input(r##"{"$ref":"#/$defs/S"}"##, r#"{"type":"number"}"#);
    assert_eq!(
        identical_with_references(Some(&a), Some(&b), &|_| false, &ComparisonLimits::default()),
        Ok(false)
    );
    assert_eq!(
        identical_with_references(Some(&a), Some(&b), &|_| true, &ComparisonLimits::default()),
        Ok(true)
    );
    for schema in [
        r##"{"not":{"$ref":"#/$defs/S"}}"##,
        r##"{"$dynamicRef":"#/$defs/S"}"##,
    ] {
        let before = input(schema, r#"{"type":"string"}"#);
        let after = input(schema, r#"{"type":"number"}"#);
        assert_eq!(
            identical_with_references(
                Some(&before),
                Some(&after),
                &|_| true,
                &ComparisonLimits::default()
            ),
            Ok(true)
        );
        assert_eq!(
            identical_with_references(
                Some(&before),
                Some(&after),
                &|_| false,
                &ComparisonLimits::default()
            ),
            Ok(false)
        );
    }
    let inline = input(r#"{"type":"string"}"#, "true");
    assert_eq!(
        identical_with_references(
            Some(&a),
            Some(&inline),
            &|_| true,
            &ComparisonLimits::default()
        ),
        Ok(true)
    );
    assert_eq!(
        identical_with_references(None, Some(&a), &|_| true, &ComparisonLimits::default()),
        Ok(false)
    );
}
#[test]
fn only_same_spelled_accounted_references_can_hide_missing_content_or_cycles() {
    let a = input(r##"{"$ref":"#/$defs/S"}"##, r##"{"$ref":"#/$defs/S"}"##);
    assert_eq!(
        identical_with_references(Some(&a), Some(&a), &|_| true, &ComparisonLimits::default()),
        Ok(true)
    );
    assert_eq!(
        (identical_with_references(Some(&a), Some(&a), &|_| false, &ComparisonLimits::default()))
            .map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::ReferenceCycle)
    );
    let opaque = input(r#"{"not":{"$ref":"not a uri"}}"#, "true");
    assert_eq!(
        (identical_with_references(
            Some(&opaque),
            Some(&opaque),
            &|_| false,
            &ComparisonLimits::default()
        ))
        .map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::InvalidReference)
    );
    let malformed_target = input(r##"{"$ref":"#/$defs/S"}"##, r#"{"$ref":"not a uri"}"#);
    assert_eq!(
        identical_with_references(
            Some(&malformed_target),
            Some(&malformed_target),
            &|_| true,
            &ComparisonLimits::default()
        ),
        Ok(true)
    );
    assert_eq!(
        (identical_with_references(
            Some(&malformed_target),
            Some(&malformed_target),
            &|_| false,
            &ComparisonLimits::default()
        ))
        .map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::InvalidReference)
    );
    let missing = input(r##"{"$ref":"#/missing"}"##, "true");
    assert_eq!(
        identical_with_references(
            Some(&missing),
            Some(&missing),
            &|_| true,
            &ComparisonLimits::default()
        ),
        Ok(true)
    );
    assert_eq!(
        (identical_with_references(
            Some(&missing),
            Some(&missing),
            &|_| false,
            &ComparisonLimits::default()
        ))
        .map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::MissingReference)
    );
    assert_eq!(
        (identical_with_references(
            Some(&a),
            Some(&missing),
            &|_| true,
            &ComparisonLimits::default()
        ))
        .map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::ReferenceCycle)
    );
}
#[test]
fn reference_rule_variants_apply_limits_and_cooperative_control() {
    let a = input(r##"{"$ref":"#/$defs/S"}"##, r#"{"type":"string"}"#);
    assert_eq!(
        (identical_with_references_and_control(
            Some(&a),
            Some(&a),
            &|_| true,
            &ComparisonLimits::default(),
            &AtomicBool::new(true)
        ))
        .map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::Cancelled)
    );
    for limits in [
        {
            let mut limits = ComparisonLimits::default();
            limits.max_work = Some(1);
            limits
        },
        {
            let mut limits = ComparisonLimits::default();
            limits.max_allocation_bytes = 1;
            limits
        },
        {
            let mut limits = ComparisonLimits::default();
            limits.max_depth = 0;
            limits
        },
    ] {
        assert!(matches!(
            (identical_with_references(Some(&a), Some(&a), &|_| true, &limits))
                .map_err(|failure| failure.kind()),
            Err(ComparisonFailureKind::LimitExceeded(_))
        ));
    }
}

#[test]
fn accounting_receives_the_original_resource_context_without_disclosing_it() {
    let reference = JsonValue::parse(r##"{"$ref":"#/$defs/S"}"##).unwrap();
    let with_target = |target: &str| {
        let root =
            JsonValue::parse(format!(r#"{{"$defs":{{"S":{{"type":"{target}"}}}}}}"#)).unwrap();
        ComparisonContext::new(root)
            .with_base("https://sentinel.test/root")
            .schema(reference.clone())
    };
    let a = with_target("string");
    let b = with_target("number");
    let accounted = |context: ReferenceContext<'_>| {
        assert_eq!(context.spelling(), "#/$defs/S");
        assert!(context.resource().get("$defs").is_some());
        assert_eq!(
            context.schema().get("$ref").unwrap().as_str().as_deref(),
            Some(context.spelling())
        );
        assert!(context.target().unwrap().get("type").is_some());
        assert!(!format!("{context:?}").contains("sentinel"));
        context.base() == Some("https://sentinel.test/root")
    };
    assert_eq!(
        identical_with_references(Some(&a), Some(&b), &accounted, &ComparisonLimits::default()),
        Ok(true)
    );
    let other = b
        .context()
        .clone()
        .with_base("https://other.test/root")
        .schema(b.schema().clone());
    assert_eq!(
        identical_with_references(
            Some(&a),
            Some(&other),
            &accounted,
            &ComparisonLimits::default()
        ),
        Ok(false)
    );
}

#[test]
fn an_inline_occurrence_does_not_keep_another_propertys_reference_as_a_leaf() {
    let left = input(
        r##"{"properties":{"owner":{"$ref":"#/$defs/S"},"author":{"$ref":"#/$defs/S"}}}"##,
        r#"{"type":"string"}"#,
    );
    let right = input(
        r##"{"properties":{"owner":{"type":"string"},"author":{"$ref":"#/$defs/S"}}}"##,
        r#"{"type":"string"}"#,
    );
    assert_eq!(
        identical_with_references(
            Some(&left),
            Some(&right),
            &|_| true,
            &ComparisonLimits::default()
        ),
        Ok(true)
    );
}

#[test]
fn shared_targets_match_reference_leaves_at_each_schema_position() {
    let left = r##"{"openbindings":"0.2.0","operations":{"op":{"input":{"properties":{"a":{"$ref":"#/schemas/Wrap"},"b":{"$ref":"#/schemas/Wrap"}}}}},"schemas":{"Wrap":{"properties":{"v":{"$ref":"#/schemas/S"}}},"S":{"type":"string"}}}"##;
    let right_ab = r##"{"openbindings":"0.2.0","operations":{"op":{"input":{"properties":{"a":{"$ref":"#/schemas/Wrap"},"b":{"$ref":"#/schemas/Wrap"}}}}},"schemas":{"Wrap":{"properties":{"v":{"$ref":"#/schemas/S"}}},"S":{"type":"number"}}}"##;
    let right_ba = r##"{"openbindings":"0.2.0","operations":{"op":{"input":{"properties":{"b":{"$ref":"#/schemas/Wrap"},"a":{"$ref":"#/schemas/Wrap"}}}}},"schemas":{"Wrap":{"properties":{"v":{"$ref":"#/schemas/S"}}},"S":{"type":"number"}}}"##;
    let l = ComparisonContext::new(JsonValue::parse(left).unwrap());
    let right_inline = right_ab.replace(
        r##""b":{"$ref":"#/schemas/Wrap"}"##,
        r#""b":{"properties":{"v":{"type":"string"}}}"#,
    );
    for right in [right_ab, right_ba, right_inline.as_str()] {
        let r = ComparisonContext::new(JsonValue::parse(right).unwrap());
        let result = identical_with_references(
            Some(&l.schema(l.document().at("/operations/op/input").unwrap().to_owned())),
            Some(&r.schema(r.document().at("/operations/op/input").unwrap().to_owned())),
            &|reference| reference.spelling() == "#/schemas/S",
            &ComparisonLimits::default(),
        );
        assert_eq!(result, Ok(true));
    }
}

#[test]
fn same_spelled_references_stay_leaves_only_when_both_are_accounted_for() {
    let integer = JsonValue::parse(r#"{"type":"integer"}"#).unwrap();
    let root = JsonValue::parse(r#"{"$ref":"answer"}"#).unwrap();
    let left = ComparisonContext::new(root.clone())
        .with_base("https://schema.test/left/")
        .with_resource("https://schema.test/left/answer", integer.clone())
        .schema(root.clone());
    let right = ComparisonContext::new(root.clone())
        .with_base("https://schema.test/right/")
        .with_resource("https://schema.test/right/answer", integer)
        .schema(root);
    for approved in ["https://schema.test/left/", "https://schema.test/right/"] {
        assert!(
            identical_with_references(
                Some(&left),
                Some(&right),
                &|reference| reference.base() == Some(approved),
                &ComparisonLimits::default(),
            )
            .unwrap()
        );
    }
}

#[test]
fn reference_accounting_finds_counterparts_after_different_hop_counts() {
    let left = ComparisonContext::new(JsonValue::parse(
        r##"{"$defs":{"Start":{"$ref":"#/$defs/Next"},"Next":{"$ref":"#/$defs/Shared"},"Shared":{"type":"integer"}}}"##,
    ).unwrap()).schema(JsonValue::parse(r##"{"$ref":"#/$defs/Start"}"##).unwrap());
    let right = ComparisonContext::new(
        JsonValue::parse(r#"{"$defs":{"Shared":{"type":"string"}}}"#).unwrap(),
    )
    .schema(JsonValue::parse(r##"{"$ref":"#/$defs/Shared"}"##).unwrap());
    let limits = ComparisonLimits::default();
    assert!(
        identical_with_references(
            Some(&left),
            Some(&right),
            &|reference| reference.spelling() == "#/$defs/Shared",
            &limits,
        )
        .unwrap()
    );
    assert!(!identical_with_references(Some(&left), Some(&right), &|_| false, &limits).unwrap());
}

#[test]
fn reference_aware_identity_preserves_two_absent_schema_slots() {
    assert!(
        identical_with_references(None, None, &|_| false, &ComparisonLimits::default()).unwrap()
    );
}
