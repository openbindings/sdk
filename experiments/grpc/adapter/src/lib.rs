//! Isolated prototype: a descriptor-driven gRPC binding resolver and adapter for the
//! OpenBindings 0.2 preview, reading the unpublished `openbindings.grpc@1` candidate
//! migrated to source `kind`/`data`. See `README.md` for scope, decisions and limits.
//!
//! Three entry points, kept apart, and one explicit composition of the last two:
//!
//! - [`GrpcBinding::resolve`] interprets one binding of a conformant OBI: source
//!   `data.location` and `data.content`, binding `data.selector`. It needs no host,
//!   runtime or network, and is independent of any invocation pattern.
//! - [`GrpcBinding::resolve_reflecting`] is the one opt-in path that may dial. For a
//!   location-only source it obtains the schema by Server Reflection under a grant
//!   that separately authorizes it, then binds exactly as `resolve` does. With
//!   `content` present it is `resolve`.
//! - [`GrpcBinding::authorize`] applies host-supplied binding context
//!   ([`Grant`]) and returns the [`Interaction`] the method's declared kind
//!   selects. Each handle runs one RPC.
//! - [`GrpcBinding::attempt`] is `resolve_reflecting` then `authorize` as one
//!   attempt: for a location-only source, reflection and the bound call share one
//!   absolute deadline instead of a full grant deadline each.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod adapt;
mod address;
mod bound;
mod budget;
mod call;
mod connect;
mod descriptor;
mod discover;
mod editions;
mod editions_text;
mod error;
mod finished;
mod host;
mod imports;
mod limits;
mod lookup;
mod named;
mod proto_text;
mod protojson;
mod reflect;
mod resolve;
mod text_check;
mod text_names;
mod tls;
mod undeclared;
mod wire;

pub use adapt::{EvaluationError, Evaluator};
pub use address::{Destination, DialAddress, Host, Scheme};
pub use call::{
    Bidirectional, ClientStreaming, Event, Inputs, Interaction, Outputs, Sent, ServerStreaming,
    Unary,
};
pub use discover::{
    Catalog, Change, Discovered, Drift, FieldChange, Names, Reflected, Side, Verdict,
};
pub use error::{
    Class, ConnectFailure, Failure, GrantError, LocalFailure, MessageBound, NoStatus,
    ReflectionFailure, ReflectionVersion, Refusal, ResolveError, SendError, ServerText, ValueError,
};
pub use host::Grant;
pub use resolve::{GrpcBinding, Shape};
pub use tonic::Code;

/// The only kind this prototype reads, compared exactly. It is a private test
/// identifier. The unpublished candidate's proposed `openbindings.grpc@1` is
/// deliberately not accepted: project tooling adopts an identifier only at publication.
pub const PROTOTYPE_KIND: &str = "local.grpc.ac13";

mod protojson_examples;
mod protojson_oracle;
