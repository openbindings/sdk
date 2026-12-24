//! Binding interpretation: what one binding of a conformant OBI denotes under the
//! prototype kind. [`GrpcBinding::resolve`] depends on no host, runtime or invocation
//! pattern. [`GrpcBinding::resolve_reflecting`] is the opt-in path that may dial,
//! and only for a location-only source; it shares every step here except where the
//! descriptor set comes from. [`GrpcBinding::attempt`] is that path and the bound
//! call's authorization as one attempt under one deadline.
use openbindings::{Binding, JsonKind, JsonMember, JsonRef, JsonValue};
use prost_reflect::{DescriptorPool, MethodDescriptor};
use tokio::time::Instant;
use tonic::codegen::http::uri::PathAndQuery;

use crate::{
    PROTOTYPE_KIND,
    adapt::{self, Adaptation},
    address::DialAddress,
    budget::Budget,
    call::{self, Interaction},
    descriptor,
    error::{Refusal, ResolveError},
    host::{self, Grant},
    lookup::{self, Lookup},
    reflect::Reflection,
};

const LOCATION_ONLY: &str = "a location-only source on the synchronous path; its schema comes from \
     Server Reflection, which only GrpcBinding::resolve_reflecting opts into";

/// The interaction shape the method descriptor declares (GRPC-P-04). The operation
/// carries no cardinality; this is read from the schema alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// One request message, one response message.
    Unary,
    /// One request message, a stream of response messages.
    ServerStreaming,
    /// A stream of request messages closed by the caller, one response message.
    ClientStreaming,
    /// Full-duplex request and response streams.
    Bidirectional,
}

impl Shape {
    pub(crate) fn of(method: &MethodDescriptor) -> Self {
        match (method.is_client_streaming(), method.is_server_streaming()) {
            (false, false) => Self::Unary,
            (false, true) => Self::ServerStreaming,
            (true, false) => Self::ClientStreaming,
            (true, true) => Self::Bidirectional,
        }
    }
}

/// One resolved binding: its dial address and the RPC method its selector names.
#[derive(Clone, Debug)]
pub struct GrpcBinding {
    key: String,
    location: DialAddress,
    pub(crate) method: MethodDescriptor,
    pub(crate) shape: Shape,
    pub(crate) path: PathAndQuery,
    adaptation: Adaptation,
    /// For a schema that came by Server Reflection.
    pub(crate) reflected: Option<Reflected>,
}

/// Where a reflected schema came from.
#[derive(Clone, Debug)]
pub(crate) struct Reflected {
    /// The identity of the grant whose context fetched it.
    context: u64,
    /// What a request message and a response message may still need, if they can need
    /// anything.
    pub(crate) request: Option<Lookup>,
    pub(crate) response: Option<Lookup>,
}

impl GrpcBinding {
    /// Interpret `binding` and its source. Every refusal here precedes any dispatch.
    /// Nothing is dialed: a location-only source is not covered on this path.
    pub fn resolve(binding: &Binding) -> Result<Self, ResolveError> {
        let data = source_data(binding)?;
        let (location, content) = source_parts(&data)?;
        let content = content.ok_or(ResolveError::NotCovered(LOCATION_ONLY))?;
        embedded(binding, location, content)
    }

    /// Opt-in resolution that may use Server Reflection (GRPC-P-01).
    ///
    /// With `content` present this is [`Self::resolve`]: reflection is never consulted, and
    /// of `grant` only the evaluator is read, for the binding's expressions. With `content`
    /// absent, this call decides everything before any stream is opened, and refuses without
    /// dialing: the selector grammar, the expressions,
    /// the grant's separate reflection consent ([`Grant::authorize_reflection`])
    /// and its coverage of the grant's metadata, never plaintext over `grpcs://`, and the
    /// transport and destination decision [`Self::authorize`] makes for the call. The
    /// returned future then reflects, within the grant's deadline counted from its
    /// first poll, and binds the schema exactly as `resolve` binds embedded content.
    /// Dropping the future cancels reflection.
    ///
    /// When a message of a call then names a type or an extension that the schema lacks,
    /// the server is asked for that too, under the same grant and within the call's
    /// deadline (GRPC-P-17).
    ///
    /// A reflected binding authorizes only under `grant` or a clone of it. The future
    /// borrows neither argument, so it can be spawned.
    pub fn resolve_reflecting(
        binding: &Binding,
        grant: &Grant,
    ) -> impl Future<Output = Result<Self, ResolveError>> + Send + use<> {
        Self::reflecting(binding, grant, None)
    }

