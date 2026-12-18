use super::*;
use std::sync::atomic::AtomicBool;

const ROOT: &str = "https://explain.invalid/root";
fn prepare(schema: JsonValue, extras: Option<JsonRef<'_>>) -> (Plan, ExternalSchemas) {
    let document = Document::parse(format!(
        r#"{{"openbindings":"0.2.0","operations":{{"op":{{"input":{{"$ref":"{ROOT}"}}}}}}}}"#
    ))
    .unwrap()
    .validate()
    .unwrap()
    .conformant()
    .unwrap();
    let mut schemas = vec![ExternalSchema {
        uri: ROOT.into(),
        document: schema,
    }];
    if let Some(extras) = extras {
        for member in extras.members().unwrap() {
            schemas.push(ExternalSchema {
                uri: member.name.as_str().unwrap().into(),
                document: JsonValue::parse(member.value.text().as_bytes()).unwrap(),
            });
        }
    }
    let schemas = ExternalSchemas::new(schemas).unwrap();
    let preparation = PreparationLimits::default();
    let control = AtomicBool::new(false);
    let environment = document
        .operation("op")
        .unwrap()
        .input()
        .unwrap()
        .environment(&schemas, &preparation, &control)
        .unwrap();
    let plan = Plan::new(environment, Limits::default(), preparation, &|| false).unwrap();
    (plan, schemas)
}

fn category(outcome: &ValueOutcome) -> &'static str {
    match outcome {
        ValueOutcome::Satisfies => "satisfies",
        ValueOutcome::Fails { .. } => "fails",
        ValueOutcome::Undefined { .. } => "undefined",
        ValueOutcome::NoVerdict { .. } => "no-verdict",
    }
}

