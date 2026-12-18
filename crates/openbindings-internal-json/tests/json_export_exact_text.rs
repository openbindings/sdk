//! JSON export (`export_json`, `write_json`) of parsed and native values.
//!
//! Expected text is spelled by hand or by the small encoders below, never by
//! the crate. Parsed values export their exact source token; native values the
//! compact form: controls as lowercase `\u00xx`, quote and backslash escaped,
//! everything else raw, binary strings as standard padded Base64, numbers as
//! their exact numeral.
//!
//! Native values are built by `JsonValue::from_native(&typed)` with
//! `typed: impl serde::Serialize`, returning
//! `Result<JsonValue, ValueConversionError>`; `serialize_bytes` becomes
//! octets. Inputs given to [`native`] are valid, so it unwraps; only the depth
//! refusals use [`try_native`]. The constructor admits at most
//! [`NATIVE_MAX_DEPTH`] containers, counting the root.
use openbindings_internal_json::{
    InputErrorKind, JsonLimits, JsonValue, ValueConversionError, ValueConversionErrorKind,
};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::io::{self, Write};

/// The native constructor's hard nesting bound, counting the root container.
const NATIVE_MAX_DEPTH: usize = 128;

fn try_native<T: Serialize>(typed: &T) -> Result<JsonValue, ValueConversionError> {
    JsonValue::from_native(typed)
}

fn native<T: Serialize>(typed: &T) -> JsonValue {
    try_native(typed).unwrap()
}

/// `depth` nested arrays around the leaf `1`: exactly `depth` containers.
fn nested_arrays(depth: usize) -> Value {
    let mut arrays = json!(1);
    for _ in 0..depth {
        arrays = Value::Array(vec![arrays]);
    }
    arrays
}

/// `depth` objects, each `{"a": ...}`, around `{}`: exactly `depth + 1` containers.
fn nested_objects(depth: usize) -> Value {
    let mut objects = json!({});
    for _ in 0..depth {
        objects = json!({ "a": objects });
    }
    objects
}

/// A binary string, serialized through `serialize_bytes`.
struct Octets<'a>(&'a [u8]);
impl Serialize for Octets<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

