use openbindings::{Document, JsonValue};
use openbindings_source_pull::*;
use std::{
    cell::{Cell, RefCell},
    future::{Future, Ready, ready},
    pin::Pin,
    rc::Rc,
    task::{Context as TaskContext, Poll, Waker},
};

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn request() -> PullRequest {
    PullRequest::new(
        Document::parse(
            r#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"kind":"example@1"}}}"#,
        )
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap(),
        "s",
    )
}
fn result() -> PullResult {
    PullResult::from_json(json(
        r#"{"additions":{},"report":{"exhaustive":true,"added":[]}}"#,
    ))
    .unwrap()
}
fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut TaskContext::from_waker(Waker::noop()))
}
fn complete<F: Future>(future: F) -> F::Output {
    match poll(Box::pin(future).as_mut()) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("expected ready"),
    }
}

enum Reply {
    Result,
    Challenge,
    Operational(Rc<str>),
    Cancelled,
}
struct Provider {
    calls: Cell<usize>,
    seen: RefCell<Option<PullRequest>>,
    child: RefCell<Option<CancellationToken>>,
    reply: Reply,
}
impl Provider {
    fn new(reply: Reply) -> Self {
        Self {
            calls: Cell::new(0),
            seen: RefCell::new(None),
            child: RefCell::new(None),
            reply,
        }
    }
}
impl SourcePuller for Provider {
    type Error = Rc<str>;
    type Pull<'a> = Ready<Result<PullOutcome, PullFailure<Self::Error>>>;
    fn handle_pull_source(
        &self,
        request: PullRequest,
        control: CancellationToken,
    ) -> Self::Pull<'_> {
        self.calls.set(self.calls.get() + 1);
        *self.seen.borrow_mut() = Some(request);
        *self.child.borrow_mut() = Some(control);
        ready(match &self.reply {
            Reply::Result => Ok(PullOutcome::Pulled(result())),
            Reply::Challenge => {
                let challenge = ContextChallenge::try_from(json(
                    r#"{"message":"supply context","schema":{"type":"object","x-exact":9007199254740993}}"#,
                )).unwrap();
                Ok(PullOutcome::Challenge(
                    ContextChallengeResult::new(challenge).unwrap(),
                ))
            }
            Reply::Operational(error) => Err(PullFailure::Operational(error.clone())),
            Reply::Cancelled => Err(PullFailure::Cancelled),
        })
    }
}

#[test]
fn dispatch_is_lazy_and_preconditions_do_not_construct_provider_work() {
    let provider = Provider::new(Reply::Result);
    let client = &provider;
    let pending = client.pull_source(request(), CancellationToken::new());
    assert_eq!(provider.calls.get(), 0);
    drop(pending);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        complete(client.pull_source(request(), cancelled)),
        Err(PullError::Cancelled)
    ));
    let missing = PullRequest::new(request().interface().clone(), "missing");
    assert!(matches!(
        complete(client.pull_source(missing, CancellationToken::new())),
        Err(PullError::Validation(PullValidationError::MissingSource))
    ));
    let client = &provider;
    let mut client_limits = PullLimits::default();
    client_limits.max_request_bytes = 0;
    assert!(matches!(
        complete(client.pull_source_with_limits(
            request(),
            CancellationToken::new(),
            client_limits
        )),
        Err(PullError::Validation(PullValidationError::LimitExceeded(
            "request-bytes"
        )))
    ));
    assert_eq!(provider.calls.get(), 0);
}