    /// [`Self::resolve_reflecting`], within `deadline` instead of the grant's. With
    /// [`Self::authorize_until`], one instant bounds an invocation whose host does the two
    /// separately (GRPC-P-58).
    pub fn resolve_reflecting_until(
        binding: &Binding,
        grant: &Grant,
        deadline: Instant,
    ) -> impl Future<Output = Result<Self, ResolveError>> + Send + use<> {
        Self::reflecting(binding, grant, Some(deadline))
    }

    fn reflecting(
        binding: &Binding,
        grant: &Grant,
        deadline: Option<Instant>,
    ) -> impl Future<Output = Result<Self, ResolveError>> + Send + use<> {
        let prepared = prepare(binding, grant);
        let allowed = grant.deadline;
        async move {
            match prepared? {
                Prepared::Resolved(resolved) => Ok(resolved),
                Prepared::Reflect {
                    key,
                    location,
                    selector,
                    adaptation,
                    context,
                    reflection,
                } => {
                    let deadline = deadline.unwrap_or_else(|| Instant::now() + allowed);
                    let lookup = reflection.fetch_until(deadline).await?;
                    let data = (selector, adaptation);
                    Self::reflected(key, location, data, lookup, context, deadline).await
                }
            }
        }
    }

    /// One explicit attempt: [`Self::resolve_reflecting`], then the bound call's
    /// [`Self::authorize`], under one deadline.
    ///
    /// With `content` present, this is `resolve` followed by `authorize`, and the call
    /// keeps the grant's deadline counted from its own dispatch. For a location-only
    /// source, the grant's deadline becomes one absolute instant at the returned
    /// future's first poll. That instant bounds reflection on both versions and then
    /// the bound call. The call sends the time left as `grpc-timeout`. If the instant
    /// has passed when the call would dispatch, the call is not dispatched: its
    /// outputs end `Failed(Refused(DeadlineElapsed))` and nothing is sent.
    ///
    /// Refusals are those of `resolve_reflecting`, and also the call's transport or
    /// destination refusal as [`ResolveError::Refused`]. Dropping the future cancels
    /// reflection.
    ///
    /// The [`Interaction`] is this attempt's one call. The binding is the one
    /// `resolve_reflecting` yields. Authorizing it again is another, independent
    /// invocation with its own deadline from dispatch, never charged with this
    /// attempt's time.
    pub fn attempt(
        binding: &Binding,
        grant: &Grant,
    ) -> impl Future<Output = Result<(Self, Interaction), ResolveError>> + Send + use<> {
        let prepared = prepare(binding, grant);
        let grant = grant.clone();
        async move {
            match prepared? {
                Prepared::Resolved(resolved) => {
                    let interaction = resolved.authorize(&grant).map_err(ResolveError::Refused)?;
                    Ok((resolved, interaction))
                }
                Prepared::Reflect {
                    key,
                    location,
                    selector,
                    adaptation,
                    context,
                    reflection,
                } => {
                    let deadline = Instant::now() + grant.deadline;
                    let lookup = reflection.fetch_until(deadline).await?;
                    let data = (selector, adaptation);
                    let resolved =
                        Self::reflected(key, location, data, lookup, context, deadline).await?;
                    let interaction = resolved
                        .authorize_within(&grant, Budget::Until(deadline))
                        .map_err(ResolveError::Refused)?;
                    Ok((resolved, interaction))
                }
            }
        }
    }

