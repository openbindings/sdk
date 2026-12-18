//! A second fictional kind: one fixed notice, with source checking but no pull.
use kind_adapter::AdapterError;
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
    InvocationError, ProviderIo,
};
use openbindings_kind_description::{
    CheckDescription, CheckFailure, CheckResult, CheckSourceRequest, DescribeKindRequest,
    InvokeDescription, KindDescription, KindDescriptor, KindSummary, SourceChecker, SourceEntry,
};
use std::{
    future::{Future, Ready, ready},
    pin::Pin,
};

pub const KIND: &str = "example.notice@1";
pub struct Notice;
const SUPPORTS: [&str; 2] = [
    openbindings_invocation::INVOKE_BINDING,
    openbindings_kind_description::CHECK_SOURCE,
];

impl KindDescriptor for Notice {
    type Error = AdapterError;
    type List<'a> = Ready<Result<Vec<KindSummary>, Self::Error>>;
    type Describe<'a> = Ready<Result<KindDescription, Self::Error>>;
    fn handle_list_kinds(&self, _: CancellationToken) -> Self::List<'_> {
        ready(Ok(vec![
            KindSummary::builder(KIND)
                .supports(SUPPORTS)
                .build()
                .unwrap(),
        ]))
    }
    fn handle_describe_kind(
        &self,
        request: DescribeKindRequest,
        _: CancellationToken,
    ) -> Self::Describe<'_> {
        if request.kind().as_str().as_deref() != Some(KIND) {
            return ready(Err(AdapterError("unsupported kind")));
        }
        ready(Ok(KindDescription::builder(KIND, "One local notice.")
            .supports(SUPPORTS)
            .invoke(InvokeDescription::new("Returns one fixed notice.", false).unwrap())
            .check(CheckDescription::new("Checks a fixed local source.", false).unwrap())
            .build()
            .unwrap()))
    }
}
impl SourceChecker for Notice {
    type Error = AdapterError;
    type Check<'a> = Ready<Result<CheckResult, CheckFailure<Self::Error>>>;
    fn handle_check_source(
        &self,
        request: CheckSourceRequest,
        _: CancellationToken,
    ) -> Self::Check<'_> {
        if request.kind().as_str().as_deref() != Some(KIND) || request.data().is_some() {
            return ready(Err(CheckFailure::Operational(AdapterError(
                "unsupported source",
            ))));
        }
        // Context never enters the returned entry.
        ready(Ok(CheckResult::Checked(
            SourceEntry::new(KIND, None).unwrap(),
        )))
    }
}
impl CanActOnKind for Notice {
    fn can_act_on(&self, kind: &str) -> bool {
        kind == KIND
    }
}
impl BindingInvoker for Notice {
    type Invoke<'a> = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send + 'a>>;
    type Preflight<'a> = Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        mut io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(async move {
            admit(&request)?;
            io.close_input();
            io.send(JsonValue::integer(1)).await
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        request: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(admit(&request).map(|()| None))
    }
}
fn admit(request: &BindingRequest) -> Result<(), InvocationError> {
    let binding = request
        .interface
        .binding(&request.binding)
        .ok_or_else(InvocationError::binding_not_found)?;
    if binding.source().kind() != KIND
        || binding.source().data().is_some()
        || binding.data().is_some()
    {
        return Err(InvocationError::new("example.notice.invalid-data", None).unwrap());
    }
    Ok(())
}
