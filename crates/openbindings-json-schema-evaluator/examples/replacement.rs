//! Application-owned replacement; run with --example replacement.
use openbindings::*;
use openbindings_json_schema_evaluator::DefaultEvaluator;
use std::{error::Error, fmt, sync::mpsc};

const DOCUMENT: &str = r#"{"openbindings":"0.2.0","operations":{"lookup":{"aliases":["find"],"input":{"$ref":"https://example.invalid/input"},"output":true}}}"#;

#[derive(Debug)]
enum LoadFailure {
    Parse(InputError),
    Version(VersionRefusal),
    Conformance(ValidationReport),
    MissingOperation,
    NoInputSchema,
    Preparation(PreparationFailure),
    MissingResources(PreparationFailure),
    UnresolvedReferences(Box<ReferenceReport>),
}
impl fmt::Display for LoadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Parse(_) => "document syntax refused",
            Self::Version(_) => "document version refused",
            Self::Conformance(_) => "document conformance was not established",
            Self::MissingOperation => "operation find is missing",
            Self::NoInputSchema => "operation find declares no input schema",
            Self::Preparation(_) => "input schema preparation failed",
            Self::MissingResources(_) => "input schema resources unavailable",
            Self::UnresolvedReferences(_) => "reference inventory is unresolved",
        })
    }
}
impl Error for LoadFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Parse(error) => Some(error),
            Self::Version(error) => Some(error),
            Self::Preparation(error) | Self::MissingResources(error) => Some(error),
            _ => None,
        }
    }
}

fn resources(schema: &str) -> Result<ExternalSchemas, Box<dyn Error>> {
    Ok(ExternalSchemas::new([ExternalSchema {
        uri: "https://example.invalid/input".into(),
        document: JsonValue::parse(schema)?,
    }])?)
}

// This application requires conformance and a fully located reference inventory.
// Inspection is an application policy, not a proof that every value is decidable.
fn candidate(
    text: &str,
    resources: ExternalSchemas,
    control: &dyn WorkControl,
) -> Result<PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>, LoadFailure> {
    let document = Document::parse(text).map_err(LoadFailure::Parse)?;
    let validation = document.validate().map_err(LoadFailure::Version)?;
    let Some(proof) = validation.conformant() else {
        return Err(LoadFailure::Conformance(validation.report().clone()));
    };
    let report = proof
        .document()
        .references_with_resources(resources.clone(), control);
    let ReferenceReport::Complete { references } = &report else {
        return Err(LoadFailure::UnresolvedReferences(Box::new(report)));
    };
    if references
        .iter()
        .any(|r| matches!(r.resolution, ReferenceResolution::Unresolved { .. }))
    {
        return Err(LoadFailure::UnresolvedReferences(Box::new(report)));
    }
    // Retain the distinct missing-operation, no-schema and no-verdict states.
    let operation = proof
        .operation_identified_by("find")
        .ok_or(LoadFailure::MissingOperation)?;
    let contract = operation.input().ok_or(LoadFailure::NoInputSchema)?;
    match contract.prepare_with_control(
        &DefaultEvaluator::new(),
        &resources,
        &openbindings::PreparationLimits::default(),
        control,
    ) {
        // Document, resource and evaluator owners end; the returned owner remains usable.
        Ok(input) => Ok(input),
        Err(detail)
            if matches!(
                detail.kind,
                PreparationFailureKind::Resolution {
                    cause: ResolutionFailureKind::ResourceUnavailable { .. }
                }
            ) =>
        {
            Err(LoadFailure::MissingResources(detail))
        }
        Err(detail) => Err(LoadFailure::Preparation(detail)),
    }
}

fn satisfies(
    input: &PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>,
    value: &JsonValue,
) {
    assert!(matches!(input.evaluate(value), ValueOutcome::Satisfies));
}
fn mismatch(
    input: &PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>,
    value: &JsonValue,
) {
    assert!(matches!(input.evaluate(value), ValueOutcome::Fails { .. }));
}

