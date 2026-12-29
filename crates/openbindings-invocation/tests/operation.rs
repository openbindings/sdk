// Run the shared provider lifecycle assertions through the inherent receiver.
async fn receive(
    input: &mut openbindings_invocation::ProviderInput,
) -> Option<openbindings::JsonValue> {
    input.next().await
}
#[path = "support/operation_cases.rs"]
mod cases;

mod kind_selection {
    use openbindings::{ConformantDocument, Document};
    use openbindings_invocation::{
        BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
        DefaultOperationInvoker, InvocationError, OperationRequest, OutputEvent, ProviderIo,
    };
    use std::{
        cell::RefCell,
        future::{Ready, ready},
    };

    fn document() -> ConformantDocument {
        Document::parse(r#"{
            "openbindings":"0.2.0","operations":{"run":{"aliases":["act"]}},
            "sources":{"one":{"kind":"demo.x@1"},"two":{"kind":"demo.x@1"},"three":{"kind":"demo.x@2"}},
            "bindings":{"A":{"operation":"run","source":"one"},
                        "K":{"operation":"run","source":"two"},
                        "B":{"operation":"run","source":"three"}}
        }"#).unwrap().validate().unwrap().conformant().unwrap()
    }

    const X: &str = "demo.x@1";
    const Y: &str = "demo.x@2";

    #[derive(Default)]
    struct Probe {
        enabled: RefCell<Vec<&'static str>>,
        queries: RefCell<Vec<String>>,
        inspections: RefCell<Vec<String>>,
        starts: RefCell<Vec<String>>,
    }
    impl CanActOnKind for Probe {
        fn can_act_on(&self, kind: &str) -> bool {
            let mut queries = self.queries.borrow_mut();
            // A second query for this kind would see the opposite availability.
            let repeated = queries.iter().any(|k| k == kind);
            queries.push(kind.to_owned());
            self.enabled.borrow().contains(&kind) != repeated
        }
    }
    impl BindingInvoker for Probe {
        type Invoke<'a> = Ready<Result<(), InvocationError>>;
        type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
        fn handle_invoke<'a>(
            &'a self,
            request: BindingRequest,
            _: ProviderIo,
            _: CancellationToken,
        ) -> Self::Invoke<'a> {
            self.starts.borrow_mut().push(request.binding);
            ready(Ok(()))
        }
        fn handle_preflight<'a>(
            &'a self,
            request: BindingRequest,
            _: CancellationToken,
        ) -> Self::Preflight<'a> {
            self.inspections.borrow_mut().push(request.binding);
            ready(Ok(None))
        }
    }

    #[tokio::test]
    async fn automatic_selection_keeps_siblings_together_and_rechecks_on_invoke() {
        let provider = Probe::default();
        let client = DefaultOperationInvoker::new(&provider);
        let request = OperationRequest::operation(document(), "act");

        provider.enabled.replace(vec![X]);
        let error = client
            .preflight(request.clone(), CancellationToken::new())
            .unwrap()
            .await
            .unwrap_err();
        assert_eq!(error.code(), "ERR_BINDING_SELECTION_REQUIRED");
        assert_eq!(error.data().unwrap().text(), r#"{"candidates":["A","K"]}"#);
        assert_eq!(provider.queries.take(), [X, Y]);
        assert!(provider.inspections.borrow().is_empty());

        provider.enabled.replace(vec![Y]);
        let answer = client
            .preflight(request.clone(), CancellationToken::new())
            .unwrap()
            .await
            .unwrap();
        assert_eq!(answer.binding, "B");
        assert!(answer.challenge.is_none());
        assert_eq!(provider.queries.take(), [X, Y]);
        assert_eq!(provider.inspections.take(), ["B"]);
        assert!(provider.starts.borrow().is_empty());

        provider.enabled.replace(vec![]);
        let (mut input, mut output) = client
            .invoke(request, CancellationToken::new())
            .unwrap()
            .split();
        input.close();
        let frame = output.next_frame().await.unwrap();
        assert!(frame.binding.is_none());
        assert!(matches!(frame.event,OutputEvent::Error(e) if e.code()=="ERR_BINDING_NOT_FOUND"));
        assert!(output.next_frame().await.is_none());
        assert!(provider.starts.borrow().is_empty());
        assert!(provider.inspections.borrow().is_empty());
        assert_eq!(provider.queries.take(), [X, Y]);
    }

    #[tokio::test]
    async fn ordered_selection_does_not_retry_a_kind_at_another_binding() {
        let provider = Probe::default();
        let client = DefaultOperationInvoker::new(&provider);
        let doc = document();
        let ordered = |names: &[&str]| {
            OperationRequest::selection(
                doc.clone(),
                "act",
                names.iter().map(|k| (*k).to_owned()).collect(),
            )
        };
        for (request, enabled, queries, winner) in [
            (ordered(&["A", "A", "K", "B"]), vec![Y], vec![X, Y], "B"),
            (ordered(&["K", "A", "B"]), vec![X, Y], vec![X], "K"),
            (ordered(&["B", "K", "A"]), vec![X, Y], vec![Y], "B"),
            (
                OperationRequest::binding(doc.clone(), "K"),
                vec![],
                vec![],
                "K",
            ),
        ] {
            provider.enabled.replace(enabled);
            let (mut input, mut output) = client
                .invoke(request, CancellationToken::new())
                .unwrap()
                .split();
            input.close();
            assert!(provider.starts.borrow().is_empty());
            let frame = output.next_frame().await.unwrap();
            assert_eq!(frame.binding.as_deref(), Some(winner));
            assert!(matches!(frame.event, OutputEvent::Complete));
            assert!(output.next_frame().await.is_none());
            assert_eq!(provider.starts.take(), [winner]);
            assert!(provider.inspections.borrow().is_empty());
            assert_eq!(provider.queries.take(), queries);
        }
    }
}
