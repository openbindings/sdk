//! Regressions for the native reservation: it charges a build's peak and what
//! its copy retains, which no later read grows, and nothing for JSON or Base64
//! a caller asks for, which the caller owns.
use super::super::{
    byte_range, escaped_pointer, node_count, number_nodes, retained_bytes, retained_reservation,
};
use super::*;
use base64::prelude::*;
use serde_json::json;
use std::borrow::Cow;
use std::sync::Arc;

fn native(value: &serde_json::Value) -> JsonValue {
    let value = JsonValue::from_native(value).expect("a native value");
    assert!(value.owner.is_native());
    value
}
// `{"pad": true, "op": <octets>}`, its leaf byte-backed.
fn octets(len: usize) -> JsonValue {
    let mut builder = crate::NativeBuilder::for_iterative_events(JsonLimits::default());
    builder.begin_object().unwrap();
    builder.key("pad").unwrap();
    builder.boolean(true).unwrap();
    builder.key("op").unwrap();
    builder.bytes(&vec![0xa5; len]).unwrap();
    builder.end().unwrap();
    let value = builder.finish().unwrap();
    assert!(value.get("op").unwrap().native_octets().is_some());
    value
}

// Parents whose `op` stresses one term each: a wide string; short strings
// whose decoded total just passes a power of two, so their buffer doubles;
// escapes; integer arrays filling three quarters of their slots, which the
// build trims; fractions kept as digits; an indexed object; nesting; and a
// byte-backed leaf shared with its parent.
fn shapes() -> Vec<(&'static str, JsonValue)> {
    let parent = |op: serde_json::Value| native(&json!({"pad": "p".repeat(4096), "op": op}));
    let short: Vec<_> = (0..=1024)
        .map(|i| if i < 1024 { "x".repeat(64) } else { "y".into() })
        .collect();
    // The deepest nesting a native conversion admits: the parent, 63
    // array-and-object pairs and one more array are 128 containers. A 64th
    // pair instead makes 129, which it refuses.
    let mut nested = json!(0);
    for _ in 0..63 {
        nested = json!([{"n": nested}, 1]);
    }
    let too_deep = json!({"pad": "p".repeat(4096), "op": [{"n": nested.clone()}, 1]});
    assert_eq!(
        JsonValue::from_native(&too_deep)
            .err()
            .map(|error| error.kind()),
        Some(crate::ValueConversionErrorKind::Limit)
    );
    let nested = json!([nested]);
    let indexed: serde_json::Map<_, _> = (0..40).map(|i| (format!("k{i}"), json!(i))).collect();
    vec![
        ("wide string", parent(json!("x".repeat(70_000)))),
        ("short strings", parent(json!(short))),
        ("escapes", parent(json!("\u{1}\"\\".repeat(5_000)))),
        (
            "768 integers",
            parent(json!((0..768).map(|i| i % 10).collect::<Vec<_>>())),
        ),
        (
            "1536 integers",
            parent(json!((0..1536).map(|i| i % 10).collect::<Vec<_>>())),
        ),
        (
            "wide integers",
            parent(json!((0..768).map(|i| u64::MAX - i).collect::<Vec<_>>())),
        ),
        (
            "fractions",
            parent(json!(
                (0..600).map(|i| f64::from(i) + 0.5).collect::<Vec<_>>()
            )),
        ),
        ("indexed object", parent(serde_json::Value::Object(indexed))),
        ("nesting", parent(nested)),
        ("octets", octets(30_000)),
    ]
}