fn main() -> Result<(), Box<dyn Error>> {
    let healthy = std::sync::atomic::AtomicBool::new(false);
    let old_value = JsonValue::parse("9007199254740993")?;
    let new_value = JsonValue::from_serializable(&9_007_199_254_740_994_u64)?;
    // Fixture-only retention demonstration: reusable candidate loading requires no output.
    {
        let document = Document::parse(DOCUMENT)?;
        let validation = document.validate()?;
        let proof = validation
            .conformant()
            .ok_or("fixture must be conformant")?;
        let evaluator = DefaultEvaluator::new();
        let resources = resources(r#"{"const":9007199254740993}"#)?;
        let find = proof
            .operation_identified_by("find")
            .expect("fixture declares find");
        let retained = find
            .input()
            .expect("fixture declares an input")
            .prepare(&evaluator, &resources)
            .expect("fixture must have a prepared input");
        let lookup = proof
            .operation_identified_by("lookup")
            .expect("fixture declares lookup");
        assert!(
            lookup
                .output()
                .expect("fixture declares an output")
                .prepare(&evaluator, &resources)
                .is_ok()
        ); // each direction prepares independently
        // The prepared owner survives the document, resources and evaluator.
        drop((find, lookup, proof, validation, document));
        drop((resources, evaluator));
        satisfies(&retained, &old_value);
    }
    // A caller can also load an input-only operation through the reusable helper.
    let input_only = candidate(
        &DOCUMENT.replace(",\"output\":true", ""),
        resources(r#"{"const":9007199254740993}"#)?,
        &healthy,
    )?;
    satisfies(&input_only, &old_value);
    drop(input_only);
    let mut active = candidate(
        DOCUMENT,
        resources(r#"{"const":9007199254740993}"#)?,
        &healthy,
    )?;
    for _ in 0..3 {
        satisfies(&active, &old_value);
    }
    // The application controls scheduling. The old job waits until after the swap.
    let old_work = active.clone();
    let (resume, wait) = mpsc::channel();
    let old_job = std::thread::spawn(move || {
        wait.recv().expect("application releases old job");
        satisfies(
            &old_work,
            &JsonValue::parse("9007199254740993").expect("fixture"),
        );
        mismatch(
            &old_work,
            &JsonValue::parse("9007199254740994").expect("fixture"),
        );
    });
    // Same URI, different immutable schema: only newly prepared work sees the change.
    active = candidate(
        DOCUMENT,
        resources(r#"{"const":9007199254740994}"#)?,
        &healthy,
    )?;
    satisfies(&active, &new_value);
    mismatch(&active, &old_value);
    resume.send(())?;
    old_job.join().expect("old preparation remains usable");

    let malformed = DOCUMENT.replace("[\"find\"]", "[false]");
    match candidate(&malformed, ExternalSchemas::default(), &healthy) {
        Err(LoadFailure::Conformance(report)) => {
            println!("replacement rejected: {:?}", report.findings)
        }
        other => panic!("expected malformed-field rejection: {other:?}"),
    }
    satisfies(&active, &new_value); // failure never assigns to the active slot
    // Preparation can succeed with partial resources; this application checks
    // declared completeness before accepting the candidate, without a probe value.
    match candidate(DOCUMENT, ExternalSchemas::default(), &healthy) {
        Err(LoadFailure::UnresolvedReferences(report)) => {
            let ReferenceReport::Complete { references } = &*report else {
                panic!("complete inventory required")
            };
            assert!(references.iter().any(|r| matches!(
                &r.resolution,
                ReferenceResolution::Unresolved { detail }
                    if matches!(detail.reason, ResolutionFailureKind::ResourceUnavailable { .. })
            )))
        }
        other => panic!("expected missing-resource rejection: {other:?}"),
    }
    satisfies(&active, &new_value);
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    cancelled.store(true, std::sync::atomic::Ordering::Release);
    // Cancellation is observed at the first cooperative boundary, reference inspection.
    match candidate(DOCUMENT, resources(r#"{"const":7}"#)?, &cancelled) {
        Err(LoadFailure::UnresolvedReferences(report)) => {
            let ReferenceReport::Incomplete { limitation, .. } = &*report else {
                panic!("incomplete inventory required")
            };
            assert_eq!(limitation.reason, ResolutionFailureKind::Cancelled);
        }
        other => panic!("expected cancelled loading: {other:?}"),
    }
    assert!(matches!(
        active.evaluate_with_control(&new_value, &cancelled),
        ValueOutcome::NoVerdict {
            detail: NoVerdict {
                reason: NoVerdictReason::Cancelled,
                ..
            }
        }
    ));
    satisfies(&active, &new_value); // cancellation has not poisoned the retained owner
    active = candidate(
        DOCUMENT,
        resources(r#"{"const":9007199254740993}"#)?,
        &std::sync::atomic::AtomicBool::new(false),
    )?;
    satisfies(&active, &old_value);
    drop(active); // old job and every earlier preparation have already released their owners
    println!("retained work, failed replacement, cancellation and healthy recovery passed");
    Ok(())
}
