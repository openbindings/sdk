//! Public API only. A cancellation wake is allowed to drive a different, pending preflight.
use openbindings::Document;
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, CanActOnKind, CancellationToken,
    ContextChallenge, DefaultOperationInvoker, InvocationError, OperationRequest, ProviderIo,
};
use std::{
    future::{Future, Ready},
    pin::{Pin, pin},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    task::{Context, Poll, Wake, Waker},
};

#[derive(Default)]
struct Observed {
    started: AtomicUsize,
    resumed: AtomicUsize,
    local: [Mutex<Option<CancellationToken>>; 2],
}
struct Advisor(usize, Arc<Observed>, CancellationToken);
impl CanActOnKind for Advisor {
    fn can_act_on(&self, _: &str) -> bool {
        panic!("explicit binding")
    }
}
impl BindingInvoker for Advisor {
    type Invoke<'a> = Ready<Result<(), InvocationError>>;
    type Preflight<'a> = Pin<
        Box<dyn Future<Output = Result<Option<ContextChallenge>, InvocationError>> + Send + 'a>,
    >;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        _: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        panic!("advisory checks must not dispatch")
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        local: CancellationToken,
    ) -> Self::Preflight<'a> {
        assert!(!local.is_cancelled());
        self.1.started.fetch_add(1, SeqCst);
        assert!(
            self.1.local[self.0]
                .lock()
                .unwrap()
                .replace(local)
                .is_none()
        );
        Box::pin(async move {
            self.2.cancelled().await;
            self.1.resumed.fetch_add(1, SeqCst);
            Ok(None)
        })
    }
}

type Action = Box<dyn FnOnce(usize) + Send>;
struct First(usize, Arc<Mutex<Option<Action>>>);
impl Wake for First {
    fn wake(self: Arc<Self>) {
        let action = self.1.lock().unwrap().take();
        if let Some(f) = action {
            f(self.0);
        }
    }
}

fn check(shared: bool, operation: bool) {
    let stop = CancellationToken::new();
    let parent = if shared {
        stop.clone()
    } else {
        CancellationToken::new()
    };
    let ledger = Arc::new(Observed::default());
    let gate = CancellationToken::new();
    let first: Arc<Mutex<Option<Action>>> = Arc::default();
    let wake = |i| Waker::from(Arc::new(First(i, first.clone())));
    // Both checks must have returned Pending. Drive the other check
    // from whichever cancellation waker the host visits first.
    let make = |i| {
        let advisor = Advisor(i, ledger.clone(), gate.clone());
        let token = parent.clone();
        let mut task = Box::pin(async move {
            let doc = Document::parse(
                r#"{
                "openbindings":"0.2.0",
                "operations":{"run":{"input":true}},
                "bindings":{"b":{"operation":"run","source":"s"}},
                "sources":{"s":{"kind":"test"}}
            }"#,
            )
            .unwrap()
            .validate()
            .unwrap()
            .conformant()
            .unwrap();
            if operation {
                DefaultOperationInvoker::new(advisor)
                    .preflight(OperationRequest::binding(doc, "b"), token)
                    .unwrap()
                    .await
                    .map(|_| ())
            } else {
                advisor
                    .preflight(BindingRequest::new(doc, "b"), token)
                    .unwrap()
                    .await
                    .map(|answer| assert!(answer.is_none()))
            }
        });
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(&wake(i)))
                .is_pending()
        );
        task
    };
    let mut tasks = [make(0), make(1)];
    let mut witness = pin!(stop.cancelled());
    assert!(
        witness
            .as_mut()
            .poll(&mut Context::from_waker(&wake(2)))
            .is_pending()
    );
    assert_eq!(ledger.started.load(SeqCst), 2);
    assert_eq!(ledger.resumed.load(SeqCst), 0);
    let state = ledger.clone();
    let trigger = stop.clone();
    let (tx, rx) = mpsc::channel();
    *first.lock().unwrap() = Some(Box::new(move |id| {
        assert!(trigger.is_cancelled());
        assert_eq!(parent.is_cancelled(), shared);
        // An unrelated witness can also be first. In that case both
        // checks are still pending and either one is a valid witness.
        let target = usize::from(id == 0);
        gate.cancel();
        assert!(
            !state.local[target]
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .is_cancelled()
        );
        let result = tasks[target]
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        let terminal = match result {
            Poll::Ready(Ok(())) => "answer".to_string(),
            Poll::Ready(Err(e)) => e.code().to_string(),
            Poll::Pending => panic!("gate was released"),
        };
        tx.send(terminal).unwrap();
    }));
    stop.cancel();
    let terminal = rx.try_recv().unwrap();
    let starts = ledger.started.load(SeqCst);
    let resumed = ledger.resumed.load(SeqCst);
    let expected = if shared {
        (2, 0, "ERR_CANCELLED")
    } else {
        (2, 1, "answer")
    };
    assert_eq!((starts, resumed, terminal.as_str()), expected);
}
#[test]
fn cancelled_binding_preflight_does_not_resume() {
    check(true, false)
}
#[test]
fn unrelated_wake_allows_binding_preflight() {
    check(false, false)
}
#[test]
fn cancelled_operation_preflight_does_not_resume() {
    check(true, true)
}
#[test]
fn unrelated_wake_allows_operation_preflight() {
    check(false, true)
}
