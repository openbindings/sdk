use openbindings::*;

#[test]
fn inability_text_borrows_literals_and_moves_owned_strings() {
    use std::borrow::Cow;
    let fixed = NoVerdict::new(NoVerdictReason::LimitExceeded, "budget", "limit reached");
    assert!(matches!(fixed.code, Cow::Borrowed("budget")));
    assert!(matches!(fixed.message, Cow::Borrowed("limit reached")));
    let cloned = fixed.clone();
    assert!(matches!(cloned.code, Cow::Borrowed("budget")));
    assert!(matches!(cloned.message, Cow::Borrowed("limit reached")));
    let code = String::from("custom-code");
    let message = String::from("owned Unicode: é\n");
    let (code_pointer, message_pointer) = (code.as_ptr(), message.as_ptr());
    let owned = NoVerdict::new(NoVerdictReason::EvaluatorFailure, code, message);
    assert!(matches!(owned.code, Cow::Owned(_)));
    assert!(matches!(owned.message, Cow::Owned(_)));
    assert_eq!(owned.code.as_ptr(), code_pointer);
    assert_eq!(owned.message.as_ptr(), message_pointer);
    let serialized = serde_json::to_value(&owned).unwrap();
    assert_eq!(serialized["code"], "custom-code");
    assert_eq!(serialized["message"], "owned Unicode: é\n");
    assert!(!format!("{owned:?}").contains("custom-code"));
}
use serde::{Serialize, Serializer, ser::SerializeMap};
use std::{collections::BTreeMap, sync::Arc};
fn parsed(operations: &str) -> Document {
    Document::parse(format!(
        r#"{{"openbindings":"0.2.0","operations":{operations}}}"#
    ))
    .unwrap()
}
#[test]
fn malformed_operation_fields_and_alias_collisions_never_acquire_proof() {
    for operations in [
        r#"{"z":{"description":"last","aliases":["go"],"input":false,"output":null},"a":{}}"#,
        r#"{"good":{"description":12},"bad":{}}"#,
        r#"{"good":{"description":12},"bad":false}"#,
        r#"{"a":{"aliases":["x","x"]},"x":{}}"#,
        r#"{"a":{"aliases":["b"]},"b":{}}"#,
        r#"{"z":{"aliases":["x"]},"a":{"aliases":["x"]}}"#,
        "null",
        "[]",
        "false",
    ] {
        let doc = parsed(operations);
        assert_eq!(doc.value().get("operations").unwrap().text(), operations);
        assert!(doc.validate().unwrap().conformant().is_none());
    }
    for aliases in ["null", "false", r#"["valid",2]"#] {
        let doc = parsed(&format!(r#"{{"good":{{}},"bad":{{"aliases":{aliases}}}}}"#));
        assert!(doc.validate().unwrap().conformant().is_none());
    }
    for source in [
        r#"{"openbindings":"0.2.0"}"#,
        r#"{"openbindings":"0.2.0","operations":{"x":{"aliases":false}}}"#,
    ] {
        assert!(
            Document::parse(source)
                .unwrap()
                .validate()
                .unwrap()
                .conformant()
                .is_none()
        );
    }
    let doc = Document::new().set("/unknown", &JsonValue::null()).unwrap();
    assert_eq!(
        doc.validate().unwrap().report().conclusion,
        Conformance::NonConformant
    );
}
#[test]
fn errors_are_owned_send_sync_without_bounds_on_serialized_values() {
    fn bound<T: std::error::Error + Send + Sync + 'static>() {}
    bound::<EditError>();
    bound::<ValueConversionError>();
    let local = std::rc::Rc::new(std::cell::Cell::new(7));
    struct Local<'a>(&'a std::cell::Cell<i32>);
    impl Serialize for Local<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_i32(self.0.get())
        }
    }
    assert_eq!(
        JsonValue::from_serializable(&Local(&local)).unwrap().text(),
        "7"
    );
}
#[test]
fn serde_profile_preserves_numbers_enums_unicode_and_refuses_loss() {
    #[derive(Serialize)]
    enum Choice {
        Unit,
        New(u128),
        Tuple(bool, char),
        Object { signed: i128 },
    }
    for (v, expected) in [
        (Choice::Unit, r#""Unit""#.to_owned()),
        (
            Choice::New(u128::MAX),
            format!(r#"{{"New":{}}}"#, u128::MAX),
        ),
        (Choice::Tuple(true, '☃'), r#"{"Tuple":[true,"☃"]}"#.into()),
        (
            Choice::Object { signed: i128::MIN },
            format!(r#"{{"Object":{{"signed":{}}}}}"#, i128::MIN),
        ),
    ] {
        assert_eq!(
            JsonValue::from_serializable(&v)
                .unwrap()
                .semantic_eq(&JsonValue::parse(expected).unwrap()),
            Some(true)
        );
    }
    for n in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            JsonValue::from_serializable(&n).unwrap_err().kind(),
            ValueConversionErrorKind::NonFiniteNumber
        );
    }
    let e = JsonValue::from_serializable(&BTreeMap::from([(1u32, true)])).unwrap_err();
    assert_eq!(e.kind(), ValueConversionErrorKind::NonStringKey);
    let exact = JsonValue::parse("1e999999999999999999999999").unwrap();
    assert_eq!(
        JsonValue::from_serializable(&exact).unwrap().text(),
        exact.text()
    );
    assert_eq!(exact.text(), "1e999999999999999999999999");
    let mut draft = Document::new();
    draft = draft.set("/x-number", &exact).unwrap();
    assert_eq!(draft.value().get("x-number").unwrap().text(), exact.text());
}
#[test]
fn emitted_limits_duplicates_and_diagnostics_are_bounded_and_located() {
    struct Duplicate;
    impl Serialize for Duplicate {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            let mut map = s.serialize_map(Some(usize::MAX))?;
            map.serialize_entry("x~/y", &1)?;
            map.serialize_entry("x~/y", &2)?;
            map.end()
        }
    }
    let e = JsonValue::from_serializable(&Duplicate).unwrap_err();
    assert_eq!(e.kind(), ValueConversionErrorKind::DuplicateKey);
    assert_eq!(e.pointer(), Some("/x~0~1y"));
    let nested = BTreeMap::from([("x~/y", vec![f64::INFINITY])]);
    let e = JsonValue::from_serializable(&nested).unwrap_err();
    assert_eq!(e.pointer(), Some("/x~0~1y/0"));
    for limits in [
        {
            let mut limits = JsonLimits::default();
            limits.max_bytes = 4;
            limits
        },
        {
            let mut limits = JsonLimits::default();
            limits.max_nodes = 2;
            limits
        },
        {
            let mut limits = JsonLimits::default();
            limits.max_depth = 0;
            limits
        },
    ] {
        assert_eq!(
            JsonValue::from_serializable_with_limits(&vec![1, 2], limits)
                .unwrap_err()
                .kind(),
            ValueConversionErrorKind::Limit
        );
    }
    assert!(
        JsonValue::from_serializable_with_limits(&vec![1, 2], {
            let mut limits = JsonLimits::default();
            limits.max_bytes = 5;
            limits.max_nodes = 3;
            limits.max_depth = 1;
            limits
        })
        .is_ok()
    );
    struct Failed;
    impl Serialize for Failed {
        fn serialize<S: Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("private".repeat(2000)))
        }
    }
    let e =
        JsonValue::from_serializable(&BTreeMap::from([("x".repeat(5000), Failed)])).unwrap_err();
    assert_eq!(e.message().len(), 4096);
    assert!(e.message_truncated());
    assert!(e.pointer().is_none());
    assert!(e.path_omitted_for_limit());
    assert!(!e.to_string().contains("private"));
    assert_eq!(
        e.to_string(),
        "JSON value conversion failed: the value's serializer returned an error"
    );
    assert!(!format!("{e:?}").contains("private"));
    assert!(e.message().starts_with("private"));
    // Output work stops at admission: the second array item is never entered.
    struct Count(Arc<std::sync::atomic::AtomicUsize>);
    impl Serialize for Count {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            s.serialize_u8(7)
        }
    }
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _ =
        JsonValue::from_serializable_with_limits(&[Count(count.clone()), Count(count.clone())], {
            let mut limits = JsonLimits::default();
            limits.max_bytes = 2;
            limits
        });
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn ignored_serializer_and_formatter_errors_cannot_resume_admission() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Key<'a>(&'a AtomicUsize, usize);
    impl Serialize for Key<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            self.0.fetch_add(1, Ordering::SeqCst);
            s.serialize_str(&self.1.to_string())
        }
    }
    struct KeepsGoing<'a>(&'a AtomicUsize);
    impl Serialize for KeepsGoing<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            let mut map = s.serialize_map(None)?;
            for i in 0..10000 {
                let _ = map.serialize_entry(&Key(self.0, i), &true);
            }
            map.end()
        }
    }
    let count = AtomicUsize::new(0);
    assert_eq!(
        JsonValue::from_serializable_with_limits(&KeepsGoing(&count), {
            let mut limits = JsonLimits::default();
            limits.max_bytes = 2;
            limits
        })
        .unwrap_err()
        .kind(),
        ValueConversionErrorKind::Limit
    );
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "keys must not be entered again after refusal"
    );
    struct Overflow;
    impl std::fmt::Display for Overflow {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let _ = f.write_str("0123456789");
            let _ = f.write_str("x");
            Ok(())
        }
    }
    struct Format<T>(T);
    impl<T: std::fmt::Display> Serialize for Format<T> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.collect_str(&self.0)
        }
    }
    let e = JsonValue::from_serializable_with_limits(&Format(Overflow), {
        let mut limits = JsonLimits::default();
        limits.max_bytes = 4;
        limits
    })
    .unwrap_err();
    assert_eq!(e.kind(), ValueConversionErrorKind::Limit);
    struct Fails;
    impl std::fmt::Display for Fails {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            Err(std::fmt::Error)
        }
    }
    assert_eq!(
        JsonValue::from_serializable(&Format(Fails))
            .unwrap_err()
            .kind(),
        ValueConversionErrorKind::Serialization
    );
    struct FormattedKey;
    impl Serialize for FormattedKey {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            let mut map = s.serialize_map(None)?;
            map.serialize_entry(&Format("string-key"), &7)?;
            map.end()
        }
    }
    assert_eq!(
        JsonValue::from_serializable(&FormattedKey).unwrap().text(),
        r#"{"string-key":7}"#
    );
}

