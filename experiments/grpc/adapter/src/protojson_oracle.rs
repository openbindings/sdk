//! What protobuf's own C++ and Go implementations answer, against this adapter.
//!
//! `tests/oracle` holds proto2, proto3, Editions 2023 and 2024 and mixed schemas, one
//! descriptor set protoc compiled from them, and a list of JSON values and encoded messages.
//! `answers.txt` holds what it said to each, one column for each implementation asked. Nothing
//! in it was written by hand or by this crate; `tests/oracle/README.md` says how to make it again.
//!
//! The adapter answers the same, unless [`DECIDED`] says otherwise and why.
#![cfg(test)]
use std::collections::HashMap;

use openbindings::{JsonKind, JsonRef, JsonValue};
use prost::Message as _;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor, Value};

use crate::{descriptor, editions, error::ResolveError, protojson};

const SET: &[u8] = include_bytes!("../tests/oracle/set.binpb");
const ANSWERS: &str = include_str!("../tests/oracle/answers.txt");
const DECIDED: &str = include_str!("../tests/oracle/decided.txt");
/// The input and output rows of the kind's own corpus, by `kind_rows.py`.
const KIND_ROWS: &str = include_str!("../tests/oracle/kind-rows.txt");
/// Rows this adapter does not pass, and why.
const GAPS: &[(&str, &str)] = &[];

fn pool() -> DescriptorPool {
    let set = editions::Set::decode(SET).expect("a descriptor set");
    descriptor::build_files(set.file).expect("the set builds")
}

/// The fields a JSON value sets, or the JSON value of an encoded message.
fn answer(message: &MessageDescriptor, direction: &str, payload: &str) -> String {
    let answer = match direction {
        "none" => protojson::no_input(message).map(|sent| shape(message, &sent.encode_to_vec())),
        // C++ and Go read text; what the SDK does not even parse is refused before.
        "json" => match JsonValue::parse(payload) {
            Ok(value) => protojson::input_message(message, &value)
                .map(|sent| shape(message, &sent.encode_to_vec())),
            Err(_) => return "refused".to_owned(),
        },
        _ => protojson::json_from_message(message, unhex(payload).into())
            .map(|value| canonical(value.view())),
    };
    answer.unwrap_or_else(|_| "refused".to_owned())
}

/// What encoded bytes set, whatever the order of map entries, and whether an entry spells out a
/// default. Bytes of one message differ in both between implementations.
fn shape(message: &MessageDescriptor, wire: &[u8]) -> String {
    DynamicMessage::decode(message.clone(), wire)
        .map_or_else(|error| error.to_string(), |message| fields(&message))
}

fn fields(message: &DynamicMessage) -> String {
    let descriptor = prost_reflect::ReflectMessage::descriptor(message);
    let mut set: Vec<String> = (descriptor.fields())
        .filter_map(|field| {
            let value = message.get_field(&field);
            let default = Value::default_value_for_field(&field);
            // The library takes negative zero for the default, which protobuf does not.
            let set = message.has_field(&field) || format!("{value:?}") != format!("{default:?}");
            set.then(|| format!("{}={}", field.number(), one(&value)))
        })
        .collect();
    set.extend((message.extensions()).map(|(of, value)| format!("{}={}", of.number(), one(value))));
    set.extend(message.unknown_fields().map(|field| format!("{field:?}")));
    format!("{{{}}}", set.join(" "))
}

fn one(value: &Value) -> String {
    match value {
        Value::Message(message) => fields(message),
        Value::List(list) => format!("[{}]", list.iter().map(one).collect::<Vec<_>>().join(" ")),
        Value::Map(map) => {
            let mut entries: Vec<String> = (map.iter())
                .map(|(key, value)| format!("{key:?}:{}", one(value)))
                .collect();
            entries.sort();
            format!("<{}>", entries.join(" "))
        }
        Value::Bytes(bytes) => hex(bytes),
        value => format!("{value:?}"),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).expect("hexadecimal"))
        .collect()
}

/// Members sorted and numbers respelled, since neither is part of a JSON value.
fn canonical(value: JsonRef<'_>) -> String {
    match value.kind() {
        JsonKind::Object => {
            let mut members: Vec<String> = (value.members().expect("members"))
                .map(|member| format!("{}:{}", member.name.text(), canonical(member.value)))
                .collect();
            members.sort();
            format!("{{{}}}", members.join(","))
        }
        JsonKind::Array => {
            let elements: Vec<String> = (value.elements().expect("elements"))
                .map(canonical)
                .collect();
            format!("[{}]", elements.join(","))
        }
        JsonKind::Number => {
            let number: f64 = (value.number_text().expect("a number"))
                .parse()
                .expect("f64");
            // Negative zero is zero (GRPC-P-45).
            format!("{:?}", number + 0.0)
        }
        JsonKind::String => format!("{:?}", value.as_str().expect("text")),
        _ => value.text().into_owned(),
    }
}