#[test]
fn original_owner_context_and_native_local_errors_are_preserved_without_retry() {
    let provider = Rc::new(Provider::new(Reply::Result));
    let client = provider.clone();
    let context = Context::try_from(json(
        r#"{"token":9007199254740993,"opaque":"\ud800","same":1}"#,
    ))
    .unwrap();
    let supplied = request()
        .with_context(context.clone())
        .with_key_prefix("billing_")
        .unwrap();
    let original = supplied.interface().as_bytes().to_vec();
    let external = CancellationToken::new();
    complete(client.pull_source(supplied, external.clone())).unwrap();
    let seen = provider.seen.borrow();
    let seen = seen.as_ref().unwrap();
    assert_eq!(seen.interface().as_bytes(), original);
    assert_eq!(
        seen.key_prefix().unwrap().as_str().as_deref(),
        Some("billing_")
    );
    assert_eq!(
        seen.context().unwrap().value().value().text(),
        context.value().value().text()
    );
    assert!(seen.interface().value().get("context").is_none());
    assert!(provider.child.borrow().as_ref().unwrap().is_cancelled());
    assert!(!external.is_cancelled());
    assert_eq!(provider.calls.get(), 1);
    let native: Rc<str> = Rc::from("native transport detail");
    let provider = Provider::new(Reply::Operational(native.clone()));
    let client = &provider;
    let mut client_limits = PullLimits::default();
    client_limits.max_response_bytes = 0;
    let error = complete(client.pull_source_with_limits(
        request(),
        CancellationToken::new(),
        client_limits,
    ))
    .unwrap_err();
    let PullError::Provider(PullFailure::Operational(returned)) = error else {
        panic!("native failure")
    };
    assert_eq!(returned.as_ref(), native.as_ref());
    assert_eq!(provider.calls.get(), 1);
}

#[test]
fn a_prefix_keeps_its_exact_string_until_the_puller_interprets_it() {
    let original = request();
    let parse = |prefix| {
        let interface = original.interface().value().text();
        PullRequest::from_json(&json(&format!(
            r#"{{"interface":{interface},"source":"s","keyPrefix":{prefix}}}"#
        )))
    };
    let supplied = parse(r#""\ud800""#).unwrap();
    let provider = Provider::new(Reply::Result);
    complete(provider.pull_source(supplied, CancellationToken::new())).unwrap();
    let seen = provider.seen.borrow();
    let prefix = seen.as_ref().unwrap().key_prefix().unwrap();
    assert_eq!(prefix.utf16_units().collect::<Vec<_>>(), [0xd800]);
    assert_eq!(prefix.json().text(), r#""\ud800""#);
    for (value, kind) in [
        (r#""""#, CarrierErrorKind::EmptyString("keyPrefix")),
        ("null", CarrierErrorKind::FieldType("keyPrefix")),
    ] {
        let RequestError::Shape(error) = parse(value).unwrap_err() else {
            panic!("prefix shape");
        };
        assert_eq!(error.kind(), kind);
        assert_eq!(error.pointer().unwrap().as_str(), Some("/keyPrefix"));
    }
}

#[test]
fn challenges_are_exact_bounded_and_never_automatically_satisfied() {
    let provider = Provider::new(Reply::Challenge);
    let client = &provider;
    let answer = complete(client.pull_source(request(), CancellationToken::new())).unwrap();
    let PullOutcome::Challenge(challenge) = answer else {
        panic!("challenge")
    };
    assert_eq!(
        challenge
            .challenge()
            .schema()
            .value()
            .get("x-exact")
            .unwrap()
            .number_text(),
        Some("9007199254740993")
    );
    assert_eq!(provider.calls.get(), 1);
    let client = &provider;
    let mut client_limits = PullLimits::default();
    client_limits.max_response_bytes = 0;
    assert!(matches!(
        complete(client.pull_source_with_limits(
            request(),
            CancellationToken::new(),
            client_limits
        )),
        Err(PullError::Validation(PullValidationError::LimitExceeded(
            "response-bytes"
        )))
    ));
    assert_eq!(provider.calls.get(), 2);
    let provider = Provider::new(Reply::Cancelled);
    assert!(matches!(
        complete((provider).pull_source(request(), CancellationToken::new())),
        Err(PullError::Cancelled)
    ));
}

struct PendingProvider {
    child: RefCell<Option<CancellationToken>>,
    dropped_cancelled: Cell<bool>,
    external: Option<CancellationToken>,
    ready: bool,
}
struct Pending<'a>(&'a PendingProvider);
impl Future for Pending<'_> {
    type Output = Result<PullOutcome, PullFailure<()>>;
    fn poll(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<Self::Output> {
        if self.0.ready {
            Poll::Ready(Ok(PullOutcome::Pulled(result())))
        } else {
            Poll::Pending
        }
    }
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0
            .dropped_cancelled
            .set(self.0.child.borrow().as_ref().unwrap().is_cancelled());
        if let Some(external) = &self.0.external {
            external.cancel();
        }
    }
}
impl SourcePuller for PendingProvider {
    type Error = ();
    type Pull<'a> = Pending<'a>;
    fn handle_pull_source(&self, _: PullRequest, control: CancellationToken) -> Self::Pull<'_> {
        *self.child.borrow_mut() = Some(control);
        Pending(self)
    }
}
#[test]
fn pending_drop_and_ready_destructor_cancellation_preserve_cleanup_order() {
    for ready in [false, true] {
        let external = CancellationToken::new();
        let provider = PendingProvider {
            child: RefCell::new(None),
            dropped_cancelled: Cell::new(false),
            external: ready.then(|| external.clone()),
            ready,
        };
        let client = &provider;
        let mut work = Box::pin(client.pull_source(request(), external.clone()));
        if ready {
            assert!(matches!(
                poll(work.as_mut()),
                Poll::Ready(Err(PullError::Cancelled))
            ));
        } else {
            assert!(poll(work.as_mut()).is_pending());
        }
        drop(work);
        assert!(provider.dropped_cancelled.get());
        assert_eq!(external.is_cancelled(), ready);
    }
}