#[test]
fn serde_profile_depth_is_explicit_and_smaller_limits_apply() {
    fn nested(depth: usize) -> serde_json::Value {
        let mut v = serde_json::Value::Bool(true);
        for _ in 0..depth {
            v = serde_json::Value::Array(vec![v]);
        }
        v
    }
    assert!(JsonValue::from_serializable(&nested(128)).is_ok());
    let e = JsonValue::from_serializable(&nested(129)).unwrap_err();
    assert_eq!(e.kind(), ValueConversionErrorKind::Limit);
    // Display names the ceiling, which a larger requested depth does not lift.
    let ceiling = "JSON value conversion failed: the value nests containers more than 128 levels deep, the most this conversion admits";
    assert_eq!(e.to_string(), ceiling);
    let mut raised = JsonLimits::default();
    raised.max_depth = 10_000;
    let e = JsonValue::from_serializable_with_limits(&nested(129), raised).unwrap_err();
    assert_eq!(e.to_string(), ceiling);
    let e = JsonValue::from_serializable_with_limits(&nested(5), {
        let mut limits = JsonLimits::default();
        limits.max_depth = 4;
        limits
    })
    .unwrap_err();
    assert_eq!(e.kind(), ValueConversionErrorKind::Limit);
    assert_eq!(
        e.to_string(),
        "JSON value conversion failed: the value nests containers more than 4 levels deep, the configured depth limit"
    );
    let mut bytes = JsonLimits::default();
    bytes.max_bytes = 4;
    assert_eq!(
        JsonValue::from_serializable_with_limits(&vec![1, 2], bytes)
            .unwrap_err()
            .to_string(),
        "JSON value conversion failed: the value's JSON exceeds the byte limit of 4 bytes"
    );
    let mut nodes = JsonLimits::default();
    nodes.max_nodes = 2;
    assert_eq!(
        JsonValue::from_serializable_with_limits(&vec![1, 2], nodes)
            .unwrap_err()
            .to_string(),
        "JSON value conversion failed: the value exceeds the node limit of 2 nodes"
    );
    let text = format!("{}true{}", "[".repeat(200), "]".repeat(200));
    assert!(
        JsonValue::parse(&text).is_ok(),
        "iterative exact parse retains its separate depth profile"
    );
}

