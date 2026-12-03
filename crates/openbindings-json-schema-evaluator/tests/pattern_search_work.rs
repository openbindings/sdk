use openbindings::{
    Document, ExternalSchema, ExternalSchemas, JsonValue, NoVerdictReason, ValueOutcome,
};
use openbindings_json_schema_evaluator::{DefaultEvaluator, DefaultValidator, Limits};
use serde_json::json;

fn prepare(
    schema: serde_json::Value,
    limits: Limits,
) -> openbindings::PreparedSchema<DefaultValidator> {
    Document::parse(
        json!({"openbindings":"0.2.0","operations":{"op":{"input":schema}}}).to_string(),
    )
    .unwrap()
    .validate()
    .unwrap()
    .conformant()
    .unwrap()
    .operation("op")
    .unwrap()
    .input()
    .unwrap()
    .prepare(
        &DefaultEvaluator::with_limits(limits),
        &ExternalSchemas::default(),
    )
    .unwrap()
}

fn refused(outcome: ValueOutcome) {
    let ValueOutcome::NoVerdict { detail } = outcome else {
        panic!("expected a search refusal")
    };
    assert_eq!(detail.reason, NoVerdictReason::LimitExceeded);
    assert_eq!(detail.code, "pattern-search-work-limit");
    assert!(!format!("{detail:?}").contains("PRIVATE_PATTERN_VALUE"));
    assert!(!detail.message.contains("PRIVATE_PATTERN_VALUE"));
}

fn supplied(
    schema: serde_json::Value,
    limits: Limits,
) -> openbindings::PreparedSchema<DefaultValidator> {
    ExternalSchemas::new([ExternalSchema {
        uri: "https://patterns.test/root".into(),
        document: JsonValue::parse(schema.to_string()).unwrap(),
    }])
    .unwrap()
    .prepare(
        "https://patterns.test/root",
        &DefaultEvaluator::with_limits(limits),
    )
    .unwrap()
}

fn class(outcome: &ValueOutcome) -> (u8, &str) {
    match outcome {
        ValueOutcome::Satisfies => (0, ""),
        ValueOutcome::Fails { .. } => (1, ""),
        ValueOutcome::Undefined { detail } => (2, &detail.code),
        ValueOutcome::NoVerdict { detail } => (3, &detail.code),
    }
}

#[test]
fn ordinary_corpus_decides_at_defaults_on_both_routes_and_details() {
    let corpus: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/pattern-work-ordinary.json")).unwrap();
    let mut false_no_verdicts = 0;
    for row in corpus {
        let unit = row["unit"].as_str().unwrap();
        let length = row["bytes"].as_u64().unwrap() as usize;
        let mut text = unit.repeat(length.div_ceil(unit.len()));
        text.truncate(length);
        let value = JsonValue::string(&text).unwrap();
        let schema = json!({"type":"string", "pattern":row["pattern"]});
        assert_eq!(
            row["ceiling"],
            json!(Limits::default().pattern_search_work_units)
        );
        for p in [
            prepare(schema.clone(), Limits::default()),
            supplied(schema, Limits::default()),
        ] {
            let expected = if row["satisfies"] == true { 0 } else { 1 };
            let evaluated = p.evaluate(&value);
            let explained = p.explain(&value);
            for outcome in [&evaluated, &explained] {
                false_no_verdicts += usize::from(matches!(outcome, ValueOutcome::NoVerdict { .. }));
                assert_eq!(class(outcome).0, expected, "{}: {outcome:?}", row["name"]);
            }
            assert_eq!(class(&evaluated), class(&explained));
        }
    }
    assert_eq!(false_no_verdicts, 0);
}

#[test]
#[ignore = "release measurement of default admission at the largest JSON strings"]
fn ordinary_corpus_default_admission_boundaries() {
    let corpus: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/pattern-work-ordinary.json")).unwrap();
    for row in corpus {
        let p = supplied(
            json!({"type":"string", "pattern":row["pattern"]}),
            Limits::default(),
        );
        let length = row["largest_bytes"].as_u64().unwrap() as usize;
        let unit = row["unit"].as_str().unwrap();
        for n in [length, length + 1] {
            let mut text = unit.repeat(n.div_ceil(unit.len()));
            text.truncate(n);
            let value = JsonValue::string(&text);
            if n > 32 * 1024 * 1024 - 2 {
                assert!(value.is_err());
            } else {
                let outcome = p.evaluate(&value.unwrap());
                if n == length {
                    assert!(
                        matches!(
                            outcome,
                            ValueOutcome::Satisfies | ValueOutcome::Fails { .. }
                        ),
                        "{}",
                        row["name"]
                    );
                } else {
                    refused(outcome);
                }
            }
        }
    }
}