/// An implementation's answer in the form of [`answer`].
fn read(message: &MessageDescriptor, direction: &str, given: &str) -> String {
    match (direction, given) {
        (_, "refused" | "aborts") => given.to_owned(),
        ("json" | "none", _) => shape(message, &unhex(given)),
        _ => canonical(JsonValue::parse(given).expect("oracle JSON").view()),
    }
}

#[test]
fn the_adapter_answers_as_protobuf_does() {
    let pool = pool();
    let mut decided: HashMap<&str, &str> = (DECIDED.lines())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.rsplit_once('\t').expect("a case and its answer"))
        .collect();
    let mut wrong = Vec::new();
    let mut cases = 0;
    for line in ANSWERS.lines() {
        let columns: Vec<&str> = line.split('\t').collect();
        let [name, direction, payload, first, more @ ..] = &columns[..] else {
            panic!("{line:?}");
        };
        cases += 1;
        let message = pool.get_message_by_name(name).expect(name);
        let read = |given: &str| read(&message, direction, given);
        let first = read(first);
        let agree = more.iter().all(|other| read(other) == first);
        let ours = answer(&message, direction, payload);
        let case = format!("{name}\t{direction}\t{payload}");
        let expected = match decided.remove(case.as_str()).map(read) {
            Some(answer) if agree && answer == first => {
                wrong.push(format!("{case}: decided, and protobuf says the same"));
                answer
            }
            Some(answer) => answer,
            None if agree => first,
            None => "an answer in decided.txt".to_owned(),
        };
        if ours != expected {
            wrong.push(format!("{line}\n  ours {ours}\n  want {expected}"));
        }
    }
    wrong.extend(
        decided
            .keys()
            .map(|case| format!("{case}: decided, and no such case")),
    );
    assert!(cases > 600, "{cases} cases");
    assert!(
        wrong.is_empty(),
        "{} of {cases}\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// The same values and messages, by the method each row binds, with the closure check in front.
#[test]
fn the_kinds_own_value_rows_pass() {
    let mut pools = HashMap::new();
    let mut wrong = Vec::new();
    let mut rows = 0;
    for line in KIND_ROWS.lines() {
        let columns: Vec<&str> = line.split('\t').collect();
        if let ["set", name, form, content] = columns[..] {
            let pool = match form {
                "json" => descriptor::pool(JsonValue::parse(content).expect("JSON").view()),
                _ => editions::Set::decode(unhex(content).as_slice())
                    .map(|set| descriptor::build_files(set.file))
                    .expect("a descriptor set"),
            };
            pools.insert(name, pool);
            continue;
        }
        let [id, set, selector, direction, payload, expected] = columns[..] else {
            panic!("{line:?}");
        };
        rows += 1;
        let method = (pools[set].as_ref().map_err(ResolveError::clone))
            .and_then(|pool| descriptor::method(pool, selector))
            .and_then(|method| descriptor::check_range(&method).map(|()| method));
        let (ours, want) = match (method, direction) {
            (Err(_), _) => ("refused".to_owned(), expected.to_owned()),
            (Ok(method), "wire") => (
                answer(&method.output(), direction, payload),
                read(&method.output(), direction, expected),
            ),
            (Ok(method), _) => (
                answer(&method.input(), direction, payload),
                read(&method.input(), direction, expected),
            ),
        };
        let passes = ours == want;
        if passes == GAPS.iter().any(|(gap, _)| *gap == id) {
            wrong.push(format!(
                "{id} {direction} {payload}\n  ours {ours}\n  want {want}"
            ));
        }
    }
    assert!(rows > 200, "{rows} rows");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Every value the cases give a field whose type has a JSON form of its own, once in the field
/// and once in an `Any`: the same bytes, or refused both times.
#[test]
fn a_form_of_its_own_is_read_alike_in_an_any() {
    let pool = pool();
    let holder = pool.get_message_by_name("vals.p3.Free").expect("Free");
    let mut compared = 0;
    for line in ANSWERS.lines() {
        let columns: Vec<&str> = line.split('\t').collect();
        let [
            name @ ("vals.p3.Times" | "vals.p3.Wrapped"),
            "json",
            payload,
            ..,
        ] = columns[..]
        else {
            continue;
        };
        let given = JsonValue::parse(payload).expect("JSON");
        let message = pool.get_message_by_name(name).expect(name);
        let mut members = given.view().members().expect("an object");
        let (Some(member), None) = (members.next(), members.next()) else {
            continue;
        };
        let field = message.get_field_by_json_name(&member.name.as_str().expect("a name"));
        let field = field.expect("a declared field");
        if field.is_list() || member.value.kind() == JsonKind::Null {
            continue;
        }
        let kind = field.kind();
        let of = kind.as_message().expect("a message").full_name();
        let value = member.value.text();
        let carried = format!(r#"{{"any":{{"@type":"x/{of}","value":{value}}}}}"#);
        let outside = protojson::input_message(&message, &given)
            .map(|sent| nested(&sent, field.number()).encode_to_vec());
        let inside = JsonValue::parse(&carried).expect("JSON");
        let inside = protojson::input_message(&holder, &inside).map(|sent| {
            match &*nested(&sent, 10).get_field_by_number(2).expect("value") {
                Value::Bytes(bytes) => bytes.to_vec(),
                other => panic!("{other:?}"),
            }
        });
        assert_eq!(inside.ok(), outside.ok(), "{carried}");
        compared += 1;
    }
    assert!(compared > 60, "{compared} values");
}

fn nested(message: &DynamicMessage, number: u32) -> DynamicMessage {
    let field = message.get_field_by_number(number).expect("declared");
    field.as_message().expect("a message").clone()
}

#[test]
fn a_refused_input_says_where() {
    let pool = pool();
    for (name, input, why) in [
        (
            "vals.p3.Presence",
            r#"{"sub":{"n":2147483648}}"#,
            "int32 field: the value is outside its range, at sub.n",
        ),
        (
            "vals.p3.Enums",
            r#"{"many":["KIND_ONE","KIND_TWO"]}"#,
            "unrecognized enum value 'KIND_TWO', at many[1]",
        ),
        (
            "vals.p3.Enums",
            r#"{"named":{"a b":1.5}}"#,
            r#"enum field: the value is not an integer, at named["a b"]"#,
        ),
        (
            "vals.p3.Keys",
            r#"{"i32":{"x":"a"}}"#,
            "int32 map key: the string is not a JSON integer numeral, at i32.x",
        ),
        (
            "vals.p3.Numbers",
            r#"{"ds":[1,"x"]}"#,
            r#""x" is no JSON number, nor NaN, Infinity or -Infinity, at ds[1]"#,
        ),
        (
            "vals.p3.Times",
            r#"{"mask":"a,,b"}"#,
            r#""a,,b" is no list of FieldMask paths, at mask"#,
        ),
        (
            "vals.p3.Presence",
            r#"{"sub":{"id":7}}"#,
            "invalid type: integer `7`, expected a string, at sub.id",
        ),
        (
            "vals.p3.Presence",
            r#"{"sub":{"no":7}}"#,
            "unrecognized field name 'no', at sub",
        ),
        (
            "vals.p3.Presence",
            r#"{"no":7}"#,
            "unrecognized field name 'no'",
        ),
        // The type comes last, and the place is kept.
        (
            "vals.p3.Free",
            r#"{"any":{"id":7,"@type":"x/vals.p3.Sub"}}"#,
            "invalid type: integer `7`, expected a string, at any.id",
        ),
        (
            "vals.p3.Free",
            r#"{"any":{"value":"a b","@type":"x/google.protobuf.FieldMask"}}"#,
            r#""a b" is no list of FieldMask paths, at any.value"#,
        ),
        (
            "vals.p3.Free",
            r#"{"any":{"@type":"x/google.protobuf.Empty","value":{}}}"#,
            r#"google.protobuf.Empty has no field "value", at any"#,
        ),
        (
            "oracle.sets.Set",
            r#"{"[oracle.sets.Item.item]":{"n":"x"}}"#,
            r#"int32 field: the string is not a JSON integer numeral, at ["[oracle.sets.Item.item]"].n"#,
        ),
    ] {
        let message = pool.get_message_by_name(name).expect(name);
        let input = JsonValue::parse(input).expect("JSON");
        let error = protojson::input_message(&message, &input).expect_err(why);
        assert_eq!(error.to_string(), why);
    }
}

#[test]
fn a_message_without_a_json_value_says_why_and_where() {
    let pool = pool();
    let holder = pool.get_message_by_name("vals.p3.Free").expect("Free");
    let any = |of: &str, value: &[u8]| {
        let any = prost_types::Any {
            type_url: format!("x/{of}"),
            value: value.to_vec(),
        };
        [&[0x52, any.encoded_len() as u8], &any.encode_to_vec()[..]].concat()
    };
    let nan = [&[0x11], &f64::NAN.to_le_bytes()[..]].concat();
    let nan = [&[0x32, 14, 0x0a, 1, b'k', 0x12, 9], &nan[..]].concat();
    for (wire, why) in [
        (
            vec![0x2a, 2, 8, 0, 0x2a, 0],
            "a google.protobuf.Value has no kind set, at values[1]",
        ),
        (
            nan,
            "a google.protobuf.Value is NaN, which JSON has no number for, at by.k",
        ),
        (
            any("a.Gone", b""),
            r#"an Any names "x/a.Gone", which the schema does not have, at any"#,
        ),
        (
            any("google.protobuf.FieldMask", b"\x0a\x03x_0"),
            r#"the FieldMask path "x_0" has no JSON form, at any.value"#,
        ),
        (
            any(
                "google.protobuf.Timestamp",
                &[0x08, 0x80, 0xc0, 0xa8, 0xca, 0x9a, 0x3a],
            ),
            "a google.protobuf.Timestamp of 2000000000000 seconds is outside its range, at any.value",
        ),
    ] {
        let error = protojson::json_from_message(&holder, wire.into()).expect_err(why);
        assert_eq!(
            error.to_string(),
            format!("response has no JSON value: {why}")
        );
    }
}
