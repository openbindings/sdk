//! A tiny selection beside a megabyte sibling registers as its own small owner,
//! natively built or parsed, and the requested live heap reconciles exactly.
//! Exported bytes belong to the caller: borrowed from a parsed owner, rendered
//! afresh from a native one, and never kept by either owner.
use openbindings::*;
use openbindings_allocation_test_counter::{Meter, Sample, measure};
use openbindings_internal_json::backend;
use openbindings_internal_schema::preparation::audit;
use std::borrow::Cow;
use std::sync::atomic::AtomicBool;

#[global_allocator]
static METER: Meter = Meter;

const BUDGET: usize = 32 * 1024;
const LARGE: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Parent {
    Native,
    Parsed,
}
const PARENTS: [Parent; 2] = [Parent::Native, Parent::Parsed];

fn build(kind: Parent) -> JsonValue {
    match kind {
        // Either map order puts the 1 MB sibling before the tiny selection.
        Parent::Native => JsonValue::from_native(&serde_json::json!({
            "large": "x".repeat(1_000_000),
            "schema": {},
        }))
        .unwrap(),
        Parent::Parsed => JsonValue::parse(format!(
            "{{\"large\":\"{}\",\"schema\":{{}}}}",
            "x".repeat(1_000_000)
        ))
        .unwrap(),
    }
}
fn register(
    documents: impl IntoIterator<Item = JsonValue>,
    budget: usize,
) -> Result<ExternalSchemas, ExternalSchemaError> {
    let mut limits = PreparationLimits::default();
    limits.max_sdk_reservation_bytes = budget;
    ExternalSchemas::new_with_limits(
        documents
            .into_iter()
            .enumerate()
            .map(|(i, document)| ExternalSchema {
                uri: format!("https://native-registration.test/{i}"),
                document,
            }),
        &limits,
        &AtomicBool::new(false),
    )
}
fn exhausted(result: Result<ExternalSchemas, ExternalSchemaError>) -> bool {
    result.is_err_and(|error| {
        matches!(error.kind, ExternalSchemaErrorKind::Limit { ref resource }
            if resource == "preparation-sdk-reservation-bytes")
    })
}
// The registration's charged peak, as the preparation audit records it.
fn audited<T>(run: impl FnOnce() -> T) -> (T, usize) {
    audit::LAST_PEAK.set(0);
    let result = run();
    (result, audit::LAST_PEAK.get())
}

struct Lifecycle {
    built: Sample,
    selected: Sample,
    registered: Sample,
    charged: usize,
    inspected: Sample,
    parent_dropped: Sample,
    exported: Sample,
    export_dropped: Sample,
    exported_again: Sample,
    set_dropped: Sample,
}
impl Lifecycle {
    fn windows(&self) -> isize {
        [
            self.built,
            self.selected,
            self.registered,
            self.inspected,
            self.parent_dropped,
            self.exported,
            self.export_dropped,
            self.exported_again,
            self.set_dropped,
        ]
        .iter()
        .map(|sample| sample.retained)
        .sum()
    }
}

// Every allocation between the windows below is asserted by their sum, so
// nothing here may allocate outside a window. Nested windows reset the peak,
// so the enclosing window reconciles only what is retained.
fn lifecycle(kind: Parent) -> (Lifecycle, Sample) {
    measure(|| {
        let (parent, built) = measure(|| build(kind));
        let (selected, picked) = measure(|| parent.get("schema").unwrap().to_owned());
        assert_eq!(
            backend::native_selection(selected.view()),
            kind == Parent::Native
        );
        let ((set, registered), charged) = audited(|| measure(|| register([selected], BUDGET)));
        let set = set.unwrap_or_else(|_| panic!("{kind:?}: the selection must fit {BUDGET}"));
        // Ownership is read from arena identity before any text is touched.
        let ((), inspected) = measure(|| {
            let kept = &set.iter().next().unwrap().document;
            assert_ne!(
                backend::occurrence(kept.view()).0,
                backend::occurrence(parent.view()).0
            );
            assert_eq!(backend::node_id(kept), 0);
            assert_eq!(kept.view().len(), Some(0));
        });
        let ((), parent_dropped) = measure(|| drop(parent));
        let kept = &set.iter().next().unwrap().document;
        // The exports leave the window alive, so it retains exactly what the
        // caller now owns; their drop is measured on its own.
        let ((bytes, source), exported) = measure(move || (kept.bytes(), kept.original_source()));
        assert_eq!(&*bytes, b"{}");
        assert_eq!(&*source, b"{}");
        let native = kind == Parent::Native;
        assert_eq!(
            (
                matches!(bytes, Cow::Owned(_)),
                matches!(source, Cow::Owned(_))
            ),
            (native, native),
            "{kind:?}"
        );
        let ((), export_dropped) = measure(move || drop((bytes, source)));
        // Two exports held at once: a native owner renders each afresh, a
        // parsed owner lends the same bytes to both.
        let ((bytes, source, fresh), exported_again) = measure(move || {
            let (first, second) = (kept.bytes(), kept.bytes());
            let fresh = first.as_ptr() != second.as_ptr();
            (first.len(), kept.original_source().len(), fresh)
        });
        assert_eq!((bytes, source, fresh), (2, 2, native), "{kind:?}");
        let ((), set_dropped) = measure(|| drop(set));
        Lifecycle {
            built,
            selected: picked,
            registered,
            charged,
            inspected,
            parent_dropped,
            exported,
            export_dropped,
            exported_again,
            set_dropped,
        }
    })
}

