//! What a binding's `input` and `output` do to the values (the kind's sections 9.7 and 9.8).
//!
//! `rows` runs the kind's own conformance rows, by their `G-` numbers. `beyond` has what they
//! leave out: limits, streams nobody reads, and how a host supplies the evaluator.
//! The server listens on 127.0.0.1 and records what really arrived.
mod beyond;
mod peer;
mod rows;

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use grpc_kind_trial::{EvaluationError, Evaluator, Grant};
use openbindings::{ConformantDocument, JsonLimits, JsonValue, validate_document};
use openbindings_jsonata as jsonata;
use prost::Message as _;
use prost_reflect::ReflectMessage as _;

/// The bound on every wait here.
const PATIENCE: Duration = Duration::from_secs(20);
/// The deadline of a call that nothing here should reach.
const LONG: Duration = Duration::from_secs(120);

/// The project's JSONata evaluator, as a host supplies it. It counts its evaluations.
#[derive(Default)]
struct Jsonata(AtomicUsize);

impl Jsonata {
    fn evaluations(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl Evaluator for Jsonata {
    fn check(&self, expression: &str) -> Result<(), EvaluationError> {
        jsonata::check(expression).map_err(reason)
    }

    fn evaluate(
        &self,
        expression: &str,
        value: Option<&JsonValue>,
        metadata: Option<&JsonValue>,
    ) -> Result<Option<JsonValue>, EvaluationError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        match metadata {
            None => jsonata::evaluate(expression, value, &[]),
            // This evaluator binds no name but `status` and `headers`, so the metadata comes
            // under the second and is renamed before the expression sees anything.
            Some(metadata) => {
                let renamed =
                    format!("($metadata := $headers; $headers := (); (\n{expression}\n))");
                jsonata::evaluate(&renamed, value, &[("headers", metadata)])
            }
        }
        .map_err(reason)
    }
}

fn reason(error: jsonata::Error) -> EvaluationError {
    match error {
        jsonata::Error::Syntax => EvaluationError::Syntax,
        jsonata::Error::Limit(_) => EvaluationError::Limit,
        jsonata::Error::Declined(_) => EvaluationError::Unsupported,
        _ => EvaluationError::Failed,
    }
}

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("test JSON")
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).expect("hexadecimal"))
        .collect()
}

/// A descriptor set's octets as `content`.
fn content(set: &[u8]) -> JsonValue {
    let set = prost_types::FileDescriptorSet::decode(set).expect("a descriptor set");
    JsonValue::from_native_with_limits(&set.transcode_to_dynamic(), JsonLimits::default())
        .expect("JSON")
}

/// An OBI with one binding, `call.api`. Without `content` the server is asked for the schema.
fn document(location: &str, content: Option<&JsonValue>, data: &str) -> ConformantDocument {
    let content = content.map_or(String::new(), |content| {
        format!(r#","content":{}"#, content.text())
    });
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"call":{{}}}},
        "sources":{{"api":{{"kind":"local.grpc.ac13","data":{{"location":"{location}"{content}}}}}}},
        "bindings":{{"call.api":{{"operation":"call","source":"api","data":{data}}}}}}}"#
    );
    validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI")
}

/// A grant for `addr`, with an evaluator and that evaluator's count.
fn evaluating(addr: SocketAddr, deadline: Duration) -> (Grant, Arc<Jsonata>) {
    let evaluator = Arc::new(Jsonata::default());
    let grant = Grant::new(addr, deadline)
        .expect("grant")
        .with_evaluator(evaluator.clone());
    (grant, evaluator)
}