#[test]
fn serde_json_numbers_preserve_tokens_and_protocol_cannot_inject_json() {
    use serde::ser::SerializeStruct;
    // Plain serde_json preserves its emitted primitive values. Extra digits
    // discarded by the caller before admission cannot be recovered by the SDK.
    // Actual arbitrary-precision Number values are exercised by consumer-compat/AP.
    for token in ["1", "9007199254740993", "0.12345678901234567890123456789"] {
        let number: serde_json::Number = serde_json::from_str(token).unwrap();
        assert_eq!(
            JsonValue::from_serializable(&number).unwrap().text(),
            number.to_string()
        );
    }
    struct Protocol<'a> {
        token: &'a str,
        mode: u8,
    }
    impl Serialize for Protocol<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            let mut st = s.serialize_struct("$serde_json::private::Number", 1)?;
            match self.mode {
                1 => {}
                2 => st.serialize_field("wrong", self.token)?,
                3 => {
                    st.serialize_field("$serde_json::private::Number", self.token)?;
                    st.serialize_field("$serde_json::private::Number", self.token)?;
                }
                4 => st.serialize_field("$serde_json::private::Number", &7)?,
                _ => st.serialize_field("$serde_json::private::Number", self.token)?,
            }
            st.end()
        }
    }
    for token in [
        "1e400",
        "1e99999999999999999999999999999999999",
        "0.12345678901234567890123456789",
        "-0.00",
    ] {
        assert_eq!(
            JsonValue::from_serializable(&Protocol { token, mode: 0 })
                .unwrap()
                .text(),
            token
        );
    }
    for p in [
        Protocol {
            token: "1",
            mode: 1,
        },
        Protocol {
            token: "1",
            mode: 2,
        },
        Protocol {
            token: "1",
            mode: 3,
        },
        Protocol {
            token: "1",
            mode: 4,
        },
        Protocol {
            token: "NaN",
            mode: 0,
        },
        Protocol {
            token: "true",
            mode: 0,
        },
        Protocol {
            token: "1,\"injected\":false",
            mode: 0,
        },
        Protocol {
            token: " 1 ",
            mode: 0,
        },
    ] {
        let e = JsonValue::from_serializable(&BTreeMap::from([("n", p)])).unwrap_err();
        assert_eq!(
            e.kind(),
            ValueConversionErrorKind::UnsupportedRepresentation
        );
        assert_eq!(e.pointer(), Some("/n"));
    }
    assert!(
        JsonValue::from_serializable_with_limits(&serde_json::json!(7), {
            let mut limits = JsonLimits::default();
            limits.max_nodes = 1;
            limits.max_bytes = 1;
            limits.max_depth = 0;
            limits
        })
        .is_ok()
    );
    let e = JsonValue::from_serializable_with_limits(
        &Protocol {
            token: "123456",
            mode: 0,
        },
        {
            let mut limits = JsonLimits::default();
            limits.max_bytes = 5;
            limits
        },
    )
    .unwrap_err();
    assert_eq!(e.kind(), ValueConversionErrorKind::Limit);
    let raw: Box<serde_json::value::RawValue> = serde_json::from_str("7").unwrap();
    assert_eq!(JsonValue::from_serializable(&raw).unwrap().text(), "7");
}