/// Standard padded Base64, written independently of the `base64` crate.
fn base64(octets: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for group in octets.chunks(3) {
        let b = [
            group[0],
            *group.get(1).unwrap_or(&0),
            *group.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (at, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            // A group of k octets yields k + 1 characters, then padding.
            if at <= group.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Accepts one byte per call, refusing every other call as interrupted.
#[derive(Default)]
struct Trickle {
    out: Vec<u8>,
    calls: usize,
}
impl Write for Trickle {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.calls += 1;
        if self.calls % 2 == 1 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let Some(&first) = bytes.first() else {
            return Ok(0);
        };
        self.out.push(first);
        Ok(1)
    }
    fn flush(&mut self) -> io::Result<()> {
        panic!("write_json must not flush")
    }
}

/// Accepts up to three bytes per call and fails on zero-based call `fail_at`.
/// Every call is counted, the refused one and any after it included.
struct FailAt {
    out: Vec<u8>,
    calls: usize,
    fail_at: usize,
}
impl Write for FailAt {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let call = self.calls;
        self.calls += 1;
        if call >= self.fail_at {
            return Err(io::Error::other("review stop"));
        }
        let n = bytes.len().min(3);
        self.out.extend_from_slice(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Short and interrupted writes yield the exact text; each failure point
/// returns the writer's own error with a clean prefix already written. The
/// first 256 failure points are all tried, then a stride, so long texts stay
/// cheap while every piece boundary near the start is still covered.
fn assert_streams(value: &JsonValue, expected: &str) {
    let mut trickle = Trickle::default();
    value.write_json(&mut trickle).unwrap();
    assert_eq!(String::from_utf8(trickle.out).unwrap(), expected);

    let stride = (expected.len() / 256).max(1);
    let mut fail_at = 0;
    loop {
        let mut writer = FailAt {
            out: Vec::new(),
            calls: 0,
            fail_at,
        };
        match value.write_json(&mut writer) {
            Ok(()) => {
                assert_eq!(writer.out, expected.as_bytes());
                break;
            }
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::Other);
                assert_eq!(error.to_string(), "review stop");
                assert!(
                    expected.as_bytes().starts_with(&writer.out),
                    "failure at call {fail_at} wrote a non-prefix"
                );
                // The error ends the export: no write after the refused one.
                assert_eq!(writer.calls, fail_at + 1, "write_json wrote after an error");
                // Each accepted call wrote at least one byte, so a refusal
                // with nothing left to write means extra calls.
                assert!(fail_at < expected.len(), "write_json never completed");
            }
        }
        fail_at += if fail_at < 256 { 1 } else { stride };
    }
}

/// Native export is owned, sized exactly by the node's span, streams the same
/// text, and parses back to itself.
fn assert_native(value: &JsonValue, expected: &str) {
    let exported = value.export_json();
    let Cow::Owned(text) = &exported else {
        panic!("a native export is owned");
    };
    assert_eq!(text, expected);
    // `with_capacity(span.len())` gives exactly len only if the span matches
    // the walk's output, the invariant every closing bracket depends on.
    assert_eq!(
        text.capacity(),
        text.len(),
        "native span length differs from output"
    );
    assert_streams(value, expected);
    assert_eq!(JsonValue::parse(text.as_str()).unwrap().text(), expected);
}

#[test]
fn parsed_selection_exports_its_exact_borrowed_token() {
    let source = r#" { "a" : [ 1.50e+0 , "A\/" , { } ] , "b" : -0 } "#;
    let value = JsonValue::parse(source).unwrap();
    let a = value.get("a").unwrap();
    let exported = a.export_json();
    assert!(matches!(exported, Cow::Borrowed(_)));
    assert_eq!(exported, r#"[ 1.50e+0 , "A\/" , { } ]"#);
    assert_eq!(exported.as_ptr(), a.text().as_ptr());
    assert_eq!(a.element(0).unwrap().export_json(), "1.50e+0");
    assert_eq!(a.element(2).unwrap().export_json(), "{ }");
    assert_eq!(value.get("b").unwrap().export_json(), "-0");
    let name = value.view().members().unwrap().next().unwrap().name;
    assert_eq!(name.export_json(), r#""a""#);
    assert_eq!(value.export_json(), source.trim());
    assert_streams(&value, source.trim());
    assert_streams(&a.to_owned(), r#"[ 1.50e+0 , "A\/" , { } ]"#);
}

#[test]
fn write_zero_is_refused_not_looped() {
    struct Zero;
    impl Write for Zero {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Ok(0)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let parsed = JsonValue::parse("[1]").unwrap();
    assert_eq!(
        parsed.write_json(&mut Zero).unwrap_err().kind(),
        io::ErrorKind::WriteZero
    );
    let built = native(&json!([1]));
    assert_eq!(
        built.write_json(&mut Zero).unwrap_err().kind(),
        io::ErrorKind::WriteZero
    );
}

#[test]
fn a_reentrant_writer_may_export_the_same_value() {
    struct Reenter<'a> {
        value: &'a JsonValue,
        out: Vec<u8>,
        nested: usize,
    }
    impl Write for Reenter<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut inner = Vec::new();
            self.value.write_json(&mut inner)?;
            assert_eq!(inner, self.value.export_json().as_bytes());
            self.nested += 1;
            self.out.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let expected = r#"{"a":[1,"\u0000"],"b":{}}"#;
    for value in [
        JsonValue::parse(expected).unwrap(),
        native(&json!({"a": [1, "\u{0}"], "b": {}})),
    ] {
        let mut writer = Reenter {
            value: &value,
            out: Vec::new(),
            nested: 0,
        };
        value.write_json(&mut writer).unwrap();
        assert_eq!(writer.out, expected.as_bytes());
        assert!(writer.nested > 0);
    }
}

#[test]
fn a_panicking_writer_leaves_the_value_exportable() {
    struct Panics;
    impl Write for Panics {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("review writer panic")
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let value = native(&json!({"a": [true, null]}));
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = value.write_json(&mut Panics);
    }));
    assert!(unwound.is_err());
    assert_native(&value, r#"{"a":[true,null]}"#);
}

#[test]
fn native_selections_never_reach_parents_or_siblings() {
    let value = native(&json!({
        "a": [1, [2, [3]], {"k": []}],
        "b": {"c": {"d": {}}},
        "e": 4
    }));
    assert_native(
        &value,
        r#"{"a":[1,[2,[3]],{"k":[]}],"b":{"c":{"d":{}}},"e":4}"#,
    );
    let a = value.get("a").unwrap();
    let cases = [
        (a, r#"[1,[2,[3]],{"k":[]}]"#),
        (a.element(0).unwrap(), "1"),
        (a.element(1).unwrap(), "[2,[3]]"),
        // Last items close several containers: none of their brackets belong.
        (a.at("/1/1").unwrap(), "[3]"),
        (a.at("/1/1/0").unwrap(), "3"),
        (a.element(2).unwrap(), r#"{"k":[]}"#),
        (a.at("/2/k").unwrap(), "[]"),
        (value.at("/b/c").unwrap(), r#"{"d":{}}"#),
        (value.at("/b/c/d").unwrap(), "{}"),
        (value.get("e").unwrap(), "4"),
    ];
    for (selection, expected) in cases {
        assert_native(&selection.to_owned(), expected);
    }
    // A member-name selection is its string alone, without colon or value.
    let names: Vec<_> = value
        .view()
        .members()
        .unwrap()
        .map(|member| member.name.export_json().into_owned())
        .collect();
    assert_eq!(names, [r#""a""#, r#""b""#, r#""e""#]);
}

#[test]
fn native_strings_escape_only_controls_quote_and_backslash() {
    let mut text: String = (0u8..0x20).map(char::from).collect();
    text.push_str("\"\\/\u{7f}\u{80}\u{2028}\u{2029}\u{feff}é😀\u{10ffff}");
    let mut spelled = String::from("\"");
    for control in 0u8..0x20 {
        spelled.push_str(&format!("\\u{control:04x}"));
    }
    // The hand spelling itself: six bytes each, lowercase hex digits.
    assert_eq!(spelled.len(), 1 + 32 * 6);
    assert!(spelled.starts_with(r#""\u0000\u0001"#));
    assert!(spelled.contains(r"\u0009\u000a\u000b\u000c\u000d"));
    assert!(spelled.ends_with(r"\u001a\u001b\u001c\u001d\u001e\u001f"));
    spelled.push_str("\\\"\\\\/\u{7f}\u{80}\u{2028}\u{2029}\u{feff}é😀\u{10ffff}\"");

    assert_native(&native(&text), &spelled);
    // Escapes at both ends and between non-ASCII runs.
    assert_native(&native(&"\n😀\t😀\""), "\"\\u000a😀\\u0009😀\\\"\"");
    assert_native(&native(&""), "\"\"");

    let mut members = serde_json::Map::new();
    members.insert(text.clone(), Value::String(text));
    let object = native(&Value::Object(members));
    assert_native(&object, &format!("{{{spelled}:{spelled}}}"));
    let name = object.view().members().unwrap().next().unwrap().name;
    assert_eq!(name.export_json(), spelled);
}

#[test]
fn native_octets_are_padded_base64_across_chunk_boundaries() {
    assert_eq!(base64(b"\xff\x00"), "/wA=");
    assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    for len in [
        0usize, 1, 2, 3, 4, 765, 766, 767, 768, 769, 770, 1535, 1536, 1537, 2304, 2305,
    ] {
        let octets: Vec<u8> = (0..len).map(|at| (at * 151 + 7) as u8).collect();
        let expected = format!("\"{}\"", base64(&octets));
        assert_native(&native(&Octets(&octets)), &expected);
        // Inside a container, the closing bracket must follow the encoded span.
        assert_native(&native(&(Octets(&octets), 1u8)), &format!("[{expected},1]"));
        assert_native(&native(&[Octets(&octets)]), &format!("[{expected}]"));
    }
}

#[test]
fn native_numbers_keep_exact_numerals_after_shifted_offsets() {
    // A native numeral is private text keyed by its node, not read through its
    // span. Each one still follows text whose compact length differs from its
    // UTF-8 or source length (multi-byte, escaped, Base64), so a numeral bound
    // to the wrong node, or a span that miscounts those items and misplaces a
    // later bracket, shows here.
    let value = native(&(
        Octets(b"\xff\x00"),
        u64::MAX,
        "é\u{1}",
        i64::MIN,
        [0u8],
        "😀",
        -1i8,
    ));
    let expected = r#"["/wA=",18446744073709551615,"é\u0001",-9223372036854775808,[0],"😀",-1]"#;
    assert_native(&value, expected);
    assert_native(
        &value.view().element(1).unwrap().to_owned(),
        "18446744073709551615",
    );
    assert_native(
        &value.view().element(3).unwrap().to_owned(),
        "-9223372036854775808",
    );
    assert_native(&value.view().at("/4/0").unwrap().to_owned(), "0");
    assert_native(&value.view().element(6).unwrap().to_owned(), "-1");
    // The host-side numeral and the exported one are the same text.
    for (at, numeral) in [
        (1, "18446744073709551615"),
        (3, "-9223372036854775808"),
        (6, "-1"),
    ] {
        let number = value.view().element(at).unwrap();
        assert_eq!(number.number_text(), Some(numeral));
        assert_eq!(number.export_json(), numeral);
    }

    let nested = native(&json!({"a": [i64::MIN, {"b": "\u{2028}"}], "c": []}));
    assert_native(
        &nested,
        "{\"a\":[-9223372036854775808,{\"b\":\"\u{2028}\"}],\"c\":[]}",
    );
    assert_native(
        &nested.at("/a/0").unwrap().to_owned(),
        "-9223372036854775808",
    );
    assert_native(
        &nested.at("/a/1").unwrap().to_owned(),
        "{\"b\":\"\u{2028}\"}",
    );
}

#[test]
fn deep_native_nesting_exports_exactly_within_the_constructor_bound() {
    // 120 arrays inside a wrapper, and 121 objects: both under the bound.
    const DEPTH: usize = 120;
    const { assert!(DEPTH + 1 < NATIVE_MAX_DEPTH) };
    // Every container closes at once after the leaf, then a sibling.
    let value = native(&json!([nested_arrays(DEPTH), 2]));
    let expected = format!("[{}1{},2]", "[".repeat(DEPTH), "]".repeat(DEPTH));
    assert_native(&value, &expected);
    // `/0` selects the outermost of the DEPTH arrays; each further `/0` drops
    // one level.
    let inner = value.at("/0/0").unwrap().to_owned();
    let levels = DEPTH - 1;
    assert_native(
        &inner,
        &format!("{}1{}", "[".repeat(levels), "]".repeat(levels)),
    );
    assert_native(&value.at(&"/0".repeat(DEPTH)).unwrap().to_owned(), "[1]");
    assert_native(&value.at(&"/0".repeat(DEPTH + 1)).unwrap().to_owned(), "1");
    assert_native(&value.at("/1").unwrap().to_owned(), "2");

    let objects = native(&nested_objects(DEPTH));
    let expected = format!("{}{{}}{}", "{\"a\":".repeat(DEPTH), "}".repeat(DEPTH));
    assert_native(&objects, &expected);
    let levels = DEPTH - 1;
    assert_native(
        &objects.at("/a").unwrap().to_owned(),
        &format!("{}{{}}{}", "{\"a\":".repeat(levels), "}".repeat(levels)),
    );
    assert_native(&objects.at(&"/a".repeat(DEPTH)).unwrap().to_owned(), "{}");
}

#[test]
fn native_construction_refuses_nesting_past_its_bound() {
    // Building and dropping a 5,000-deep serde_json value recurses, so this
    // runs on a large stack; the refusal itself happens before any export.
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(|| {
            for depth in [NATIVE_MAX_DEPTH + 1, NATIVE_MAX_DEPTH + 2, 256, 5_000] {
                // Arrays alone, and objects alone, `depth` containers each.
                let arrays = nested_arrays(depth);
                let objects = nested_objects(depth - 1);
                for typed in [&arrays, &objects] {
                    let Err(error) = try_native(typed) else {
                        panic!("{depth} nested containers were admitted");
                    };
                    assert_eq!(error.kind(), ValueConversionErrorKind::Limit, "{depth}");
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn very_deep_parsed_selection_exports_its_exact_token_without_recursion() {
    // 10,000 arrays inside a wrapper: one level past the default parse depth,
    // so the limits are explicit and exactly what the text needs.
    const DEPTH: usize = 10_000;
    let mut limits = JsonLimits::default();
    limits.max_depth = DEPTH + 1;

    let deep = format!("[{}1{},2]", "[".repeat(DEPTH), "]".repeat(DEPTH));
    let refused = JsonValue::parse(&deep).unwrap_err();
    assert_eq!(
        (refused.kind(), refused.code()),
        (InputErrorKind::Limit, "depth-limit")
    );
    let parsed = JsonValue::parse_with_limits(&deep, limits).unwrap();
    let exported = parsed.export_json();
    assert!(matches!(exported, Cow::Borrowed(_)));
    assert_eq!(exported, deep);
    assert_streams(&parsed, &deep);

    // Each selection borrows its own exact token from the one source text.
    let levels = DEPTH - 1;
    let cases = [
        (
            "/0/0".to_owned(),
            format!("{}1{}", "[".repeat(levels), "]".repeat(levels)),
        ),
        ("/0".repeat(DEPTH), "[1]".to_owned()),
        ("/0".repeat(DEPTH + 1), "1".to_owned()),
        ("/1".to_owned(), "2".to_owned()),
    ];
    for (pointer, expected) in &cases {
        let selection = parsed.at(pointer).unwrap();
        let exported = selection.export_json();
        assert!(matches!(exported, Cow::Borrowed(_)));
        assert_eq!(&exported, expected);
        assert_eq!(exported.as_ptr(), selection.text().as_ptr());
        assert_streams(&selection.to_owned(), expected);
    }

    // The same limits refuse one level more.
    let deeper = format!("[{deep}]");
    let refused = JsonValue::parse_with_limits(&deeper, limits).unwrap_err();
    assert_eq!(
        (refused.kind(), refused.code()),
        (InputErrorKind::Limit, "depth-limit")
    );

    // DEPTH objects around `{}`: the same DEPTH + 1 containers.
    let objects = format!("{}{{}}{}", "{\"a\":".repeat(DEPTH), "}".repeat(DEPTH));
    let parsed = JsonValue::parse_with_limits(&objects, limits).unwrap();
    assert_eq!(parsed.export_json(), objects);
    assert_streams(&parsed, &objects);
    let innermost = parsed.at(&"/a".repeat(DEPTH)).unwrap();
    assert_eq!(innermost.export_json(), "{}");
    assert_eq!(innermost.export_json().as_ptr(), innermost.text().as_ptr());
}
