//! Boxed twins hold invokers of different types behind one type.
use openbindings::{ConformantDocument, Document, JsonValue};
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, BoxBindingInvoker, CancellationToken,
    ContextChallenge, InvocationError, InvocationSupport, LocalBoxBindingInvoker, OutputEvent,
    ProviderIo,
};
use std::{
    collections::BTreeMap,
    future::{Future, Ready, ready},
    marker::PhantomData,
    pin::Pin,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

fn request(binding: &str) -> BindingRequest {
    let document: ConformantDocument = Document::parse(r#"{"openbindings":"0.2.0","operations":{"a":{}},"sources":{"a":{"kind":"example.a"},"b":{"kind":"example.b"}},"bindings":{"a":{"operation":"a","source":"a"},"b":{"operation":"a","source":"b"}}}"#).unwrap().validate().unwrap().conformant().unwrap();
    BindingRequest::new(document, binding)
}
async fn echo<P: BindingInvoker>(invoker: &P, binding: &str) -> Vec<String> {
    let call = invoker
        .invoke(request(binding), CancellationToken::new())
        .unwrap();
    let (mut input, mut output) = call.split();
    input.send(JsonValue::integer(7)).await.unwrap();
    input.close();
    let mut seen = Vec::new();
    while let Some(event) = output.next().await {
        match event {
            OutputEvent::Output(value) => seen.push(value.text().to_owned()),
            OutputEvent::Complete => seen.push("complete".into()),
            OutputEvent::Error(error) => panic!("{error}"),
            _ => (),
        }
    }
    seen
}

/// Echoes each value with `Send` futures, counting hook calls.
struct Echo(Arc<AtomicUsize>);
impl BindingInvoker for Echo {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        mut io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            while let Some(value) = io.next().await {
                io.send(value).await?;
            }
            Ok(())
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        self.0.fetch_add(1, Ordering::Relaxed);
        ready(Ok(None))
    }
}
impl InvocationSupport for Echo {
    fn can_invoke(&self, kind: &str) -> bool {
        kind == "example.a"
    }
}

/// Holds `!Send` state and answers with no value.
struct Silent(PhantomData<Rc<()>>);
impl BindingInvoker for Silent {
    type Invoke<'a> = Ready<Result<(), InvocationError>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        _: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        ready(Ok(()))
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(Err(InvocationError::refused()))
    }
}
impl InvocationSupport for Silent {
    fn can_invoke(&self, kind: &str) -> bool {
        kind == "example.b"
    }
}

fn send<T: Send>(_: &T) {}

#[tokio::test]
async fn a_send_box_forwards_hooks_and_routing_and_keeps_checked_calls_send() {
    let calls = Arc::new(AtomicUsize::new(0));
    let boxed = Arc::new(BoxBindingInvoker::new(Echo(calls.clone())));
    assert!(boxed.can_invoke("example.a") && !boxed.can_invoke("example.b"));
    let call = boxed
        .invoke(request("a"), CancellationToken::new())
        .unwrap();
    send(&call);
    drop(call);
    let preflight = boxed
        .preflight(request("a"), CancellationToken::new())
        .unwrap();
    send(&preflight);
    assert!(preflight.await.unwrap().is_none());
    assert_eq!(echo(&boxed, "a").await, ["7", "complete"]);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn local_boxes_hold_invokers_of_different_types_in_one_map() {
    let calls = Arc::new(AtomicUsize::new(0));
    let invokers = BTreeMap::from([
        ("example.a", LocalBoxBindingInvoker::new(Echo(calls))),
        (
            "example.b",
            LocalBoxBindingInvoker::new(Silent(PhantomData)),
        ),
    ]);
    assert!(
        invokers
            .iter()
            .all(|(kind, invoker)| invoker.can_invoke(kind))
    );
    assert_eq!(echo(&invokers["example.a"], "a").await, ["7", "complete"]);
    assert_eq!(echo(&invokers["example.b"], "b").await, ["complete"]);
    let refused = invokers["example.b"]
        .preflight(request("b"), CancellationToken::new())
        .unwrap()
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "ERR_REFUSED");
}