#[test]
fn batched_strings_preserve_utf8_escaping_and_every_byte_limit_boundary() {
    for value in [
        "plain",
        "é☃😀",
        "quote\"slash\\",
        "\u{0000}\n\r\t\u{001f}",
        "é\"☃\\😀\nend",
    ] {
        let admitted = JsonValue::from_serializable(value).unwrap();
        let expected = JsonValue::parse(serde_json::to_vec(value).unwrap()).unwrap();
        assert_eq!(admitted.semantic_eq(&expected), Some(true));
        for max_bytes in 0..=admitted.encoded_len() {
            let mut limits = JsonLimits::default();
            limits.max_bytes = max_bytes;
            let result = JsonValue::from_serializable_with_limits(value, limits);
            if max_bytes == admitted.encoded_len() {
                assert_eq!(result.unwrap().bytes(), admitted.bytes());
            } else {
                assert_eq!(result.unwrap_err().kind(), ValueConversionErrorKind::Limit);
            }
        }
    }
    // A successfully encoded member can have an omitted path; that omission must
    // not leak into a later sibling's refusal when the shared path buffer resets.
    let values = BTreeMap::from([("a".repeat(5000), 1.0), ("z~/é".into(), f64::NAN)]);
    let error = JsonValue::from_serializable(&values).unwrap_err();
    assert_eq!(error.pointer(), Some("/z~0~1é"));
    assert!(!error.path_omitted_for_limit());
    #[derive(Serialize)]
    enum Branch {
        First(Vec<u8>),
        Second { bad: f64 },
    }
    let error = JsonValue::from_serializable(&[
        Branch::First(vec![1, 2]),
        Branch::Second { bad: f64::INFINITY },
    ])
    .unwrap_err();
    assert_eq!(error.pointer(), Some("/1/Second/bad"));
    // Exactly 4 KiB of an escaped UTF-8 pointer is truthful and retained; one
    // additional byte omits the whole pointer instead of returning a prefix.
    let key = format!("{}aaa", "é/~".repeat(682));
    let expected = format!("/{}aaa", "é~1~0".repeat(682));
    assert_eq!(expected.len(), 4096);
    let error =
        JsonValue::from_serializable(&BTreeMap::from([(key.clone(), f64::NAN)])).unwrap_err();
    assert_eq!(error.pointer(), Some(expected.as_str()));
    assert!(!error.path_omitted_for_limit());
    let error = JsonValue::from_serializable(&BTreeMap::from([(key + "b", f64::NAN)])).unwrap_err();
    assert_eq!(error.pointer(), None);
    assert!(error.path_omitted_for_limit());
}

