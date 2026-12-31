//! Admission rules for detached evaluator responses. Derive field names and
//! tags from the actual metadata serializers once when a worker starts. No
//! worker-supplied text or value is round-tripped through these descriptors.
use openbindings::{
    NoVerdictReason as Reason, PreparationFailureKind as Prep, ReferenceDefect as Defect,
    ResolutionFailureKind as Resolution, ValueProblemDetails as Fact,
};
use serde_json::json;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(js_name = workerDiagnostics)]
pub fn worker_diagnostics() -> String {
    // One example per supported variant. A new variant requires explicit
    // support in the public TypeScript type before admitting it here.
    let preparation = [
        Prep::Cancelled,
        Prep::InvalidExternalSchema,
        Prep::Resolution {
            cause: Resolution::Cancelled,
        },
        Prep::LimitExceeded {
            resource: String::new(),
        },
        Prep::Implementation {
            message: String::new(),
        },
        Prep::UnsupportedCapability {
            capability: String::new(),
        },
    ];
    let resolution = [
        Resolution::Undefined(Defect::MalformedReference),
        Resolution::InvalidExternalSchema,
        Resolution::IdentityConflict,
        Resolution::ResolverFailure,
        Resolution::Cancelled,
        Resolution::WrongEnvironment,
        Resolution::NotSchemaLocation,
        Resolution::InvalidAnchorName,
        Resolution::LimitExceeded {
            resource: String::new(),
        },
        Resolution::UnsupportedDialect { uri: String::new() },
        Resolution::ResourceUnavailable { uri: String::new() },
        Resolution::UnsupportedCapability {
            capability: String::new(),
        },
    ];
    let defects = [
        Defect::MalformedReference,
        Defect::MissingTarget,
        Defect::NonSchemaTarget,
        Defect::MissingAnchor,
        Defect::AmbiguousAnchor,
        Defect::InvalidIdentifier,
    ];
    let reasons = [
        Reason::UnsupportedCapability,
        Reason::ConservativePreparation,
        Reason::ResourceUnavailable,
        Reason::LimitExceeded,
        Reason::Cancelled,
        Reason::EvaluatorFailure,
    ];
    // Pair the actual serializer with the observation required from JS. Both
    // numeric variants carry one original token, never a converted JS number.
    let facts = [
        ("types", Fact::Type { expected: vec![] }),
        (
            "text",
            Fact::Required {
                member: String::new(),
            },
        ),
        (
            "number",
            Fact::NumericBound {
                bound: String::new(),
            },
        ),
        (
            "number",
            Fact::SizeBound {
                bound: String::new(),
            },
        ),
        ("tokens", Fact::Enum { choices: vec![] }),
        ("groups", Fact::Alternatives { problems: vec![] }),
        (
            "ascending",
            Fact::Matched {
                alternatives: vec![],
            },
        ),
    ]
    .map(|(observation, fact)| {
        let shape = json!(fact);
        let mut fields = shape.as_object().unwrap().keys().filter(|k| *k != "kind");
        let field = fields.next().unwrap();
        assert!(fields.next().is_none());
        json!({"kind": shape["kind"], "field": field, "observe": observation})
    });
    super::encoded(json!({
        "facts": facts,
        "types": ["array", "boolean", "integer", "null", "number", "object", "string"],
        "preparation": preparation, "resolution": resolution,
        "defects": defects, "reasons": reasons,
    }))
}

/// The validator contract permits a failure with no explanation at either
/// detail level, but never calls that explanation complete.
#[wasm_bindgen(js_name = workerFailureDetail)]
pub fn worker_failure_detail(explain: bool, has_problems: bool, complete: bool) -> bool {
    if has_problems { explain } else { !complete }
}

/// Only the pointer separators and escapes carry syntax. The original
/// detached JS string, including any lone UTF-16 units, stays with the caller.
#[wasm_bindgen(js_name = workerPointer)]
pub fn worker_pointer(text: &str) -> bool {
    text.parse::<openbindings::Pointer>().is_ok()
}

/// Use the same whitespace definition as the native evaluator support suite.
#[wasm_bindgen(js_name = workerLabel)]
pub fn worker_label(text: &str) -> bool {
    !text.trim().is_empty()
}

/// The JS boundary already checked that both operands are safe integers.
/// The initial predecessor is -1, before any legal zero-based index.
#[wasm_bindgen(js_name = workerIndex)]
pub fn worker_index(previous: f64, current: f64) -> bool {
    current >= 0.0 && current > previous
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_metadata_uses_the_native_text_rules() {
        assert!(worker_pointer("/~01/~1/"));
        assert!(!worker_pointer("/~"));
        assert!(!worker_label(" \u{85}\n"));
        assert!(worker_label("\u{feff}"));
        assert!(worker_index(-1.0, 0.0));
        assert!(!worker_index(1.0, 1.0));
        assert!(worker_index(1.0, 9007199254740991.0));
    }

    #[test]
    fn only_an_explanation_may_contain_problems() {
        for explain in [true, false] {
            for complete in [true, false] {
                assert_eq!(worker_failure_detail(explain, true, complete), explain);
                assert_eq!(worker_failure_detail(explain, false, complete), !complete);
            }
        }
    }
}