    /// Apply host-supplied binding context and obtain the handle the declared kind
    /// selects. Refuses before dispatch on a transport or destination it cannot
    /// authorize, or on a grant other than the one a reflected schema came under.
    /// Nothing is dialed before the call is dispatched.
    pub fn authorize(&self, grant: &Grant) -> Result<Interaction, Refusal> {
        self.authorize_within(grant, Budget::FromDispatch(grant.deadline))
    }

    /// [`Self::authorize`], with `deadline` bounding the call instead of the grant's
    /// deadline from dispatch. Once it has passed, a call is refused unsent.
    pub fn authorize_until(
        &self,
        grant: &Grant,
        deadline: Instant,
    ) -> Result<Interaction, Refusal> {
        self.authorize_within(grant, Budget::Until(deadline))
    }

    /// [`Self::authorize`], with the bound call's deadline falling as `budget` says.
    fn authorize_within(&self, grant: &Grant, budget: Budget) -> Result<Interaction, Refusal> {
        if (self.reflected.as_ref()).is_some_and(|reflected| reflected.context != grant.context) {
            return Err(Refusal::ReflectedUnderAnotherGrant);
        }
        // What is wrong with the binding comes before what the grant lacks (GRPC-P-53).
        let adapter = self.adaptation.ready(grant)?;
        let dial = host::authorize(&self.location, grant)?;
        Ok(call::interaction(self, adapter, dial, grant, budget))
    }

    /// Whether a call can send `input`, `None` being a call without a value, as the call
    /// itself would find out. Asked before the transport is settled: an input that cannot be
    /// sent is refused, whatever `grant` still lacks (GRPC-P-53). Nothing is dialed, so what
    /// only a lookup by reflection could tell is no refusal here.
    pub fn check_input(&self, input: Option<&JsonValue>, grant: &Grant) -> Result<(), Refusal> {
        call::check_input(self, &self.adaptation.ready(grant)?, input, grant)
    }

    /// The binding's key in the document.
    pub fn key(&self) -> &str {
        &self.key
    }
    /// The declared interaction shape.
    pub fn shape(&self) -> Shape {
        self.shape
    }
    /// The gRPC request path, `/<service>/<method>`.
    pub fn path(&self) -> &str {
        self.path.as_str()
    }
    /// The source's dial address.
    pub fn location(&self) -> &DialAddress {
        &self.location
    }
    /// The resolved method in the schema.
    pub fn method(&self) -> &MethodDescriptor {
        &self.method
    }

    async fn reflected(
        key: String,
        location: DialAddress,
        (selector, adaptation): (String, Adaptation),
        lookup: Lookup,
        context: u64,
        deadline: Instant,
    ) -> Result<Self, ResolveError> {
        let request = descriptor::method(&lookup.pool(), &selector)?.input();
        let needs = |request: &_| adaptation.needs(request);
        lookup.complete(&request, deadline, needs).await?;
        let mut binding = Self::bind(key, location, &lookup.pool(), &selector, adaptation)?;
        let for_message = |message| lookup::possible(&message).then(|| lookup.clone());
        binding.reflected = Some(Reflected {
            context,
            request: for_message(binding.method.input()),
            response: for_message(binding.method.output()),
        });
        Ok(binding)
    }

    /// The tail both paths share: the selector's method in `pool`, the range check,
    /// the member map against the request type, the route from the resolved descriptor and
    /// the shape from the method alone.
    fn bind(
        key: String,
        location: DialAddress,
        pool: &DescriptorPool,
        selector: &str,
        adaptation: Adaptation,
    ) -> Result<Self, ResolveError> {
        let method = descriptor::method(pool, selector)?;
        descriptor::check_range(&method)?;
        adaptation.fits(&method.input())?;
        // The gRPC route, from the resolved descriptor rather than the selector text.
        let route = format!("/{}/{}", method.parent_service().full_name(), method.name());
        let path = PathAndQuery::try_from(route.as_str())
            .map_err(|_| ResolveError::Descriptor(format!("{route:?} is not a request path")))?;
        Ok(Self {
            key,
            location,
            shape: Shape::of(&method),
            method,
            path,
            adaptation,
            reflected: None,
        })
    }
}

