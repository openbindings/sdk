//! Detach one selected operation value into an owner of its own, bounded
//! before anything is built. A native selection is copied by the native
//! builder, logical values directly, so neither its parent nor any JSON text is
//! materialized; a parsed selection keeps its exact standalone parse. A root is
//! returned as itself, as [`super::standalone`] returns it.
use crate::raw::{
    Arena, Node,
    native::{BUILDER, INDEXED_NAMES, INTEGER_RECORD, NUMBER_RECORD, OCTET_RECORD, STORAGE},
};
use crate::{JsonLimits, JsonRef, JsonValue};

/// Why a selection was not detached. A refusal leaves nothing behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// The selection holds more nodes than the limits admit.
    Nodes,
    /// The selection's encoded byte range exceeds the limits.
    Bytes,
    /// The selection nests deeper than the limits admit.
    Depth,
    /// The reservation overflows or exceeds the caller's budget.
    Storage,
    /// The builder or parser refused the selection; its partial owner is dropped.
    Build,
}

/// The bytes detaching `value` may retain, checked; `None` on overflow. A root
/// and a parsed selection keep their exact [`super::retained_reservation`]. A
/// native selection is bounded from its node count and encoded byte range
/// alone, reading neither its parent nor its siblings.
pub fn operation_reservation(value: JsonRef<'_>) -> Option<usize> {
    reservation(
        value,
        super::node_count(value),
        super::byte_range(value).len(),
    )
}
fn reservation(value: JsonRef<'_>, nodes: usize, bytes: usize) -> Option<usize> {
    if value.id == 0 || !value.owner.is_native() {
        return Some(super::retained_reservation(&value.to_owned()));
    }
    native_reservation(nodes, bytes)
}
// The most a native build holds at once, and the whole owner it may come to
// retain, so that no later use of the copy outgrows its charge. A built owner
// stores nothing more: JSON and Base64 a caller asks for are streamed or
// returned owned, never kept by the owner.
fn native_reservation(nodes: usize, bytes: usize) -> Option<usize> {
    // The capacity a vector grown one entry at a time reaches.
    let slots = nodes.max(4).checked_next_power_of_two()?;
    // Payloads, together at most twice the encoded range: decoded strings
    // and number digits, each no longer than its own token, in buffers grown
    // by doubling past their first eight bytes, and shared binary bytes,
    // which even padded to a word take at most twice their Base64 and
    // quotes. A native owner keeps no source text, so it
    // has no position checkpoints either.
    let payloads = bytes.checked_mul(2)?;
    // One buffer is moved at a time while building, its old and new copies
    // both live: a payload's other copy holds at most the encoded range, and
    // a per-node vector's at most three quarters of its slots, since it is
    // grown by doubling and trimmed only with a quarter spare; the items
    // list's old copy holds fewer items than there are nodes.
    let transient = bytes.max((slots / 4 * 3).checked_mul(RECORD)?);
    node_storage(nodes, slots)?
        .checked_add(payloads)?
        .checked_add(transient)?
        .checked_add(FIXED)
        .filter(|&total| total <= isize::MAX as usize)
}
// Every per-node vector a build of `nodes` may hold at once, by capacity.
fn node_storage(nodes: usize, slots: usize) -> Option<usize> {
    let shared = slots.checked_mul(SHARED)?;
    // Each node is of one kind, so at most one kind's entries number more
    // than half the slots; each other kind's fit in half, or in its first
    // four.
    let kinds = slots
        .checked_mul(WIDEST_KIND)?
        .checked_add((slots / 2).max(4).checked_mul(KINDS - WIDEST_KIND)?)?;
    // Member names and their values are distinct nodes below the root, and
    // each indexed object has names of its own: index entries are pushed one
    // per indexed object, and their name slots allocated once, exactly.
    let names = nodes.saturating_sub(1) / 2;
    let objects = names / INDEXED_NAMES;
    let indexes = if objects == 0 {
        0
    } else {
        objects
            .checked_next_power_of_two()?
            .max(4)
            .checked_mul(size_of::<(u32, std::ops::Range<usize>, usize)>())?
            .checked_add(names.checked_mul(size_of::<(u64, u32)>())?)?
    };
    shared.checked_add(kinds)?.checked_add(indexes)
}
// Every node's record and pending entry, and two items: the items list grows
// by a whole container's items at once, so its capacity can reach twice them.
const SHARED: usize = size_of::<Node>() + 3 * size_of::<u32>();
// The entries one node of each kind adds: a string's decoded end, an
// integer's record, another number's digit range, a byte-backed string's
// record, and an open container's copy frame beside its builder frame, a few
// flags within four bytes.
const KIND: [usize; 5] = [
    size_of::<usize>(),
    INTEGER_RECORD,
    NUMBER_RECORD,
    OCTET_RECORD,
    size_of::<(JsonRef<'static>, usize)>() + FRAME,
];
const FRAME: usize = size_of::<u32>();
const _: () = assert!(
    crate::NativeBuilder::FRAME <= FRAME,
    "a builder frame outgrows its charge"
);
const KINDS: usize = total(&KIND);
const WIDEST_KIND: usize = widest(&KIND);
// The widest entry of a vector grown or trimmed while the others are held.
const RECORD: usize = widest(&[
    size_of::<Node>(),
    size_of::<(u32, std::ops::Range<usize>, usize)>(),
    WIDEST_KIND,
]);
// The boxed builder, released only once its arena and storage are moved
// into the owner; the owner's counts and arena and its boxed storage; the
// pthread box `Arena::retained_bytes` counts on Apple; the synchronization
// backing a root reservation adds; and each payload buffer's first eight
// bytes.
const FIXED: usize =
    BUILDER + 2 * size_of::<usize>() + size_of::<Arena>() + STORAGE + MUTEX_BOX + 128 + 2 * 8;
const MUTEX_BOX: usize = if cfg!(target_vendor = "apple") { 64 } else { 0 };
const fn widest(sizes: &[usize]) -> usize {
    let (mut at, mut most) = (0, 0);
    while at < sizes.len() {
        if sizes[at] > most {
            most = sizes[at];
        }
        at += 1;
    }
    most
}
const fn total(sizes: &[usize]) -> usize {
    let (mut at, mut sum) = (0, 0);
    while at < sizes.len() {
        sum += sizes[at];
        at += 1;
    }
    sum
}

/// Whether `value` is a non-root selection of a natively built owner: the
/// selections this module detaches without its parent's text. Constant time.
pub fn native_selection(value: JsonRef<'_>) -> bool {
    value.id != 0 && value.owner.is_native()
}

/// Detach `value` under `limits` and `budget` bytes. Its node count, encoded
/// bytes, [`operation_reservation`] and depth are checked first, in that
/// order, so a refusal builds nothing and an unaffordable selection is never
/// walked; a failure while building returns no partial value. A native copy
/// whose [`super::retained_reservation`] exceeds its reservation is refused as
/// [`SnapshotError::Storage`] and dropped before it is returned.
pub fn operation_snapshot(
    value: JsonRef<'_>,
    limits: JsonLimits,
    budget: usize,
) -> Result<JsonValue, SnapshotError> {
    if value.id == 0 {
        return Ok(value.to_owned());
    }
    let nodes = super::node_count(value);
    if nodes > limits.max_nodes.min(u32::MAX as usize) {
        return Err(SnapshotError::Nodes);
    }
    let bytes = super::byte_range(value).len();
    if bytes > limits.max_bytes {
        return Err(SnapshotError::Bytes);
    }
    let reserved = reservation(value, nodes, bytes)
        .filter(|&reserved| reserved <= budget)
        .ok_or(SnapshotError::Storage)?;
    // Nesting never exceeds the node count, so only a tighter limit is walked.
    if nodes > limits.max_depth && !super::depth_at_most(&value.to_owned(), limits.max_depth) {
        return Err(SnapshotError::Depth);
    }
    if !value.owner.is_native() {
        return JsonValue::parse_with_limits(value.text().as_bytes(), limits)
            .map_err(|_| SnapshotError::Build);
    }
    let mut builder = crate::NativeBuilder::for_iterative_events(limits);
    builder.copy(value).map_err(|_| SnapshotError::Build)?;
    within_reservation(
        builder.finish().map_err(|_| SnapshotError::Build)?,
        reserved,
    )
}
// The caller has charged `reserved` for the copy; one that could retain more
// is dropped here, so an underestimate is refused rather than returned.
fn within_reservation(copy: JsonValue, reserved: usize) -> Result<JsonValue, SnapshotError> {
    if super::retained_reservation(&copy) > reserved {
        return Err(SnapshotError::Storage);
    }
    Ok(copy)
}

#[cfg(test)]
mod reservation_tests;

#[cfg(test)]
mod tests {
    use super::super::{
        byte_range, depth, member_at, node_count, retained_bytes, retained_reservation,
    };
    use super::*;
    use crate::JsonKind;
    use serde_json::json;
    use std::sync::Arc;

    const BUDGET: usize = 32 * 1024;

    fn native(value: &serde_json::Value) -> JsonValue {
        let value = JsonValue::from_native(value).expect("a native value");
        assert!(value.owner.is_native());
        value
    }
    // Logical equality through the public views; names are distinct here.
    fn same(left: JsonRef<'_>, right: JsonRef<'_>) {
        let mut pending = vec![(left, right)];
        while let Some((left, right)) = pending.pop() {
            assert_eq!(left.kind(), right.kind());
            assert_eq!(left.len(), right.len());
            match left.kind() {
                JsonKind::Object => {
                    for member in left.members().unwrap() {
                        let name = member.name.as_str().unwrap();
                        pending.push((member.value, right.get(&name).expect(&name)));
                    }
                }
                JsonKind::Array => {
                    pending.extend(left.elements().unwrap().zip(right.elements().unwrap()));
                }
                JsonKind::Number => {
                    let (l, r) = (left.as_number().unwrap(), right.as_number().unwrap());
                    assert_eq!(l, r);
                    assert_eq!(l.canonical_text(64), r.canonical_text(64));
                }
                JsonKind::String => assert_eq!(left.utf16_units(), right.utf16_units()),
                _ => assert_eq!(left.as_bool(), right.as_bool()),
            }
        }
    }
    // The copy's retained reservation within what detaching `source`
    // reserved, and its text `source`'s own byte for byte; exporting that
    // text, the caller's own, leaves the copy's size as built.
    fn assert_within(label: &str, source: JsonRef<'_>, copy: &JsonValue) {
        let reserved = operation_reservation(source).unwrap();
        let (bytes, built) = (retained_bytes(copy), retained_reservation(copy));
        assert_eq!(copy.text(), source.text(), "{label}");
        assert_eq!(copy.encoded_len(), byte_range(source).len(), "{label}");
        assert_eq!(
            (retained_bytes(copy), retained_reservation(copy)),
            (bytes, built),
            "{label}: an export grew the copy"
        );
        assert!(
            built <= reserved,
            "{label}: reserved {reserved} bytes but retained {built} \
             for {} nodes, {} bytes",
            node_count(source),
            byte_range(source).len(),
        );
    }

    #[test]
    fn a_tiny_operation_beside_a_large_sibling_fits_32_kib_in_either_order() {
        let big = "x".repeat(1_000_000);
        for op_first in [true, false] {
            let (op_name, big_name) = if op_first { ("a", "b") } else { ("b", "a") };
            let mut members = serde_json::Map::new();
            members.insert(op_name.into(), json!({}));
            members.insert(big_name.into(), json!(big));
            let parent = native(&serde_json::Value::Object(members));
            let op = parent.get(op_name).unwrap();
            let position = usize::from(!op_first);
            assert_eq!(member_at(parent.view(), position).unwrap().value.id, op.id);
            let (owners, parent_bytes) =
                (Arc::strong_count(&parent.owner), retained_bytes(&parent));
            assert!(parent_bytes > 1_000_000);
            assert_eq!((node_count(op), byte_range(op).len()), (1, 2));

            let reserved = operation_reservation(op).unwrap();
            assert!(reserved <= BUDGET, "{reserved}");
            let limits = JsonLimits {
                max_bytes: 2,
                max_depth: 1,
                max_nodes: 1,
            };
            let snapshot = operation_snapshot(op, limits, BUDGET).unwrap();
            assert!(!Arc::ptr_eq(&snapshot.owner, &parent.owner));
            assert_eq!(snapshot.kind(), JsonKind::Object);
            assert_eq!(snapshot.view().len(), Some(0));
            assert!(retained_reservation(&snapshot) <= reserved);
            // The parent neither grew nor gained an owner.
            assert_eq!(Arc::strong_count(&parent.owner), owners);
            assert_eq!(retained_bytes(&parent), parent_bytes);
            drop(parent);
            assert_eq!(snapshot.view().len(), Some(0));
        }
    }

    #[test]
    fn snapshots_copy_escaped_names_empty_children_wide_and_negative_numbers() {
        let operation = json!({
            "quote\"back\\slash": {"line\nfeed\t": "tab\u{1}"},
            "~/": [],
            "": {},
            "é😀": "",
            "numbers": [9007199254740993u64, u64::MAX, -9007199254740993i64, i64::MIN, -1, 0, -0.5],
            "nested": [[[{"deep": [true, false, null]}]], {"a": {"b": {"c": []}}}]
        });
        let oracle = JsonValue::parse(concat!(
            r#"{"quote\"back\\slash":{"line\nfeed\t":"tab\u0001"},"~/":[],"":{},"é😀":"","#,
            r#""numbers":[9007199254740993,18446744073709551615,-9007199254740993,"#,
            r#"-9223372036854775808,-1,0,-0.5],"#,
            r#""nested":[[[{"deep":[true,false,null]}]],{"a":{"b":{"c":[]}}}]}"#
        ))
        .unwrap();
        let parent =
            native(&json!({"before": [1, {"x": "y"}], "operation": operation, "z": "tail"}));
        let op = parent.get("operation").unwrap();
        same(op, oracle.view());
        let (owners, parent_bytes) = (Arc::strong_count(&parent.owner), retained_bytes(&parent));

        let snapshot = operation_snapshot(op, JsonLimits::default(), usize::MAX).unwrap();
        same(snapshot.view(), oracle.view());
        assert_eq!(node_count(snapshot.view()), node_count(op));
        assert_within("operation", op, &snapshot);
        let number = |pointer| snapshot.at(pointer).unwrap().as_number().unwrap();
        assert_eq!(number("/numbers/0").to_u64(), Some(9007199254740993));
        assert_eq!(number("/numbers/1").to_u64(), Some(u64::MAX));
        assert_eq!(number("/numbers/2").to_i64(), Some(-9007199254740993));
        assert_eq!(number("/numbers/3").to_i64(), Some(i64::MIN));
        assert_eq!(snapshot.at("/~0~1").unwrap().len(), Some(0));

        // Each child alone, empty containers and scalars included.
        for member in op.members().unwrap() {
            let name = member.name.as_str().unwrap();
            let child = operation_snapshot(member.value, JsonLimits::default(), BUDGET).unwrap();
            same(child.view(), oracle.get(&name).unwrap());
            assert_within(&name, member.value, &child);
        }
        assert_eq!(Arc::strong_count(&parent.owner), owners);
        assert_eq!(retained_bytes(&parent), parent_bytes);
    }

    #[test]
    fn dense_integer_arrays_stay_within_their_reservation() {
        // Wide, negative and small integers, every element a number leaf.
        let dense = |len: usize| -> serde_json::Value {
            (0..len)
                .map(|i| match i % 5 {
                    0 => json!(u64::MAX - i as u64),
                    1 => json!(i64::MIN + i as i64),
                    2 => json!(-(i as i64)),
                    3 => json!(9007199254740993u64 + i as u64),
                    _ => json!(i),
                })
                .collect()
        };
        for len in [1, 4, 16, 17, 255, 1024, 4096] {
            let parent = native(&json!({"pad": "p".repeat(4096), "ints": dense(len), "z": [0]}));
            let ints = parent.get("ints").unwrap();
            let reserved = operation_reservation(ints).unwrap();
            if len <= 16 {
                assert!(reserved <= BUDGET, "{len} integers reserve {reserved}");
            }
            assert_eq!(
                operation_snapshot(ints, JsonLimits::default(), reserved - 1).err(),
                Some(SnapshotError::Storage)
            );
            let copy = operation_snapshot(ints, JsonLimits::default(), reserved).unwrap();
            same(copy.view(), ints);
            assert_eq!(
                copy.at("/0").unwrap().as_number().unwrap().to_u64(),
                Some(u64::MAX)
            );
            assert_within(&format!("{len} integers"), ints, &copy);
        }
    }

    #[test]
    fn a_copy_retaining_more_than_its_reservation_is_refused() {
        let parent = native(&json!({"op": {"n": [u64::MAX, i64::MIN, -0.5]}, "z": "tail"}));
        let op = parent.get("op").unwrap();
        let copy = operation_snapshot(op, JsonLimits::default(), usize::MAX).unwrap();
        let retained = retained_reservation(&copy);
        assert_eq!(
            within_reservation(copy.clone(), retained - 1).err(),
            Some(SnapshotError::Storage)
        );
        assert!(within_reservation(copy, retained).is_ok());
    }

    #[test]
    fn each_limit_refuses_before_building_and_leaves_nothing() {
        let parent =
            native(&json!({"operation": {"a": [[1, 2]], "b": "text"}, "pad": "p".repeat(4096)}));
        let op = parent.get("operation").unwrap();
        let (nodes, bytes, depth) = (node_count(op), byte_range(op).len(), depth(&op.to_owned()));
        assert_eq!((nodes, depth), (8, 3));
        let reserved = operation_reservation(op).unwrap();
        let exact = JsonLimits {
            max_bytes: bytes,
            max_depth: depth,
            max_nodes: nodes,
        };
        let (owners, parent_bytes) = (Arc::strong_count(&parent.owner), retained_bytes(&parent));
        for (limits, budget, error) in [
            (
                JsonLimits {
                    max_nodes: nodes - 1,
                    ..exact
                },
                reserved,
                SnapshotError::Nodes,
            ),
            (
                JsonLimits {
                    max_bytes: bytes - 1,
                    ..exact
                },
                reserved,
                SnapshotError::Bytes,
            ),
            (
                JsonLimits {
                    max_depth: depth - 1,
                    ..exact
                },
                reserved,
                SnapshotError::Depth,
            ),
            (exact, reserved - 1, SnapshotError::Storage),
        ] {
            assert_eq!(operation_snapshot(op, limits, budget).err(), Some(error));
            assert_eq!(Arc::strong_count(&parent.owner), owners);
            assert_eq!(retained_bytes(&parent), parent_bytes);
        }
        let snapshot = operation_snapshot(op, exact, reserved).unwrap();
        same(snapshot.view(), op);
        assert_eq!(Arc::strong_count(&parent.owner), owners);

        // The measure is checked rather than saturated.
        assert_eq!(native_reservation(usize::MAX, 0), None);
        assert_eq!(native_reservation(1, usize::MAX), None);
        assert!(native_reservation(1, 2).unwrap() <= native_reservation(5, 2).unwrap());
    }

    #[test]
    fn roots_and_parsed_selections_keep_their_existing_storage() {
        let none = JsonLimits {
            max_bytes: 0,
            max_depth: 0,
            max_nodes: 0,
        };
        let root = native(&json!({"a": 1}));
        assert_eq!(
            operation_reservation(root.view()),
            Some(retained_reservation(&root))
        );
        let same_root = operation_snapshot(root.view(), none, 0).unwrap();
        assert!(Arc::ptr_eq(&same_root.owner, &root.owner));

        let parsed = JsonValue::parse(
            r#"{"pad":[0,0,0],"op":{"n":1.0,"s":"a","big":9007199254740993,"neg":-0}}"#,
        )
        .unwrap();
        assert!(!parsed.owner.is_native());
        let same_root = operation_snapshot(parsed.view(), none, 0).unwrap();
        assert!(Arc::ptr_eq(&same_root.owner, &parsed.owner));
        let op = parsed.get("op").unwrap();
        let reserved = operation_reservation(op).unwrap();
        assert_eq!(reserved, retained_reservation(&op.to_owned()));
        assert_eq!(
            operation_snapshot(op, JsonLimits::default(), reserved - 1).err(),
            Some(SnapshotError::Storage)
        );
        let snapshot = operation_snapshot(op, JsonLimits::default(), reserved).unwrap();
        assert!(!Arc::ptr_eq(&snapshot.owner, &parsed.owner));
        assert_eq!(snapshot.text(), op.text());
        assert!(retained_bytes(&snapshot) <= reserved);
    }

    #[test]
    fn copies_keep_a_negative_zero_apart_from_a_typed_integer_zero() {
        // `-0` scanned into a native owner and parsed into a text owner, and a
        // native typed integer zero: one value, which each copy spells as given.
        let mut builder = crate::NativeBuilder::for_iterative_events(JsonLimits::default());
        builder.begin_object().unwrap();
        builder.key("pad").unwrap();
        builder.boolean(true).unwrap();
        builder.key("op").unwrap();
        builder.number("-0").unwrap();
        builder.end().unwrap();
        let scanned = builder.finish().unwrap();
        let typed = native(&json!({"pad": true, "op": 0}));
        let parsed = JsonValue::parse(r#"{"pad":true,"op":-0}"#).unwrap();
        let detach = |parent: &JsonValue| {
            let op = parent.get("op").unwrap();
            let copy = operation_snapshot(op, JsonLimits::default(), BUDGET).unwrap();
            assert!(!Arc::ptr_eq(&copy.owner, &parent.owner));
            assert_eq!(copy.owner.is_native(), parent.owner.is_native());
            assert_eq!(copy.text(), op.text());
            assert_eq!(copy.view().integer_parts(), op.integer_parts());
            copy
        };
        let (scanned, typed, parsed) = (detach(&scanned), detach(&typed), detach(&parsed));
        assert_eq!(scanned.view().number_text(), Some("-0"));
        assert_eq!(parsed.view().number_text(), Some("-0"));
        assert_eq!(typed.view().number_text(), Some("0"));
        // Only the typed zero is an integer record; a scanned `-0` keeps its digits.
        assert_eq!(typed.view().integer_parts(), Some((false, 0)));
        assert_eq!(scanned.view().integer_parts(), None);
        for zero in [&scanned, &parsed] {
            same(zero.view(), typed.view());
            assert_eq!(zero.view().as_number().unwrap().to_i64(), Some(0));
        }
    }
}