#[test]
fn every_shape_fits_its_reservation_and_spells_its_range() {
    for (label, parent) in shapes() {
        let op = parent.get("op").unwrap();
        let bytes = byte_range(op).len();
        let reserved = operation_reservation(op).unwrap();
        assert_eq!(
            operation_snapshot(op, JsonLimits::default(), reserved - 1).err(),
            Some(SnapshotError::Storage),
            "{label}"
        );
        let copy = operation_snapshot(op, JsonLimits::default(), reserved)
            .unwrap_or_else(|error| panic!("{label}: {error:?} within {reserved} bytes"));
        assert!(!Arc::ptr_eq(&copy.owner, &parent.owner), "{label}");
        assert_eq!(node_count(copy.view()), node_count(op), "{label}");
        // A copy spells its selection exactly, byte for byte.
        let expected = op.text().into_owned();
        assert_eq!(expected.len(), bytes, "{label}");
        assert_eq!(copy.encoded_len(), bytes, "{label}");
        let held = retained_reservation(&copy);
        assert!(
            retained_bytes(&copy) + 128 == held && held <= reserved,
            "{label}: reserved {reserved}, the copy may hold {held}, retains {}",
            retained_bytes(&copy)
        );
        // The copy is its own root, whole without its parent; reading it every
        // way leaves its size and location as built.
        let (size, location) = (retained_bytes(&copy), copy.location());
        assert_eq!(
            (location.byte_offset, location.line, location.byte_column),
            (0, 1, 1),
            "{label}"
        );
        drop(parent);
        assert_eq!(copy.text(), expected, "{label}");
        assert_eq!(&*copy.bytes(), expected.as_bytes(), "{label}");
        assert_eq!(&*copy.original_source(), expected.as_bytes(), "{label}");
        let mut written = Vec::new();
        copy.write_json(&mut written).unwrap();
        assert_eq!(written, expected.as_bytes(), "{label}");
        assert_eq!(copy.location(), location, "{label}");
        assert_eq!(copy.encoded_len(), bytes, "{label}");
        assert_eq!(retained_bytes(&copy), size, "{label}");
        assert_eq!(retained_reservation(&copy), held, "{label}");
    }
}

#[test]
fn encoded_bytes_are_charged_at_least_twice_and_at_most_three_times() {
    for nodes in [1, 3, 4, 5, 17, 768, 1025, 1 << 20] {
        let base = native_reservation(nodes, 0).unwrap();
        for bytes in [0, 2, 4096, 262_154, 1 << 24] {
            let total = native_reservation(nodes, bytes).unwrap();
            // Payload buffers twice over, then the build's moved buffer: no
            // text export, binary form or checkpoints.
            assert!(
                (base + 2 * bytes..=base + 3 * bytes).contains(&total),
                "{nodes} nodes, {bytes} bytes: {total} beside {base}"
            );
        }
    }
    // Where a trimmed per-node vector outweighs the text, a byte adds only its
    // payload; where the text outweighs it, its payload's moved copy too.
    let step = |nodes, bytes| {
        native_reservation(nodes, bytes + 1).unwrap() - native_reservation(nodes, bytes).unwrap()
    };
    assert_eq!(step(1024, 0), 2);
    assert_eq!(step(1, 100_000), 3);
}

#[test]
fn a_native_owner_reserves_no_text_export_and_keeps_no_caller_export() {
    let object =
        native(&json!({"pad": "p".repeat(5000), "op": {"s": "é\u{1}", "n": [-0.5, u64::MAX]}}));
    let parents = [("object", object, false), ("octets", octets(3000), true)];
    for (label, parent, byte_backed) in parents {
        let pointer = escaped_pointer("/op".to_owned());
        let op = parent.get("op").unwrap();
        let before = retained_bytes(&parent);
        let whole = before + 128;
        assert_eq!(retained_reservation(&parent), whole, "{label}");
        assert_eq!(retained_reservation(&op.to_owned()), whole, "{label}");
        let (Cow::Owned(root), Cow::Owned(text)) = (parent.text(), op.text()) else {
            panic!("{label}: a native export was borrowed");
        };
        let range = byte_range(op);
        assert_eq!(root.len(), parent.encoded_len(), "{label}");
        assert_eq!(text, root[range.clone()], "{label}");
        assert_eq!(&*parent.bytes(), root.as_bytes(), "{label}");
        let source = op.to_owned().original_source().into_owned();
        assert_eq!(source, root.as_bytes(), "{label}");
        let mut written = Vec::new();
        op.write_json(&mut written).unwrap();
        assert_eq!(written, text.as_bytes(), "{label}");
        // A byte-backed `op` reads as Base64 generated for each caller anew;
        // any other is no string.
        assert_eq!(op.native_octets().is_some(), byte_backed, "{label}");
        if let Some(raw) = op.native_octets() {
            crate::probe::take();
            let Some(Cow::Owned(base64)) = op.as_str() else {
                panic!("{label}: byte-backed text was not the caller's own");
            };
            let again = op.as_str();
            assert!(
                matches!(&again, Some(Cow::Owned(own)) if *own == base64),
                "{label}"
            );
            assert_eq!(crate::probe::take().base64, 2, "{label}");
            assert_eq!(base64, BASE64_STANDARD.encode(raw), "{label}");
            assert_eq!(text, format!("\"{base64}\""), "{label}");
            assert_eq!(base64.len() + 2, op.encoded_len(), "{label}");
            let units: Vec<u16> = base64.encode_utf16().collect();
            assert_eq!(op.utf16_units(), Some(units), "{label}");
        } else {
            assert_eq!(op.as_str(), None, "{label}");
        }
        let location = op.location();
        assert_eq!(
            (location.byte_offset, location.line, location.byte_column),
            (range.start, 1, range.start + 1),
            "{label}"
        );
        let located = parent.locate(&pointer);
        assert_eq!(located.as_ref(), Some(&location), "{label}");
        assert_eq!(op.location(), location, "{label}");
        assert_eq!(op.encoded_len(), range.len(), "{label}");
        assert_eq!(
            retained_bytes(&parent),
            before,
            "{label}: an export grew its owner"
        );
        assert_eq!(retained_reservation(&parent), whole, "{label}");
    }
}