#[test]
fn static_struct_fields_keep_duplicate_and_fused_admission_checks() {
    use serde::ser::{SerializeStruct, SerializeStructVariant};
    struct Repeated {
        variant: bool,
    }
    impl Serialize for Repeated {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            if self.variant {
                let mut object = s.serialize_struct_variant("E", 0, "V", 2)?;
                object.serialize_field("a~/é", &true)?;
                object.serialize_field("a~/é", &false)?;
                object.end()
            } else {
                let mut object = s.serialize_struct("Repeated", 2)?;
                object.serialize_field("a~/é", &true)?;
                object.serialize_field("a~/é", &false)?;
                object.end()
            }
        }
    }
    for (variant, path) in [(false, "/a~0~1é"), (true, "/V/a~0~1é")] {
        let error = JsonValue::from_serializable(&Repeated { variant }).unwrap_err();
        assert_eq!(error.kind(), ValueConversionErrorKind::DuplicateKey);
        assert_eq!(error.pointer(), Some(path));
    }
    struct KeepGoing<'a>(&'a std::cell::Cell<usize>);
    struct Value<'a>(&'a std::cell::Cell<usize>);
    impl Serialize for Value<'_> {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            self.0.set(self.0.get() + 1);
            s.serialize_bool(true)
        }
    }
    impl Serialize for KeepGoing<'_> {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            let mut object = s.serialize_struct("KeepGoing", usize::MAX)?;
            for key in ["one", "two", "three"].into_iter().cycle().take(10_000) {
                let _ = object.serialize_field(key, &Value(self.0));
            }
            object.end()
        }
    }
    let calls = std::cell::Cell::new(0);
    let error = JsonValue::from_serializable_with_limits(&KeepGoing(&calls), {
        let mut limits = JsonLimits::default();
        limits.max_bytes = 2;
        limits
    })
    .unwrap_err();
    assert_eq!(error.kind(), ValueConversionErrorKind::Limit);
    assert_eq!(calls.get(), 0);
}
#[test]
fn contextual_schemas_and_prepared_validators_own_their_inputs() {
    fn owned<T: Clone + Send + Sync + 'static>() {}
    #[derive(Clone)]
    struct Validator;
    impl SchemaValidator for Validator {
        fn evaluate(&self, _: &JsonValue, _: Detail, _: &dyn WorkControl) -> ValueOutcome {
            ValueOutcome::Satisfies
        }
    }
    owned::<PreparedSchema<Validator>>();
    owned::<Schema>();
    let schema = {
        let document =
            Document::parse(r#"{"openbindings":"0.2.0","operations":{"read":{"input":false}}}"#)
                .unwrap();
        let proof = document.validate().unwrap().conformant().unwrap();
        proof
            .operation_identified_by("read")
            .unwrap()
            .input()
            .unwrap()
    };
    assert_eq!(schema.json().text(), "false");
    assert_eq!(
        schema.location().pointer.as_str(),
        Some("/operations/read/input")
    );
    assert!(schema.document().operation_identified_by("read").is_some());
}

#[test]
fn version_refusals_are_built_only_for_unsupported_declarations() {
    let validated = validate_document(r#"{"openbindings":"0.3.0","operations":{}}"#).unwrap_err();
    let parsed = Document::parse(r#"{"openbindings":"0.3.0","operations":{}}"#)
        .unwrap()
        .validate()
        .unwrap_err();
    assert_eq!(parsed, validated);
    assert_eq!(
        (parsed.declared.as_str(), parsed.supported_line),
        ("0.3.0", "0.2")
    );
    assert_eq!(parsed.to_string(), validated.to_string());
    assert!(validate_document(r#"{"openbindings":"0.2.0-rc.1","operations":{}}"#).is_err());
    for declared in ["0.2.0", "0.2.99+build", "0.2", "not a version", ""] {
        assert!(
            validate_document(format!(
                r#"{{"openbindings":"{declared}","operations":{{}}}}"#
            ))
            .is_ok(),
            "{declared:?}"
        );
    }
}
#[test]
fn evaluator_records_build_with_constructors_and_optional_fields() {
    let location = SchemaOrigin::new(
        Some("https://example.invalid/s".into()),
        "/type".parse().unwrap(),
    );
    let refusal = NoVerdict::new(
        NoVerdictReason::LimitExceeded,
        "budget",
        "work limit reached",
    );
    assert!(refusal.location.is_none());
    let refusal = refusal.with_location(location.clone());
    assert_eq!(
        (
            refusal.reason,
            refusal.code.as_ref(),
            refusal.message.as_ref()
        ),
        (
            NoVerdictReason::LimitExceeded,
            "budget",
            "work limit reached"
        )
    );
    assert!(refusal.location == Some(location.clone()));
    let problem = ValueProblem::new(
        "/0".parse().unwrap(),
        location.clone(),
        "type",
        "wrong type",
    );
    assert!(problem.details.is_none());
    let problem = problem.with_details(ValueProblemDetails::Type {
        expected: vec!["integer".into()],
    });
    assert_eq!(
        serde_json::to_string(&problem).unwrap(),
        r#"{"instance":"/0","schema":{"retrieval_uri":"https://example.invalid/s","pointer":"/type"},"code":"type","message":"wrong type","details":{"kind":"type","expected":["integer"]}}"#
    );
}
#[test]
fn outcome_and_report_records_compare_by_value() {
    fn eq<T: Eq>(_: &T) {}
    let text = r#"{"openbindings":"0.2.0","operations":{"op":{"input":{"$ref":"https://example.invalid/missing"}}},"bindings":{"b":{"operation":"absent","source":"absent"}}}"#;
    let report = validate_document(text).unwrap().report().clone();
    let again = Document::parse(text).unwrap().validate().unwrap();
    eq(&report);
    assert_eq!(&report, again.report());
    assert_eq!(report.findings[0], again.report().findings[0]);
    let mut other = report.clone();
    other.findings[0].message.push('.');
    assert_ne!(report, other);
    let references = Document::parse(text).unwrap().references();
    eq(&references);
    assert_eq!(references, Document::parse(text).unwrap().references());
    let location = SchemaOrigin::new(None, "/operations/op/input".parse().unwrap());
    let refusal = NoVerdict::new(NoVerdictReason::LimitExceeded, "budget", "limit")
        .with_location(location.clone());
    let undefined = UndefinedResult::new("static-reference-defect", "undefined");
    let problem = ValueProblem::new("".parse().unwrap(), location, "type", "wrong type")
        .with_details(ValueProblemDetails::Type {
            expected: vec!["integer".into()],
        });
    let outcomes = [
        ValueOutcome::Satisfies,
        ValueOutcome::Fails {
            message: "wrong type".into(),
            problems: vec![problem.clone()],
            problems_complete: true,
        },
        ValueOutcome::Undefined {
            detail: undefined.clone(),
        },
        ValueOutcome::NoVerdict {
            detail: refusal.clone(),
        },
    ];
    for (i, left) in outcomes.iter().enumerate() {
        eq(left);
        for (j, right) in outcomes.iter().enumerate() {
            assert_eq!(left == right, i == j);
        }
        assert_eq!(left, &left.clone());
    }
    let mut changed = refusal.clone();
    changed.code.to_mut().push('!');
    assert_ne!(refusal, changed);
    assert_eq!(problem, problem.clone());
    assert_eq!(undefined, undefined.clone());
}

#[test]
fn nested_exact_values_preserve_tokens_units_and_conversion_limits() {
    #[derive(Serialize)]
    struct Envelope {
        payload: JsonValue,
        tail: bool,
    }
    let text =
        r#"{ "\ud800": [123456789012345678901234567890, 1e999999999999999999, -0.00, "\udfff"] }"#;
    let envelope = Envelope {
        payload: JsonValue::parse(text).unwrap(),
        tail: true,
    };
    let value = JsonValue::from_serializable(&envelope).unwrap();
    assert_eq!(value.get("payload").unwrap().text(), text);
    assert_eq!(value.text(), format!(r#"{{"payload":{text},"tail":true}}"#));
    assert_eq!(
        value
            .get("payload")
            .unwrap()
            .to_owned()
            .semantic_eq(&envelope.payload),
        Some(true)
    );
    // Root + two names + tail + the complete embedded subtree.
    let nodes = 4 + openbindings_internal_json::backend::node_count(envelope.payload.view());
    let mut limits = JsonLimits::default();
    limits.max_bytes = value.encoded_len();
    limits.max_nodes = nodes;
    limits.max_depth = 3;
    assert_eq!(
        JsonValue::from_serializable_with_limits(&envelope, limits)
            .unwrap()
            .text(),
        value.text()
    );
    for limits in [
        {
            let mut bounds = limits;
            bounds.max_bytes = limits.max_bytes - 1;
            bounds
        },
        {
            let mut bounds = limits;
            bounds.max_nodes = nodes - 1;
            bounds
        },
        {
            let mut bounds = limits;
            bounds.max_depth = 2;
            bounds
        },
    ] {
        assert_eq!(
            JsonValue::from_serializable_with_limits(&envelope, limits)
                .unwrap_err()
                .kind(),
            ValueConversionErrorKind::Limit
        );
    }
    let duplicate = Envelope {
        payload: JsonValue::parse(r#"{"a":1,"\u0061":2}"#).unwrap(),
        tail: false,
    };
    let error = JsonValue::from_serializable(&duplicate).unwrap_err();
    assert_eq!(error.kind(), ValueConversionErrorKind::DuplicateKey);
    assert_eq!(error.pointer(), Some("/payload"));
    let deep = JsonValue::parse(format!("{}0{}", "[".repeat(129), "]".repeat(129))).unwrap();
    assert_eq!(
        JsonValue::from_serializable(&deep).unwrap_err().kind(),
        ValueConversionErrorKind::Limit
    );
}

#[test]
fn raw_json_protocol_is_checked_and_cannot_hide_a_refusal() {
    struct Raw<'a> {
        field: &'static str,
        text: &'a str,
        count: usize,
        swallow: bool,
    }
    impl Serialize for Raw<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeStruct;
            let mut raw = s.serialize_struct("$serde_json::private::RawValue", self.count)?;
            for _ in 0..self.count {
                let result = raw.serialize_field(self.field, self.text);
                if !self.swallow {
                    result?;
                }
            }
            raw.end()
        }
    }
    let token = "$serde_json::private::RawValue";
    for (field, text, count) in [
        (token, "1,2", 1),
        ("wrong", "1", 1),
        (token, "1", 0),
        (token, "1", 2),
    ] {
        for swallow in [false, true] {
            let error = JsonValue::from_serializable(&Raw {
                field,
                text,
                count,
                swallow,
            })
            .unwrap_err();
            assert_eq!(
                error.kind(),
                ValueConversionErrorKind::UnsupportedRepresentation
            );
        }
    }
}

#[test]
fn preparation_display_names_causes_without_changing_debug_redaction() {
    let invalid = PreparationFailure::new(PreparationFailureKind::InvalidExternalSchema)
        .with_origin(SchemaOrigin::new(
            Some("https://example.test/schema".into()),
            "/$defs/bad".parse().unwrap(),
        ));
    assert_eq!(
        invalid.to_string(),
        "schema preparation failed: invalid external schema"
    );
    assert_eq!(
        format!("{invalid:?}"),
        r#"PreparationFailure { kind: "InvalidExternalSchema", has_origin: true, .. }"#
    );
    let limit = PreparationFailure::new(PreparationFailureKind::LimitExceeded {
        resource: "schema-nodes".into(),
    });
    assert!(
        limit
            .to_string()
            .contains("raise PreparationLimits::max_schema_nodes")
    );
    let missing = PreparationFailure::new(PreparationFailureKind::Resolution {
        cause: ResolutionFailureKind::ResourceUnavailable {
            uri: "https://example.test/missing".into(),
        },
    });
    assert!(
        missing
            .to_string()
            .contains("resource unavailable; supply the required external schema")
    );
    let private = PreparationFailure::new(PreparationFailureKind::Implementation {
        message: "PRIVATE SCHEMA".into(),
    });
    assert_eq!(
        private.to_string(),
        "schema preparation failed: implementation failure"
    );
}
