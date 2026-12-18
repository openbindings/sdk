use openbindings::*;
use openbindings_internal_json::backend;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn resource(uri: usize, document: JsonValue) -> ExternalSchema {
    ExternalSchema {
        uri: format!("https://retained.test/{uri}"),
        document,
    }
}
fn array() -> String {
    format!("{{\"const\":[{}]}}", vec!["0"; 16_384].join(","))
}
fn exhausted(error: ExternalSchemaError) {
    assert!(
        matches!(error.kind, ExternalSchemaErrorKind::Limit { ref resource }
        if resource == "preparation-sdk-reservation-bytes")
    );
}
#[test]
fn root_owners_are_charged_once_and_equal_independent_roots_are_distinct() {
    let text = array();
    let root = JsonValue::parse(&text).unwrap();
    let mut limits = PreparationLimits::default();
    limits.max_sdk_reservation_bytes = backend::retained_reservation(&root) + 256 * 1024;
    let shared = ExternalSchemas::new_with_limits(
        (0..64).map(|i| resource(i, root.clone())),
        &limits,
        &AtomicBool::new(false),
    );
    assert!(shared.is_ok(), "shared roots must not be charged 64 times");
    exhausted(
        ExternalSchemas::new_with_limits(
            (0..2).map(|i| resource(i, JsonValue::parse(&text).unwrap())),
            &limits,
            &AtomicBool::new(false),
        )
        .unwrap_err(),
    );
}
#[test]
fn default_reservation_stops_a_lazy_stream_before_the_443rd_root_is_kept() {
    let text = array();
    let yielded = AtomicUsize::new(0);
    let result = ExternalSchemas::new((0..729).map(|i| {
        yielded.fetch_add(1, Ordering::Relaxed);
        resource(i, JsonValue::parse(&text).unwrap())
    }));
    exhausted(result.unwrap_err());
    // Iterator::next allocates the rejected item before registration can check it.
    // The 443rd owner may be yielded, but it must never enter the retained set.
    assert!(yielded.load(Ordering::Relaxed) <= 443);
}
#[test]
fn selected_subtree_is_detached_and_charged_as_its_new_owner() {
    let text = format!(
        "{{\"large\":\"{}\",\"schema\":{{}}}}",
        "x".repeat(1_000_000)
    );
    let root = JsonValue::parse(text).unwrap();
    let selected = root.get("schema").unwrap().to_owned();
    let mut limits = PreparationLimits::default();
    limits.max_sdk_reservation_bytes = 32_768;
    assert!(
        ExternalSchemas::new_with_limits([resource(0, selected)], &limits, &AtomicBool::new(false))
            .is_ok()
    );
    exhausted(
        ExternalSchemas::new_with_limits([resource(0, root)], &limits, &AtomicBool::new(false))
            .unwrap_err(),
    );
}
#[test]
fn native_selection_after_a_large_sibling_is_built_into_its_own_owner() {
    // Either map order puts the 1 MB sibling before the tiny selection.
    let parent = JsonValue::from_native(&serde_json::json!({
        "large": "x".repeat(1_000_000),
        "schema": {},
    }))
    .unwrap_or_else(|_| panic!("a native value"));
    let mut limits = PreparationLimits::default();
    limits.max_sdk_reservation_bytes = 32_768;
    let root = |limits: &PreparationLimits| {
        ExternalSchemas::new_with_limits(
            [resource(0, parent.clone())],
            limits,
            &AtomicBool::new(false),
        )
        .err()
        .map(|error| error.kind)
    };
    let before = (
        root(&limits),
        root(&PreparationLimits::default()),
        backend::retained_bytes(&parent),
    );
    assert!(
        matches!(&before.0, Some(ExternalSchemaErrorKind::Limit { resource })
        if resource == "preparation-sdk-reservation-bytes")
    );
    assert_eq!(before.1, None);

    let selected = parent.get("schema").unwrap().to_owned();
    assert!(backend::native_selection(selected.view()));
    let set =
        ExternalSchemas::new_with_limits([resource(0, selected)], &limits, &AtomicBool::new(false))
            .unwrap();
    let kept = &set.iter().next().unwrap().document;
    assert_ne!(
        backend::occurrence(kept.view()).0,
        backend::occurrence(parent.view()).0
    );
    assert_eq!(backend::node_id(kept), 0);
    assert_eq!(kept.view().len(), Some(0));
    assert!(backend::retained_bytes(kept) <= limits.max_sdk_reservation_bytes);

    // The parent root is admitted, and refused, exactly as before.
    let after = (
        root(&limits),
        root(&PreparationLimits::default()),
        backend::retained_bytes(&parent),
    );
    assert_eq!(after, before);
    drop(parent);
    assert_eq!(kept.view().len(), Some(0));
}
