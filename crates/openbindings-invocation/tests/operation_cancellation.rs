//! Cancellation reaches synchronous work and never changes an earlier terminal.
use openbindings::{ConformantDocument, Document};
use openbindings_invocation::ContextChallenge;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, DefaultOperationInvoker,
    InvocationError, OperationRequest, OutputEvent, ProviderIo,
};
use std::{
    future::Future,
    pin::{Pin, pin},
    task::{Context, Poll, Waker},
};
fn doc() -> ConformantDocument {
    Document::parse(r#"{"openbindings":"0.2.0","operations":{"run":{"input":true}},"bindings":{"b":{"operation":"run","source":"s"}},"sources":{"s":{"kind":"test"}}}"#).unwrap().validate().unwrap().conformant().unwrap()
}
fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}
fn terminal(result: Poll<Option<OutputEvent>>) -> InvocationError {
    match result {
        Poll::Ready(Some(OutputEvent::Error(error))) => error,
        other => panic!("terminal required: {other:?}"),
    }
}
struct CancelThenComplete {
    external: CancellationToken,
    synchronous: bool,
}
impl CanActOnKind for CancelThenComplete {
    fn can_act_on(&self, _: &str) -> bool {
        true
    }
}
impl BindingInvoker for CancelThenComplete {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send + 'a>>;
    type Preflight<'a> = Pin<
        Box<dyn Future<Output = Result<Option<ContextChallenge>, InvocationError>> + Send + 'a>,
    >;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        _: ProviderIo,
        local: CancellationToken,
    ) -> Self::Invoke<'a> {
        if self.synchronous {
            self.external.cancel();
            assert!(local.is_cancelled());
        }
        Box::pin(async move {
            self.external.cancel();
            assert!(local.is_cancelled());
            Ok(())
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        local: CancellationToken,
    ) -> Self::Preflight<'a> {
        if self.synchronous {
            self.external.cancel();
            assert!(local.is_cancelled());
        }
        Box::pin(async move {
            self.external.cancel();
            assert!(local.is_cancelled());
            Ok(None)
        })
    }
}
fn cancellation_overrides_success(synchronous: bool, preflight: bool) {
    let external = CancellationToken::new();
    let client = DefaultOperationInvoker::new(CancelThenComplete {
        external: external.clone(),
        synchronous,
    });
    if preflight {
        let future = client
            .preflight(OperationRequest::binding(doc(), "b"), external.clone())
            .unwrap();
        assert!(
            matches!(poll(pin!(future)),Poll::Ready(Err(error)) if error.code()=="ERR_CANCELLED")
        );
    } else {
        let call = client
            .invoke(OperationRequest::binding(doc(), "b"), external.clone())
            .unwrap();
        let (mut input, mut output) = call.split();
        input.close();
        assert_eq!(terminal(poll(pin!(output.next()))).code(), "ERR_CANCELLED");
    }
    assert!(external.is_cancelled());
}
#[test]
fn cancellation_during_poll_overrides_ready_provider_success() {
    cancellation_overrides_success(false, false);
}
#[test]
fn cancellation_during_poll_overrides_ready_preflight_success() {
    cancellation_overrides_success(false, true);
}
#[test]
fn synchronous_provider_and_preflight_start_observe_relay() {
    cancellation_overrides_success(true, false);
    cancellation_overrides_success(true, true);
}

#[test]
fn an_unstarted_operation_retains_the_selected_key_after_external_cancellation() {
    for before in [true, false] {
        let external = CancellationToken::new();
        let on_start = CancellationToken::new();
        let client = DefaultOperationInvoker::new(CancelThenComplete {
            external: on_start.clone(),
            synchronous: false,
        });
        if before {
            external.cancel();
        }
        let call = client
            .invoke(OperationRequest::binding(doc(), "b"), external.clone())
            .unwrap();
        if !before {
            external.cancel();
        }
        let (input, mut output) = call.split();
        assert!(input.is_closed());
        assert_eq!(output.control().undelivered_inputs(), Some(0));
        let Poll::Ready(Some(frame)) = poll(pin!(output.next_frame())) else {
            panic!("missing terminal");
        };
        assert_eq!(frame.binding.as_deref(), Some("b"));
        assert!(matches!(frame.event, OutputEvent::Error(e) if e.code() == "ERR_CANCELLED"));
        assert!(matches!(poll(pin!(output.next())), Poll::Ready(None)));
        assert!(!on_start.is_cancelled());
    }
}
