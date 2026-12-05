use openbindings::*;
use std::{
    cell::Cell,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

fn selected() -> Schema {
    Document::parse(r#"{"openbindings":"0.2.0","operations":{"run":{"input":true}}}"#)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap()
        .operation_identified_by("run")
        .unwrap()
        .input()
        .unwrap()
}
struct LocalEvaluator(Rc<Cell<usize>>);
struct LocalValidator {
    root: SchemaNode,
    evaluations: Rc<Cell<usize>>,
}
impl SchemaEvaluator for LocalEvaluator {
    type Validator = LocalValidator;
    fn prepare(
        &self,
        request: EvaluationRequest<'_>,
        limits: &PreparationLimits,
        control: &dyn WorkControl,
    ) -> Result<Self::Validator, PreparationFailure> {
        Ok(LocalValidator {
            root: request.environment(limits, control)?.root(),
            evaluations: self.0.clone(),
        })
    }
}
impl SchemaValidator for LocalValidator {
    fn evaluate(&self, _: &JsonValue, _: Detail, _: &dyn WorkControl) -> ValueOutcome {
        assert_eq!(self.root.value().view().as_bool(), Some(true));
        self.evaluations.set(self.evaluations.get() + 1);
        ValueOutcome::Satisfies
    }
}
#[test]
fn local_nonclone_validator_owns_only_what_it_retains() {
    let calls = Rc::new(Cell::new(0));
    let prepared = {
        let evaluator = LocalEvaluator(calls.clone());
        let schema = selected();
        let external = ExternalSchemas::default();
        evaluator
            .prepare(
                EvaluationRequest {
                    root: SchemaRoot::Contained(&schema),
                    external_schemas: &external,
                },
                &PreparationLimits::default(),
                &AtomicBool::new(false),
            )
            .unwrap()
    };
    assert!(matches!(
        prepared.evaluate(&JsonValue::null(), Detail::Outcome, &AtomicBool::new(false)),
        ValueOutcome::Satisfies
    ));
    assert_eq!(calls.get(), 1);
    let validator: LocalValidator = prepared;
    assert_eq!(
        validator.root.pointer().as_str(),
        Some("/operations/run/input")
    );
}
struct SendEvaluator;
struct SendValidator(Cell<usize>);
impl SchemaEvaluator for SendEvaluator {
    type Validator = SendValidator;
    fn prepare(
        &self,
        _: EvaluationRequest<'_>,
        _: &PreparationLimits,
        _: &dyn WorkControl,
    ) -> Result<Self::Validator, PreparationFailure> {
        Ok(SendValidator(Cell::new(0)))
    }
}
impl SchemaValidator for SendValidator {
    fn evaluate(&self, _: &JsonValue, _: Detail, _: &dyn WorkControl) -> ValueOutcome {
        self.0.set(self.0.get() + 1);
        ValueOutcome::Satisfies
    }
}
#[test]
fn owned_send_validator_does_not_require_sync_or_arc() {
    fn assert_send<T: Send>(_: &T) {}
    let prepared = selected()
        .prepare(&SendEvaluator, &ExternalSchemas::default())
        .unwrap();
    assert_send(&prepared);
    std::thread::spawn(move || {
        assert!(matches!(
            prepared.evaluate(&JsonValue::null()),
            ValueOutcome::Satisfies
        ))
    })
    .join()
    .unwrap();
}
struct CancelDuring<'a> {
    signal: &'a AtomicBool,
    calls: &'a Cell<usize>,
    drops: Rc<Cell<usize>>,
}
struct Dropped(Rc<Cell<usize>>);
impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
impl SchemaValidator for Dropped {
    fn evaluate(&self, _: &JsonValue, _: Detail, _: &dyn WorkControl) -> ValueOutcome {
        ValueOutcome::Satisfies
    }
}
impl SchemaEvaluator for CancelDuring<'_> {
    type Validator = Dropped;
    fn prepare(
        &self,
        _: EvaluationRequest<'_>,
        _: &PreparationLimits,
        _: &dyn WorkControl,
    ) -> Result<Dropped, PreparationFailure> {
        self.calls.set(self.calls.get() + 1);
        self.signal.store(true, Ordering::Release);
        Ok(Dropped(self.drops.clone()))
    }
}
#[test]
fn preparation_cancellation_never_returns_or_leaks_a_ready_validator() {
    let calls = Cell::new(0);
    let drops = Rc::new(Cell::new(0));
    let signal = AtomicBool::new(true);
    let evaluator = CancelDuring {
        signal: &signal,
        calls: &calls,
        drops: drops.clone(),
    };
    let schema = selected();
    let external = ExternalSchemas::default();
    let limits = PreparationLimits::default();
    assert_eq!(
        schema
            .prepare_with_control(&evaluator, &external, &limits, &signal)
            .unwrap_err()
            .kind,
        PreparationFailureKind::Cancelled
    );
    assert_eq!(calls.get(), 0);
    let signal = AtomicBool::new(false);
    let evaluator = CancelDuring {
        signal: &signal,
        calls: &calls,
        drops: drops.clone(),
    };
    assert_eq!(
        schema
            .prepare_with_control(&evaluator, &external, &limits, &signal)
            .unwrap_err()
            .kind,
        PreparationFailureKind::Cancelled
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(drops.get(), 1);
    assert!(
        schema
            .prepare_with_control(
                &SendEvaluator,
                &external,
                &limits,
                &std::sync::atomic::AtomicBool::new(false)
            )
            .is_ok()
    );
}
#[test]
fn supplied_preparation_checks_availability_and_cancellation_at_handoff() {
    let uri = "https://example.test/schema";
    let external = ExternalSchemas::new([ExternalSchema {
        uri: uri.into(),
        document: JsonValue::parse("true").unwrap(),
    }])
    .unwrap();
    let calls = Cell::new(0);
    let drops = Rc::new(Cell::new(0));
    let limits = PreparationLimits::default();
    for initially_cancelled in [true, false] {
        let signal = AtomicBool::new(initially_cancelled);
        let evaluator = CancelDuring {
            signal: &signal,
            calls: &calls,
            drops: drops.clone(),
        };
        assert_eq!(
            external
                .prepare_with_control(uri, &evaluator, &limits, &signal)
                .unwrap_err()
                .kind,
            PreparationFailureKind::Cancelled
        );
    }
    assert_eq!(calls.get(), 1);
    assert_eq!(drops.get(), 1);
    let prepared = external
        .prepare(uri, &LocalEvaluator(drops.clone()))
        .unwrap();
    assert!(matches!(
        prepared.evaluate(&JsonValue::null()),
        ValueOutcome::Satisfies
    ));
    // Even an evaluator that ignores the environment cannot prepare an absent root.
    assert!(matches!(
        external
            .prepare("https://example.test/missing", &SendEvaluator)
            .unwrap_err()
            .kind,
        PreparationFailureKind::Resolution {
            cause: ResolutionFailureKind::ResourceUnavailable { .. }
        }
    ));
}

struct StoredSupplied;
impl SchemaEvaluator for StoredSupplied {
    type Validator = SendValidator;
    fn prepare(
        &self,
        request: EvaluationRequest<'_>,
        _: &PreparationLimits,
        _: &dyn WorkControl,
    ) -> Result<Self::Validator, PreparationFailure> {
        let SchemaRoot::Supplied(uri) = request.root else {
            panic!("supplied root required")
        };
        let resource = request
            .external_schemas
            .iter()
            .find(|resource| resource.uri == uri)
            .expect("root is the stored retrieval identity");
        assert_eq!(resource.document.view().as_bool(), Some(true));
        Ok(SendValidator(Cell::new(0)))
    }
}

#[test]
fn supplied_root_lends_the_stored_normalized_identity() {
    let external = ExternalSchemas::new([ExternalSchema {
        uri: "urn:kind#".into(),
        document: JsonValue::boolean(true),
    }])
    .unwrap();
    for uri in ["urn:kind#", "urn:kind"] {
        let prepared = external.prepare(uri, &StoredSupplied).unwrap();
        assert_eq!(
            prepared.evaluate(&JsonValue::null()),
            ValueOutcome::Satisfies
        );
    }
}

#[test]
fn supplied_root_lookup_refuses_oversized_work_storage_and_identity() {
    let external = ExternalSchemas::default();
    let uri = format!("https://private.example/{}", "x".repeat(100_000));
    let control = AtomicBool::new(false);
    for (limits, resource) in [
        (
            {
                let mut limits = PreparationLimits::default();
                limits.max_sdk_work_units = Some(1);
                limits
            },
            "preparation-sdk-work-units",
        ),
        (
            {
                let mut limits = PreparationLimits::default();
                limits.max_sdk_reservation_bytes = 1;
                limits
            },
            "preparation-sdk-reservation-bytes",
        ),
        (
            {
                let mut limits = PreparationLimits::default();
                limits.max_identity_bytes = 1;
                limits
            },
            "schema-identity-bytes",
        ),
    ] {
        let failure = external
            .prepare_with_control(&uri, &SendEvaluator, &limits, &control)
            .unwrap_err();
        assert_eq!(
            failure.kind,
            PreparationFailureKind::LimitExceeded {
                resource: resource.into()
            }
        );
        assert!(failure.origin.is_none());
        assert!(!format!("{failure} {failure:?}").contains("private.example"));
    }
    let failure = external.prepare(&uri, &SendEvaluator).unwrap_err();
    assert_eq!(
        failure.kind,
        PreparationFailureKind::Resolution {
            cause: ResolutionFailureKind::ResourceUnavailable { uri },
        }
    );
}
struct ResolveOnly;
impl SchemaEvaluator for ResolveOnly {
    type Validator = SendValidator;
    fn prepare(
        &self,
        request: EvaluationRequest<'_>,
        limits: &PreparationLimits,
        control: &dyn WorkControl,
    ) -> Result<SendValidator, PreparationFailure> {
        let environment = request.environment(limits, control)?;
        let external = environment
            .resolve(&environment.root(), "https://example.test/external")?
            .schema;
        environment.resolve(&external, "#missing")?;
        Ok(SendValidator(Cell::new(0)))
    }
}
#[test]
fn local_reference_defect_is_a_preparation_cause_not_an_instance_verdict() {
    let external = ExternalSchemas::new([openbindings::ExternalSchema {
        uri: ("https://example.test/external").into(),
        document: JsonValue::parse("{}").unwrap(),
    }])
    .unwrap();
    let error = selected().prepare(&ResolveOnly, &external).unwrap_err();
    assert_eq!(
        error.kind,
        PreparationFailureKind::Resolution {
            cause: ResolutionFailureKind::Undefined(ReferenceDefect::MissingAnchor)
        }
    );
    assert_eq!(
        error.origin.unwrap().retrieval_uri.as_deref(),
        Some("https://example.test/external")
    );
}

#[test]
fn validator_owner_wrappers_forward_estimates_and_include_their_allocation() {
    struct Accounted([u8; 32]);
    impl SchemaValidator for Accounted {
        fn retained_bytes(&self) -> Option<usize> {
            Some(self.0.len())
        }
        fn evaluate(&self, _: &JsonValue, _: Detail, _: &dyn WorkControl) -> ValueOutcome {
            ValueOutcome::Satisfies
        }
    }
    let boxed: Box<dyn SchemaValidator> = Box::new(Accounted([0; 32]));
    let rc: Rc<dyn SchemaValidator> = Rc::new(Accounted([0; 32]));
    let arc: std::sync::Arc<dyn SchemaValidator> = std::sync::Arc::new(Accounted([0; 32]));
    assert_eq!(boxed.retained_bytes(), Some(64));
    assert_eq!(rc.retained_bytes(), Some(64 + 2 * size_of::<usize>()));
    assert_eq!(arc.retained_bytes(), rc.retained_bytes());
    assert_eq!(rc.clone().retained_bytes(), rc.retained_bytes());
    assert_eq!(arc.clone().retained_bytes(), arc.retained_bytes());
    let custom: Box<dyn SchemaValidator> = Box::new(SendValidator(Cell::new(0)));
    assert_eq!(custom.retained_bytes(), None);
}

#[test]
fn custom_validator_without_estimate_returns_none_from_prepared_schema() {
    let calls = Rc::new(Cell::new(0));
    let prepared = selected()
        .prepare(&LocalEvaluator(calls.clone()), &ExternalSchemas::default())
        .unwrap();
    assert_eq!(prepared.retained_bytes(), None);
    assert_eq!(calls.get(), 0);
}
