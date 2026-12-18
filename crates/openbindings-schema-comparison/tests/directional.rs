use openbindings::{ConformantDocument, Document, JsonValue};
use openbindings_schema_comparison::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn schema(text: &str) -> SchemaInput {
    let value = JsonValue::parse(text).unwrap();
    ComparisonContext::new(value.clone()).schema(value)
}
fn doc(text: &str) -> ConformantDocument {
    Document::parse(text)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap()
}
#[test]
fn reasons_keep_deciding_keywords_nested_paths_and_exact_values() {
    for (direction, target, candidate, reason) in [
        (
            Direction::Input,
            r#"{"const":2}"#,
            r#"{"enum":[1]}"#,
            "enum: target value 2 not in candidate enum",
        ),
        (
            Direction::Output,
            r#"{"const":2}"#,
            r#"{"enum":[1]}"#,
            "const: candidate value 1 does not match target const 2",
        ),
        (
            Direction::Input,
            r#"{"type":"array","items":{"enum":[2,1]}}"#,
            r#"{"type":"array","items":{"enum":[3]}}"#,
            "items: enum: target value 2 not in candidate enum",
        ),
        (
            Direction::Input,
            r#"{"type":"object","properties":{"z":{"const":1},"a":{"const":2}}}"#,
            r#"{"type":"object","properties":{"z":{"const":2},"a":{"const":3}}}"#,
            "properties[\"a\"]: const: candidate const 3 does not match target const 2",
        ),
        (
            Direction::Input,
            r#"{"type":"object"}"#,
            r#"{"type":"object","required":["z","a"]}"#,
            "required: candidate requires \"a\" but target does not",
        ),
        (
            Direction::Input,
            r#"{"type":"number","minimum":0,"exclusiveMinimum":-1}"#,
            r#"{"type":"number","exclusiveMinimum":0}"#,
            "minimum: candidate minimum exclusive 0 is greater than target minimum 0",
        ),
        (
            Direction::Output,
            r#"{"type":"object","additionalProperties":false}"#,
            r#"{"type":"object","properties":{"a":true},"additionalProperties":false}"#,
            "properties[\"a\"]: candidate property not allowed by target",
        ),
        (
            Direction::Input,
            r#"{"anyOf":[{"const":1},{"const":2}]}"#,
            r#"{"oneOf":[{"const":1}]}"#,
            "outside-profile: differing position has no profile decision rule",
        ),
        (
            Direction::Output,
            r#"{"anyOf":[{"const":1}]}"#,
            r#"{"oneOf":[{"const":1},{"const":2}]}"#,
            "outside-profile: differing position has no profile decision rule",
        ),
        (
            Direction::Input,
            r#"{"const":{"a":[9007199254740993,"\ud800"]}}"#,
            r#"{"enum":[null]}"#,
            "enum: target value {\"a\":[9007199254740993,\"\\ud800\"]} not in candidate enum",
        ),
    ] {
        let result = compare(
            direction,
            &schema(target),
            &schema(candidate),
            &ComparisonLimits::default(),
        )
        .unwrap();
        assert_eq!(
            result.verdict(),
            if target.contains("oneOf") || candidate.contains("oneOf") {
                Verdict::Indeterminate
            } else {
                Verdict::Incompatible
            }
        );
        assert_eq!(result.reason(), Some(reason));
    }
}
#[test]
fn decisions_carry_the_reasons_path_keyword_and_exact_values() {
    type Side = Option<(&'static str, &'static str)>;
    let cases: [(Direction, &str, &str, &str, &str, Side, Side); 9] = [
        (
            Direction::Input,
            r#"{"const":2}"#,
            r#"{"enum":[1]}"#,
            "",
            "enum",
            Some(("const", "2")),
            None,
        ),
        (
            Direction::Output,
            r#"{"const":2}"#,
            r#"{"enum":[1]}"#,
            "",
            "const",
            Some(("const", "2")),
            Some(("enum", "1")),
        ),
        (
            Direction::Input,
            r#"{"type":"array","items":{"enum":[2,1]}}"#,
            r#"{"type":"array","items":{"enum":[3]}}"#,
            "/items",
            "enum",
            Some(("enum", "2")),
            None,
        ),
        (
            Direction::Input,
            r#"{"type":"object","properties":{"a/b~":{"const":2}}}"#,
            r#"{"type":"object","properties":{"a/b~":{"const":3}}}"#,
            "/properties/a~1b~0",
            "const",
            Some(("const", "2")),
            Some(("const", "3")),
        ),
        (
            Direction::Input,
            r#"{"type":"object","additionalProperties":{"type":"string"}}"#,
            r#"{"type":"object","additionalProperties":{"type":"integer"}}"#,
            "/additionalProperties",
            "type",
            Some(("type", r#""string""#)),
            None,
        ),
        (
            Direction::Input,
            r#"{"type":"object"}"#,
            r#"{"type":"object","required":["z","a"]}"#,
            "",
            "required",
            None,
            Some(("required", r#""a""#)),
        ),
        (
            Direction::Input,
            r#"{"type":"number","minimum":0,"exclusiveMinimum":-1}"#,
            r#"{"type":"number","exclusiveMinimum":0}"#,
            "",
            "minimum",
            Some(("minimum", "0")),
            Some(("exclusiveMinimum", "0")),
        ),
        (
            Direction::Output,
            r#"{"type":"object","additionalProperties":false}"#,
            r#"{"type":"object","properties":{"a":true},"additionalProperties":false}"#,
            "/properties/a",
            "properties",
            None,
            None,
        ),
        (
            Direction::Input,
            r#"{"const":{"a":[9007199254740993,"\ud800"]}}"#,
            r#"{"enum":[null]}"#,
            "",
            "enum",
            Some(("const", r#"{"a":[9007199254740993,"\ud800"]}"#)),
            None,
        ),
    ];
    for (direction, target, candidate, path, keyword, target_value, candidate_value) in cases {
        let result = compare(
            direction,
            &schema(target),
            &schema(candidate),
            &ComparisonLimits::default(),
        )
        .unwrap();
        let decision = result.decision().unwrap();
        let operand = |operand: Option<&Operand>| {
            operand.map(|operand| (operand.keyword(), operand.value().text().into_owned()))
        };
        let expected = |side: Side| side.map(|(keyword, json)| (keyword, json.to_owned()));
        assert_eq!(
            (
                decision.path().as_str(),
                decision.keyword(),
                operand(decision.target()),
                operand(decision.candidate()),
                decision.unresolved(),
            ),
            (
                Some(path),
                keyword,
                expected(target_value),
                expected(candidate_value),
                None
            ),
            "{target} {candidate}"
        );
    }
    let compatible = schema(r#"{"type":"string"}"#);
    let answer = compare(
        Direction::Input,
        &compatible,
        &compatible,
        &ComparisonLimits::default(),
    )
    .unwrap();
    assert!(answer.decision().is_none());
    let union = compare(
        Direction::Input,
        &schema(r#"{"anyOf":[{"type":"string","pattern":"secret"}]}"#),
        &schema(r#"{"anyOf":[{"type":"string"}]}"#),
        &ComparisonLimits::default(),
    )
    .unwrap();
    let decision = union.decision().unwrap();
    assert_eq!(
        (decision.keyword(), decision.unresolved()),
        ("anyOf", Some(Unresolved::PairwiseCoverage))
    );
    assert_eq!(decision.target().unwrap().value().text(), "0");
    let required =
        doc(r#"{"openbindings":"0.2.0","operations":{"a":{"input":{"type":"string"}}}}"#);
    let provided =
        doc(r#"{"openbindings":"0.2.0","operations":{"a":{"input":{"type":"integer"}}}}"#);
    let report = check_interface(
        &required,
        &provided,
        &ComparisonContext::new(required.document().value().clone()),
        &ComparisonContext::new(provided.document().value().clone()),
        &|_| true,
        &|_, _| Some(OperationRole::Consumed),
        &ComparisonLimits::default(),
    )
    .unwrap();
    let issue = report.issues().next().unwrap();
    let decision = issue.decision().unwrap();
    assert_eq!(
        (
            decision.keyword(),
            decision
                .target()
                .map(|operand| operand.value().text())
                .as_deref()
        ),
        ("type", Some(r#""integer""#))
    );
}
#[test]
fn union_search_preserves_uncertainty_but_a_definitive_match_decides() {
    let target = schema(r#"{"anyOf":[{"type":"string","pattern":"secret"}]}"#);
    for (candidate, expected) in [
        (r#"{"anyOf":[{"type":"string"}]}"#, Verdict::Indeterminate),
        (
            r#"{"anyOf":[{"type":"string"},{"type":"string","pattern":"secret"}]}"#,
            Verdict::Compatible,
        ),
    ] {
        assert_eq!(
            compare(
                Direction::Input,
                &target,
                &schema(candidate),
                &ComparisonLimits::default()
            )
            .unwrap()
            .verdict(),
            expected
        );
    }
}
#[test]
fn interface_reports_sorted_slots_missing_and_verdicts_without_discarding_operations() {
    let required = doc(
        r#"{"openbindings":"0.2.0","operations":{"z":{},"b":{"aliases":["old"],"output":{"allOf":[{"type":"string"},{"type":"integer"}]},"input":{"type":"number"}},"a":{"output":{"pattern":"secret"},"input":true}}}"#,
    );
    let provided = doc(
        r#"{"openbindings":"0.2.0","operations":{"old":{"output":true,"input":{"type":"string"}},"a":{"output":true}}}"#,
    );
    let report = check_interface(
        &required,
        &provided,
        &ComparisonContext::new(required.document().value().clone()),
        &ComparisonContext::new(provided.document().value().clone()),
        &|_| true,
        &|_, _| Some(OperationRole::Realized),
        &ComparisonLimits::default(),
    )
    .unwrap();
    assert_eq!(
        report
            .operations()
            .iter()
            .map(OperationComparison::required)
            .collect::<Vec<_>>(),
        ["a", "b", "z"]
    );
    assert_eq!(report.operations()[1].provided(), Some("old"));
    assert!(report.operations()[0].input().is_none());
    assert_eq!(
        report
            .issues()
            .map(|i| (i.operation(), i.kind()))
            .collect::<Vec<_>>(),
        [
            ("a", InterfaceIssueKind::OutputIndeterminate),
            ("b", InterfaceIssueKind::OutputIndeterminate),
            ("b", InterfaceIssueKind::InputIncompatible),
            ("z", InterfaceIssueKind::Missing),
        ]
    );
    assert_eq!(
        (summary(&report)).map_err(|failure| failure.kind()),
        Ok(Verdict::Incompatible)
    );
    assert_eq!(
        (report.issues().nth(1).unwrap().failure()).map(|failure| failure.kind()),
        None
    );
    let opposite = check_interface(
        &provided,
        &required,
        &ComparisonContext::new(provided.document().value().clone()),
        &ComparisonContext::new(required.document().value().clone()),
        &|_| true,
        &|_, _| Some(OperationRole::Realized),
        &ComparisonLimits::default(),
    )
    .unwrap();
    assert!(
        opposite
            .operations()
            .iter()
            .any(|o| o.required() == "old" && o.provided() == Some("b"))
    );
    assert_eq!(
        Verdict::collapse([
            Verdict::Incompatible,
            Verdict::Compatible,
            Verdict::Indeterminate
        ]),
        Verdict::Incompatible
    );
    assert_eq!(Verdict::collapse([]), Verdict::Compatible);
}
#[test]
fn public_diagnostic_formatting_does_not_disclose_report_data() {
    let kind = ComparisonFailureKind::LimitExceeded("PRIVATE_CALLER_LABEL");
    assert!(matches!(
        kind,
        ComparisonFailureKind::LimitExceeded("PRIVATE_CALLER_LABEL")
    ));
    let failure = openbindings_schema_comparison::ComparisonFailure::from(kind);
    assert_eq!(failure.kind(), kind);
    for diagnostic in [
        format!("{kind:?}"),
        format!("{kind:#?}"),
        format!("{failure}"),
        format!("{failure:?}"),
    ] {
        assert!(!diagnostic.contains("PRIVATE_CALLER_LABEL"));
    }
    // The error's Display is still a diagnostic.
    assert!(!failure.to_string().trim().is_empty());
    let required =
        doc(r#"{"openbindings":"0.2.0","operations":{"sentinel":{"input":{"const":"sentinel"}}}}"#);
    let provided =
        doc(r#"{"openbindings":"0.2.0","operations":{"sentinel":{"input":{"const":"other"}}}}"#);
    let report = check_interface(
        &required,
        &provided,
        &ComparisonContext::new(required.document().value().clone()),
        &ComparisonContext::new(provided.document().value().clone()),
        &|_| true,
        &|_, _| Some(OperationRole::Realized),
        &ComparisonLimits::default(),
    )
    .unwrap();
    let result = report.operations()[0].input().unwrap().as_ref().unwrap();
    assert!(result.reason().unwrap().contains("sentinel"));
    for text in [
        format!("{result}"),
        format!("{result:?}"),
        format!("{report:?}"),
        format!("{:?}", report.operations()[0]),
        format!("{:?}", report.issues().next().unwrap()),
    ] {
        assert!(!text.contains("sentinel"));
        assert!(!text.contains("other"));
    }
}
#[test]
fn wide_enum_search_and_later_interface_slots_share_the_finite_allowance() {
    let values = (0..1000).map(|i| i.to_string()).collect::<Vec<_>>();
    let t = format!("{{\"enum\":[{}]}}", values.join(","));
    let c = format!(
        "{{\"enum\":[{}]}}",
        values.into_iter().rev().collect::<Vec<_>>().join(",")
    );
    let mut limits = ComparisonLimits::default();
    limits.max_work = Some(200_000);
    let (target, candidate) = (schema(&t), schema(&c));
    assert_eq!(
        identical(Some(&target), Some(&candidate), &limits),
        Ok(false)
    );
    assert!(matches!(
        (compare(Direction::Input, &target, &candidate, &limits)).map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::LimitExceeded(_))
    ));
    let required = doc(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{"a":{{"output":{c},"input":{t}}},"b":{{"input":true}}}}}}"#
    ));
    let provided = doc(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{"a":{{"output":{t},"input":{c}}},"b":{{"input":true}}}}}}"#
    ));
    let report = check_interface(
        &required,
        &provided,
        &ComparisonContext::new(required.document().value().clone()),
        &ComparisonContext::new(provided.document().value().clone()),
        &|_| true,
        &|_, _| Some(OperationRole::Realized),
        &limits,
    )
    .unwrap();
    assert_eq!(report.operations().len(), 2);
    let failure = report.operations()[0]
        .output()
        .unwrap()
        .as_ref()
        .unwrap_err();
    assert!(matches!(
        (failure).kind(),
        ComparisonFailureKind::LimitExceeded(_)
    ));
    assert_eq!(
        report.operations()[0].input().unwrap(),
        &Err(failure.clone())
    );
    assert_eq!(
        report.operations()[1].input().unwrap(),
        &Err(failure.clone())
    );
}
struct Control {
    checks: AtomicUsize,
    cancel: usize,
}
impl openbindings::WorkControl for Control {
    fn is_cancelled(&self) -> bool {
        self.checks.fetch_add(1, Ordering::Relaxed) >= self.cancel
    }
}
#[test]
fn controlled_directional_calls_refuse_resources_and_cancel_without_a_verdict() {
    assert_eq!(ComparisonLimits::default().max_work, None);
    let target = schema(r#"{"anyOf":[{"type":"number","minimum":1},{"type":"string"}]}"#);
    let candidate = schema(r#"{"anyOf":[{"type":"string"},{"type":"number","minimum":0}]}"#);
    compare(
        Direction::Input,
        &target,
        &candidate,
        &ComparisonLimits::default(),
    )
    .unwrap();
    let baseline = Control {
        checks: AtomicUsize::new(0),
        cancel: usize::MAX,
    };
    assert_eq!(
        compare_with_control(
            Direction::Input,
            &target,
            &candidate,
            &ComparisonLimits::default(),
            &baseline
        )
        .unwrap()
        .verdict(),
        Verdict::Compatible
    );
    let count = baseline.checks.load(Ordering::Relaxed);
    for cancel in [0, count / 2, count - 1] {
        assert_eq!(
            (compare_with_control(
                Direction::Input,
                &target,
                &candidate,
                &ComparisonLimits::default(),
                &Control {
                    checks: AtomicUsize::new(0),
                    cancel
                }
            ))
            .map_err(|failure| failure.kind()),
            Err(ComparisonFailureKind::Cancelled)
        );
    }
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
            (compare(Direction::Input, &target, &candidate, &limits))
                .map_err(|failure| failure.kind()),
            Err(ComparisonFailureKind::LimitExceeded(_))
        ));
    }
    assert_eq!(
        (compare_with_control(
            Direction::Input,
            &target,
            &candidate,
            &ComparisonLimits::default(),
            &AtomicBool::new(true)
        ))
        .map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::Cancelled)
    );
}

#[test]
fn interface_memory_allows_sequential_slots_but_refuses_one_large_slot() {
    let literal = "x".repeat(8192);
    let contract = serde_json::json!({"enum":[literal]});
    let operations: serde_json::Map<_, _> = (0..32)
        .map(|i| (format!("o{i}"), serde_json::json!({"input":contract})))
        .collect();
    let document =
        doc(&serde_json::json!({"openbindings":"0.2.0","operations":operations}).to_string());
    let mut limits = ComparisonLimits::default();
    limits.max_allocation_bytes = 128 * 1024;
    let report = check_interface(
        &document,
        &document,
        &ComparisonContext::new(document.document().value().clone()),
        &ComparisonContext::new(document.document().value().clone()),
        &|_| true,
        &|_, _| Some(OperationRole::Realized),
        &limits,
    )
    .unwrap();
    assert_eq!(report.operations().len(), 32);
    assert_eq!(report.issues().count(), 0);
    let wide = schema(&serde_json::json!({"enum":vec![literal; 32]}).to_string());
    assert_eq!(
        (compare(Direction::Input, &wide, &wide, &limits)).map_err(|failure| failure.kind()),
        Err(ComparisonFailureKind::LimitExceeded("allocation-bytes"))
    );
}

#[test]
fn interface_memory_keeps_retained_report_reasons_charged() {
    let document = |letter: &str| {
        let operations: serde_json::Map<_, _> = (0..64)
            .map(|i| {
                (
                    format!("o{i:02}"),
                    serde_json::json!({"input":{"const":letter.repeat(512)}}),
                )
            })
            .collect();
        doc(&serde_json::json!({"openbindings":"0.2.0","operations":operations}).to_string())
    };
    let required = document("a");
    let provided = document("b");
    let report = check_interface(
        &required,
        &provided,
        &ComparisonContext::new(required.document().value().clone()),
        &ComparisonContext::new(provided.document().value().clone()),
        &|_| true,
        &|_, _| Some(OperationRole::Realized),
        &{
            let mut limits = ComparisonLimits::default();
            limits.max_allocation_bytes = 80 * 1024;
            limits
        },
    )
    .unwrap();
    assert_eq!(
        report.operations()[0]
            .input()
            .unwrap()
            .as_ref()
            .unwrap()
            .verdict(),
        Verdict::Incompatible
    );
    assert_eq!(
        (report.operations().last().unwrap().input())
            .map(|slot| slot.as_ref().map_err(|failure| failure.kind())),
        Some(Err(ComparisonFailureKind::LimitExceeded(
            "allocation-bytes"
        )))
    );
}

fn summary(report: &InterfaceComparison) -> Result<Verdict, ComparisonFailure> {
    let mut verdicts = Vec::new();
    for operation in report.operations() {
        if operation.is_missing() {
            verdicts.push(Verdict::Incompatible);
        }
        for slot in [operation.output(), operation.input()]
            .into_iter()
            .flatten()
        {
            verdicts.push(slot.as_ref().map_err(Clone::clone)?.verdict());
        }
    }
    Ok(Verdict::collapse(verdicts))
}

#[test]
fn every_alias_match_is_checked_in_each_selected_role() {
    let provided = doc(
        r#"{"openbindings":"0.2.0","operations":{"b":{"aliases":["second"],"input":{"type":"number"},"output":{"type":"number"}},"a":{"aliases":["first"],"input":{"type":"number"},"output":{"type":"number"}}}}"#,
    );
    for aliases in [r#"["second","first"]"#, r#"["first","second"]"#] {
        let required = doc(&format!(
            r#"{{"openbindings":"0.2.0","operations":{{"z":{{}},"contract":{{"aliases":{aliases},"input":{{"type":"integer"}},"output":{{"type":"integer"}}}},"skip":{{}}}}}}"#
        ));
        let report = check_interface(
            &required,
            &provided,
            &ComparisonContext::new(required.document().value().clone()),
            &ComparisonContext::new(provided.document().value().clone()),
            &|operation| operation.key() != "skip",
            &|operation, _| match operation.key() {
                "contract" => Some(OperationRole::Both),
                "z" => Some(OperationRole::Consumed),
                _ => None,
            },
            &ComparisonLimits::default(),
        )
        .unwrap();
        assert_eq!(
            report
                .operations()
                .iter()
                .map(|o| (o.required(), o.provided(), o.role()))
                .collect::<Vec<_>>(),
            [
                ("contract", Some("a"), Some(OperationRole::Realized)),
                ("contract", Some("a"), Some(OperationRole::Consumed)),
                ("contract", Some("b"), Some(OperationRole::Realized)),
                ("contract", Some("b"), Some(OperationRole::Consumed)),
                ("z", None, None),
            ]
        );
        for operation in &report.operations()[..4] {
            let realized = operation.role() == Some(OperationRole::Realized);
            assert_eq!(
                operation.input().unwrap().as_ref().unwrap().verdict(),
                if realized {
                    Verdict::Compatible
                } else {
                    Verdict::Incompatible
                }
            );
            assert_eq!(
                operation.output().unwrap().as_ref().unwrap().verdict(),
                if realized {
                    Verdict::Incompatible
                } else {
                    Verdict::Compatible
                }
            );
        }
    }
    let required = doc(
        r#"{"openbindings":"0.2.0","operations":{"a":{"aliases":["first"],"input":{"type":"number"}}}}"#,
    );
    assert_eq!(
        check_interface(
            &required,
            &provided,
            &ComparisonContext::new(required.document().value().clone()),
            &ComparisonContext::new(provided.document().value().clone()),
            &|_| true,
            &|_, _| Some(OperationRole::Realized),
            &ComparisonLimits::default()
        )
        .unwrap()
        .operations()
        .len(),
        1
    );
}

#[test]
fn scope_and_accepted_matches_determine_missing_operations() {
    let required = doc(
        r#"{"openbindings":"0.2.0","operations":{"wide":{"aliases":["narrow"],"input":{"type":"integer"}},"gone":{}}}"#,
    );
    let provided = doc(
        r#"{"openbindings":"0.2.0","operations":{"wide":{"input":{"type":"number"}},"narrow":{"input":{"type":"integer","minimum":0}}}}"#,
    );
    let calls = std::cell::RefCell::new(Vec::new());
    let report = check_interface(
        &required,
        &provided,
        &ComparisonContext::new(required.document().value().clone()),
        &ComparisonContext::new(provided.document().value().clone()),
        &|_| true,
        &|required, provided| {
            calls
                .borrow_mut()
                .push((required.key().to_owned(), provided.key().to_owned()));
            Some(match provided.key() {
                "wide" => OperationRole::Realized,
                "narrow" => OperationRole::Consumed,
                _ => OperationRole::Both,
            })
        },
        &ComparisonLimits::default(),
    )
    .unwrap();
    assert_eq!(calls.borrow().len(), 2);
    assert_eq!(
        report
            .operations()
            .iter()
            .map(|o| (o.required(), o.provided(), o.role()))
            .collect::<Vec<_>>(),
        [
            ("gone", None, None),
            ("wide", Some("narrow"), Some(OperationRole::Consumed)),
            ("wide", Some("wide"), Some(OperationRole::Realized)),
        ]
    );
    assert_eq!(
        report.issues().map(|i| i.kind()).collect::<Vec<_>>(),
        [InterfaceIssueKind::Missing]
    );
    for operation in &report.operations()[1..] {
        assert_eq!(
            operation.input().unwrap().as_ref().unwrap().verdict(),
            Verdict::Compatible
        );
    }
    let excluded = check_interface(
        &required,
        &provided,
        &ComparisonContext::new(required.document().value().clone()),
        &ComparisonContext::new(provided.document().value().clone()),
        &|required| required.key() == "wide",
        &|_, _| None,
        &ComparisonLimits::default(),
    )
    .unwrap();
    assert_eq!(excluded.operations().len(), 1);
    assert_eq!(excluded.operations()[0].required(), "wide");
    assert!(excluded.operations()[0].is_missing());
}

#[test]
fn interface_cancellation_including_the_final_slot_returns_no_report() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Control {
        calls: AtomicUsize,
        cancel_at: usize,
    }
    impl openbindings::WorkControl for Control {
        fn is_cancelled(&self) -> bool {
            self.calls.fetch_add(1, Ordering::Relaxed) >= self.cancel_at
        }
    }
    let document =
        doc(r#"{"openbindings":"0.2.0","operations":{"a":{"input":{"type":"string"}}}}"#);
    let run = |control: &Control| {
        check_interface_with_control(
            &document,
            &document,
            &ComparisonContext::new(document.document().value().clone()),
            &ComparisonContext::new(document.document().value().clone()),
            &|_| true,
            &|_, _| Some(OperationRole::Realized),
            &ComparisonLimits::default(),
            control,
        )
    };
    let counter = Control {
        calls: AtomicUsize::new(0),
        cancel_at: usize::MAX,
    };
    assert!(run(&counter).is_ok());
    for cancel_at in 0..counter.calls.load(Ordering::Relaxed) {
        let control = Control {
            calls: AtomicUsize::new(0),
            cancel_at,
        };
        assert!(matches!(
            (run(&control)).map_err(|failure| failure.kind()),
            Err(ComparisonFailureKind::Cancelled)
        ));
    }
}

#[test]
fn retained_definitions_do_not_make_the_parent_outside_the_profile() {
    let root = openbindings::JsonValue::parse(r#"{"target":{"type":"object","$defs":{},"properties":{"p":{"pattern":"^x"}}},"candidate":{"type":"object","$defs":{},"properties":{"p":{"pattern":"^x"}},"required":["p"]}}"#).unwrap();
    let context = ComparisonContext::new(root);
    let target = context.schema(context.document().get("target").unwrap().to_owned());
    let candidate = context.schema(context.document().get("candidate").unwrap().to_owned());
    assert_eq!(
        compare(
            Direction::Input,
            &target,
            &candidate,
            &ComparisonLimits::default()
        )
        .unwrap()
        .verdict(),
        Verdict::Incompatible
    );
}