// `{"pad": true, "op": [...]}`: byte-backed leaves among digits, strings and
// containers, as only native events make them.
fn events() -> JsonValue {
    let mut builder = crate::NativeBuilder::for_iterative_events(JsonLimits::default());
    builder.begin_object().unwrap();
    builder.key("pad").unwrap();
    builder.boolean(true).unwrap();
    builder.key("op").unwrap();
    builder.begin_array().unwrap();
    for i in 0..300 {
        match i % 4 {
            0 => builder.bytes(&[0xa5; 6][..i % 7]).unwrap(),
            1 => builder.number(&format!("{i}.5")).unwrap(),
            2 => builder.string(&"x".repeat(i % 9)).unwrap(),
            _ => {
                builder.begin_array().unwrap();
                builder.bytes(&[1, 2, 3]).unwrap();
                builder.end().unwrap();
            }
        }
    }
    builder.end().unwrap();
    builder.end().unwrap();
    builder.finish().unwrap()
}

// Parents whose `op` stresses the per-node terms: integers filling 1024 slots
// exactly, so that nothing is trimmed; signed and wide integers; every kind of
// number among strings, literals and containers; a container closed before
// its parent, which doubles the items list; indexed objects inside an indexed
// object; and byte-backed leaves among digits and strings.
fn per_node_shapes() -> Vec<(&'static str, JsonValue)> {
    let parent = |op: serde_json::Value| native(&json!({"pad": "p".repeat(4096), "op": op}));
    let mixed: Vec<_> = (0..1000u32)
        .map(|i| match i % 10 {
            0 => json!(i),
            1 => json!(-i64::from(i)),
            2 => json!(f64::from(i) + 0.25),
            3 => json!(u64::MAX - u64::from(i)),
            4 => json!(format!("s{i}")),
            5 => json!(i % 3 == 0),
            6 => json!(null),
            7 => json!([i, "\u{1}"]),
            8 => json!({"k": i, "v": [0.5]}),
            _ => json!("é\"\\"),
        })
        .collect();
    let object = |i: usize| {
        serde_json::Value::Object((0..16).map(|k| (format!("k{k}"), json!(i + k))).collect())
    };
    let nested = (0..16).map(|i| (format!("o{i}"), object(i))).collect();
    let signed: Vec<_> = (0..1023i64)
        .map(|i| if i % 2 == 0 { i64::MIN + i } else { -i })
        .collect();
    vec![
        ("small integers", parent(json!(vec![7; 1023]))),
        ("signed integers", parent(json!(signed))),
        ("mixed", parent(json!(mixed))),
        ("items closed in turn", parent(json!([vec![0; 1022]]))),
        (
            "nested indexed objects",
            parent(serde_json::Value::Object(nested)),
        ),
        ("events", events()),
    ]
}

