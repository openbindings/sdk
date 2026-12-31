use crate::{
    JsonLimits, JsonValue, NativeBuilder as Builder, ValueConversionErrorKind as Kind, probe,
};

fn builder() -> Builder {
    Builder::new(JsonLimits::default())
}
#[test]
fn references_survive_reorder_reuse_drop_and_explicit_export() {
    let mut from = builder();
    let mut payload = vec![0xfa; 196_608];
    from.begin_object().unwrap();
    from.key("payload").unwrap();
    from.bytes(&payload).unwrap();
    from.key("secret").unwrap();
    from.string("do not retain").unwrap();
    from.end().unwrap();
    let from = from.finish().unwrap();
    payload.fill(0);
    let leaf = from.get("payload").unwrap();
    let ptr = leaf.native_octets().unwrap().as_ptr();
    let parsed = JsonValue::parse(
        r#"{"id":9007199254740993,"scale":-0.00e+15,"tags":[true,"","\u0000",null,{},[]]}"#,
    )
    .unwrap();
    let integer = JsonValue::from_native(&u128::MAX).unwrap();
    probe::take();
    let mut b = builder();
    b.begin_object().unwrap();
    b.key("nested").unwrap();
    b.copy(parsed.view()).unwrap();
    b.key("int").unwrap();
    b.copy(integer.view()).unwrap();
    b.key("images").unwrap();
    b.begin_array().unwrap();
    b.copy(leaf).unwrap();
    b.copy(leaf).unwrap();
    b.end().unwrap();
    b.end().unwrap();
    let result = b.finish().unwrap();
    drop((from, integer, parsed));
    assert_eq!(
        result.at("/nested/scale").unwrap().number_text(),
        Some("-0.00e+15")
    );
    assert_eq!(
        result
            .at("/nested/id")
            .unwrap()
            .to_owned()
            .construct_native::<u64>()
            .unwrap(),
        9007199254740993
    );
    assert_eq!(
        result
            .get("int")
            .unwrap()
            .to_owned()
            .construct_native::<u128>()
            .unwrap(),
        u128::MAX
    );
    for n in [0, 1] {
        let bytes = result
            .at(&format!("/images/{n}"))
            .unwrap()
            .native_octets()
            .unwrap();
        assert_eq!(ptr, bytes.as_ptr());
        assert!(bytes.iter().all(|b| *b == 0xfa));
    }
    let counters = probe::take();
    assert_eq!(
        (
            counters.parses,
            counters.exports,
            counters.base64,
            counters.numerals
        ),
        (0, 0, 0, 0)
    );
    let exact = result.text();
    assert_eq!(result.encoded_len(), exact.len());
    assert!(!exact.contains("secret"));
    let replay = JsonValue::parse(exact.as_bytes()).unwrap();
    assert_eq!(replay.at("/nested/scale").unwrap().text(), "-0.00e+15");
    let counts = probe::take();
    assert_eq!((counts.parses, counts.exports, counts.base64), (1, 1, 2));
}
#[test]
fn numeric_tokens_require_complete_json_grammar_and_checked_destinations() {
    for token in [
        "",
        "-",
        "00",
        "1.",
        "-01",
        "+.1",
        "1e+",
        ".3",
        "1\n",
        " 1",
        "true",
        "null",
        "nan",
        "NaN",
        "-Infinity",
        "0,0",
        "[]",
        "٠",
        "1e💡",
    ] {
        let mut b = builder();
        assert!(b.number(token).is_err(), "{token}");
        assert!(b.null().is_err());
        assert!(b.finish().is_err());
    }
    for (token, expected) in [
        ("1.50e2", Some(150)),
        ("-0", Some(0)),
        ("255", Some(255)),
        ("1e-99999", None),
        ("-1", None),
        ("256", None),
        ("1.5", None),
        ("1e170141183460469231731687303715884105727", None),
    ] {
        let mut b = builder();
        b.number(token).unwrap();
        let n = b.finish().unwrap();
        assert_eq!(n.construct_native::<u8>().ok(), expected, "{token}");
        assert_eq!(n.view().number_text(), Some(token));
    }
    for n in [i128::MIN, i128::MAX, -1, 0] {
        assert_eq!(
            JsonValue::parse(n.to_string())
                .unwrap()
                .construct_native::<i128>()
                .unwrap(),
            n
        );
    }
    assert_eq!(
        JsonValue::parse(u128::MAX.to_string())
            .unwrap()
            .construct_native::<u128>()
            .unwrap(),
        u128::MAX
    );
    assert!(
        JsonValue::parse(u128::MAX.to_string())
            .unwrap()
            .construct_native::<i128>()
            .is_err()
    );
}
#[test]
fn bad_event_order_and_copy_failures_latch() {
    for op in [0, 1, 2, 3, 4, 5] {
        let mut b = builder();
        match op {
            0 => {
                b.null().unwrap();
                assert!(b.boolean(true).is_err());
            }
            1 => {
                b.begin_array().unwrap();
                assert!(b.key("x").is_err());
            }
            2 => {
                b.begin_object().unwrap();
                assert!(b.null().is_err());
            }
            3 => {
                b.begin_object().unwrap();
                b.key("x").unwrap();
                assert!(b.end().is_err());
            }
            4 => {
                assert!(b.end().is_err());
            }
            _ => {
                b.begin_object().unwrap();
                b.key("x").unwrap();
                assert!(b.key("y").is_err());
            }
        }
        assert!(b.finish().is_err());
    }
    assert!(builder().finish().is_err());
    let mut b = builder();
    b.begin_array().unwrap();
    assert!(b.finish().is_err());
    for token in [r#""\ud800""#, r#"{"\ud800":0}"#] {
        let mut b = builder();
        assert!(b.copy(JsonValue::parse(token).unwrap().view()).is_err());
        assert!(b.finish().is_err());
    }
    let mut b = builder();
    b.copy(JsonValue::parse(r#"{"x":0,"\u0078":1}"#).unwrap().view())
        .unwrap();
    assert_eq!(b.finish().unwrap_err().kind(), Kind::DuplicateKey);
}
#[test]
fn count_keys_and_separators_and_stop_before_partial_result() {
    let value = JsonValue::parse(r#"{"a":[1,"\u0000"]}"#).unwrap();
    for (bytes, nodes, depth, ok) in [
        (18, 5, 2, true),
        (17, 5, 2, false),
        (18, 4, 2, false),
        (18, 5, 1, false),
    ] {
        let limits = JsonLimits {
            max_bytes: bytes,
            max_nodes: nodes,
            max_depth: depth,
        };
        let mut b = Builder::new(limits);
        let result = b.copy(value.view());
        assert_eq!(result.is_ok(), ok, "{bytes} {nodes} {depth}");
        assert_eq!(b.finish().is_ok(), ok);
    }
    let mut b = builder();
    let mut calls = 0;
    let err = b
        .copy_while(value.view(), || {
            calls += 1;
            calls < 3
        })
        .unwrap_err();
    assert_eq!(calls, 3);
    assert_eq!(err.kind(), Kind::Limit);
    assert_eq!(err, b.finish().unwrap_err());
}

#[test]
fn nested_exact_offers_use_parent_limits_without_hidden_export() {
    let mut leaf = builder();
    leaf.bytes(&[0xff, 2]).unwrap();
    let image = leaf.finish().unwrap();
    let token = JsonValue::parse("1.2300e-19").unwrap();
    let mut map = std::collections::BTreeMap::new();
    map.insert("a", &image);
    map.insert("b", &token);
    probe::take();
    let built = JsonValue::from_native(&(0, &map, &map, 2)).unwrap();
    assert_eq!(
        built.at("/1/a").unwrap().native_octets().unwrap().as_ptr(),
        image.view().native_octets().unwrap().as_ptr()
    );
    assert_eq!(built.at("/2/b").unwrap().number_text(), Some("1.2300e-19"));
    let limits = JsonLimits {
        max_nodes: 3,
        ..JsonLimits::default()
    };
    let e = JsonValue::from_native_with_limits(&map, limits).unwrap_err();
    assert_eq!(e.kind(), Kind::Limit);
    let duplicate = JsonValue::parse(r#"{"x":2,"x":2}"#).unwrap();
    assert_eq!(
        JsonValue::from_native(&[duplicate]).unwrap_err().kind(),
        Kind::DuplicateKey
    );
    let counts = probe::take();
    assert_eq!((counts.parses, counts.base64, counts.exports), (1, 0, 0));
    assert_eq!(
        built.text(),
        r#"[0,{"a":"/wI=","b":1.2300e-19},{"a":"/wI=","b":1.2300e-19},2]"#
    );
    assert_eq!(serde_json::to_string(&image).unwrap(), r#""/wI=""#);
}

#[test]
fn floating_destinations_preserve_native_bits_and_refuse_changed_decimals() {
    for n in [
        -0.0,
        0.0,
        f64::MIN,
        f64::MAX,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        0.1,
        1.0e-200,
    ] {
        assert_eq!(
            JsonValue::from_native(&n)
                .unwrap()
                .construct_native::<f64>()
                .unwrap()
                .to_bits(),
            n.to_bits()
        );
    }
    for n in [
        -0.0,
        0.0,
        f32::MIN,
        f32::MAX,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
        0.1,
    ] {
        assert_eq!(
            JsonValue::from_native(&n)
                .unwrap()
                .construct_native::<f32>()
                .unwrap()
                .to_bits(),
            n.to_bits()
        );
    }
    for token in [
        "1e400",
        "1e-400",
        "1.00000000000000001",
        "9007199254740993",
        "1.7976931348623158e308",
    ] {
        assert!(
            JsonValue::parse(token)
                .unwrap()
                .construct_native::<f64>()
                .is_err(),
            "{token}"
        );
    }
    assert!(
        JsonValue::parse("16777217")
            .unwrap()
            .construct_native::<f32>()
            .is_err()
    );
    assert_eq!(
        JsonValue::parse("1.2300e-1")
            .unwrap()
            .construct_native::<f64>()
            .unwrap(),
        0.123
    );
    assert!(JsonValue::from_native(&f64::NAN).is_err());
}

#[test]
fn fixed_destinations_do_not_drop_trailing_array_elements() {
    let src = JsonValue::from_native(&[1u8, 2, 3]).unwrap();
    assert!(src.construct_native::<[u8; 2]>().is_err());
    assert!(src.construct_native::<(u8, u8)>().is_err());
    assert_eq!(src.construct_native::<[u8; 3]>().unwrap(), [1, 2, 3]);
}

#[test]
fn dynamic_numeric_recovery_cannot_silently_choose_float() {
    for token in ["9007199254740993", "16777217"] {
        let x = JsonValue::parse(token).unwrap();
        assert!(x.construct_native::<serde_json::Value>().is_err());
        assert_eq!(
            x.construct_native::<u64>().unwrap(),
            token.parse::<u64>().unwrap()
        );
    }
}
