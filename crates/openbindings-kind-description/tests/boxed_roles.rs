//! Boxed twins hold descriptors and checkers of different types behind one type.
use openbindings::JsonValue;
use openbindings_kind_description::*;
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
fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn check_request() -> CheckSourceRequest {
    CheckSourceRequest::from_json(json(r#"{"kind":"example.a"}"#)).unwrap()
}

/// A native error the host maps into its own.
#[derive(Debug, PartialEq)]
struct Native(&'static str);

/// Describes `example.a` with `Send` futures; its checker rejects every source.
struct Described;
type Work<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;
impl KindDescriptor for Described {
    type Error = Native;
    type List<'a> = Work<'a, Vec<KindSummary>, Native>;
    type Describe<'a> = Work<'a, KindDescription, Native>;
    fn handle_list_kinds(&self, _: CancellationToken) -> Self::List<'_> {
        Box::pin(async {
            Ok(vec![
                KindSummary::from_json(json(r#"{"kind":"example.a","supports":[]}"#)).unwrap(),
            ])
        })
    }
    fn handle_describe_kind(
        &self,
        _: DescribeKindRequest,
        _: CancellationToken,
    ) -> Self::Describe<'_> {
        Box::pin(async { Err(Native("describe")) })
    }
}
impl SourceChecker for Described {
    type Error = Native;
    type Check<'a> = Work<'a, CheckResult, CheckFailure<Native>>;
    fn handle_check_source(&self, _: CheckSourceRequest, _: CancellationToken) -> Self::Check<'_> {
        Box::pin(async {
            Ok(CheckResult::Rejected(
                CheckRejection::from_json(json(
                    r#"{"rejection":{"code":"bad","message":"refused"}}"#,
                ))
                .unwrap(),
            ))
        })
    }
}

/// Holds `!Send` state; its checker fails with a native error.
struct Local(PhantomData<Rc<()>>);
impl SourceChecker for Local {
    type Error = &'static str;
    type Check<'a> = Ready<Result<CheckResult, CheckFailure<&'static str>>>;
    fn handle_check_source(&self, _: CheckSourceRequest, _: CancellationToken) -> Self::Check<'_> {
        ready(Err(CheckFailure::Operational("unreachable")))
    }
}

#[test]
fn a_send_box_forwards_both_hooks_and_maps_only_the_native_error() {
    let boxed = BoxKindDescriptor::new(Described, |Native(why)| format!("mapped {why}"));
    let list = boxed.list_kinds(CancellationToken::new());
    send(&list);
    let listed = complete(list).unwrap();
    assert_eq!(listed[0].kind().as_str().as_deref(), Some("example.a"));
    let describe = boxed.describe_kind(
        DescribeKindRequest::new("example.a").unwrap(),
        CancellationToken::new(),
    );
    send(&describe);
    let KindError::Provider(error) = complete(describe).unwrap_err() else {
        panic!("provider error")
    };
    assert_eq!(error, "mapped describe");
    let checker = BoxSourceChecker::new(Described, std::convert::identity);
    let check = checker.check_source(check_request(), CancellationToken::new());
    send(&check);
    let CheckResult::Rejected(rejection) = complete(check).unwrap() else {
        panic!("rejection")
    };
    assert_eq!(rejection.code().as_str().as_deref(), Some("bad"));
}

#[test]
fn local_boxes_hold_checkers_of_different_types_under_one_error() {
    let checkers: [LocalBoxSourceChecker<String>; 2] = [
        LocalBoxSourceChecker::new(Described, |Native(why)| why.into()),
        LocalBoxSourceChecker::new(Local(PhantomData), String::from),
    ];
    let failures: Vec<_> = checkers
        .iter()
        .map(|checker| complete(checker.check_source(check_request(), CancellationToken::new())))
        .map(|result| match result {
            Ok(CheckResult::Rejected(_)) => "rejected".to_owned(),
            Err(KindError::Provider(CheckFailure::Operational(error))) => error,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(failures, ["rejected", "unreachable"]);
}