#[test]
fn send_futures_can_borrow_non_static_providers_in_each_ownership_form() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Borrowed<'env>(&'env AtomicUsize);
    impl SourcePuller for Borrowed<'_> {
        type Error = ();
        type Pull<'a>
            =
            Pin<Box<dyn Future<Output = Result<PullOutcome, PullFailure<Self::Error>>> + Send + 'a>>
        where
            Self: 'a;
        fn handle_pull_source(&self, _: PullRequest, _: CancellationToken) -> Self::Pull<'_> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(PullOutcome::Pulled(result()))
            })
        }
    }
    fn drive<'a, P: SourcePuller + Sync + 'a>(client: &'a P)
    where
        P::Pull<'a>: Send,
    {
        fn send<T: Send>(_: &T) {}
        let mut future = Box::pin(client.pull_source(request(), CancellationToken::new()));
        send(&future);
        assert!(matches!(poll(future.as_mut()), Poll::Ready(Ok(_))));
    }
    let calls = AtomicUsize::new(0);
    let provider = Borrowed(&calls);
    drive(&&provider);
    drive(&Borrowed(&calls));
    drive(&Box::new(Borrowed(&calls)));
    drive(&Arc::new(Borrowed(&calls)));
    assert_eq!(calls.load(Ordering::Relaxed), 4);
}

#[test]
fn pull_display_and_sources_retain_native_and_validation_causes() {
    use std::error::Error;
    let error = PullError::Provider(PullFailure::Operational(std::io::Error::other(
        "connection reset",
    )));
    assert_eq!(error.to_string(), "source pull provider failed");
    assert_eq!(format!("{error:?}"), "Provider(Operational { .. })");
    let provider = error.source().unwrap();
    assert!(
        provider
            .downcast_ref::<PullFailure<std::io::Error>>()
            .is_some()
    );
    assert!(
        provider
            .source()
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .is_some()
    );
    let validation = PullError::<std::io::Error>::Validation(PullValidationError::MissingSource);
    assert!(
        validation
            .source()
            .unwrap()
            .downcast_ref::<PullValidationError>()
            .is_some()
    );
    assert_eq!(validation.to_string(), "source pull validation failed");
    assert_eq!(
        validation.source().unwrap().to_string(),
        "source-pull validation requires the selected source"
    );
    assert!(PullError::<std::io::Error>::Cancelled.source().is_none());
    assert!(PullFailure::<std::io::Error>::Cancelled.source().is_none());
    assert_eq!(
        PullFailure::<std::io::Error>::Cancelled.to_string(),
        "source pulling was cancelled"
    );
}