#[test]
fn every_buffer_a_copy_keeps_lies_within_its_own_term() {
    for (label, parent) in shapes().into_iter().chain(per_node_shapes()) {
        let op = parent.get("op").unwrap();
        let (nodes, bytes) = (node_count(op), byte_range(op).len());
        let slots = nodes.max(4).next_power_of_two();
        let reserved = operation_reservation(op).unwrap();
        let copy = operation_snapshot(op, JsonLimits::default(), reserved)
            .unwrap_or_else(|error| panic!("{label}: {error:?} within {reserved} bytes"));
        let held = copy.owner.native_held();
        // The owner is these buffers beside its counts, arena and storage.
        assert_eq!(
            retained_bytes(&copy),
            2 * size_of::<usize>()
                + size_of::<Arena>()
                + STORAGE
                + MUTEX_BOX
                + held.per_node
                + held.payload
                + held.unused,
            "{label}: a buffer the reservation does not name"
        );
        assert_eq!(held.unused, 0, "{label}");
        assert!(
            held.nodes <= slots && held.items <= 2 * slots,
            "{label}: {held:?} beside {slots} slots"
        );
        let per_node = node_storage(nodes, slots).unwrap();
        assert!(
            held.per_node <= per_node,
            "{label}: {held:?} beside {per_node} for {nodes} nodes"
        );
        assert!(
            held.payload <= 2 * bytes + 2 * 8,
            "{label}: {held:?} beside {bytes} bytes"
        );
        // Reading its text stores nothing: the owner keeps what was charged.
        let charged = retained_reservation(&copy);
        assert!(charged <= reserved, "{label}: {charged} beside {reserved}");
        assert_eq!(copy.text().len(), bytes, "{label}");
        assert!(copy.owner.source().is_empty(), "{label}");
        assert_eq!(retained_bytes(&copy) + 128, charged, "{label}");
        assert_eq!(retained_reservation(&copy), charged, "{label}");
    }
}

#[test]
fn a_container_closed_before_its_parent_doubles_the_items_past_the_slots() {
    let parent = native(&json!({"pad": "p".repeat(4096), "op": [vec![0; 1022]]}));
    let op = parent.get("op").unwrap();
    let slots = node_count(op);
    assert_eq!(slots, 1024);
    let reserved = operation_reservation(op).unwrap();
    let copy = operation_snapshot(op, JsonLimits::default(), reserved).unwrap();
    // 1022 items, then the outer array's one more.
    let held = copy.owner.native_held();
    assert!((slots + 1..=2 * slots).contains(&held.items), "{held:?}");
}

// What vectors holding `counts` entries of each kind reach: nothing for an
// empty kind, else the power of two that pushing them one at a time reaches.
fn held_by(counts: [usize; 5]) -> usize {
    counts
        .iter()
        .zip(KIND)
        .map(|(&count, record)| match count {
            0 => 0,
            _ => count.next_power_of_two().max(4) * record,
        })
        .sum()
}

#[test]
fn every_kind_is_charged_at_this_targets_own_record_sizes() {
    let word = size_of::<usize>();
    // A 12-byte kind and a parent link beside a two-word span.
    assert_eq!(size_of::<Node>(), 16 + 2 * word);
    assert_eq!((NUMBER_RECORD, OCTET_RECORD), (3 * word, 5 * word));
    // An id, a 128-bit magnitude, its sign and width, and forty inline
    // digits beside their once-flag.
    const {
        assert!(
            INTEGER_RECORD >= size_of::<u128>() + size_of::<usize>() + 42,
            "an integer record is narrower than its fields"
        );
    }
    assert_eq!(INTEGER_RECORD % align_of::<u128>(), 0);
    let check = |nodes: usize, counts: [usize; 5]| {
        let slots = nodes.max(4).next_power_of_two();
        let charged = node_storage(nodes, slots).unwrap();
        let held = slots * SHARED + held_by(counts);
        assert!(
            held <= charged,
            "{nodes} nodes as {counts:?} of {KIND:?}: {held} beside {charged}"
        );
    };
    // Every way of sharing a few nodes among all the kinds.
    for nodes in [1, 3, 4, 5, 8, 9, 16, 17, 33] {
        for a in 0..=nodes {
            for b in 0..=nodes - a {
                for c in 0..=nodes - a - b {
                    for d in 0..=nodes - a - b - c {
                        check(nodes, [a, b, c, d, nodes - a - b - c - d]);
                    }
                }
            }
        }
    }
    // Every split of more nodes between two kinds, either side of a power of two.
    for nodes in [63, 64, 65, 1023, 1024, 1025] {
        for first in 0..KIND.len() {
            for second in 0..KIND.len() {
                for share in 0..=nodes {
                    let mut counts = [0; 5];
                    counts[first] += share;
                    counts[second] += nodes - share;
                    check(nodes, counts);
                }
            }
        }
    }
}