#[test]
fn required_property_and_additional_property_failures_keep_original_coordinates() {
    let (plan, _) = prepare(JsonValue::parse(r#"{"type":"object","properties":{"a":{"type":"string"},"b":{"type":"integer"}},"required":["a","b","c"],"additionalProperties":false}"#).unwrap(), None);
    let value = JsonValue::parse(r#"{"a":1,"b":"x","z":true}"#).unwrap();
    let result = plan.evaluate(&value, Detail::Explain, &AtomicBool::new(false));
    println!("{}", serde_json::to_string_pretty(&result).unwrap());
    let ValueOutcome::Fails {
        problems,
        problems_complete,
        ..
    } = result
    else {
        panic!("expected failure")
    };
    assert!(problems_complete);
    assert_eq!(
        problems
            .iter()
            .map(|p| (
                p.instance.as_str().unwrap(),
                p.schema.pointer.as_str().unwrap(),
                p.code.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("", "/required", "required"),
            ("/a", "/properties/a/type", "type"),
            ("/b", "/properties/b/type", "type"),
            ("/z", "/additionalProperties", "falseSchema"),
        ]
    );
}

fn explain(schema: &str, value: &str) -> (Vec<ValueProblem>, bool) {
    let (plan, _) = prepare(JsonValue::parse(schema).unwrap(), None);
    let value = JsonValue::parse(value).unwrap();
    let ordinary = plan.evaluate(&value, Detail::Outcome, &AtomicBool::new(false));
    let explained = plan.evaluate(&value, Detail::Explain, &AtomicBool::new(false));
    assert_eq!(category(&ordinary), category(&explained));
    let ValueOutcome::Fails {
        problems,
        problems_complete,
        ..
    } = explained
    else {
        panic!("expected failure")
    };
    (problems, problems_complete)
}

#[test]
fn multiple_local_assertions_and_missing_members_are_all_retained() {
    let (problems, complete) = explain(
        r#"{"minimum":10,"maximum":0,"multipleOf":2,"enum":[42],"const":6}"#,
        "5",
    );
    assert!(complete);
    assert_eq!(
        problems.iter().map(|p| p.code.as_str()).collect::<Vec<_>>(),
        ["const", "enum", "maximum", "minimum", "multipleOf"]
    );
    let (problems, complete) = explain(
        r#"{"required":["title","a","b"],"dependentRequired":{"title":["c","d"]}}"#,
        r#"{"title":"present"}"#,
    );
    assert!(complete);
    assert_eq!(
        problems
            .iter()
            .map(|p| p.schema.pointer.as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "/dependentRequired",
            "/dependentRequired",
            "/required",
            "/required"
        ]
    );
    assert_eq!(
        problems
            .iter()
            .map(|p| p.details.as_ref())
            .collect::<Vec<_>>(),
        ["c", "d", "a", "b"]
            .map(|member| Some(ValueProblemDetails::Required {
                member: member.into()
            }))
            .iter()
            .map(Option::as_ref)
            .collect::<Vec<_>>()
    );
}

#[test]
fn facts_reserve_exact_backing_before_copying_and_never_return_partial_lists() {
    let control = AtomicBool::new(false);
    for (schema, keyword) in [
        (r#"{"required":["é"]}"#, "required"),
        (r#"{"type":["null","integer"]}"#, "type"),
        (r#"{"minimum":1E+400}"#, "minimum"),
        (r#"{"minItems":2.00e+0}"#, "minItems"),
        (r#"{"enum":[1E+400,"é"]}"#, "enum"),
    ] {
        let source = JsonValue::parse(schema).unwrap();
        let operand = source.get(keyword).unwrap();
        let member = (keyword == "required").then(|| operand.element(0).unwrap());
        let mut graph = Graph::new(0, None, 0, &control);
        let (facts, complete) = schema_facts(&mut graph, keyword, operand, member).unwrap();
        assert!(facts.is_none(), "{schema}");
        assert!(!complete);
        let mut graph = Graph::new(usize::MAX, None, 0, &control);
        let (facts, complete) = schema_facts(&mut graph, keyword, operand, member).unwrap();
        assert!(facts.is_some(), "{schema}");
        assert!(complete);
    }
}

#[test]
fn nested_occurrences_sort_by_instance_then_original_schema() {
    let schema = r#"{"properties":{"rows":{"items":{"properties":{"~/":{"allOf":[{"minimum":5},{"const":8}]}}}}}}"#;
    let (problems, complete) = explain(schema, r#"{"rows":[{"~/":1},{"~/":2}]}"#);
    assert!(complete);
    let coordinates = problems
        .iter()
        .map(|p| {
            (
                p.instance.as_str().unwrap(),
                p.schema.pointer.as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        coordinates,
        [
            (
                "/rows/0/~0~1",
                "/properties/rows/items/properties/~0~1/allOf/0/minimum"
            ),
            (
                "/rows/0/~0~1",
                "/properties/rows/items/properties/~0~1/allOf/1/const"
            ),
            (
                "/rows/1/~0~1",
                "/properties/rows/items/properties/~0~1/allOf/0/minimum"
            ),
            (
                "/rows/1/~0~1",
                "/properties/rows/items/properties/~0~1/allOf/1/const"
            ),
        ]
    );
    let schema = r#"{"additionalProperties":{"allOf":[{"type":"string"},{"const":null}]}}"#;
    let (expected, _) = explain(schema, r#"{"z":1,"a":2}"#);
    for _ in 0..5 {
        assert_eq!(explain(schema, r#"{"a":2,"z":1}"#).0, expected);
    }
}

#[test]
fn applicators_report_only_the_failures_that_apply() {
    for (schema, value, expected) in [
        (
            r#"{"allOf":[{"type":"string"},false]}"#,
            "1",
            vec![
                ("", "/allOf/0/type", "type"),
                ("", "/allOf/1", "falseSchema"),
            ],
        ),
        (
            r#"{"anyOf":[{"type":"string"},{"type":"boolean"}]}"#,
            "1",
            vec![("", "/anyOf", "anyOf")],
        ),
        (
            r#"{"oneOf":[{"type":"string"},false]}"#,
            "1",
            vec![("", "/oneOf", "oneOf")],
        ),
        (
            r#"{"oneOf":[true,true,false]}"#,
            "1",
            vec![("", "/oneOf", "oneOf")],
        ),
        (
            r#"{"not":{"type":"integer"}}"#,
            "1",
            vec![("", "/not", "not")],
        ),
        (
            r#"{"anyOf":[false,true],"not":false,"const":2}"#,
            "1",
            vec![("", "/const", "const")],
        ),
        (
            r#"{"if":true,"then":{"minimum":2,"const":3},"else":false}"#,
            "1",
            vec![
                ("", "/then/const", "const"),
                ("", "/then/minimum", "minimum"),
            ],
        ),
        (
            r#"{"if":false,"then":false,"else":{"minimum":2,"const":3}}"#,
            "1",
            vec![
                ("", "/else/const", "const"),
                ("", "/else/minimum", "minimum"),
            ],
        ),
        (
            r#"{"contains":{"type":"string"},"minContains":2}"#,
            "[1]",
            vec![("", "/contains", "contains")],
        ),
        (
            r#"{"propertyNames":{"pattern":"^x$"}}"#,
            r#"{"y":1,"z":2}"#,
            vec![("", "/propertyNames", "propertyNames")],
        ),
        (
            r#"{"properties":{"a":true},"additionalProperties":false}"#,
            r#"{"z":1,"a":2,"b":3}"#,
            vec![
                ("/b", "/additionalProperties", "falseSchema"),
                ("/z", "/additionalProperties", "falseSchema"),
            ],
        ),
        (
            r#"{"allOf":[{"properties":{"a":true}}],"unevaluatedProperties":false}"#,
            r#"{"z":1,"a":2,"b":3}"#,
            vec![
                ("/b", "/unevaluatedProperties", "falseSchema"),
                ("/z", "/unevaluatedProperties", "falseSchema"),
            ],
        ),
        (
            r#"{"prefixItems":[true],"unevaluatedItems":false}"#,
            "[1,2,3]",
            vec![
                ("/1", "/unevaluatedItems", "falseSchema"),
                ("/2", "/unevaluatedItems", "falseSchema"),
            ],
        ),
    ] {
        let (problems, complete) = explain(schema, value);
        assert!(complete, "{schema}");
        assert_eq!(
            problems
                .iter()
                .map(|p| (
                    p.instance.as_str().unwrap(),
                    p.schema.pointer.as_str().unwrap(),
                    p.code.as_str()
                ))
                .collect::<Vec<_>>(),
            expected,
            "{schema}"
        );
    }
}

#[test]
fn problem_limit_distinguishes_exactly_full_from_truncated() {
    for count in [
        MAX_EXPLANATION_PROBLEMS - 1,
        MAX_EXPLANATION_PROBLEMS,
        MAX_EXPLANATION_PROBLEMS + 1,
    ] {
        let required = (0..count).map(|n| format!("field{n}")).collect::<Vec<_>>();
        let (problems, complete) =
            explain(&serde_json::json!({"required":required}).to_string(), "{}");
        assert_eq!(problems.len(), count.min(MAX_EXPLANATION_PROBLEMS));
        assert_eq!(complete, count <= MAX_EXPLANATION_PROBLEMS);
        let (problems, complete) = explain(
            r#"{"items":{"type":"string"}}"#,
            &serde_json::to_string(&vec![1; count]).unwrap(),
        );
        assert_eq!(problems.len(), count.min(MAX_EXPLANATION_PROBLEMS));
        assert_eq!(complete, count <= MAX_EXPLANATION_PROBLEMS);
        assert!(problems.windows(2).all(|p| {
            p[0].instance
                .utf16_units()
                .cmp(p[1].instance.utf16_units())
                .is_le()
        }));
    }
}

#[test]
fn unresolved_assertions_or_guards_never_claim_completeness() {
    for schema in [
        r#"{"required":["missing"],"$ref":"https://example.test/missing"}"#,
        r#"{"required":["missing"],"patternProperties":{"(?i)x":false},"additionalProperties":false}"#,
        r#"{"required":["missing"],"if":{"$ref":"https://example.test/missing"},"then":false,"else":false}"#,
    ] {
        let (problems, complete) = explain(schema, r#"{"a":1}"#);
        assert!(!complete, "{schema}");
        assert_eq!(problems.len(), 1, "{schema}");
        assert_eq!(problems[0].code, "required");
    }
}

#[test]
fn required_format_assertion_is_reported_alongside_pattern() {
    let extras = JsonValue::parse(r#"{"https://explain.invalid/format-meta":{"$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/format-assertion":true},"type":["object","boolean"]}}"#).unwrap();
    let (plan, _) = prepare(
        JsonValue::parse(
            r#"{"$schema":"https://explain.invalid/format-meta","format":"email","pattern":"^z"}"#,
        )
        .unwrap(),
        Some(extras.view()),
    );
    let result = plan.evaluate(
        &JsonValue::parse(r#""bad""#).unwrap(),
        Detail::Explain,
        &AtomicBool::new(false),
    );
    let ValueOutcome::Fails {
        problems,
        problems_complete,
        ..
    } = result
    else {
        panic!("expected failure")
    };
    assert!(problems_complete);
    assert_eq!(
        problems.iter().map(|p| p.code.as_str()).collect::<Vec<_>>(),
        ["format", "pattern"]
    );
}

#[test]
fn repeated_references_share_evidence_without_duplicating_problems() {
    let (problems, complete) = explain(
        r##"{"$id":"https://explain.invalid/root","$defs":{"bad":{"minimum":5,"const":6}},"allOf":[{"$ref":"#/$defs/bad"},{"$ref":"#/$defs/bad"}]}"##,
        "1",
    );
    assert!(complete);
    assert_eq!(
        problems
            .iter()
            .map(|p| p.schema.pointer.as_str().unwrap())
            .collect::<Vec<_>>(),
        ["/$defs/bad/const", "/$defs/bad/minimum"]
    );
}

#[test]
fn independent_original_explanation_controls_preserve_proof_and_exact_locations() {
    // The control file itself contains exact lone-unit pointer expectations.
    let controls = JsonValue::parse(include_str!("controls.json")).unwrap();
    let cases = controls.get("cases").unwrap();
    let mut count = 0;
    for case in cases.elements().unwrap() {
        count += 1;
        let id = case.get("id").unwrap().as_str().unwrap();
        let schema = case
            .get("schema_text")
            .map(|v| JsonValue::parse(v.as_str().unwrap().as_bytes()).unwrap())
            .unwrap_or_else(|| {
                JsonValue::parse(case.get("schema").unwrap().text().as_bytes()).unwrap()
            });
        let (plan, resources) = prepare(schema, case.get("resources"));
        let mut value = case
            .get("value_text")
            .map(|v| JsonValue::parse(v.as_str().unwrap().as_bytes()).unwrap())
            .unwrap_or_else(|| case.get("value").unwrap().to_owned());
        if let Some(pointer) = case.get("evaluate_subtree") {
            value = value.at(&pointer.as_str().unwrap()).unwrap().to_owned();
        }
        let control = AtomicBool::new(false);
        let ordinary = plan.evaluate(&value, Detail::Outcome, &control);
        let explained = plan.evaluate(&value, Detail::Explain, &control);
        let required = case.get("required_outcome").unwrap().as_str().unwrap();
        assert_eq!(category(&ordinary), required, "{id}: {ordinary:?}");
        assert_eq!(category(&explained), required, "{id}: {explained:?}");
        if required == "fails" {
            let first =
                plan.evaluate_pass(&value, &control, None, &mut None, plan.allowance(), false);
            let second =
                plan.evaluate_pass(&value, &control, None, &mut None, first.remaining, true);
            assert_eq!(
                category(&second.outcome),
                "fails",
                "{id}: healthy diagnostic pass diverged"
            );
        }
        if let ValueOutcome::Fails { problems, .. } = ordinary {
            assert!(problems.is_empty(), "{id}");
        }
        let must_report = case
            .get("must_report_problem_when_funded")
            .unwrap()
            .as_bool()
            .unwrap();
        if let ValueOutcome::Fails {
            problems,
            problems_complete,
            ..
        } = explained
        {
            assert_eq!(
                problems_complete,
                case.get("problems_complete").unwrap().as_bool().unwrap(),
                "{id}"
            );
            assert_eq!(problems.len(), usize::from(must_report), "{id}");
            if must_report {
                assert_eq!(problems.len(), 1, "{id}");
            }
            for problem in problems {
                for forbidden in case.get("forbidden_keywords").unwrap().elements().unwrap() {
                    assert_ne!(problem.code, forbidden.as_str().unwrap(), "{id}");
                }
                if let Some(keyword) = case.get("keyword") {
                    let keyword = keyword.as_str().unwrap();
                    assert_eq!(
                        problem.code,
                        if keyword == "$false" {
                            "falseSchema"
                        } else {
                            &*keyword
                        },
                        "{id}"
                    );
                }
                if let Some(expected) = case.get("instance_pointer") {
                    assert!(
                        problem
                            .instance
                            .utf16_units()
                            .eq(expected.as_string().unwrap().utf16_units()),
                        "{id}: instance pointer"
                    );
                }
                if let Some(expected) = case.get("schema_pointer") {
                    assert!(
                        problem
                            .schema
                            .pointer
                            .utf16_units()
                            .eq(expected.as_string().unwrap().utf16_units()),
                        "{id}: schema pointer"
                    );
                }
                let retrieval_uri = case
                    .get("schema_retrieval_uri")
                    .map(|v| v.as_str().unwrap());
                let retrieval_uri = retrieval_uri.as_deref().unwrap_or(ROOT);
                assert_eq!(
                    problem.schema.retrieval_uri.as_deref(),
                    Some(retrieval_uri),
                    "{id}"
                );
                assert!(
                    value.at_pointer(&problem.instance).is_some(),
                    "{id}: instance provenance"
                );
                assert!(
                    resources.locate(&problem.schema).is_some(),
                    "{id}: schema provenance"
                );
                assert_eq!(problem.message, "value fails this schema assertion");
            }
        } else {
            assert!(!must_report, "{id}");
        }
    }
    assert_eq!(count, 42);
}

fn has_problem(outcome: &ValueOutcome) -> bool {
    matches!(outcome, ValueOutcome::Fails { problems, .. } if problems.len() == 1)
}

#[test]
fn every_cancellation_boundary_distinguishes_before_and_after_the_verdict() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CancelAfter {
        after: usize,
        checks: AtomicUsize,
    }
    impl WorkControl for CancelAfter {
        fn is_cancelled(&self) -> bool {
            self.checks.fetch_add(1, Ordering::Relaxed) >= self.after
        }
    }
    let (plan, _) = prepare(
        JsonValue::parse(r#"{"properties":{"a":{"type":"integer"}}}"#).unwrap(),
        None,
    );
    let value = JsonValue::parse(r#"{"a":"x"}"#).unwrap();
    let count = CancelAfter {
        after: usize::MAX,
        checks: AtomicUsize::new(0),
    };
    assert_eq!(
        category(&plan.evaluate(&value, Detail::Outcome, &count)),
        "fails"
    );
    let verdict_checks = count.checks.swap(0, Ordering::Relaxed);
    assert!(has_problem(&plan.evaluate(&value, Detail::Explain, &count)));
    let all_checks = count.checks.load(Ordering::Relaxed);
    assert!(all_checks > verdict_checks);
    for after in 0..all_checks {
        let control = CancelAfter {
            after,
            checks: AtomicUsize::new(0),
        };
        let result = plan.evaluate(&value, Detail::Explain, &control);
        assert_eq!(
            category(&result),
            if after < verdict_checks {
                "no-verdict"
            } else {
                "fails"
            },
            "checkpoint {after}/{all_checks}, verdict {verdict_checks}"
        );
        assert!(!has_problem(&result), "checkpoint {after}");
        assert!(has_problem(&plan.evaluate(
            &value,
            Detail::Explain,
            &AtomicBool::new(false)
        )));
    }
}

#[test]
fn enclosing_attempt_exhaustion_is_not_hidden_by_the_established_verdict() {
    use openbindings_internal_schema::preparation::Attempt;
    let (plan, _) = prepare(JsonValue::parse(r#"{"type":"integer"}"#).unwrap(), None);
    let value = JsonValue::parse(r#""x""#).unwrap();
    let control = AtomicBool::new(false);
    let run = |detail, work, bytes| {
        Attempt::run(work, bytes, &|| false, |attempt| {
            let outcome = plan.evaluate_with_preparation(&value, detail, &control, Some(attempt));
            (outcome, attempt.allocated())
        })
    };
    let (_, first_bytes) = run(Detail::Outcome, usize::MAX, usize::MAX).unwrap();
    let (explained, _) = run(Detail::Explain, usize::MAX, usize::MAX).unwrap();
    assert!(has_problem(&explained));
    {
        let bytes = first_bytes;
        let refusal = Attempt::run(usize::MAX, bytes, &|| false, |attempt| {
            let outcome =
                plan.evaluate_with_preparation(&value, Detail::Explain, &control, Some(attempt));
            assert_eq!(category(&outcome), "fails");
            assert!(!has_problem(&outcome));
            // Ignoring the diagnostic refusal cannot hide enclosing exhaustion.
            true
        })
        .unwrap_err();
        assert_eq!(refusal.code, "preparation-sdk-reservation-bytes");
    }

    // Locate the enclosing work boundary itself, including backend work and
    // Attempt's checks, instead of assuming it equals the Graph's work count.
    let minimum = |detail| {
        let (mut low, mut high) = (0, 1_000_000);
        assert!(run(detail, high, usize::MAX).is_ok());
        while low < high {
            let middle = low + (high - low) / 2;
            if run(detail, middle, usize::MAX).is_ok() {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        low
    };
    let first_work = minimum(Detail::Outcome);
    {
        let work = first_work;
        let refusal = Attempt::run(work, usize::MAX, &|| false, |attempt| {
            let outcome =
                plan.evaluate_with_preparation(&value, Detail::Explain, &control, Some(attempt));
            assert_eq!(category(&outcome), "fails");
            assert!(!has_problem(&outcome));
        })
        .unwrap_err();
        assert_eq!(refusal.code, "preparation-sdk-work-units");
    }
}

#[test]
fn a_failed_primitive_does_not_skip_later_work_or_its_refusal() {
    let (mut plain, _) = prepare(JsonValue::parse(r#"{"type":"null"}"#).unwrap(), None);
    let (mut more, _) = prepare(
        JsonValue::parse(r#"{"type":"null","minLength":1}"#).unwrap(),
        None,
    );
    let value = JsonValue::parse(format!("\"{}\"", "x".repeat(2048))).unwrap();
    let control = AtomicBool::new(false);
    plain.limits.evaluation_sdk_work_units = Some(1_000_000);
    let first = plain.evaluate_pass(&value, &control, None, &mut None, plain.allowance(), false);
    assert_eq!(category(&first.outcome), "fails");
    more.limits.evaluation_sdk_work_units = Some(1_000_000 - first.remaining.work.unwrap());
    for detail in [Detail::Outcome, Detail::Explain] {
        assert_eq!(
            category(&more.evaluate(&value, detail, &control)),
            "no-verdict"
        );
    }
    more.limits.evaluation_sdk_work_units = None;
    let ValueOutcome::Fails { problems, .. } = more.evaluate(&value, Detail::Explain, &control)
    else {
        panic!("the fully funded assertion fails");
    };
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].code, "type");
}

#[test]
fn zero_unlimited_and_overflow_allowances_do_not_renew_work() {
    let (mut plan, _) = prepare(JsonValue::parse("false").unwrap(), None);
    let value = JsonValue::parse("null").unwrap();
    let control = AtomicBool::new(false);
    for work in [None, Some(usize::MAX)] {
        plan.limits.evaluation_sdk_work_units = work;
        assert!(has_problem(&plan.evaluate(
            &value,
            Detail::Explain,
            &control
        )));
    }
    plan.limits.evaluation_sdk_work_units = Some(0);
    assert_eq!(
        category(&plan.evaluate(&value, Detail::Explain, &control)),
        "no-verdict"
    );
    plan.limits.evaluation_sdk_work_units = None;
    plan.limits.evaluation_sdk_reservation_bytes = 0;
    assert_eq!(
        category(&plan.evaluate(&value, Detail::Explain, &control)),
        "no-verdict"
    );

    let mut graph = Graph::new(usize::MAX, Some(usize::MAX), 0, &control);
    graph.charge(usize::MAX).unwrap();
    assert!(graph.charge(1).is_err());
    graph.work(usize::MAX).unwrap();
    assert!(graph.work(1).is_err());
}

#[test]
fn concurrent_calls_keep_exact_occurrences_and_independent_controls() {
    let (plan, _) = prepare(
        JsonValue::parse(r#"{"properties":{"a":{"type":"integer"},"b":{"type":"integer"}}}"#)
            .unwrap(),
        None,
    );
    std::thread::scope(|scope| {
        for worker in 0..8 {
            let plan = &plan;
            scope.spawn(move || {
                for step in 0..25 {
                    let (text, expected) = if (worker + step) % 2 == 0 {
                        (r#"{"a":"same","b":1}"#, "/a")
                    } else {
                        (r#"{"a":1,"b":"same"}"#, "/b")
                    };
                    let value = JsonValue::parse(text).unwrap();
                    assert_eq!(
                        category(&plan.evaluate(&value, Detail::Explain, &AtomicBool::new(true))),
                        "no-verdict"
                    );
                    let ValueOutcome::Fails { problems, .. } =
                        plan.evaluate(&value, Detail::Explain, &AtomicBool::new(false))
                    else {
                        panic!("a healthy concurrent call fails");
                    };
                    assert_eq!(problems.len(), 1);
                    assert_eq!(problems[0].instance.as_str(), Some(expected));
                    assert!(value.at_pointer(&problems[0].instance).is_some());
                }
            });
        }
    });
}

type Coordinates<'a> = Vec<(&'a str, &'a str, &'a str)>;
fn coordinates(problems: &[ValueProblem]) -> Coordinates<'_> {
    problems
        .iter()
        .map(|p| {
            (
                p.instance.as_str().unwrap(),
                p.schema.pointer.as_str().unwrap(),
                p.code.as_str(),
            )
        })
        .collect()
}
fn alternatives(problem: &ValueProblem) -> &[Vec<ValueProblem>] {
    match &problem.details {
        Some(ValueProblemDetails::Alternatives { problems }) => problems,
        other => panic!("expected alternatives, found {other:?}"),
    }
}

#[test]
fn a_failed_any_of_carries_each_alternatives_problems_down_to_the_deepest_location() {
    let (problems, complete) = explain(
        r##"{"anyOf":[{"type":"object","required":["satellites"],"properties":{"satellites":{"type":"array","items":{"$ref":"#/$defs/satellite"}}}},{"type":"string"}],"$defs":{"satellite":{"type":"object","properties":{"orbit":{"type":"object","properties":{"planet":{"type":"object"}}}}}}}"##,
        r#"{"satellites":[{"orbit":{"planet":null}}]}"#,
    );
    assert!(complete);
    assert_eq!(coordinates(&problems), [("", "/anyOf", "anyOf")]);
    let lists = alternatives(&problems[0]);
    assert_eq!(lists.len(), 2);
    assert_eq!(
        coordinates(&lists[0]),
        [(
            "/satellites/0/orbit/planet",
            "/$defs/satellite/properties/orbit/properties/planet/type",
            "type"
        )]
    );
    assert_eq!(
        lists[0][0].details,
        Some(ValueProblemDetails::Type {
            expected: vec!["object".into()]
        })
    );
    assert_eq!(coordinates(&lists[1]), [("", "/anyOf/1/type", "type")]);
    // The cheap check and a repeated explanation agree.
    assert_eq!(
        explain(
            r##"{"anyOf":[{"type":"object","required":["satellites"],"properties":{"satellites":{"type":"array","items":{"$ref":"#/$defs/satellite"}}}},{"type":"string"}],"$defs":{"satellite":{"type":"object","properties":{"orbit":{"type":"object","properties":{"planet":{"type":"object"}}}}}}}"##,
            r#"{"satellites":[{"orbit":{"planet":null}}]}"#,
        )
        .0,
        problems
    );
}

#[test]
fn nested_applicators_nest_their_alternatives() {
    let (problems, complete) = explain(
        r#"{"anyOf":[{"properties":{"b":{"anyOf":[{"type":"integer"},{"type":"null"}]}}},{"type":"null"}]}"#,
        r#"{"b":"x"}"#,
    );
    assert!(complete);
    assert_eq!(coordinates(&problems), [("", "/anyOf", "anyOf")]);
    let outer = alternatives(&problems[0]);
    assert_eq!(
        coordinates(&outer[0]),
        [("/b", "/anyOf/0/properties/b/anyOf", "anyOf")]
    );
    assert_eq!(coordinates(&outer[1]), [("", "/anyOf/1/type", "type")]);
    let inner = alternatives(&outer[0][0]);
    assert_eq!(
        inner
            .iter()
            .map(|list| coordinates(list))
            .collect::<Vec<_>>(),
        [
            vec![("/b", "/anyOf/0/properties/b/anyOf/0/type", "type")],
            vec![("/b", "/anyOf/0/properties/b/anyOf/1/type", "type")],
        ]
    );
}

#[test]
fn a_one_of_reports_every_failed_alternative_or_every_match() {
    let (problems, complete) = explain(
        r#"{"oneOf":[{"type":"integer"},{"type":"boolean","const":true}]}"#,
        r#""x""#,
    );
    assert!(complete);
    assert_eq!(coordinates(&problems), [("", "/oneOf", "oneOf")]);
    assert_eq!(
        alternatives(&problems[0])
            .iter()
            .map(|list| coordinates(list))
            .collect::<Vec<_>>(),
        [
            vec![("", "/oneOf/0/type", "type")],
            vec![
                ("", "/oneOf/1/const", "const"),
                ("", "/oneOf/1/type", "type")
            ],
        ]
    );
    for (schema, matched) in [
        (
            r#"{"oneOf":[{"type":"integer"},{"type":"string"},{"minimum":0}]}"#,
            vec![0, 2],
        ),
        (r#"{"oneOf":[true,true,false]}"#, vec![0, 1]),
        (r#"{"oneOf":[true,true,true]}"#, vec![0, 1, 2]),
    ] {
        let (problems, complete) = explain(schema, "1");
        assert!(complete, "{schema}");
        assert_eq!(
            coordinates(&problems),
            [("", "/oneOf", "oneOf")],
            "{schema}"
        );
        assert_eq!(
            problems[0].details,
            Some(ValueProblemDetails::Matched {
                alternatives: matched
            }),
            "{schema}"
        );
    }
}

#[test]
fn nested_problems_count_toward_the_problem_cap() {
    let names = |prefix: &str, count: usize| {
        (0..count)
            .map(|n| format!("{prefix}{n}"))
            .collect::<Vec<_>>()
    };
    // One applicator problem leaves 99 for its alternatives.
    for (first, second, retained, fits) in [
        (49, 50, [49, 50], true),
        (50, 50, [50, 49], false),
        (2, 98, [2, 97], false),
        (0, 98, [1, 98], true),
        (0, 99, [1, 98], false),
    ] {
        let required = names("b", second);
        let schema = serde_json::json!({"anyOf":[
            {"required": names("a", first), "type": if first == 0 { "string" } else { "object" }},
            {"required": required},
        ]});
        let (problems, complete) = explain(&schema.to_string(), "{}");
        assert_eq!(complete, fits, "{first}+{second}");
        assert_eq!(coordinates(&problems), [("", "/anyOf", "anyOf")]);
        let lists = alternatives(&problems[0]);
        assert_eq!(lists.iter().map(Vec::len).collect::<Vec<_>>(), retained);
        for (problem, expected) in lists[1].iter().zip(&required) {
            assert_eq!(
                problem.details.as_ref(),
                Some(&ValueProblemDetails::Required {
                    member: expected.clone(),
                })
            );
        }
    }
    // A full top-level list leaves nothing for alternatives.
    let items = serde_json::json!({"items":{"anyOf":[{"type":"string"},{"type":"null"}]}});
    let (problems, complete) = explain(
        &items.to_string(),
        &serde_json::to_string(&vec![1; 100]).unwrap(),
    );
    assert!(!complete);
    assert_eq!(problems.len(), MAX_EXPLANATION_PROBLEMS);
    assert!(problems.iter().all(|p| p.details.is_none()));
    let (problems, complete) = explain(
        &items.to_string(),
        &serde_json::to_string(&vec![1; 33]).unwrap(),
    );
    assert!(complete);
    assert_eq!(problems.len(), 33);
    assert!(problems.iter().all(|p| alternatives(p).len() == 2));

    // The 98 missing members and the union leave just one slot. The first
    // branch fails at the root as well as at /a/b.
    let schema = serde_json::json!({
        "required": names("missing", 98),
        "anyOf": [
            {"required": ["x"], "properties": {"a": {"properties": {"b": {"type": "number"}}}}},
            false
        ]
    });
    let (problems, complete) = explain(&schema.to_string(), r#"{"a":{"b":null}}"#);
    assert!(!complete);
    assert_eq!(problems.len(), 99);
    let lists = alternatives(problems.iter().find(|p| p.code == "anyOf").unwrap());
    assert_eq!(lists.len(), 1);
    assert_eq!(
        coordinates(&lists[0]),
        [("/a/b", "/anyOf/0/properties/a/properties/b/type", "type")]
    );
}

#[test]
fn fitting_unions_keep_their_branch_evidence_at_each_level() {
    use serde_json::json;
    let wide = json!({"anyOf": vec![false; 150]});
    let narrow = json!({"oneOf": [{"type": "string"}, {"type": "boolean"}]});
    for (schema, value, nested) in [
        (
            json!({"properties": {"a": wide, "b": narrow}}),
            r#"{"a":5,"b":5}"#,
            false,
        ),
        (json!({"allOf": [wide, narrow]}), "5", false),
        (json!({"anyOf": [wide, narrow]}), "5", true),
    ] {
        let (problems, complete) = explain(&schema.to_string(), value);
        assert!(!complete);
        let (wide, narrow) = if nested {
            let outer = alternatives(&problems[0]);
            (&outer[0][0], &outer[1][0])
        } else {
            (&problems[0], &problems[1])
        };
        assert_eq!(alternatives(wide).len(), if nested { 95 } else { 96 });
        let narrow = alternatives(narrow);
        assert_eq!(narrow.len(), 2);
        for (list, expected) in narrow.iter().zip(["string", "boolean"]) {
            assert_eq!(list.len(), 1);
            assert_eq!(
                list[0].details,
                Some(ValueProblemDetails::Type {
                    expected: vec![expected.into()]
                })
            );
        }
    }
}

#[test]
fn shortened_branches_keep_the_deepest_problems_and_break_ties_in_collection_order() {
    use serde_json::json;
    for count in [98, 99, 100] {
        let mut branches = vec![json!(false); count];
        branches[1] = json!({
            "required": ["root"],
            "properties": {"a": {
                "required": ["first", "second"],
                "properties": {"b": {"type": "integer"}}
            }}
        });
        let (problems, complete) = explain(
            &json!({"oneOf": branches}).to_string(),
            r#"{"a":{"b":"s"}}"#,
        );
        assert!(!complete);
        let kept = &alternatives(&problems[0])[1];
        if count == 98 {
            assert_eq!(kept.len(), 2);
            assert_eq!(kept[0].instance, "/a");
            assert_eq!(
                kept[0].details,
                Some(ValueProblemDetails::Required {
                    member: "first".into()
                })
            );
        } else {
            assert_eq!(kept.len(), 1);
        }
        assert_eq!(kept.last().unwrap().instance, "/a/b");
    }
}

#[test]
fn empty_alternatives_preserve_indexes_without_displacing_problems() {
    use serde_json::json;
    let unknown = json!({"$ref": "https://example.test/unavailable"});
    // The conjunction fails for either truth value of the missing schema.
    let empty = json!({"allOf": [unknown, {"not": unknown}]});
    for nonempty in [1, 100] {
        let mut branches = vec![empty.clone(); 100];
        branches.extend(vec![json!(false); nonempty]);
        let (problems, complete) = explain(&json!({"anyOf": branches}).to_string(), "5");
        assert!(!complete);
        let lists = alternatives(&problems[0]);
        assert_eq!(lists.len(), 100 + nonempty.min(99));
        assert!(lists[..100].iter().all(Vec::is_empty));
        for (offset, list) in lists[100..].iter().enumerate() {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].schema.pointer, format!("/anyOf/{}", 100 + offset));
        }
    }
}

#[test]
fn large_array_keeps_failing_members_of_root_alternatives() {
    let schema = r#"{
        "anyOf": [
            {"properties": {"data": {"items": {"required": ["name"]}}}},
            {"properties": {"data": {"items": {"properties": {
                "compression": {"type": "string"},
                "data_type": {"type": "string"}
            }}}}}
        ]
    }"#;
    let item = serde_json::json!({"compression": null, "data_type": null});
    let value = serde_json::json!({"data": vec![item; 223]});
    let (problems, complete) = explain(schema, &value.to_string());
    assert!(!complete);
    assert_eq!(coordinates(&problems), [("", "/anyOf", "anyOf")]);
    let lists = alternatives(&problems[0]);
    assert_eq!(lists[0][0].instance.as_str(), Some("/data/0"));
    assert_eq!(lists[0][0].code, "required");
    assert_eq!(
        coordinates(&lists[1][..2]),
        [
            (
                "/data/0/compression",
                "/anyOf/1/properties/data/items/properties/compression/type",
                "type"
            ),
            (
                "/data/0/data_type",
                "/anyOf/1/properties/data/items/properties/data_type/type",
                "type"
            ),
        ]
    );
}

#[test]
fn nested_alternatives_stop_at_the_depth_bound() {
    let schema = r##"{"anyOf":[{"type":"integer"},{"type":"array","items":{"$ref":"#"}}]}"##;
    for nesting in [MAX_ALTERNATIVE_DEPTH - 1, MAX_ALTERNATIVE_DEPTH, 60] {
        let value = format!("{}\"x\"{}", "[".repeat(nesting), "]".repeat(nesting));
        let (problems, complete) = explain(schema, &value);
        assert_eq!(complete, nesting < MAX_ALTERNATIVE_DEPTH, "{nesting}");
        let mut depth = 0;
        let mut problem = &problems[0];
        let mut instance = String::new();
        while let Some(ValueProblemDetails::Alternatives { problems }) = &problem.details {
            assert_eq!(
                coordinates(&problems[0]),
                [(instance.as_str(), "/anyOf/0/type", "type")]
            );
            depth += 1;
            if problems[1][0].code == "type" {
                break;
            }
            instance.push_str("/0");
            problem = &problems[1][0];
            assert_eq!(problem.instance.as_str(), Some(instance.as_str()));
        }
        assert_eq!(depth, (nesting + 1).min(MAX_ALTERNATIVE_DEPTH), "{nesting}");
        // A serialized outcome stays within the Serde conversion depth.
        let outcome = ValueOutcome::Fails {
            message: String::new(),
            problems,
            problems_complete: complete,
        };
        JsonValue::from_serializable(&outcome).unwrap();
    }
}

#[test]
fn an_exhausted_allowance_cuts_nested_detail_whole_and_marks_it_incomplete() {
    let schema = r#"{"anyOf":[{"properties":{"a":{"type":"string"},"b":{"type":"string"}}},{"type":"null","minimum":3}]}"#;
    let value = JsonValue::parse(r#"{"a":1,"b":2}"#).unwrap();
    let (mut plan, _) = prepare(JsonValue::parse(schema).unwrap(), None);
    let control = AtomicBool::new(false);
    let ValueOutcome::Fails {
        problems: funded,
        problems_complete: true,
        ..
    } = plan.evaluate(&value, Detail::Explain, &control)
    else {
        panic!("a funded explanation is complete")
    };
    let full = alternatives(&funded[0]).to_vec();
    assert_eq!(full.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    let (mut cut, mut detailed) = (false, false);
    for bytes in (0..256 * 1024).step_by(16) {
        plan.limits.evaluation_sdk_reservation_bytes = bytes;
        let ValueOutcome::Fails {
            problems,
            problems_complete,
            ..
        } = plan.evaluate(&value, Detail::Explain, &control)
        else {
            continue;
        };
        let Some(problem) = problems.first() else {
            assert!(!problems_complete);
            continue;
        };
        assert_eq!(problems.len(), 1);
        match &problem.details {
            Some(ValueProblemDetails::Alternatives { problems }) => {
                detailed = true;
                assert_eq!(problems, &full, "{bytes}");
                assert!(problems_complete, "{bytes}");
            }
            None => {
                cut = true;
                assert!(!problems_complete, "{bytes}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(cut && detailed);
}

#[test]
fn deeply_nested_alternatives_explain_on_a_small_stack() {
    let schema = r##"{"anyOf":[{"type":"integer"},{"type":"array","items":{"$ref":"#"}}]}"##;
    let (plan, _) = prepare(JsonValue::parse(schema).unwrap(), None);
    let nesting = 4000;
    let value = JsonValue::parse(format!(
        "{}\"x\"{}",
        "[".repeat(nesting),
        "]".repeat(nesting)
    ))
    .unwrap();
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            let ValueOutcome::Fails {
                problems,
                problems_complete,
                ..
            } = plan.evaluate(&value, Detail::Explain, &AtomicBool::new(false))
            else {
                panic!("the value fails");
            };
            assert!(!problems_complete);
            let mut depth = 0;
            let mut problem = &problems[0];
            while let Some(ValueProblemDetails::Alternatives { problems }) = &problem.details {
                depth += 1;
                problem = &problems[1][0];
            }
            assert_eq!(depth, MAX_ALTERNATIVE_DEPTH);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn a_long_chain_of_failed_alternatives_drops_without_recursion() {
    // Dropping releases nested evidence from a heap list. Recursive drop glue
    // would need far more than this thread's stack for this many levels.
    std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(|| {
            let mut chain = Alternatives::Failed {
                branches: vec![None],
                with_evidence: 0,
            };
            for level in 0..200_000 {
                let seed = WitnessSeed {
                    schema: level,
                    keyword: Some("anyOf"),
                    instance: level,
                    evidence: Evidence::Alternatives(Arc::new(chain)),
                };
                let witnesses = Witnesses {
                    seeds: vec![seed],
                    complete: true,
                };
                chain = Alternatives::Failed {
                    branches: vec![Some(Arc::new(witnesses)), None],
                    with_evidence: 1,
                };
            }
            drop(chain);
        })
        .unwrap()
        .join()
        .unwrap();
}