#[test]
fn a_selection_beside_a_megabyte_sibling_detaches_and_reconciles_its_heap() {
    // Warm process and thread lazies on both paths before any window counts.
    for kind in PARENTS {
        lifecycle(kind);
    }
    for kind in PARENTS {
        let (r, total) = lifecycle(kind);
        eprintln!(
            "native-registration child kind={kind:?} parent={} registered_retained={} \
             registered_peak={} charge={} parent_drop={} export_retained={} export_peak={} \
             export_drop={} export_again_peak={} set_drop={} total={}",
            r.built.retained,
            r.registered.retained,
            r.registered.peak,
            r.charged,
            r.parent_dropped.retained,
            r.exported.retained,
            r.exported.peak,
            r.export_dropped.retained,
            r.exported_again.peak,
            r.set_dropped.retained,
            total.retained,
        );
        assert!(r.built.retained > 1_000_000, "{kind:?}");
        // Registration fits, and peaks, under the small budget and its own charge.
        assert!(r.registered.retained > 0, "{kind:?}");
        assert!((r.registered.retained as usize) < BUDGET, "{kind:?}");
        assert!(r.registered.peak < BUDGET, "{kind:?}");
        assert!(r.charged <= BUDGET, "{kind:?}");
        assert!(r.registered.peak <= r.charged, "{kind:?}");
        assert_eq!((r.inspected.peak, r.inspected.retained), (0, 0), "{kind:?}");
        // The set holds nothing of the parent: dropping it returns all of it.
        assert_eq!(
            r.parent_dropped.retained,
            -(r.built.retained + r.selected.retained),
            "{kind:?}: the parent drop must free the parent entirely while the set lives"
        );
        // A native owner renders two caller-owned buffers of at least `{}`
        // each; a parsed owner lends its own text and allocates nothing.
        match kind {
            Parent::Native => assert!(r.exported.retained >= 4, "{kind:?}"),
            Parent::Parsed => {
                assert_eq!((r.exported.peak, r.exported.retained), (0, 0), "{kind:?}")
            }
        }
        // The caller's drop releases exactly what it was handed, no more.
        assert_eq!(
            (r.export_dropped.peak, r.export_dropped.retained),
            (0, -r.exported.retained),
            "{kind:?}: the caller's drop must free exactly its own export"
        );
        // Every native access renders again, and keeps nothing once released.
        assert_eq!(r.exported_again.retained, 0, "{kind:?}");
        match kind {
            Parent::Native => assert!(r.exported_again.peak >= 6, "{kind:?}"),
            Parent::Parsed => assert_eq!(r.exported_again.peak, 0, "{kind:?}"),
        }
        assert!(r.exported.peak < BUDGET, "{kind:?}");
        assert!(r.exported_again.peak < BUDGET, "{kind:?}");
        // An export cached on the owner would leave the set drop freeing more
        // than the registration kept; a leaked owner would leave it all behind.
        assert_eq!(
            r.set_dropped.retained, -r.registered.retained,
            "{kind:?}: the set drop must free exactly its owner, which holds no export"
        );
        assert_eq!(
            r.windows(),
            total.retained,
            "{kind:?}: unmeasured allocation"
        );
        assert_eq!(total.retained, 0, "{kind:?}");
    }
}

struct Roots {
    built: Sample,
    refused: Sample,
    single: usize,
    arena: usize,
    shared: Sample,
    charged: usize,
    export: usize,
    borrowed: bool,
    released: Sample,
    refused_holding: bool,
    single_holding: usize,
}

