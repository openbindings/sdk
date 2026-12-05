//! A Cloudflare Workers service in Rust. It checks each request body against
//! one operation's input schema, with every limit sized for a Workers isolate,
//! and answers with an HTTP status: 200 when the body satisfies the schema, 422
//! when it fails, 400 when it is not admitted JSON, and 503 when the evaluator
//! reaches no verdict, such as when a limit stops it. A Worker must not accept
//! an undecided value or call it invalid.
//!
//! `worker.mjs` is the Worker's entry. Build and test it locally with
//! `node test.mjs`; see the README.
use openbindings::{
    Document, ExternalSchemas, JsonLimits, JsonValue, NeverCancelled, PreparationLimits,
    PreparedSchema, ValueOutcome,
};
use openbindings_json_schema_evaluator::{DefaultEvaluator, DefaultValidator, Limits};
use serde_json::json;
use wasm_bindgen::prelude::*;

/// The contract this service accepts.
const DOCUMENT: &str = include_str!("orders.json");
const OPERATION: &str = "createOrder";
const MIB: usize = 1024 * 1024;

/// What the service admits, prepares and evaluates within.
#[derive(Clone, Debug)]
pub struct Settings {
    json: JsonLimits,
    preparation: PreparationLimits,
    evaluation: Limits,
}
impl Settings {
    /// Limits for a Workers isolate's 128 MB, as `docs/workers.md` recommends
    /// them: a 4 MiB, 250,000-node body; 16 MiB of preparation storage and
    /// 100,000,000 preparation work units; 4 MiB of evaluation storage and
    /// 100,000,000 evaluation work units. None of them selects a lane: the
    /// evaluator enforces each on its faster compiled lane, which this
    /// contract's input schema fits.
    pub fn worker() -> Self {
        let mut json = JsonLimits::default();
        json.max_bytes = 4 * MIB;
        json.max_nodes = 250_000;
        let mut preparation = PreparationLimits::default();
        preparation.max_sdk_reservation_bytes = 16 * MIB;
        preparation.max_sdk_work_units = Some(100_000_000);
        let mut evaluation = Limits::default();
        evaluation.evaluation_sdk_reservation_bytes = 4 * MIB;
        evaluation.evaluation_sdk_work_units = Some(100_000_000);
        Self {
            json,
            preparation,
            evaluation,
        }
    }
    /// The SDK's defaults. Their 512 MiB preparation allowance exceeds an
    /// isolate; `test.mjs` uses them only to compare speed.
    pub fn defaults() -> Self {
        Self {
            json: JsonLimits::default(),
            preparation: PreparationLimits::default(),
            evaluation: Limits::default(),
        }
    }
}

/// The prepared contract.
#[wasm_bindgen]
#[derive(Debug)]
pub struct Service {
    input: PreparedSchema<DefaultValidator>,
    json: JsonLimits,
}

/// A response: its HTTP status and JSON body.
#[wasm_bindgen]
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    #[wasm_bindgen(getter_with_clone)]
    pub body: String,
}

impl Service {
    /// Validate the contract and prepare the operation's input schema.
    ///
    /// # Errors
    /// The contract is not conformant, or preparing it reached a limit.
    pub fn prepare(settings: Settings) -> Result<Self, String> {
        let document = Document::parse_with_limits(DOCUMENT, settings.json)
            .map_err(|error| error.to_string())?;
        let validation = document.validate().map_err(|error| error.to_string())?;
        let proof = validation
            .conformant()
            .ok_or("the contract is not a conformant OpenBindings document")?;
        let input = proof
            .operation_identified_by(OPERATION)
            .and_then(|operation| operation.input())
            .ok_or("the contract's operation has no input schema")?;
        let input = input
            .prepare_with_control(
                &DefaultEvaluator::with_limits(settings.evaluation),
                &ExternalSchemas::default(),
                &settings.preparation,
                &NeverCancelled,
            )
            .map_err(|failure| failure.to_string())?;
        Ok(Self {
            input,
            json: settings.json,
        })
    }
}

#[wasm_bindgen]
impl Service {
    /// The service with Worker limits. Construct it while a request is
    /// handled: preparing draws the engine's hash seed from host entropy,
    /// which a Worker supplies only then.
    ///
    /// # Errors
    /// As [`Service::prepare`].
    #[wasm_bindgen(constructor)]
    pub fn new() -> Result<Service, JsError> {
        Self::prepare(Settings::worker()).map_err(|message| JsError::new(&message))
    }
    /// The service with the SDK's default limits, for comparison only.
    ///
    /// # Errors
    /// As [`Service::prepare`].
    #[wasm_bindgen(js_name = withDefaultLimits)]
    pub fn with_default_limits() -> Result<Service, JsError> {
        Self::prepare(Settings::defaults()).map_err(|message| JsError::new(&message))
    }
    /// Check one request body.
    pub fn check(&self, body: &[u8]) -> Reply {
        let value = match JsonValue::parse_with_limits(body, self.json) {
            Ok(value) => value,
            Err(error) => {
                return reply(400, json!({"error": "json", "message": error.to_string()}));
            }
        };
        match self.input.evaluate(&value) {
            ValueOutcome::Satisfies => reply(200, json!({"outcome": "satisfies"})),
            ValueOutcome::Fails { message, .. } => {
                reply(422, json!({"outcome": "fails", "message": message}))
            }
            // An invalid pattern in the contract leaves the result undefined.
            ValueOutcome::Undefined { detail } => {
                reply(500, json!({"outcome": "undefined", "code": detail.code}))
            }
            ValueOutcome::NoVerdict { detail } => {
                reply(503, json!({"outcome": "no-verdict", "code": detail.code}))
            }
        }
    }
}

fn reply(status: u16, body: serde_json::Value) -> Reply {
    Reply {
        status,
        body: body.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(service: &Service, body: &str) -> u16 {
        service.check(body.as_bytes()).status
    }

    #[test]
    fn worker_limits_decide_as_the_defaults_do() {
        let order = r#"{"customer":"a@example.com","items":[{"sku":"ABC-1234","quantity":2}]}"#;
        let wrong = r#"{"customer":"a@example.com","items":[{"sku":"abc","quantity":0}]}"#;
        for settings in [Settings::worker(), Settings::defaults()] {
            let service = Service::prepare(settings).unwrap();
            assert_eq!(status(&service, order), 200);
            assert_eq!(status(&service, wrong), 422);
            assert_eq!(status(&service, r#"{"customer":"#), 400);
        }
        // A body past the Worker's byte limit is refused before parsing.
        let large = format!(r#"{{"note":"{}"}}"#, "x".repeat(4 * MIB));
        let worker = Service::prepare(Settings::worker()).unwrap();
        assert_eq!(status(&worker, &large), 400);
    }
}