#[test]
fn the_per_node_measure_is_checked_at_every_width() {
    assert_eq!(native_reservation(1 << (usize::BITS - 2), 0), None);
    assert_eq!(node_storage(usize::MAX, usize::MAX), None);
    let nodes = u32::MAX as usize;
    let measured = nodes
        .checked_next_power_of_two()
        .and_then(|slots| node_storage(nodes, slots));
    assert_eq!(native_reservation(nodes, 0).is_some(), measured.is_some());
    // The most nodes admitted round up to 2^32 slots: past a 32-bit `usize`,
    // so refused there, and measured on any wider target.
    if usize::BITS <= 32 {
        assert_eq!(native_reservation(nodes, 0), None);
    } else {
        assert!(native_reservation(nodes, 0).is_some());
    }
    // Doubling the encoded bytes is checked rather than wrapped, and a total
    // that fits a `usize` is still refused past `isize::MAX`, at any width.
    assert_eq!(native_reservation(1, usize::MAX / 2 + 1), None);
    assert_eq!(native_reservation(1, isize::MAX as usize / 2), None);
    assert!(native_reservation(1, 0).is_some());
}

// Owners whose text mixes every spelling, each read every way a caller can:
// multibyte names and values beside escapes, Base64, wide and fractional
// numbers, and the deepest nesting a native conversion admits. No read stores
// anything, and a position anywhere in the text agrees with the text itself.
#[test]
fn generated_reads_and_positions_keep_a_native_owner_unchanged() {
    let multibyte = native(&json!({
        "é😀": ["\u{1}é\"\\", -0.5, u64::MAX, i64::MIN, {"ü": "日本", "": []}],
        "n": null
    }));
    let inside = multibyte.text().find('😀').unwrap() + 1;
    assert_eq!(multibyte.owner.position(inside), None);
    let owners = shapes()
        .into_iter()
        .chain([("multibyte", multibyte), ("small octets", octets(40))]);
    for (label, value) in owners {
        let (bytes, reserved) = (retained_bytes(&value), retained_reservation(&value));
        assert_eq!(reserved, bytes + 128, "{label}");
        let text = value.text();
        assert_eq!(text.len(), value.encoded_len(), "{label}");
        assert_eq!(&*value.original_source(), text.as_bytes(), "{label}");
        let mut written = Vec::new();
        value.write_json(&mut written).unwrap();
        assert_eq!(written, text.as_bytes(), "{label}");
        for number in number_nodes(&value).flatten() {
            assert!(!number.is_empty(), "{label}");
        }
        // A selection exports exactly its own bytes of the owner's text, at its
        // own location; the octets owners' selections are Base64 each time.
        let op = value.get("op").unwrap_or_else(|| value.view());
        let range = byte_range(op);
        assert_eq!(op.text(), &text[range.clone()], "{label}");
        let location = op.location();
        assert_eq!(
            (location.byte_offset, location.line, location.byte_column),
            (range.start, 1, range.start + 1),
            "{label}"
        );
        let byte_backed = label.ends_with("octets");
        assert_eq!(op.native_octets().is_some(), byte_backed, "{label}");
        if let Some(raw) = op.native_octets() {
            let base64 = BASE64_STANDARD.encode(raw);
            assert!(
                matches!(op.as_str(), Some(Cow::Owned(own)) if own == base64),
                "{label}"
            );
            assert_eq!(op.text(), format!("\"{base64}\""), "{label}");
            let units: Vec<u16> = base64.encode_utf16().collect();
            assert_eq!(op.utf16_units(), Some(units), "{label}");
        }
        assert_eq!(op.location(), location, "{label}");
        // Every offset of a small text, a sample of a larger one, and its end.
        let step = text.len() / 1024 + 1;
        let ends = [text.len(), text.len() + 1];
        for offset in (0..=text.len()).step_by(step).chain(ends) {
            assert_eq!(
                value.owner.position(offset),
                text.get(..offset).map(|_| (1, offset + 1)),
                "{label}: offset {offset}"
            );
        }
        assert_eq!(retained_bytes(&value), bytes, "{label}");
        assert_eq!(retained_reservation(&value), reserved, "{label}");
    }
}