/// Embedded `content`: the synchronous interpretation, in its original order.
fn embedded(
    binding: &Binding,
    location: DialAddress,
    content: JsonRef<'_>,
) -> Result<GrpcBinding, ResolveError> {
    let (selector, adaptation) = adapt::read(binding.data())?;
    let pool = descriptor::pool(content)?;
    let key = binding.key().to_owned();
    GrpcBinding::bind(key, location, &pool, &selector, adaptation)
}

/// What the reflecting path decided before dialing.
enum Prepared {
    /// Supplied content: the synchronous resolution.
    Resolved(GrpcBinding),
    /// Location-only, with reflection authorized under the grant `context`.
    Reflect {
        key: String,
        location: DialAddress,
        selector: String,
        adaptation: Adaptation,
        context: u64,
        reflection: Reflection,
    },
}

fn prepare(binding: &Binding, grant: &Grant) -> Result<Prepared, ResolveError> {
    let data = source_data(binding)?;
    let (location, content) = source_parts(&data)?;
    if let Some(content) = content {
        // Supplied content displaces reflection entirely (§6).
        let resolved = embedded(binding, location, content)?;
        (resolved.adaptation.ready(grant)).map_err(ResolveError::Refused)?;
        return Ok(Prepared::Resolved(resolved));
    }
    let (selector, adaptation) = adapt::read(binding.data())?;
    descriptor::split(&selector)?;
    adaptation.ready(grant).map_err(ResolveError::Refused)?;
    let reflection = Reflection::authorize(&location, &selector, grant)?;
    Ok(Prepared::Reflect {
        key: binding.key().to_owned(),
        location,
        selector,
        adaptation,
        context: grant.context,
        reflection,
    })
}

fn source_data(binding: &Binding) -> Result<JsonValue, ResolveError> {
    let source = binding.source();
    let kind = source.kind();
    if kind != PROTOTYPE_KIND {
        return Err(ResolveError::KindNotCovered(kind.into_owned()));
    }
    source
        .data()
        .ok_or_else(|| ResolveError::SourceData("data is required; it carries the location".into()))
}

/// The dial address and, when the member is present, object `content`. Absence of
/// the member, never any value of it, selects reflection (§5).
fn source_parts(data: &JsonValue) -> Result<(DialAddress, Option<JsonRef<'_>>), ResolveError> {
    let members = data
        .view()
        .members()
        .ok_or_else(|| ResolveError::SourceData("data must be an object".into()))?;
    let (mut location, mut content) = (None, None);
    for JsonMember { name, value } in members {
        match name.as_str().as_deref() {
            Some("location") => location = Some(value),
            Some("content") => content = Some(value),
            // GRPC-D-04: such a member carries no meaning.
            Some(name) if name.starts_with("x-") => {}
            _ => {
                return Err(ResolveError::SourceData(format!(
                    "member {} is not defined by this reading",
                    name.text()
                )));
            }
        }
    }
    let location = location
        .ok_or_else(|| ResolveError::SourceData("location is required".into()))?
        .as_str()
        .ok_or_else(|| ResolveError::SourceData("location must be a string".into()))?;
    let location = DialAddress::parse(&location).map_err(ResolveError::Location)?;
    let Some(content) = content else {
        return Ok((location, None));
    };
    match content.kind() {
        JsonKind::Object => Ok((location, Some(content))),
        JsonKind::String => Err(ResolveError::NotCovered(
            "string content, single-file .proto source text",
        )),
        _ => Err(ResolveError::SourceData(
            "content must be a string or an object".into(),
        )),
    }
}
