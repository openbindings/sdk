//! What protobuf's own C++ implementation answers, against this adapter.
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
const GAPS: &[(&str, &str)] = &[("G-169", "message sets")];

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
