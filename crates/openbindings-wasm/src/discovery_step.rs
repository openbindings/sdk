//! Visible HTTP discovery response observations from Fetch.
use openbindings_http_discovery::step::Hop;
use wasm_bindgen::prelude::*;

// Flat transport observations avoid a second header encoding and JSON parse.
#[wasm_bindgen(js_name = discoveryStep)]
#[allow(clippy::too_many_arguments)]
pub fn discovery_step(
    current: &str,
    individual_hops: bool,
    allow_http: bool,
    followed: usize,
    well_known: bool,
    status: u16,
    redirected: bool,
    observed: Option<String>,
    location: Option<String>,
    resolved: Option<String>,
) -> String {
    let hop = Hop {
        individual_hops,
        allow_http,
        followed,
        well_known,
    };
    crate::encoded(hop.fetch(
        current,
        observed.as_deref(),
        redirected,
        status,
        location.as_deref(),
        resolved.as_deref(),
    ))
}
