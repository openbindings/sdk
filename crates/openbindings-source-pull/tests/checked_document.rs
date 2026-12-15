use openbindings::{Document, Edit, JsonLimits, JsonValue};
use openbindings_source_pull::{
    CancellationToken, PullFailure, PullLimits, PullOutcome, PullRequest, PullResult, SourcePuller,
    SourcePullerExt,
};
use std::{
    future::{Future, Ready, ready},
    pin::pin,
    task::{Context, Poll, Waker},
};

struct Provider(PullResult);
impl SourcePuller for Provider {
    type Error = ();
    type Pull<'a> = Ready<Result<PullOutcome, PullFailure<()>>>;
    fn handle_pull_source(&self, _: PullRequest, _: CancellationToken) -> Self::Pull<'_> {
        ready(Ok(PullOutcome::Pulled(self.0.clone())))
    }
}
fn complete<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("expected ready"),
    }
}

#[test]
fn both_checked_methods_return_all_additions_without_applying_stale_proposals() {
    let mut limits = JsonLimits::default();
    limits.max_bytes = 4096;
    limits.max_nodes = 128;
    let original = Document::parse_with_limits(r#"{"openbindings":"0.2.0","operations":{"old":{"input":true}},"sources":{"s":{"kind":"example@1"}},"bindings":{"old":{"operation":"old","source":"s","data":1}}}"#, limits)
        .unwrap().validate().unwrap().conformant().unwrap();
    let request = PullRequest::new(original.clone(), "s");
    let provider = Provider(PullResult::from_json(JsonValue::parse(r##"{"additions":{"operations":{"new":{"input":{"$ref":"#/schemas/S"}}},"schemas":{"S":false},"bindings":{"new":{"operation":"new","source":"s"}},"metadata":"private"},"report":{"exhaustive":true,"added":[{"binding":"new","operation":"new"}],"existing":[{"binding":"old","status":"stale","change":"dangerous","proposal":{"input":false,"data":null}}]}}"##).unwrap()).unwrap());
    for custom in [false, true] {
        let outcome = if custom {
            complete(provider.pull_source_with_limits(
                request.clone(),
                CancellationToken::new(),
                PullLimits::default(),
            ))
            .unwrap()
        } else {
            complete(provider.pull_source(request.clone(), CancellationToken::new())).unwrap()
        };
        let (result, prospective) = outcome.into_pulled().unwrap();
        assert_eq!(
            result.value().value().text(),
            provider.0.value().value().text()
        );
        assert!(prospective.operation("new").is_some());
        assert!(prospective.binding("new").is_some());
        assert!(
            prospective
                .value()
                .get("schemas")
                .unwrap()
                .get("S")
                .is_some()
        );
        assert_eq!(
            prospective
                .operation("old")
                .unwrap()
                .value()
                .get("input")
                .unwrap()
                .as_bool(),
            Some(true)
        );
        assert_eq!(
            prospective
                .binding("old")
                .unwrap()
                .data()
                .unwrap()
                .view()
                .number_text(),
            Some("1")
        );
        assert!(prospective.value().get("metadata").is_none());
        let retained = prospective.document().limits();
        assert_eq!(
            (retained.max_bytes, retained.max_nodes, retained.max_depth),
            (limits.max_bytes, limits.max_nodes, limits.max_depth)
        );
        let too_large = JsonValue::parse(format!("\"{}\"", "x".repeat(4096))).unwrap();
        assert!(
            prospective
                .document()
                .edit(&[Edit::set(&["description"], too_large)])
                .is_err()
        );
        assert!(original.operation("new").is_none());
        assert!(original.binding("new").is_none());
        assert!(original.value().get("schemas").is_none());
    }
}

#[test]
fn empty_pulls_return_the_original_proof_and_keep_its_exact_document() {
    let original = Document::parse("{ \"openbindings\":\"0.2.0\", \"operations\":{},\"sources\":{\"s\":{\"kind\":\"example@1\"}} }")
        .unwrap().validate().unwrap().conformant().unwrap();
    let request = PullRequest::new(original.clone(), "s");
    let provider = Provider(
        PullResult::from_json(
            JsonValue::parse(r#"{"additions":{},"report":{"exhaustive":true,"added":[]}}"#)
                .unwrap(),
        )
        .unwrap(),
    );
    let (_, prospective) = complete(provider.pull_source(request, CancellationToken::new()))
        .unwrap()
        .into_pulled()
        .unwrap();
    assert_eq!(
        prospective.as_bytes().as_ptr(),
        original.as_bytes().as_ptr()
    );
    assert_eq!(prospective.as_bytes(), original.as_bytes());
}

#[test]
fn native_ownership_is_refused_before_provider_work_and_result_validation() {
    use openbindings::native_draft as nd;
    use openbindings_source_pull::{PullError, PullValidationError};

    struct Never;
    impl SourcePuller for Never {
        type Error = ();
        type Pull<'a> = Ready<Result<PullOutcome, PullFailure<()>>>;
        fn handle_pull_source(&self, _: PullRequest, _: CancellationToken) -> Self::Pull<'_> {
            panic!("provider work started")
        }
    }
    let result = PullResult::from_json(
        JsonValue::parse(r#"{"additions":{},"report":{"exhaustive":true,"added":[]}}"#).unwrap(),
    )
    .unwrap();
    let assess = |bytes: &[u8]| {
        nd::assess(
            bytes,
            vec![nd::Resource::Present {
                uri: "urn:source".into(),
                bytes: br#"{"kind":"fixture"}"#.to_vec(),
            }],
            nd::Limits::default(),
        )
        .unwrap()
        .conformant()
        .unwrap()
    };
    for bytes in [
        r#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"$ref":"urn:source"}}}"#,
        r##"{"openbindings":"0.2.0","operations":{"a":{}},"sources":{"s":{"kind":"fixture"}},"bindings":{"one":{"$ref":"#/x-b"},"two":{"$ref":"#/x-b"}},"x-b":{"operation":"a","source":"s"}}"##,
    ] {
        let original = assess(bytes.as_bytes());
        let request = PullRequest::new(original.clone(), "s");
        assert!(matches!(
            complete(Never.pull_source(request.clone(), CancellationToken::new())),
            Err(PullError::Validation(
                PullValidationError::UnsupportedNativeReferences
            ))
        ));
        assert!(matches!(
            result.validate_for(&request, &PullLimits::default(), &CancellationToken::new()),
            Err(PullValidationError::UnsupportedNativeReferences)
        ));
        assert_eq!(original.as_bytes(), bytes.as_bytes());
    }
    let original = assess(br#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"kind":"fixture","data":{"$ref":"urn:source"}}}}"#);
    let request = PullRequest::new(original.clone(), "s");
    let (_, unchanged) = complete(Provider(result).pull_source(request, CancellationToken::new()))
        .unwrap()
        .into_pulled()
        .unwrap();
    assert_eq!(unchanged.as_bytes().as_ptr(), original.as_bytes().as_ptr());
}

#[test]
fn checked_additions_cannot_introduce_a_local_native_hop() {
    use openbindings_source_pull::PullValidationError;
    let input = Document::parse(
        r#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"kind":"fixture"}},"x-op":{}}"#,
    )
    .unwrap();
    let result = PullResult::from_json(JsonValue::parse(r##"{"additions":{"operations":{"new":{"$ref":"#/x-op"}},"bindings":{"b":{"operation":"new","source":"s"}}},"report":{"exhaustive":true,"added":[{"binding":"b","operation":"new"}]}}"##).unwrap()).unwrap();
    for proof in [
        input.validate().unwrap().conformant().unwrap(),
        input
            .assess_native_draft(vec![], Default::default())
            .unwrap()
            .conformant()
            .unwrap(),
    ] {
        let request = PullRequest::new(proof, "s");
        assert!(matches!(
            result.validate_for(&request, &PullLimits::default(), &CancellationToken::new()),
            Err(PullValidationError::UnsupportedNativeReferences)
        ));
    }
}
