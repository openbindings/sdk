//! Regressions for registering detached native selections: each is charged
//! its build's peak while it is built, and afterwards only what its copy
//! retains, which no later read or caller-owned export grows. Uses the default
//! preparation limits.
use openbindings::*;
use openbindings_allocation_test_counter::{Meter, measure};
use openbindings_internal_json::{JsonLimits, NativeBuilder, backend};
use openbindings_internal_schema::preparation::audit;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[global_allocator]
static METER: Meter = Meter;

// Every window reads one allocation counter, so the tests take turns.
fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}
fn register(
    documents: impl IntoIterator<Item = JsonValue>,
) -> Result<ExternalSchemas, ExternalSchemaError> {
    ExternalSchemas::new_with_limits(
        documents
            .into_iter()
            .enumerate()
            .map(|(i, document)| ExternalSchema {
                uri: format!("https://native-reservation-regression.test/{i}"),
                document,
            }),
        &PreparationLimits::default(),
        &AtomicBool::new(false),
    )
}
// `{"const": leaf}`, selected from beside one small member.
fn selection(leaf: serde_json::Value) -> JsonValue {
    let parent =
        JsonValue::from_native(&serde_json::json!({"pad": true, "schema": {"const": leaf}}))
            .unwrap();
    let schema = parent.get("schema").unwrap().to_owned();
    assert!(backend::native_selection(schema.view()));
    schema
}
// `{"const": [...]}` of `count` one-byte leaves, each its own shared buffer,
// selected from beside one small member.
fn octet_selection(count: usize) -> JsonValue {
    let mut builder = NativeBuilder::for_iterative_events(JsonLimits::default());
    builder.begin_object().unwrap();
    builder.key("pad").unwrap();
    builder.boolean(true).unwrap();
    builder.key("schema").unwrap();
    builder.begin_object().unwrap();
    builder.key("const").unwrap();
    builder.begin_array().unwrap();
    for i in 0..count {
        builder.bytes(&[i as u8]).unwrap();
    }
    builder.end().unwrap();
    builder.end().unwrap();
    builder.end().unwrap();
    let parent = builder.finish().unwrap();
    let schema = parent.get("schema").unwrap().to_owned();
    assert!(backend::native_selection(schema.view()));
    schema
}
// A registered copy is a root of its own that spells `expected` byte for byte,
// at the start of its own text, and that exporting and locating leave as it was.
fn assert_isolated(kept: &JsonValue, expected: &str) {
    assert!(!backend::native_selection(kept.view()));
    assert_eq!(backend::node_id(kept), 0);
    let (bytes, reserved) = (
        backend::retained_bytes(kept),
        backend::retained_reservation(kept),
    );
    assert_eq!(kept.text(), expected);
    assert_eq!(&*kept.original_source(), expected.as_bytes());
    let mut written = Vec::new();
    kept.write_json(&mut written).unwrap();
    assert_eq!(written, expected.as_bytes());
    let location = kept.location();
    assert_eq!(
        (location.byte_offset, location.line, location.byte_column),
        (0, 1, 1)
    );
    assert_eq!(kept.location(), location);
    assert_eq!(backend::retained_bytes(kept), bytes);
    assert_eq!(backend::retained_reservation(kept), reserved);
}
// Register `documents`, returning the set, its charged peak and its live heap peak.
fn registered(documents: Vec<JsonValue>) -> (ExternalSchemas, usize, usize) {
    audit::LAST_PEAK.set(0);
    let (result, sample) = measure(|| register(documents));
    let charged = audit::LAST_PEAK.get();
    let set = result.unwrap_or_else(|error| panic!("registration refused: {error:?}"));
    (set, charged, sample.peak)
}

#[test]
fn registered_selections_release_their_build_reservations() {
    let _serial = serial();
    const COUNT: usize = 4;
    let leaf = || serde_json::json!("x".repeat(16 * 1024));
    drop(register([selection(leaf())]));
    let documents: Vec<_> = (0..COUNT).map(|_| selection(leaf())).collect();
    let one = backend::operation_reservation(documents[0].view()).unwrap();
    let expected = documents[0].text().into_owned();
    let (set, charged, peak) = registered(documents);
    assert!(
        peak <= charged,
        "live heap {peak} exceeded its charge {charged}"
    );
    // The build's peak is still charged before each copy is admitted...
    assert!(
        charged >= one,
        "charged {charged}, below one reservation {one}"
    );
    // ...but no longer held for every copy at once.
    assert!(
        charged < COUNT * one,
        "charged {charged}, as if {COUNT} reservations of {one} were all held"
    );
    assert_eq!(set.iter().len(), COUNT);
    for resource in set.iter() {
        let kept = &resource.document;
        assert!(!backend::native_selection(kept.view()));
        assert!(backend::retained_reservation(kept) <= one);
        assert_eq!(kept.at("/const").unwrap().encoded_len(), 16 * 1024 + 2);
        assert_isolated(kept, &expected);
    }
}

#[test]
fn trimmed_integer_selections_stay_within_their_charge() {
    let _serial = serial();
    // Three quarters of a power of two, so the build trims its integer records.
    for len in [768, 1536] {
        let leaf = || serde_json::json!((0..len).map(|i| i % 10).collect::<Vec<_>>());
        drop(register([selection(leaf())]));
        let document = selection(leaf());
        let one = backend::operation_reservation(document.view()).unwrap();
        let expected = document.text().into_owned();
        let (set, charged, peak) = registered(vec![document]);
        assert!(
            peak <= charged,
            "{len}: live heap {peak} exceeded its charge {charged}"
        );
        let kept = &set.iter().next().unwrap().document;
        assert!(backend::retained_reservation(kept) <= one, "{len}");
        assert_eq!(kept.at("/const").unwrap().len(), Some(len));
        assert_isolated(kept, &expected);
    }
}

#[test]
fn many_tiny_octet_leaves_retain_no_more_than_their_copy_reports() {
    let _serial = serial();
    // Each one-byte buffer is padded to its counts' alignment: a few bytes a
    // leaf, past the reservation's fixed slack only once there are many.
    const COUNT: usize = 512;
    drop(register([octet_selection(COUNT)]));
    let document = octet_selection(COUNT);
    let one = backend::operation_reservation(document.view()).unwrap();
    let expected = document.text().into_owned();
    let (set, charged, peak) = registered(vec![document]);
    assert!(
        peak <= charged,
        "live heap {peak} exceeded its charge {charged}"
    );
    // The selection and its parent went with registration, and the set goes
    // now, so the copy alone holds its leaves' buffers.
    let kept = set.iter().next().unwrap().document.clone();
    drop(set);
    assert_isolated(&kept, &expected);
    assert_eq!(kept.at("/const").unwrap().len(), Some(COUNT));
    assert_eq!(
        kept.at("/const/1").unwrap().native_octets(),
        Some(&[1u8][..])
    );
    let reported = backend::retained_reservation(&kept);
    assert!(reported <= one, "retains {reported}, reserved {one}");
    // Dropping its last handle frees exactly what the copy held.
    let ((), dropped) = measure(move || drop(kept));
    let freed = usize::try_from(-dropped.retained).expect("a drop allocated");
    assert_eq!(dropped.peak, 0);
    assert!(
        freed >= COUNT * (2 * size_of::<usize>() + 1),
        "freed {freed}, fewer than its {COUNT} leaves' buffers"
    );
    assert!(
        freed <= reported,
        "{COUNT} one-byte leaves held {freed}, reported {reported}"
    );
}
