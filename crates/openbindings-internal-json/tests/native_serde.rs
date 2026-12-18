//! Regression probes at the native Serde boundary: flattened exact values,
//! objects spelling serde_json's private protocol names, and derived newtypes.
//! Each probe collects every failing case before asserting, so one run reports
//! the whole prior behavior. Fixtures are synthetic; messages show only them.
use openbindings_internal_json::{JsonValue, ValueConversionError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use std::{collections::BTreeMap, fmt};

const RAW: &str = "$serde_json::private::RawValue";
const NUMBER: &str = "$serde_json::private::Number";

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).expect("fixture is JSON")
}
// Compare with the SDK's own equality: parsing the expectation as a
// serde_json `Value` would itself reinterpret a private-token member.
fn same(actual: &JsonValue, expected: &str) -> bool {
    actual.semantic_eq(&json(expected)) == Some(true)
}
fn conversions<T: Serialize + ?Sized>(
    value: &T,
) -> [(&'static str, Result<JsonValue, ValueConversionError>); 2] {
    [
        ("from_serializable", JsonValue::from_serializable(value)),
        ("from_native", JsonValue::from_native(value)),
    ]
}

#[derive(Default)]
struct Failures(Vec<String>);
impl Failures {
    /// Both conversions must accept `value` as exactly `expected`.
    fn exact<T: Serialize + ?Sized>(&mut self, case: &str, value: &T, expected: &str) {
        for (route, result) in conversions(value) {
            match result {
                Ok(actual) if same(&actual, expected) => {}
                Ok(actual) => self.0.push(format!(
                    "{case} via {route}: accepted as {} instead of {expected}",
                    actual.text()
                )),
                Err(e) => self.0.push(format!(
                    "{case} via {route}: refused ({:?}) instead of {expected}",
                    e.kind()
                )),
            }
        }
    }
    /// Either conversion may refuse; an accepted value must be `expected`.
    fn exact_or_refused<T: Serialize + ?Sized>(&mut self, case: &str, value: &T, expected: &str) {
        for (route, result) in conversions(value) {
            if let Ok(actual) = result
                && !same(&actual, expected)
            {
                self.0.push(format!(
                    "{case} via {route}: accepted as {} instead of {expected} or a refusal",
                    actual.text()
                ));
            }
        }
    }
    /// Both conversions must refuse.
    fn refused<T: Serialize + ?Sized>(&mut self, case: &str, value: &T) {
        for (route, result) in conversions(value) {
            if let Ok(actual) = result {
                self.0.push(format!(
                    "{case} via {route}: accepted as {} instead of a refusal",
                    actual.text()
                ));
            }
        }
    }
    /// `construct_native` may refuse; `unfaithful` describes an accepted value
    /// that is not the input's literal object.
    fn constructed<T: DeserializeOwned>(
        &mut self,
        case: &str,
        input: &str,
        unfaithful: impl FnOnce(T) -> Option<String>,
    ) {
        if let Ok(value) = json(input).construct_native::<T>()
            && let Some(observed) = unfaithful(value)
        {
            self.0.push(format!(
                "{case}: {input} constructed as {observed} instead of the literal object or a refusal"
            ));
        }
    }
    fn roundtrip<T: Serialize + DeserializeOwned + PartialEq + fmt::Debug>(
        &mut self,
        case: &str,
        value: T,
    ) {
        for (route, result) in conversions(&value) {
            let converted = match result {
                Ok(converted) => converted,
                Err(e) => {
                    self.0
                        .push(format!("{case} via {route}: refused ({:?})", e.kind()));
                    continue;
                }
            };
            match converted.construct_native::<T>() {
                Ok(back) if back == value => {}
                Ok(back) => self.0.push(format!(
                    "{case} via {route}: {} constructed as {back:?}",
                    converted.text()
                )),
                Err(e) => self.0.push(format!(
                    "{case} via {route}: {} not constructed: {e}",
                    converted.text()
                )),
            }
        }
    }
    #[track_caller]
    fn check(self) {
        assert!(
            self.0.is_empty(),
            "{} failing case(s):\n{}",
            self.0.len(),
            self.0.join("\n")
        );
    }
}

// (1) Serialize: flattening an exact value beside an ordinary field.

#[derive(Serialize)]
struct Flat<E> {
    id: u32,
    #[serde(flatten)]
    extra: E,
}
#[derive(Serialize)]
#[serde(transparent)]
struct ExactExtra(JsonValue);

fn flat<E>(extra: E) -> Flat<E> {
    Flat { id: 1, extra }
}

#[test]
fn flattened_json_value_object_is_spliced_or_refused() {
    let mut f = Failures::default();
    f.exact_or_refused(
        "object",
        &flat(json(r#"{"a":1,"b":[true,null]}"#)),
        r#"{"id":1,"a":1,"b":[true,null]}"#,
    );
    f.exact_or_refused("empty object", &flat(json("{}")), r#"{"id":1}"#);
    f.exact_or_refused(
        "parsed subtree",
        &flat(json(r#"{"x":{"a":1}}"#).get("x").unwrap().to_owned()),
        r#"{"id":1,"a":1}"#,
    );
    f.exact_or_refused(
        "nested in map",
        &BTreeMap::from([("k", flat(json(r#"{"a":1}"#)))]),
        r#"{"k":{"id":1,"a":1}}"#,
    );
    f.exact_or_refused(
        "nested in sequence",
        &vec![flat(json(r#"{"a":1}"#))],
        r#"[{"id":1,"a":1}]"#,
    );
    f.check();
}

#[test]
fn flattened_exact_wrappers_are_spliced_or_refused_but_raw_value_stays_literal() {
    let mut f = Failures::default();
    f.exact_or_refused(
        "transparent JsonValue wrapper",
        &flat(ExactExtra(json(r#"{"a":1}"#))),
        r#"{"id":1,"a":1}"#,
    );
    // serde_json's own RawValue makes no SDK offer, and serde's flatten passes
    // its one field on as a map entry: it is neither spliced nor refused but
    // is the literal member serde_json emits, as a flattened ordinary map with
    // that key is.
    f.exact(
        "Box<RawValue>",
        &flat(RawValue::from_string(r#"{"a":1}"#.to_owned()).unwrap()),
        &format!(
            r#"{{"id":1,"{RAW}":{}}}"#,
            serde_json::to_string(r#"{"a":1}"#).unwrap()
        ),
    );
    f.exact_or_refused(
        "Some(JsonValue)",
        &flat(Some(json(r#"{"a":1}"#))),
        r#"{"id":1,"a":1}"#,
    );
    f.check();
}

// The Box<RawValue> case above, checked against serde_json itself. Serde's
// flatten ignores the RawValue struct name and passes its one field on as a
// map entry, so serde_json emits the private name as a literal member holding
// the raw text as a string. Both conversions must give exactly that object.
#[test]
fn flattened_box_raw_value_matches_serde_json() {
    let raw = r#"{"a":1}"#;
    let value = flat(RawValue::from_string(raw.to_owned()).unwrap());
    let emitted = serde_json::to_string(&value).expect("serde_json serializes the value");
    let literal = format!(
        r#"{{"id":1,"{RAW}":{}}}"#,
        serde_json::to_string(raw).unwrap()
    );
    assert!(
        same(&json(&emitted), &literal),
        "serde_json emits {emitted}"
    );
    let mut f = Failures::default();
    f.exact("Box<RawValue>", &value, &emitted);
    f.check();
}

#[test]
fn flattened_json_value_with_literal_private_member_is_spliced_or_refused() {
    // The literal member is data; it must survive as itself, not as the
    // protocol wrapper around the whole object.
    let literal = format!(r#"{{"{RAW}":"[1,2]"}}"#);
    let mut f = Failures::default();
    f.exact_or_refused(
        "JsonValue",
        &flat(json(&literal)),
        &format!(r#"{{"id":1,"{RAW}":"[1,2]"}}"#),
    );
    f.exact_or_refused(
        "transparent JsonValue wrapper",
        &flat(ExactExtra(json(&literal))),
        &format!(r#"{{"id":1,"{RAW}":"[1,2]"}}"#),
    );
    f.check();
}

#[test]
fn flattened_json_value_that_cannot_splice_is_refused() {
    let mut f = Failures::default();
    for text in ["[1,2]", "7", r#""x""#, "true"] {
        f.refused(&format!("non-object {text}"), &flat(json(text)));
        f.refused(
            &format!("transparent non-object {text}"),
            &flat(ExactExtra(json(text))),
        );
    }
    f.refused("member repeating a sibling", &flat(json(r#"{"id":2}"#)));
    f.refused(
        "object with repeated members",
        &flat(json(r#"{"a":1,"a":2}"#)),
    );
    // Serde flattens a unit as nothing; either reading is exact.
    f.exact_or_refused("null", &flat(json("null")), r#"{"id":1}"#);
    f.check();
}

#[test]
fn flattened_ordinary_maps_keep_literal_private_names() {
    let literal: serde_json::Value =
        serde_json::Map::from_iter([(RAW.to_owned(), serde_json::Value::from("[1,2]"))]).into();
    let mut f = Failures::default();
    f.exact(
        "serde_json::Value",
        &flat(literal),
        &format!(r#"{{"id":1,"{RAW}":"[1,2]"}}"#),
    );
    f.exact(
        "BTreeMap<&str, &str>",
        &flat(BTreeMap::from([(RAW, "[1,2]"), (NUMBER, "12")])),
        &format!(r#"{{"id":1,"{NUMBER}":"12","{RAW}":"[1,2]"}}"#),
    );
    f.exact(
        "BTreeMap<&str, JsonValue>",
        &flat(BTreeMap::from([
            ("a", json("[1]")),
            (RAW, json(r#""[1,2]""#)),
        ])),
        &format!(r#"{{"id":1,"a":[1],"{RAW}":"[1,2]"}}"#),
    );
    f.check();
}

#[test]
fn ordinary_maps_and_structs_keep_literal_private_names() {
    #[derive(Serialize)]
    struct Literal {
        #[serde(rename = "$serde_json::private::RawValue")]
        raw: &'static str,
        #[serde(rename = "$serde_json::private::Number")]
        number: &'static str,
    }
    #[derive(Serialize)]
    struct LiteralExact {
        #[serde(rename = "$serde_json::private::RawValue")]
        raw: JsonValue,
    }
    let value: serde_json::Value = serde_json::Map::from_iter([
        (RAW.to_owned(), serde_json::Value::from("[1,2]")),
        (NUMBER.to_owned(), serde_json::Value::from("12")),
    ])
    .into();
    let mut f = Failures::default();
    f.exact(
        "BTreeMap raw name",
        &BTreeMap::from([(RAW, "[1,2]")]),
        &format!(r#"{{"{RAW}":"[1,2]"}}"#),
    );
    f.exact(
        "BTreeMap number name",
        &BTreeMap::from([(NUMBER, "12")]),
        &format!(r#"{{"{NUMBER}":"12"}}"#),
    );
    f.exact(
        "serde_json::Value object",
        &value,
        &format!(r#"{{"{NUMBER}":"12","{RAW}":"[1,2]"}}"#),
    );
    f.exact(
        "struct with renamed fields",
        &Literal {
            raw: "[1,2]",
            number: "12",
        },
        &format!(r#"{{"{RAW}":"[1,2]","{NUMBER}":"12"}}"#),
    );
    f.exact(
        "struct field holding JsonValue",
        &LiteralExact {
            raw: json(r#"{"a":1}"#),
        },
        &format!(r#"{{"{RAW}":{{"a":1}}}}"#),
    );
    f.exact(
        "JsonValue holding literal name",
        &json(&format!(r#"{{"{RAW}":"[1,2]"}}"#)),
        &format!(r#"{{"{RAW}":"[1,2]"}}"#),
    );
    f.check();
}

// (2) construct_native: objects spelling the private RawValue/Number names.

#[derive(Deserialize)]
struct Field<V> {
    v: V,
}
#[derive(Deserialize)]
#[serde(transparent)]
struct Exact(JsonValue);
#[derive(Deserialize)]
struct ExactNewtype(JsonValue);

const RAW_TEXTS: &[&str] = &[
    "[1,2]",
    " [1,2]\n",
    r#"{"a":1}"#,
    r#"{"a":1,"a":2}"#,
    "12",
    "1e400",
    "-0.0",
    r#""x""#,
    r#""\ud800""#,
    "null",
    "",
    "not json",
    "[1,2",
    "[1,2] [3]",
    r#"{"$serde_json::private::RawValue":"[3]"}"#,
];

fn forged(raw: &str) -> String {
    format!(r#"{{"{RAW}":{}}}"#, serde_json::to_string(raw).unwrap())
}
fn unless_exact(expected: &str) -> impl FnOnce(JsonValue) -> Option<String> + '_ {
    move |v| (!same(&v, expected)).then(|| v.text().into_owned())
}
fn literal_value(name: &str, member: serde_json::Value) -> serde_json::Value {
    serde_json::Map::from_iter([(name.to_owned(), member)]).into()
}

#[test]
fn forged_raw_value_object_into_json_value_field_is_preserved_or_refused() {
    let mut f = Failures::default();
    for &raw in RAW_TEXTS {
        let object = forged(raw);
        let field = format!(r#"{{"v":{object}}}"#);
        f.constructed(
            &format!("Field<JsonValue> {raw:?}"),
            &field,
            |h: Field<JsonValue>| unless_exact(&object)(h.v),
        );
        f.constructed(
            &format!("root JsonValue {raw:?}"),
            &object,
            unless_exact(&object),
        );
    }
    f.check();
}

#[test]
fn forged_raw_value_object_into_typed_wrappers_is_preserved_or_refused() {
    let mut f = Failures::default();
    for &raw in RAW_TEXTS {
        let object = forged(raw);
        let field = format!(r#"{{"v":{object}}}"#);
        f.constructed(
            &format!("transparent {raw:?}"),
            &field,
            |h: Field<Exact>| unless_exact(&object)(h.v.0),
        );
        f.constructed(
            &format!("newtype {raw:?}"),
            &field,
            |h: Field<ExactNewtype>| unless_exact(&object)(h.v.0),
        );
        f.constructed(
            &format!("Option {raw:?}"),
            &field,
            |h: Field<Option<JsonValue>>| match h.v {
                Some(v) => unless_exact(&object)(v),
                None => Some("None".to_owned()),
            },
        );
        f.constructed(
            &format!("Vec {raw:?}"),
            &format!("[{object}]"),
            |v: Vec<JsonValue>| match <[JsonValue; 1]>::try_from(v) {
                Ok([v]) => unless_exact(&object)(v),
                Err(v) => Some(format!("{} elements", v.len())),
            },
        );
        f.constructed(
            &format!("BTreeMap {raw:?}"),
            &field,
            |mut m: BTreeMap<String, JsonValue>| match m.remove("v") {
                Some(v) if m.is_empty() => unless_exact(&object)(v),
                _ => Some("other members".to_owned()),
            },
        );
        f.constructed(
            &format!("Box<RawValue> {raw:?}"),
            &field,
            |h: Field<Box<RawValue>>| match JsonValue::parse(h.v.get()) {
                Ok(v) => unless_exact(&object)(v),
                Err(_) => Some(format!("non-JSON raw text of {} bytes", h.v.get().len())),
            },
        );
    }
    f.check();
}

#[test]
fn forged_raw_value_object_spellings_are_preserved_or_refused() {
    let mut f = Failures::default();
    let cases = [
        // An escaped name decodes to the private name.
        (
            r#"{"v":{"$serde_json::private::RawValue":"[1,2]"}}"#.to_owned(),
            format!(r#"{{"{RAW}":"[1,2]"}}"#),
        ),
        (
            format!(r#"{{"v":{{"{RAW}":"[1,,2]"}}}}"#),
            format!(r#"{{"{RAW}":"[1,,2]"}}"#),
        ),
        (
            format!(r#"{{"v":{{"{RAW}":"[1,2]","w":3}}}}"#),
            format!(r#"{{"{RAW}":"[1,2]","w":3}}"#),
        ),
        (
            format!(r#"{{"v":{{"w":3,"{RAW}":"[1,2]"}}}}"#),
            format!(r#"{{"w":3,"{RAW}":"[1,2]"}}"#),
        ),
        (
            format!(r#"{{"v":{{"{RAW}":[1,2]}}}}"#),
            format!(r#"{{"{RAW}":[1,2]}}"#),
        ),
        (
            format!(r#"{{"v":{{"{RAW}":"[1]","{RAW}":"[2]"}}}}"#),
            format!(r#"{{"{RAW}":"[1]","{RAW}":"[2]"}}"#),
        ),
    ];
    for (input, object) in &cases {
        f.constructed("Field<JsonValue>", input, |h: Field<JsonValue>| {
            unless_exact(object)(h.v)
        });
        f.constructed("Field<Exact>", input, |h: Field<Exact>| {
            unless_exact(object)(h.v.0)
        });
    }
    f.check();
}

#[test]
fn forged_private_objects_into_serde_json_types_are_preserved_or_refused() {
    let mut f = Failures::default();
    for &raw in RAW_TEXTS {
        let object = forged(raw);
        let expected = literal_value(RAW, raw.into());
        f.constructed(
            &format!("Field<serde_json::Value> {raw:?}"),
            &format!(r#"{{"v":{object}}}"#),
            |h: Field<serde_json::Value>| (h.v != expected).then(|| h.v.to_string()),
        );
        f.constructed(
            &format!("root serde_json::Value {raw:?}"),
            &object,
            |v: serde_json::Value| (v != expected).then(|| v.to_string()),
        );
    }
    for token in ["12", "1e400", "-0", "x", ""] {
        let input = format!(
            r#"{{"v":{{"{NUMBER}":{}}}}}"#,
            serde_json::to_string(token).unwrap()
        );
        let expected = literal_value(NUMBER, token.into());
        f.constructed(
            &format!("Number token into serde_json::Value {token:?}"),
            &input,
            |h: Field<serde_json::Value>| (h.v != expected).then(|| h.v.to_string()),
        );
        // A Number cannot hold the literal object: only a refusal is faithful.
        f.constructed(
            &format!("Number token into serde_json::Number {token:?}"),
            &input,
            |h: Field<serde_json::Number>| Some(h.v.to_string()),
        );
        f.constructed(
            &format!("Number token into JsonValue {token:?}"),
            &input,
            |h: Field<JsonValue>| {
                unless_exact(&format!(
                    r#"{{"{NUMBER}":{}}}"#,
                    serde_json::to_string(token).unwrap()
                ))(h.v)
            },
        );
    }
    f.check();
}

// (3) construct_native: ordinary derived newtypes.

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Count(u64);
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Label(String);
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(transparent)]
struct TransparentCount(u64);
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Record {
    count: Count,
    label: Label,
    counts: Vec<Count>,
    maybe: Option<Label>,
}

#[test]
fn derived_u64_newtype_roundtrips() {
    let mut f = Failures::default();
    for n in [0, 7, u64::from(u32::MAX) + 1, u64::MAX] {
        f.roundtrip(&format!("Count({n})"), Count(n));
    }
    f.roundtrip("Vec<Count>", vec![Count(1), Count(u64::MAX)]);
    f.roundtrip("TransparentCount", TransparentCount(u64::MAX));
    f.check();
}

#[test]
fn derived_string_newtype_roundtrips() {
    let mut f = Failures::default();
    for s in ["", "plain", "quote \" slash \\ tab \t", "\u{1F600}", RAW] {
        f.roundtrip(&format!("Label({s:?})"), Label(s.to_owned()));
    }
    f.roundtrip("Option<Label>", Some(Label("x".to_owned())));
    f.check();
}

#[test]
fn record_of_derived_newtypes_roundtrips() {
    let mut f = Failures::default();
    f.roundtrip(
        "Record",
        Record {
            count: Count(u64::MAX),
            label: Label("label".to_owned()),
            counts: vec![Count(0), Count(2)],
            maybe: Some(Label(String::new())),
        },
    );
    f.roundtrip(
        "Record without option",
        Record {
            count: Count(1),
            label: Label("l".to_owned()),
            counts: Vec::new(),
            maybe: None,
        },
    );
    f.check();
}

#[test]
fn derived_newtypes_construct_from_parsed_json_without_coercion() {
    let mut f = Failures::default();
    let expect = |f: &mut Failures, case: &str, ok: bool| {
        if !ok {
            f.0.push(case.to_owned());
        }
    };
    expect(
        &mut f,
        "Count from 18446744073709551615",
        json("18446744073709551615")
            .construct_native::<Count>()
            .ok()
            == Some(Count(u64::MAX)),
    );
    expect(
        &mut f,
        "Label from \"x\"",
        json(r#""x""#).construct_native::<Label>().ok() == Some(Label("x".to_owned())),
    );
    for text in ["-1", "1.5", "18446744073709551616", r#""7""#, "null", "[7]"] {
        expect(
            &mut f,
            &format!("Count from {text} must be refused"),
            json(text).construct_native::<Count>().is_err(),
        );
    }
    for text in ["7", "null", r#"["x"]"#] {
        expect(
            &mut f,
            &format!("Label from {text} must be refused"),
            json(text).construct_native::<Label>().is_err(),
        );
    }
    f.check();
}
