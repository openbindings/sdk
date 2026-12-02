//! Wire representation of the existing preparation limits.
use openbindings::PreparationLimits;
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

// Rust's preparation limits under their field names. An omitted field keeps
// its Rust default.
#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    max_schema_nodes: usize,
    max_schema_depth: usize,
    max_identity_bytes: usize,
    max_sdk_work_units: Option<usize>,
    max_sdk_reservation_bytes: usize,
}
impl From<PreparationLimits> for Settings {
    fn from(limits: PreparationLimits) -> Self {
        Self {
            max_schema_nodes: limits.max_schema_nodes,
            max_schema_depth: limits.max_schema_depth,
            max_identity_bytes: limits.max_identity_bytes,
            max_sdk_work_units: limits.max_sdk_work_units,
            max_sdk_reservation_bytes: limits.max_sdk_reservation_bytes,
        }
    }
}
impl From<Settings> for PreparationLimits {
    fn from(settings: Settings) -> Self {
        let mut limits = PreparationLimits::default();
        limits.max_schema_nodes = settings.max_schema_nodes;
        limits.max_schema_depth = settings.max_schema_depth;
        limits.max_identity_bytes = settings.max_identity_bytes;
        limits.max_sdk_work_units = settings.max_sdk_work_units;
        limits.max_sdk_reservation_bytes = settings.max_sdk_reservation_bytes;
        limits
    }
}
impl Default for Settings {
    fn default() -> Self {
        PreparationLimits::default().into()
    }
}

pub(super) fn preparation(text: Option<String>) -> Result<PreparationLimits, JsValue> {
    text.map_or(Ok(PreparationLimits::default()), |text| {
        serde_json::from_str::<Settings>(&text)
            .map(PreparationLimits::from)
            .map_err(|_| {
                super::error(
                    "invalid-preparation-limits",
                    "expected valid preparation limit settings",
                )
            })
    })
}

#[wasm_bindgen(js_name = preparationLimits)]
pub fn preparation_limits() -> String {
    super::encoded(Settings::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_wire_limits_use_rust_defaults_and_null_work() {
        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(PreparationLimits::from(empty), PreparationLimits::default());
        let settings: Settings = serde_json::from_str(
            r#"{"max_schema_nodes":11,"max_schema_depth":13,"max_identity_bytes":17,"max_sdk_work_units":0,"max_sdk_reservation_bytes":23}"#,
        ).unwrap();
        let mut expected = PreparationLimits::default();
        expected.max_schema_nodes = 11;
        expected.max_schema_depth = 13;
        expected.max_identity_bytes = 17;
        expected.max_sdk_work_units = Some(0);
        expected.max_sdk_reservation_bytes = 23;
        assert_eq!(PreparationLimits::from(settings), expected);
        let settings: Settings = serde_json::from_str(r#"{"max_sdk_work_units":null}"#).unwrap();
        assert_eq!(
            PreparationLimits::from(settings),
            PreparationLimits::default()
        );
        for invalid in [
            r#"{"unknown":1}"#,
            r#"{"max_schema_nodes":-1}"#,
            r#"{"max_sdk_work_units":0.5}"#,
            r#"{"max_identity_bytes":null}"#,
        ] {
            assert!(serde_json::from_str::<Settings>(invalid).is_err());
        }
    }

    // TypeScript sets and reads exactly Rust's limits: the wire names every
    // field that Rust's Debug names.
    #[test]
    fn the_wire_carries_every_preparation_limit() {
        let rust = format!("{:?}", PreparationLimits::default());
        let fields = rust
            .split_once('{')
            .and_then(|(_, rest)| rest.rsplit_once('}'))
            .map(|(fields, _)| fields)
            .unwrap();
        let mut rust: Vec<_> = fields
            .split(", ")
            .map(|field| field.trim().split_once(':').unwrap().0)
            .collect();
        rust.sort_unstable();
        let wire = serde_json::to_value(Settings::default()).unwrap();
        let mut wire: Vec<_> = wire
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        wire.sort_unstable();
        assert_eq!(wire, rust);
    }
}
