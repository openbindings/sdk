//! Boxed twins hold pullers of different types behind one type.
use openbindings::{Document, JsonValue};
use openbindings_source_pull::*;
use std::{
    future::{Future, Ready, ready},
    marker::PhantomData,
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

fn complete<F: Future>(future: F) -> F::Output {
    match Box::pin(future)
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("ready local provider"),
    }
}
fn send<T: Send>(_: &T) {}
fn request() -> PullRequest {
    let document = Document::parse(
        r#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"kind":"example.a"}}}"#,
    )
    .unwrap()
    .validate()
    .unwrap()
    .conformant()
    .unwrap();
    PullRequest::new(document, "s")
}

/// Fails with its own error, through a `Send` future.
struct Failing;
impl SourcePuller for Failing {
    type Error = std::io::Error;
    type Pull<'a> =
        Pin<Box<dyn Future<Output = Result<PullResult, PullFailure<Self::Error>>> + Send + 'a>>;
    fn handle_pull_source(&self, _: PullRequest, _: CancellationToken) -> Self::Pull<'_> {
        Box::pin(async { Err(PullFailure::Operational(std::io::Error::other("offline"))) })
    }
}

/// Holds `!Send` state and asks for context.
struct Asking(PhantomData<Rc<()>>);
impl SourcePuller for Asking {
    type Error = ();
    type Pull<'a> = Ready<Result<PullResult, PullFailure<()>>>;
    fn handle_pull_source(&self, _: PullRequest, _: CancellationToken) -> Self::Pull<'_> {
        let challenge = JsonValue::parse(r#"{"message":"sign in","schema":{}}"#).unwrap();
        ready(Err(PullFailure::ContextRequired(
            ContextChallenge::try_from(challenge).unwrap(),
        )))
    }
}

#[test]
fn a_send_box_maps_the_native_error_and_keeps_checked_calls_send() {
    let boxed = BoxSourcePuller::new(Failing, |error| error.to_string());
    let pull = boxed.pull_source(request(), CancellationToken::new());
    send(&pull);
    let PullError::Provider(PullFailure::Operational(error)) = complete(pull).unwrap_err() else {
        panic!("operational failure")
    };
    assert_eq!(error, "offline");
}

#[test]
fn local_boxes_hold_pullers_of_different_types_and_pass_challenges_through() {
    let pullers = [
        LocalBoxSourcePuller::new(Failing, |error| error.to_string()),
        LocalBoxSourcePuller::new(Asking(PhantomData), |()| String::new()),
    ];
    let outcomes: Vec<_> = pullers
        .iter()
        .map(
            |puller| match complete(puller.pull_source(request(), CancellationToken::new())) {
                Err(PullError::Provider(PullFailure::Operational(error))) => error,
                Err(PullError::Provider(PullFailure::ContextRequired(challenge))) => {
                    challenge.value().value().text().to_owned()
                }
                other => panic!("{:?}", other.err()),
            },
        )
        .collect();
    assert_eq!(
        outcomes,
        ["offline", r#"{"message":"sign in","schema":{}}"#]
    );
}
