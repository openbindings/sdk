//! Measurement fixtures for the public SDK. The executable owns the allocator.
mod core;
mod interfaces;
pub mod meter;
mod schemas;

use openbindings::{ConformantDocument, Document, JsonValue, WorkControl};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const CATALOG: &str = include_str!("../families.tsv");

pub struct Family<'a> {
    pub id: &'a str,
    pub group: &'a str,
    pub sizes: Vec<usize>,
}

pub fn catalog() -> impl Iterator<Item = Family<'static>> {
    CATALOG.lines().skip(1).map(|line| {
        let mut fields = line.split('\t');
        Family {
            id: fields.next().unwrap(),
            group: fields.next().unwrap(),
            sizes: fields
                .next()
                .unwrap()
                .split(',')
                .map(|n| n.parse().unwrap())
                .collect(),
        }
    })
}

pub fn sample(family: &Family<'_>, n: usize) -> Value {
    assert!(
        family.sizes.contains(&n),
        "size must be on the recorded grid"
    );
    match family.group {
        "json" | "prefix" | "sequence" | "document" | "validation" | "edit" | "lookup" => {
            core::sample(family.id, n)
        }
        "references" | "registration" | "preparation" | "evaluation" | "explanation"
        | "comparison" => schemas::sample(family.id, n),
        _ => interfaces::sample(family.id, n),
    }
}

// Public cancellation callbacks give observable checkpoints. They are not work units.
#[derive(Default)]
struct Polls(AtomicUsize);
impl WorkControl for Polls {
    fn is_cancelled(&self) -> bool {
        self.0.fetch_add(1, Ordering::Relaxed);
        false
    }
}

struct Outcome {
    label: String,
    count: Option<usize>,
    complete: Option<bool>,
    limits: Vec<(&'static str, usize, usize)>,
}

impl Outcome {
    fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            count: None,
            complete: None,
            limits: Vec::new(),
        }
    }

    fn count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }

    fn complete(mut self, complete: bool) -> Self {
        self.complete = Some(complete);
        self
    }

    fn bound(mut self, unit: &'static str, observed: usize, ceiling: usize) -> Self {
        self.limits.push((unit, observed, ceiling));
        self
    }
}

fn pointer_bytes(pointer: &openbindings::Pointer) -> usize {
    pointer
        .as_str()
        .map_or_else(|| 2 * pointer.utf16_units().count(), str::len)
}

fn measured<T>(
    input_bytes: usize,
    polls: Option<&Polls>,
    run: impl FnOnce() -> T,
    observe: impl FnOnce(T) -> Outcome,
) -> Value {
    let (value, m) = meter::measure(run);
    let outcome = observe(value);
    json!({
        "input_bytes": input_bytes, "calls": m.calls, "bytes": m.bytes,
        "baseline": m.baseline, "peak": m.peak, "overlap_peak": m.overlap_peak, "ns": m.nanos as u64,
        "polls": polls.map(|p| p.0.load(Ordering::Relaxed)),
        "outcome": outcome.label, "count": outcome.count, "complete": outcome.complete, "bounds": outcome.limits
    })
}

fn exact(value: &Value) -> JsonValue {
    JsonValue::parse_owned_with_limits(serde_json::to_vec(value).unwrap(), Default::default())
        .unwrap()
}

fn proof(text: &[u8]) -> ConformantDocument {
    Document::parse(text)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant fixture")
}

fn named(i: usize) -> String {
    format!("field{i:06}")
}

fn object(n: usize, mut value: impl FnMut(usize) -> Value) -> Value {
    Value::Object((0..n).map(|i| (named(i), value(i))).collect())
}

fn document(operations: Value) -> Value {
    json!({"openbindings":"0.2.0","operations":operations})
}

/// Infer the smallest completing finite limit on these fixed ordinary fixtures.
/// Trials start with fresh inputs. SDK work totals have no general public getter.
pub fn work_limits() -> Vec<Value> {
    let mut rows = Vec::new();
    for id in [
        "compare-depth",
        "compare-enum",
        "register-shared",
        "prepare-record",
        "eval-mixed",
        "pull-relationships",
    ] {
        let sizes: &[usize] = match id {
            "compare-depth" => &[1, 4, 16, 64, 128],
            "compare-enum" | "register-shared" | "eval-mixed" => &[8, 32, 128, 512, 2048],
            _ => &[2, 8, 32, 128, 256],
        };
        for &n in sizes {
            let passes = |cap| {
                if id == "pull-relationships" {
                    interfaces::pull_work_trial(n, cap)
                } else {
                    schemas::work_trial(id, n, cap)
                }
            };
            let mut lo = 0;
            let mut hi = 64_000_000;
            assert!(passes(hi), "bracket for {id} {n}");
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if passes(mid) {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            assert!(passes(lo) && (lo == 0 || !passes(lo - 1)));
            rows.push(json!({"family":id, "n":n, "completing_units":lo, "refused_units":lo.checked_sub(1)}));
        }
    }
    rows
}
