//! The forms the evaluator keeps for a contract's patterns are bounded
//! together. A form spells every set out, so a short pattern can have a long
//! form (`\S` takes about 200 bytes): preparation counts each form as it is
//! written, refuses at the first that passes `Limits::total_pattern_bytes`,
//! and keeps one copy of each distinct `pattern` form.
use super::measured;
use openbindings::{
    ConformantDocument, Document, JsonValue, PreparationFailure, PreparationFailureKind,
    PreparedSchema, ValueOutcome,
};
use openbindings_json_schema_evaluator::{DefaultEvaluator, Limits};
use serde_json::json;

fn conformant(input: &str) -> ConformantDocument {
    let text = format!(r#"{{"openbindings":"0.2.0","operations":{{"op":{{"input":{input}}}}}}}"#);
    Document::parse(text)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant fixture")
}
fn prepare(
    proof: &ConformantDocument,
    limits: Limits,
) -> Result<PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>, PreparationFailure>
{
    proof
        .operation_identified_by("op")
        .expect("declared operation")
        .input()
        .expect("declared input")
        .prepare(
            &DefaultEvaluator::with_limits(limits),
            &openbindings::ExternalSchemas::default(),
        )
}
fn refusal_resource(failure: PreparationFailure) -> String {
    match failure.kind {
        PreparationFailureKind::LimitExceeded { resource } => resource,
        other => panic!("expected a typed limit, got {other:?}"),
    }
}
// Properties each holding one of `patterns`.
fn properties(patterns: impl Iterator<Item = String>) -> String {
    let properties: Vec<String> = patterns
        .enumerate()
        .map(|(i, pattern)| format!(r#""p{i}":{{"pattern":"{pattern}"}}"#))
        .collect();
    format!(
        r#"{{"type":"object","properties":{{{}}}}}"#,
        properties.join(",")
    )
}
// A pattern of 5,000 `\S` (written as JSON), whose form is about a megabyte,
// distinguished by `i`.
fn spelled(i: usize) -> String {
    format!(r"{}z{i}", r"\\S".repeat(5_000))
}
// The bytes of the form the evaluator keeps for `pattern`: the least total
// limit within which a contract holding only it prepares.
fn form_bytes(pattern: &str) -> usize {
    let proof = conformant(&properties(std::iter::once(pattern.to_owned())));
    let (mut refused, mut admitted) = (0, Limits::default().total_pattern_bytes);
    assert!(prepare(&proof, Limits::default()).is_ok());
    let limited = proof
        .operation_identified_by("op")
        .unwrap()
        .input()
        .unwrap()
        .prepare_with_control(
            &DefaultEvaluator::default(),
            &openbindings::ExternalSchemas::default(),
            &{
                let mut limits = openbindings::PreparationLimits::default();
                limits.max_sdk_work_units = Some(20_000_000);
                limits
            },
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap_err();
    assert_eq!(refusal_resource(limited), "preparation-sdk-work-units");
    while admitted - refused > 1 {
        let total = (refused + admitted) / 2;
        let mut limits = Limits::default();
        limits.total_pattern_bytes = total;
        if prepare(&proof, limits).is_ok() {
            admitted = total;
        } else {
            refused = total;
        }
    }
    admitted
}

pub fn run() {
    let limit = Limits::default().total_pattern_bytes;
    let form = form_bytes(&spelled(0));
    // Each form is far longer than its 10,002-byte pattern but within the
    // per-pattern limit, so only the total refuses.
    assert!(
        form > 900_000 && form <= Limits::default().pattern_bytes,
        "{form}"
    );
    let within = limit / form;
    assert!(within >= 2, "{form}");
    // Beyond what preparing the same document without patterns takes, the
    // forms the total admits and one form being written, whose buffer and
    // its shared copy can hold three times the per-pattern limit.
    let allowance = limit + 3 * Limits::default().pattern_bytes;
    let names = |count: usize| {
        let names: Vec<String> = (0..count)
            .map(|i| format!(r#""{}":true"#, spelled(i)))
            .collect();
        format!(
            r#"{{"type":"object","patternProperties":{{{}}}}}"#,
            names.join(",")
        )
    };
    let cases: Vec<(&str, String, &str)> = vec![
        // 3.8 MB of patterns whose forms take 380 MB.
        (
            "many-patterns",
            properties((0..380).map(spelled)),
            "pattern-total-byte-limit",
        ),
        (
            "within-total",
            properties((0..within).map(spelled)),
            "satisfies",
        ),
        (
            "past-total",
            properties((0..=within).map(spelled)),
            "pattern-total-byte-limit",
        ),
        // One pattern repeated keeps one form, counted once.
        (
            "repeated-pattern",
            properties((0..380).map(|_| spelled(0))),
            "satisfies",
        ),
        // Distinct names each retain one normalized form.
        (
            "names-past-total",
            names(within + 1),
            "pattern-total-byte-limit",
        ),
    ];
    let value = JsonValue::parse("{}").unwrap();
    for (case, input, expected) in cases {
        let proof = conformant(&input);
        // The control holds the same text as annotations and property names.
        let control = conformant(
            &input
                .replace(r#""pattern""#, r#""description""#)
                .replace(r#""patternProperties""#, r#""properties""#),
        );
        let (prepared, control_bytes, _) =
            measured(|| prepare(&control, Limits::default()).is_ok());
        assert!(prepared, "{case} control");
        let ceiling = control_bytes + allowance;
        for repetition in 0..3 {
            let (outcome, bytes, nanos) = measured(|| match prepare(&proof, Limits::default()) {
                Ok(contract) => match contract.evaluate(&value) {
                    ValueOutcome::Satisfies => "satisfies".to_owned(),
                    other => format!("{other:?}"),
                },
                Err(detail) => refusal_resource(detail),
            });
            assert_eq!(outcome, expected, "{case}");
            println!(
                "{}",
                json!({"phase":"pattern-forms","case":case,"source_bytes":input.len(),
                "form_bytes":form,"repetition":repetition,"peak_bytes":bytes,"nanos":nanos,
                "outcome":outcome,"control_peak_bytes":control_bytes,"ceiling_bytes":ceiling})
            );
            assert!(
                bytes <= ceiling,
                "pattern forms: {case}: {bytes} exceeds {ceiling} bytes"
            );
        }
    }
    compiled();
    run_matchers();
}

// A run matcher holds its own bytes of the pattern memory: 104 bytes, a step
// for each change of set and a byte for each byte of literal text. 380
// distinct literal patterns of 10,002 bytes, 3.8 MB within the default
// total_pattern_bytes, once held about 1 MB each (a 56-byte run and an 8-byte
// set for every character, in a vector of doubling capacity), 380 MB in all,
// which the pattern memory did not count; each now holds the 10,128 bytes it
// counts.
// Preparing them must keep no more than the same document with the patterns
// as annotations, those bytes and 576 bytes for each `pattern` keyword's
// compiled node and site (about 530 measured against a control whose
// annotation-only properties are folded into their parent and so keep no
// definition of their own), and peak within that and the forms preparation
// keeps while it reads them, the default total_pattern_bytes.
fn run_matchers() {
    let count = 380;
    let literal = |i: usize| format!("^t{i:03}x{}$", "a".repeat(9_995));
    let input = properties((0..count).map(literal));
    let matchers = count * (104 + 24 + 10_000);
    let keywords = count * 576;
    let value = JsonValue::parse(format!(r#"{{"p7":"t007x{}"}}"#, "a".repeat(9_995))).unwrap();
    let proof = conformant(&input);
    let control = conformant(&input.replace(r#""pattern""#, r#""description""#));
    let before = super::LIVE.load(std::sync::atomic::Ordering::Relaxed);
    let (control_kept, control_bytes, _) = measured(|| {
        let contract = prepare(&control, Limits::default()).unwrap();
        let kept = super::LIVE
            .load(std::sync::atomic::Ordering::Relaxed)
            .saturating_sub(before);
        drop(contract);
        kept
    });
    for repetition in 0..3 {
        let before = super::LIVE.load(std::sync::atomic::Ordering::Relaxed);
        let ((outcome, kept), bytes, nanos) = measured(|| {
            let contract = prepare(&proof, Limits::default()).unwrap();
            let kept = super::LIVE
                .load(std::sync::atomic::Ordering::Relaxed)
                .saturating_sub(before);
            let outcome = match contract.evaluate(&value) {
                ValueOutcome::Satisfies => "satisfies".to_owned(),
                other => format!("{other:?}"),
            };
            (outcome, kept)
        });
        assert_eq!(outcome, "satisfies", "run matchers");
        println!(
            "{}",
            json!({"phase":"run-matchers","case":"literal-patterns","patterns":count,
            "source_bytes":input.len(),"repetition":repetition,"peak_bytes":bytes,
            "kept_bytes":kept,"nanos":nanos,"outcome":outcome,"matcher_bytes":matchers,
            "control_kept_bytes":control_kept,"control_peak_bytes":control_bytes})
        );
        assert!(
            kept <= control_kept + matchers + keywords,
            "run matchers: keeps {kept} bytes"
        );
        let ceiling = control_bytes + matchers + keywords + Limits::default().total_pattern_bytes;
        assert!(
            bytes <= ceiling,
            "run matchers: {bytes} exceeds {ceiling} bytes"
        );
    }
}

// Preserve the counted-name workloads under the current shared structural
// profile. Four names still prepare and match. 40/300 refuse at the aggregate
// helper-payload ceiling. Physical peaks are measured independently of the
// retained footprint; the retired equal-slot division no longer applies.
fn compiled() {
    let memory = Limits::default().total_pattern_memory;
    let names = |count: usize| {
        let names: Vec<String> = (0..count)
            .map(|i| format!(r#""^.{{1,10000}}{i}$":true"#))
            .collect();
        format!(
            r#"{{"type":"object","patternProperties":{{{}}}}}"#,
            names.join(",")
        )
    };
    let value = JsonValue::parse(r#"{"a0":1}"#).unwrap();
    for (case, count, expected) in [
        (
            "counted-names-40",
            40,
            "pattern-construction-helper-payload",
        ),
        (
            "counted-names-300",
            300,
            "pattern-construction-helper-payload",
        ),
        ("counted-names-4", 4, "satisfies"),
    ] {
        let input = names(count);
        let proof = conformant(&input);
        let control = conformant(&input.replace(r#""patternProperties""#, r#""properties""#));
        let (prepared, control_bytes, _) =
            measured(|| prepare(&control, Limits::default()).is_ok());
        assert!(prepared, "{case} control");
        for repetition in 0..3 {
            let before = super::LIVE.load(std::sync::atomic::Ordering::Relaxed);
            let ((outcome, kept), bytes, nanos) =
                measured(|| match prepare(&proof, Limits::default()) {
                    Ok(contract) => {
                        let kept = super::LIVE
                            .load(std::sync::atomic::Ordering::Relaxed)
                            .saturating_sub(before);
                        let outcome = match contract.evaluate(&value) {
                            ValueOutcome::Satisfies => "satisfies".to_owned(),
                            other => format!("{other:?}"),
                        };
                        (outcome, kept)
                    }
                    Err(detail) => (refusal_resource(detail), 0),
                });
            assert_eq!(outcome, expected, "{case}");
            println!(
                "{}",
                json!({"phase":"compiled-patterns","case":case,"names":count,
                "source_bytes":input.len(),"repetition":repetition,"peak_bytes":bytes,
                "kept_bytes":kept,"nanos":nanos,"outcome":outcome,
                "control_peak_bytes":control_bytes,"pattern_memory":memory})
            );
            let ceiling = if outcome == "satisfies" {
                assert!(
                    kept <= control_bytes + memory,
                    "compiled patterns: {case}: keeps {kept} bytes"
                );
                control_bytes + 2 * memory
            } else {
                // Refusing takes far less than the 2 s a host may give it.
                assert!(
                    nanos < 2_000_000_000,
                    "compiled patterns: {case}: {nanos} ns"
                );
                // Workload-specific measured ceiling: the structural profile
                // stops while retained programs and one build peak below64MiB.
                // This replaces the retired3*(memory/count) slot formula; it
                // is not a dependency-wide or process-memory certificate.
                control_bytes + memory
            };
            assert!(
                bytes <= ceiling,
                "compiled patterns: {case}: {bytes} exceeds {ceiling} bytes"
            );
        }
    }
    search_caches(memory);
}

// Preserve the ambiguous-search cache-growth workload. Search scratch is now
// call-owned NFA state. Preparation and evaluation of 100 names on a 64KiB random
// bit key must stay within the measured 64MiB incremental allowance.
fn search_caches(memory: usize) {
    let names: Vec<String> = (0..100)
        .map(|i| format!(r#""[01]*1[01]{{20}}z{i}":true"#))
        .collect();
    let input = format!(
        r#"{{"type":"object","patternProperties":{{{}}}}}"#,
        names.join(",")
    );
    let mut state = 12_345_u64;
    let key: String = (0..65_536)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            if (state >> 33) & 1 == 1 { '1' } else { '0' }
        })
        .collect();
    let value = JsonValue::parse(format!(r#"{{"{key}":1}}"#)).unwrap();
    let proof = conformant(&input);
    let control = conformant(&input.replace(r#""patternProperties""#, r#""properties""#));
    let (decided, control_bytes, _) = measured(|| {
        let contract = prepare(&control, Limits::default()).unwrap();
        matches!(contract.evaluate(&value), ValueOutcome::Satisfies)
    });
    assert!(decided, "search caches control");
    for repetition in 0..3 {
        let (outcome, bytes, nanos) = measured(|| {
            let contract = prepare(&proof, Limits::default()).unwrap();
            match contract.evaluate(&value) {
                ValueOutcome::Satisfies => "satisfies".to_owned(),
                other => format!("{other:?}"),
            }
        });
        assert_eq!(outcome, "satisfies", "search caches");
        println!(
            "{}",
            json!({"phase":"compiled-patterns","case":"search-caches","names":100,
            "source_bytes":input.len(),"value_bytes":key.len(),"repetition":repetition,
            "peak_bytes":bytes,"nanos":nanos,"outcome":outcome,
            "control_peak_bytes":control_bytes,"pattern_memory":memory})
        );
        let ceiling = control_bytes + memory;
        assert!(
            bytes <= ceiling,
            "search caches: {bytes} exceeds {ceiling} bytes"
        );
    }
}