#[test]
fn hostile_corpus_refuses_before_an_anchored_search_exceeds_its_work_ceiling() {
    let corpus: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/pattern-work-hostile.json")).unwrap();
    for row in corpus {
        let text = format!(
            "{}b",
            "a".repeat(row["bytes"].as_u64().unwrap() as usize - 1)
        );
        let value = JsonValue::string(&text).unwrap();
        assert_eq!(
            row["ceiling"],
            json!(Limits::default().pattern_search_work_units)
        );
        let schema = json!({"pattern":row["pattern"]});
        for p in [
            prepare(schema.clone(), Limits::default()),
            supplied(schema, Limits::default()),
        ] {
            refused(p.evaluate(&value));
            refused(p.explain(&value));
        }
    }
}

#[test]
fn explanation_preserves_the_selected_verdict_at_each_search_allowance() {
    // Finite Original inspection now admits the review's default-limit witness.
    // Every search, in either lane, is charged within the same ceiling.
    for pattern in ["^.{0,1000}$", r"^[\p{L}\p{N} ]+$"] {
        let value = JsonValue::string(&format!("{}!", "a".repeat(2_941_176))).unwrap();
        for cap in [
            None,
            Some(0),
            Some(23),
            Some(249_999_999),
            Some(250_000_000),
            Some(250_000_001),
        ] {
            let p = prepare(json!({"type":"string", "pattern":pattern}), {
                let mut limits = Limits::default();
                limits.pattern_search_work_units = cap;
                limits
            });
            let evaluated = p.evaluate(&value);
            let explained = p.explain(&value);
            assert_eq!(class(&evaluated), class(&explained), "{pattern} {cap:?}");
        }
    }
    // At the least work that decides the value, an explanation runs out of
    // work, and the established failure stands with incomplete problems.
    let schema = json!({"type":"string", "pattern":r"^[\p{L}\p{N} ]+$"});
    let value = JsonValue::string(&format!("{}!", "a".repeat(1_000))).unwrap();
    let capped = |work| {
        prepare(schema.clone(), {
            let mut limits = Limits::default();
            limits.evaluation_sdk_work_units = Some(work);
            limits
        })
    };
    let (mut low, mut high) = (0usize, 1usize << 32);
    assert!(matches!(
        capped(high).evaluate(&value),
        ValueOutcome::Fails { .. }
    ));
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        match capped(middle).evaluate(&value) {
            ValueOutcome::Fails { .. } => high = middle,
            outcome => {
                assert_eq!(class(&outcome), (3, "evaluation-work-limit"));
                low = middle;
            }
        }
    }
    assert!(matches!(
        capped(high).explain(&value),
        ValueOutcome::Fails { problems, problems_complete: false, .. } if problems.is_empty()
    ));
    assert!(matches!(
        capped(1 << 32).explain(&value),
        ValueOutcome::Fails { problems, problems_complete: true, .. } if !problems.is_empty()
    ));
}

#[test]
fn bounded_prefix_matches_use_the_complete_haystack_for_assertions() {
    for (pattern, text, matches) in [
        ("a", "ab", true),
        ("a$", "ab", false),
        (r"a\b", "ab", false),
        (r"a\b", "a!", true),
        ("é$", "éx", false),
        ("é", "éx", true),
    ] {
        let schema = json!({"pattern":pattern});
        let value = JsonValue::string(text).unwrap();
        // Find the least cap that can prove a prefix match through the public
        // API. A false boundary match must never become Satisfies at any cap.
        for cap in [0, 8, 32, 64, 128, 256, 512] {
            let p = supplied(schema.clone(), {
                let mut limits = Limits::default();
                limits.pattern_search_work_units = Some(cap);
                limits
            });
            let outcome = p.evaluate(&value);
            if matches!(outcome, ValueOutcome::Satisfies) {
                assert!(matches);
            }
            if matches!(outcome, ValueOutcome::Fails { .. }) {
                assert!(!matches);
            }
        }
    }
}

#[test]
fn hostile_searches_are_refused_by_default_and_run_with_the_ceiling_removed() {
    for pattern in ["^(?:(?:a{1,200}){1,200}|a)*$", "^(?:a{1,200}){1,200}$"] {
        let schema = json!({"pattern":pattern});
        let bounded = prepare(schema.clone(), Limits::default());
        for length in [2_000, 20_000, 50_000] {
            refused(
                bounded.evaluate(&JsonValue::string(&format!("{}b", "a".repeat(length))).unwrap()),
            );
        }
        let unbounded = prepare(schema, {
            let mut limits = Limits::default();
            limits.pattern_search_work_units = None;
            limits
        });
        let value = JsonValue::string(&format!("{}b", "a".repeat(2_000))).unwrap();
        assert!(matches!(
            unbounded.evaluate(&value),
            ValueOutcome::Fails { .. }
        ));
    }
}

