//! Host preflight uses measured lengths. The full set stays in JS until it fits.
use openbindings::native_references::supply;
use wasm_bindgen::prelude::*;

pub(crate) mod ordinary;

// A typed array or a proxy reporting an array length can exceed u32::MAX.
// Do not narrow observations at the ABI and accidentally admit a wrapped set.
fn length(n: f64) -> Option<usize> {
    if !(0.0..=f64::from(u32::MAX)).contains(&n) || n.fract() != 0.0 {
        return None;
    }
    Some(n as usize)
}

#[wasm_bindgen(js_name = supplyStart)]
pub fn supply_start(count: f64, max_resources: usize, max_bytes: u32) -> Option<u32> {
    supply::start(length(count)?, max_resources, max_bytes as usize).map(|n| n as u32)
}

#[wasm_bindgen(js_name = supplyCharge)]
pub fn supply_charge(remaining: u32, bytes: f64) -> Option<u32> {
    supply::charge(remaining as usize, length(bytes)?).map(|n| n as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_set_fits_inclusively_without_wrapping_lengths() {
        assert_eq!(supply_start(1.0, 0, 100), None);
        assert_eq!(supply_start(1.0, 1, u32::MAX), Some(u32::MAX));
        assert_eq!(supply_start(f64::from(u32::MAX) + 1.0, 0, 100), None);
        assert_eq!(supply_charge(u32::MAX, f64::from(u32::MAX)), Some(0));
        assert_eq!(supply_charge(u32::MAX, f64::from(u32::MAX) + 1.0), None);
        assert_eq!(supply_charge(0, 0.0), Some(0));
        assert_eq!(supply_charge(0, 1.0), None);
    }
}
