//! Independent review witnesses for driver cancellation and value ownership.
#[cfg(test)]
mod tests {
    use openbindings::{ConformantDocument, Document, JsonValue};
    use openbindings_invocation::{
        BindingInvoker, BindingInvokerExt, BindingRequest, CanActOnKind, CancellationToken,
        ContextChallenge, DefaultOperationInvoker, InvocationError, OperationRequest, OutputEvent,
        ProviderInput, ProviderIo, ProviderOutput,
    };
    use std::{
        future::{Future, pending},
        pin::{Pin, pin},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll, Waker},
    };
    fn j(t: &str) -> JsonValue {
        JsonValue::parse(t).unwrap()
    }
    fn doc(body: &str) -> ConformantDocument {
        Document::parse(format!(r#"{{"openbindings":"0.2.0","operations":{{"op":{body}}},"sources":{{"s":{{"kind":"review"}}}},"bindings":{{"b":{{"operation":"op","source":"s"}}}}}}"#)).unwrap().validate().unwrap().conformant().unwrap()
    }
    fn poll<F: Future>(f: Pin<&mut F>) -> Poll<F::Output> {
        f.poll(&mut Context::from_waker(Waker::noop()))
    }
    #[derive(Clone, Copy)]
    enum Mode {
        PublishOutput,
        PublishInput,
        Park,
    }
    struct P {
        mode: Mode,
        writer: Arc<Mutex<Option<ProviderOutput>>>,
        reader: Arc<Mutex<Option<ProviderInput>>>,
        calls: Arc<AtomicUsize>,
        advisory_control: Arc<Mutex<Option<CancellationToken>>>,
        advisory_cancelled_on_drop: Arc<Mutex<Option<bool>>>,
    }
    impl P {
        fn new(mode: Mode) -> Self {
            Self {
                mode,
                writer: Arc::default(),
                reader: Arc::default(),
                calls: Arc::default(),
                advisory_control: Arc::default(),
                advisory_cancelled_on_drop: Arc::default(),
            }
        }
    }
    impl CanActOnKind for P {
        fn can_act_on(&self, _: &str) -> bool {
            true
        }
    }
    impl BindingInvoker for P {
        type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send + 'a>>;
        type Preflight<'a> = Pin<
            Box<dyn Future<Output = Result<Option<ContextChallenge>, InvocationError>> + Send + 'a>,
        >;
        fn handle_invoke<'a>(
            &'a self,
            _: BindingRequest,
            io: ProviderIo,
            _: CancellationToken,
        ) -> Self::Invoke<'a> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                match self.mode {
                    Mode::PublishOutput => {
                        let (reader, writer) = io.split();
                        *self.writer.lock().unwrap() = Some(writer);
                        let _hold = reader;
                        pending().await
                    }
                    Mode::PublishInput => {
                        let (reader, writer) = io.split();
                        *self.reader.lock().unwrap() = Some(reader);
                        let _hold = writer;
                        pending().await
                    }
                    Mode::Park => pending().await,
                }
            })
        }
        fn handle_preflight<'a>(
            &'a self,
            _: BindingRequest,
            control: CancellationToken,
        ) -> Self::Preflight<'a> {
            *self.advisory_control.lock().unwrap() = Some(control.clone());
            Box::pin(PendingPreflight {
                control,
                cancelled_on_drop: self.advisory_cancelled_on_drop.clone(),
            })
        }
    }
    struct PendingPreflight {
        control: CancellationToken,
        cancelled_on_drop: Arc<Mutex<Option<bool>>>,
    }
    impl Future for PendingPreflight {
        type Output = Result<Option<ContextChallenge>, InvocationError>;
        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Pending
        }
    }
    impl Drop for PendingPreflight {
        fn drop(&mut self) {
            *self.cancelled_on_drop.lock().unwrap() = Some(self.control.is_cancelled());
        }
    }
    fn error(p: Poll<Option<OutputEvent>>) -> String {
        let Poll::Ready(Some(OutputEvent::Error(e))) = p else {
            panic!("expected error, got {p:?}")
        };
        e.code().into()
    }
    #[test]
    fn external_cancellation_preserves_committed_prefix_and_stops_blocked_send() {
        let p = P::new(Mode::PublishOutput);
        let external = CancellationToken::new();
        let client = DefaultOperationInvoker::new(&p);
        let (_input, mut output) = client
            .invoke(
                OperationRequest::binding(doc(r#"{"output":true}"#), "b"),
                external.clone(),
            )
            .unwrap()
            .split();
        assert!(poll(pin!(output.next())).is_pending());
        let mut writer = p.writer.lock().unwrap().take().unwrap();
        let capacity = openbindings_invocation::InvocationLimits::default().output_capacity;
        for _ in 0..capacity {
            assert!(matches!(
                poll(pin!(writer.send(j("1")))),
                Poll::Ready(Ok(()))
            ))
        }
        let mut send = pin!(writer.send(j("42")));
        assert!(poll(send.as_mut()).is_pending());
        external.cancel();
        let completion = poll(send.as_mut());
        assert!(
            !matches!(completion, Poll::Ready(Ok(()))),
            "output committed after external cancellation returned: {completion:?}"
        );
        for _ in 0..capacity {
            assert!(
                matches!(poll(pin!(output.next())),Poll::Ready(Some(OutputEvent::Output(v))) if v.text()=="1")
            );
        }
        assert_eq!(error(poll(pin!(output.next()))), "ERR_CANCELLED");
    }
    #[test]
    fn external_cancellation_withholds_independent_acknowledged_input_before_delivery() {
        let p = P::new(Mode::PublishInput);
        let external = CancellationToken::new();
        let client = DefaultOperationInvoker::new(&p);
        let (mut input, mut output) = client
            .invoke(
                OperationRequest::binding(doc(r#"{"input":true}"#), "b"),
                external.clone(),
            )
            .unwrap()
            .split();
        assert!(poll(pin!(output.next())).is_pending());
        assert!(poll(pin!(input.send(j("42")))).is_ready());
        assert!(poll(pin!(output.next())).is_pending());
        external.cancel();
        {
            let mut guard = p.reader.lock().unwrap();
            let completion = poll(pin!(guard.as_mut().unwrap().next()));
            assert!(
                completion.is_pending(),
                "cancelled input released or treated as EOF: {completion:?}"
            );
        }
        assert_eq!(error(poll(pin!(output.next()))), "ERR_CANCELLED");
    }
    #[test]
    fn operation_call_is_send_and_advisory_drop_cancels_provider() {
        fn send<T: Send>(_: &T) {}
        let p = P::new(Mode::Park);
        let external = CancellationToken::new();
        let client = DefaultOperationInvoker::new(&p);
        let call = client
            .invoke(
                OperationRequest::binding(doc(r#"{"input":true}"#), "b"),
                external.clone(),
            )
            .unwrap();
        send(&call);
        drop(call);
        {
            let advisory = client
                .preflight(
                    OperationRequest::binding(doc(r#"{"input":false}"#), "b"),
                    external,
                )
                .unwrap();
            send(&advisory);
            let mut advisory = pin!(advisory);
            assert!(poll(advisory.as_mut()).is_pending());
        }
        assert!(
            p.advisory_control
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .is_cancelled()
        );
        assert_eq!(*p.advisory_cancelled_on_drop.lock().unwrap(), Some(true));
    }
    #[test]
    fn binding_preflight_cancels_before_provider_cleanup() {
        let p = P::new(Mode::Park);
        let external = CancellationToken::new();
        let mut advisory = Box::pin(
            p.preflight(BindingRequest::new(doc("{}"), "b"), external.clone())
                .unwrap(),
        );
        assert!(poll(advisory.as_mut()).is_pending());
        drop(advisory);
        assert_eq!(*p.advisory_cancelled_on_drop.lock().unwrap(), Some(true));
        assert!(!external.is_cancelled());
    }
}