// The backtracking matcher stops a search that would pass the per-search
// ceiling, the evaluation work cap or the evaluation storage allowance, and
// gives no verdict; with the ceiling removed the same search decides.
#[test]
fn backtracking_searches_stop_without_a_verdict_at_each_limit() {
    // Each split of the run of `a` into ones and twos is tried before the
    // lookahead fails: exponentially many for a long run. A lookahead that
    // ends the pattern would be matched as its body, linearly.
    let schema = json!({"pattern":"^(?=(?:a|aa)*c)a"});
    let run = |length: usize, last: char| {
        JsonValue::string(&format!("{}{last}", "a".repeat(length))).unwrap()
    };
    let with = |set: fn(&mut Limits)| {
        let mut limits = Limits::default();
        set(&mut limits);
        prepare(schema.clone(), limits)
    };
    let bounded = prepare(schema.clone(), Limits::default());
    for value in [run(20, 'c'), run(20_000, 'c')] {
        assert!(matches!(bounded.evaluate(&value), ValueOutcome::Satisfies));
    }
    assert!(matches!(
        bounded.evaluate(&run(20, 'b')),
        ValueOutcome::Fails { .. }
    ));
    for outcome in [
        bounded.evaluate(&run(60, 'b')),
        bounded.explain(&run(60, 'b')),
    ] {
        assert_eq!(class(&outcome), (3, "pattern-search-work-limit"));
    }
    let capped = with(|limits| limits.evaluation_sdk_work_units = Some(1_000_000));
    assert_eq!(
        class(&capped.evaluate(&run(60, 'b'))),
        (3, "evaluation-work-limit")
    );
    assert!(matches!(
        capped.evaluate(&run(20, 'c')),
        ValueOutcome::Satisfies
    ));
    let unbounded = with(|limits| limits.pattern_search_work_units = None);
    assert!(matches!(
        unbounded.evaluate(&run(24, 'b')),
        ValueOutcome::Fails { .. }
    ));
    // The matcher keeps a record for each iteration it may take back.
    let small = with(|limits| limits.evaluation_sdk_reservation_bytes = 64 * 1024);
    assert_eq!(
        class(&small.evaluate(&run(20_000, 'c'))),
        (3, "semantic-analysis-memory-limit")
    );
    assert!(matches!(
        small.evaluate(&run(20, 'c')),
        ValueOutcome::Satisfies
    ));
}

#[test]
fn search_ceiling_is_inclusive_per_search_and_can_be_raised() {
    // The normalized literal has six units per input byte plus the end position.
    let schema = json!({"items":{"pattern":"^abc$"}});
    let value = JsonValue::parse(r#"["abc","abc"]"#).unwrap();
    for cap in [
        None,
        Some(24),
        Some(25),
        Limits::default().pattern_search_work_units,
    ] {
        assert!(matches!(
            prepare(schema.clone(), {
                let mut limits = Limits::default();
                limits.pattern_search_work_units = cap;
                limits
            })
            .evaluate(&value),
            ValueOutcome::Satisfies
        ));
    }
    refused(
        prepare(schema, {
            let mut limits = Limits::default();
            limits.pattern_search_work_units = Some(23);
            limits
        })
        .evaluate(&value),
    );
    for schema in [
        json!({"propertyNames":{"pattern":"^abc$"}}),
        json!({"patternProperties":{"abc":true}}),
    ] {
        let prepared = prepare(schema, {
            let mut limits = Limits::default();
            limits.pattern_search_work_units = Some(0);
            limits
        });
        let value = JsonValue::parse(r#"{"PRIVATE_PATTERN_VALUE":0}"#).unwrap();
        refused(prepared.evaluate(&value));
        assert!(matches!(
            prepared.evaluate(&JsonValue::parse("1").unwrap()),
            ValueOutcome::Satisfies
        ));
    }
}

#[test]
fn the_evaluation_work_cap_counts_every_search() {
    // Each search of `^abc$` through "abc" is charged 24 units, as above.
    let schema = json!({"items":{"pattern":"^abc$"}});
    let value = JsonValue::parse(r#"["abc","abc"]"#).unwrap();
    let capped = |work| {
        prepare(schema.clone(), {
            let mut limits = Limits::default();
            limits.evaluation_sdk_work_units = Some(work);
            limits
        })
        .evaluate(&value)
    };
    assert_eq!(class(&capped(47)), (3, "evaluation-work-limit"));
    assert!(matches!(capped(1 << 20), ValueOutcome::Satisfies));
}

#[test]
fn search_limit_serde_uses_the_optional_integer_contract() {
    assert_eq!(
        Limits::default().pattern_search_work_units,
        Some(250_000_000)
    );
    for value in [json!(null), json!(0), json!(u32::MAX)] {
        let parsed: Limits =
            serde_json::from_value(json!({"pattern_search_work_units":value})).unwrap();
        assert_eq!(
            serde_json::to_value(parsed).unwrap()["pattern_search_work_units"],
            value
        );
    }
    for value in [json!(-1), json!(0.5), json!("1")] {
        assert!(
            serde_json::from_value::<Limits>(json!({"pattern_search_work_units":value})).is_err()
        );
    }
}
