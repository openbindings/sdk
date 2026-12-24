//! A target reached along many paths is compared once, and answers as it would
//! if every reference to it were written out.
use openbindings::JsonValue;
use openbindings_schema_comparison::{
    Comparison, ComparisonContext, ComparisonFailureKind, ComparisonLimits, Direction, SchemaInput,
    Verdict, compare, identical, identical_with_references,
};

/// Enough for each case below, and a fraction of what one path at a time needs
/// at 40 levels, so a regression fails instead of never ending.
const WORK: usize = 40_000_000;

fn limits() -> ComparisonLimits {
    let mut limits = ComparisonLimits::default();
    limits.max_work = Some(WORK);
    limits
}
fn schema(text: &str) -> SchemaInput {
    let value = JsonValue::parse(text).unwrap();
    ComparisonContext::new(value.clone()).schema(value)
}
/// `levels` definitions, each written by `level` from the reference to the one
/// below it, over `leaf`. The document's root is the top one.
fn graph(levels: usize, leaf: &str, level: impl Fn(&str) -> String) -> SchemaInput {
    let mut definitions = format!(r#""S0":{leaf}"#);
    for n in 1..=levels {
        let below = format!(r##"{{"$ref":"#/$defs/S{}"}}"##, n - 1);
        definitions.push_str(&format!(r#","S{n}":{}"#, level(&below)));
    }
    schema(&format!(
        r##"{{"$ref":"#/$defs/S{levels}","$defs":{{{definitions}}}}}"##
    ))
}
/// The same schema with every reference written out.
fn written_out(levels: usize, leaf: &str, level: impl Fn(&str) -> String) -> SchemaInput {
    schema(&(0..levels).fold(leaf.to_owned(), |below, _| level(&below)))
}
/// Without the work cap: written out, a small schema can need more than `WORK`.
fn answer(direction: Direction, target: &SchemaInput, candidate: &SchemaInput) -> Comparison {
    compare(direction, target, candidate, &ComparisonLimits::default()).unwrap()
}

type Level = fn(&str) -> String;
/// Ways a description names one schema twice.
const LEVELS: [(&str, Level); 7] = [
    ("anyOf", |s| format!(r#"{{"anyOf":[{s},{s}]}}"#)),
    ("properties", |s| {
        format!(r#"{{"type":"object","properties":{{"a":{s},"b":{s}}}}}"#)
    }),
    ("required", |s| {
        format!(r#"{{"type":"object","required":["a"],"properties":{{"a":{s},"b":{s}}}}}"#)
    }),
    ("nullable", |s| {
        format!(
            r#"{{"type":"object","properties":{{"a":{{"anyOf":[{s},{{"type":"null"}}]}},"b":{{"anyOf":[{s},{{"type":"null"}}]}}}}}}"#
        )
    }),
    ("containers", |s| {
        format!(r#"{{"type":["array","object"],"items":{s},"additionalProperties":{s}}}"#)
    }),
    ("described", |s| {
        format!(
            r#"{{"type":"object","properties":{{"a":{{"description":"one","allOf":[{s}]}},"b":{{"description":"two","allOf":[{s}]}}}}}}"#
        )
    }),
    ("siblings", |s| {
        format!(
            r#"{{"type":"object","properties":{{"a":{s}}},"anyOf":[{{"properties":{{"b":{s}}}}},{{"properties":{{"c":{s}}}}}]}}"#
        )
    }),
];
/// The depth limit counts schema positions. Two shapes use several a level.
fn admitted(shape: &str, levels: usize) -> usize {
    match shape {
        "nullable" | "siblings" => levels.min(24),
        _ => levels,
    }
}
/// A leaf, and one that replaces it.
const LEAVES: [(&str, &str); 6] = [
    (r#"{"type":"string"}"#, r#"{"type":"integer"}"#),
    (r#"{"type":"string"}"#, r#"{"type":["string","null"]}"#),
    (r#"{"type":"string"}"#, r#"{"type":"string","maxLength":4}"#),
    (r#"{"enum":["a","b"]}"#, r#"{"enum":["a","b","c"]}"#),
    (r#"{"type":"string"}"#, "{}"),
    (
        r#"{"type":"string"}"#,
        r#"{"type":"string","description":"same"}"#,
    ),
];

#[test]
fn a_shared_target_answers_as_if_written_out() {
    for (shape, level) in LEVELS {
        for (old, new) in LEAVES {
            for levels in 1..=3 {
                let shared = (graph(levels, old, level), graph(levels, new, level));
                let plain = (
                    written_out(levels, old, level),
                    written_out(levels, new, level),
                );
                for direction in [Direction::Input, Direction::Output] {
                    // Both ways around, and each form against the other.
                    for (a, b) in [(&shared.0, &shared.1), (&shared.0, &plain.1)] {
                        assert_eq!(
                            answer(direction, a, b),
                            answer(direction, &plain.0, &plain.1),
                            "{shape} {levels} {direction:?}: {old} / {new}"
                        );
                        assert_eq!(
                            answer(direction, b, a),
                            answer(direction, &plain.1, &plain.0),
                            "{shape} {levels} {direction:?}: {new} / {old}"
                        );
                    }
                }
                assert_eq!(
                    identical(
                        Some(&shared.0),
                        Some(&shared.1),
                        &ComparisonLimits::default()
                    )
                    .unwrap(),
                    identical(Some(&plain.0), Some(&plain.1), &ComparisonLimits::default())
                        .unwrap(),
                    "{shape} {levels}: {old} / {new}"
                );
            }
        }
    }
}

#[test]
fn forty_levels_of_a_twice_named_schema_reach_the_answer_four_levels_do() {
    let mut unanswered = Vec::new();
    for (shape, level) in LEVELS {
        for (old, new) in LEAVES {
            for direction in [Direction::Input, Direction::Output] {
                let expected =
                    answer(direction, &graph(4, old, level), &graph(4, new, level)).verdict();
                for levels in [16, 20, 40].map(|levels| admitted(shape, levels)) {
                    let (a, b) = (graph(levels, old, level), graph(levels, new, level));
                    match compare(direction, &a, &b, &limits()) {
                        Ok(answer) => assert_eq!(answer.verdict(), expected, "{shape} {levels}"),
                        Err(failure) => unanswered
                            .push(format!("{shape} {levels} {direction:?} {new}: {}", failure)),
                    }
                }
            }
        }
    }
    assert!(unanswered.is_empty(), "{unanswered:#?}");
}

#[test]
fn forty_levels_have_an_identity_answer() {
    for (shape, level) in LEVELS {
        let [a, b, c] = ["string", "integer", "string"].map(|leaf| {
            graph(
                admitted(shape, 40),
                &format!(r#"{{"type":"{leaf}"}}"#),
                level,
            )
        });
        assert!(
            !identical(Some(&a), Some(&b), &limits()).unwrap(),
            "{shape}"
        );
        assert!(identical(Some(&a), Some(&c), &limits()).unwrap(), "{shape}");
    }
}

/// One side alone names a schema twice at each level.
#[test]
fn forty_levels_against_a_schema_of_another_shape_have_an_answer() {
    let string = r#"{"type":"string"}"#;
    let mut unanswered = Vec::new();
    for (shape, level) in LEVELS {
        for other in [
            "{}",
            string,
            r#"{"type":"object"}"#,
            r#"{"type":"object","additionalProperties":{"type":"object"}}"#,
            r#"{"enum":["a",1]}"#,
            r#"{"const":{"a":{"a":{"a":1}}}}"#,
        ] {
            let wrapped =
                |inner: &str| format!(r#"{{"type":"object","properties":{{"value":{inner}}}}}"#);
            let other = [schema(other), schema(&wrapped(other))];
            for direction in [Direction::Input, Direction::Output] {
                for other in &other {
                    for swap in [false, true] {
                        let at = |levels| {
                            let deep = graph(levels, string, level);
                            let (t, c) = if swap { (other, &deep) } else { (&deep, other) };
                            compare(direction, t, c, &limits()).map(|c| c.verdict())
                        };
                        let expected = at(6).unwrap();
                        match at(admitted(shape, 40)) {
                            Ok(verdict) => assert_eq!(verdict, expected, "{shape}"),
                            Err(failure) => unanswered.push(format!(
                                "{shape} {direction:?} {:?} swap {swap}: {}",
                                other.schema(),
                                failure
                            )),
                        }
                    }
                }
            }
        }
    }
    assert!(unanswered.is_empty(), "{unanswered:#?}");
}

#[test]
fn an_optional_property_of_forty_levels_can_be_removed() {
    let (_, level) = LEVELS[1];
    let below = graph(40, r#"{"type":"string"}"#, level);
    let text = below.schema().text().into_owned();
    let body = text.strip_prefix('{').unwrap();
    let with = schema(&format!(
        r##"{{"properties":{{"gone":{{"$ref":"#/$defs/S40"}}}},{}"##,
        body.split_once(',').unwrap().1
    ));
    let without = schema(r#"{"properties":{}}"#);
    for direction in [Direction::Input, Direction::Output] {
        for (t, c) in [(&with, &without), (&without, &with)] {
            compare(direction, t, c, &limits()).unwrap();
        }
    }
}

#[test]
fn a_recursive_schema_below_forty_levels_has_an_answer() {
    let leaf = |ty: &str| {
        format!(
            r##"{{"type":"object","properties":{{"next":{{"$ref":"#/$defs/S0"}},"value":{{"type":"{ty}"}}}}}}"##
        )
    };
    for (shape, level) in LEVELS {
        for direction in [Direction::Input, Direction::Output] {
            let at = |levels| {
                let old = graph(levels, &leaf("string"), level);
                let same = graph(levels, &leaf("string"), level);
                let new = graph(levels, &leaf("integer"), level);
                [&same, &new].map(|other| {
                    compare(direction, &old, other, &limits())
                        .map(|c| c.verdict())
                        .map_err(|f| f.kind())
                })
            };
            assert_eq!(at(admitted(shape, 40)), at(4), "{shape}");
            assert_eq!(
                at(admitted(shape, 40))[0],
                Ok(Verdict::Compatible),
                "{shape}"
            );
        }
    }
}

/// A sibling `allOf` whose one branch adds nothing leaves the reference as the
/// whole schema, whether that branch is written there or itself a reference.
#[test]
fn a_reference_beside_an_all_of_that_adds_nothing_is_that_reference() {
    for target in [
        r#"{"anyOf":[{"type":"string"},{"type":"integer"}]}"#,
        r#"{"type":"string","pattern":"^a"}"#,
        r#"{"pattern":"^a"}"#,
    ] {
        for any in ["{}", r#"{"description":"anything"}"#] {
            let reference = |beside: &str| {
                schema(&format!(
                    r##"{{"$ref":"#/$defs/U"{beside},"$defs":{{"U":{target},"Any":{any}}}}}"##
                ))
            };
            let plain = reference("");
            for beside in [
                r##","allOf":[{"$ref":"#/$defs/Any"}]"##.to_owned(),
                format!(r#","allOf":[{any}]"#),
            ] {
                let beside = reference(&beside);
                for direction in [Direction::Input, Direction::Output] {
                    for (a, b) in [(&plain, &beside), (&beside, &plain)] {
                        assert_eq!(
                            answer(direction, a, b).verdict(),
                            Verdict::Compatible,
                            "{direction:?}: {target} / {any}"
                        );
                    }
                }
            }
        }
    }
}

/// Remembering what a shared receiver accepts takes only spare room, so a long
/// authored value ends as it does without a reference.
#[test]
fn remembering_a_long_authored_value_never_refuses_it() {
    let long = schema(&format!(r#"{{"const":[{}true]}}"#, "true,".repeat(599_999)));
    let shared = schema(
        r##"{"type":"array","items":{"$ref":"#/$defs/B"},"$defs":{"B":{"type":"boolean"}}}"##,
    );
    let plain = schema(r#"{"type":"array","items":{"type":"boolean"}}"#);
    for receiver in [&plain, &shared] {
        assert_eq!(
            answer(Direction::Output, receiver, &long).verdict(),
            Verdict::Compatible
        );
    }
}

/// Every path back to the top is its own normalized form, so this ends at the
/// memory allowance, as it did before: a refusal in bounded time, not a verdict.
#[test]
fn forty_levels_that_return_to_the_top_stop_at_the_memory_allowance() {
    let (_, level) = LEVELS[1];
    let leaf = |ty: &str| {
        format!(
            r##"{{"type":"object","properties":{{"top":{{"$ref":"#/$defs/S40"}},"value":{{"type":"{ty}"}}}}}}"##
        )
    };
    let (old, new) = (
        graph(40, &leaf("string"), level),
        graph(40, &leaf("integer"), level),
    );
    assert_eq!(
        compare(Direction::Input, &old, &new, &limits())
            .unwrap_err()
            .kind(),
        ComparisonFailureKind::LimitExceeded("allocation-bytes")
    );
}

/// Following references under the caller's rule gives every use its own form,
/// so with default limits the memory allowance ends it.
#[test]
fn followed_references_at_forty_levels_stop_at_the_memory_allowance() {
    for (shape, level) in LEVELS {
        let [a, b] =
            ["string", "integer"].map(|leaf| graph(40, &format!(r#"{{"type":"{leaf}"}}"#), level));
        assert_eq!(
            identical_with_references(Some(&a), Some(&b), &|_| false, &ComparisonLimits::default())
                .unwrap_err()
                .kind(),
            ComparisonFailureKind::LimitExceeded("allocation-bytes"),
            "{shape}"
        );
    }
}