fn roots(kind: Parent) -> Roots {
    let (root, built) = measure(|| build(kind));
    // Refused at once: nothing has exported the root's text.
    let (refusal, refused) = measure(|| exhausted(register([root.clone()], BUDGET)));
    assert!(refusal, "{kind:?}: a megabyte root must not fit {BUDGET}");
    let (set, single) = audited(|| register([root.clone()], LARGE).unwrap());
    drop(set);
    let arena = backend::retained_bytes(&root);
    let ((set, shared), charged) =
        audited(|| measure(|| register((0..64).map(|_| root.clone()), LARGE).unwrap()));
    assert_eq!(set.iter().count(), 64);
    drop(set);
    // Sharing one arena never lowers its single charge, and the shared
    // charge is an exact limit.
    assert!(register([root.clone()], single).is_ok(), "{kind:?}");
    assert!(exhausted(register([root.clone()], single - 1)), "{kind:?}");
    assert!(
        exhausted(register((0..64).map(|_| root.clone()), single - 1)),
        "{kind:?}"
    );
    assert!(
        register((0..64).map(|_| root.clone()), charged).is_ok(),
        "{kind:?}"
    );
    assert!(
        exhausted(register((0..64).map(|_| root.clone()), charged - 1)),
        "{kind:?}"
    );
    // Each export is the caller's, one at a time: released, it leaves nothing
    // on the root's owner.
    let ((export, borrowed), released) = measure(|| {
        let bytes = root.bytes();
        let (export, borrowed) = (bytes.len(), matches!(bytes, Cow::Borrowed(_)));
        drop(bytes);
        let source = root.original_source();
        assert_eq!(source.len(), export, "{kind:?}");
        (export, borrowed)
    });
    // While a caller holds an export, the root is still refused and charged
    // exactly as before any export.
    let held = root.original_source();
    let refused_holding = exhausted(register([root.clone()], BUDGET));
    let (set, single_holding) = audited(|| register([root.clone()], LARGE).unwrap());
    drop(set);
    drop(held);
    // An equal but independently built root is another arena, charged again.
    assert!(
        exhausted(register([root.clone(), build(kind)], charged)),
        "{kind:?}"
    );
    Roots {
        built,
        refused,
        single,
        arena,
        shared,
        charged,
        export,
        borrowed,
        released,
        refused_holding,
        single_holding,
    }
}

#[test]
fn a_large_root_is_refused_unexported_and_its_shared_arena_is_charged_once() {
    for kind in PARENTS {
        roots(kind);
    }
    for kind in PARENTS {
        let r = roots(kind);
        eprintln!(
            "native-registration root kind={kind:?} parent={} refused_retained={} \
             refused_peak={} single_charge={} arena={} shared_charge={} shared_retained={} \
             shared_peak={} export={} released_retained={} released_peak={} \
             single_holding={}",
            r.built.retained,
            r.refused.retained,
            r.refused.peak,
            r.single,
            r.arena,
            r.charged,
            r.shared.retained,
            r.shared.peak,
            r.export,
            r.released.retained,
            r.released.peak,
            r.single_holding,
        );
        // Refusal builds and exports nothing large; at most the parent's own
        // lazy synchronization backing is kept.
        assert!(r.refused.peak < BUDGET, "{kind:?}");
        assert!(
            (0..BUDGET as isize).contains(&r.refused.retained),
            "{kind:?}"
        );
        assert!(r.single >= r.arena, "{kind:?}");
        assert!(
            r.charged < r.single + r.arena,
            "{kind:?}: 64 clones of one root must not charge its arena twice"
        );
        // The arena and everything registering 64 clones allocated stay
        // within the shared charge.
        assert!(
            r.built.retained + r.refused.retained + (r.shared.peak as isize)
                <= (r.charged as isize),
            "{kind:?}"
        );
        // A parsed root lends its text; a native root renders one export at a
        // time, so the window peaks near one rendering and keeps none of it.
        assert!(r.export > 1_000_000, "{kind:?}");
        assert_eq!(r.borrowed, kind == Parent::Parsed, "{kind:?}");
        assert_eq!(
            r.released.retained, 0,
            "{kind:?}: an export must leave nothing on the root's owner"
        );
        match kind {
            Parent::Native => assert!(
                (r.export..3 * r.export + BUDGET).contains(&r.released.peak),
                "{kind:?}"
            ),
            Parent::Parsed => assert_eq!(r.released.peak, 0, "{kind:?}"),
        }
        // Root registration is unaffected by a caller's export.
        assert!(r.refused_holding, "{kind:?}");
        assert_eq!(r.single_holding, r.single, "{kind:?}");
    }
}
