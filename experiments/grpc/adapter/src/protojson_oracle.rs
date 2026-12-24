//! What protobuf's own C++ and Go implementations answer, against this adapter.
//!
//! `tests/oracle` holds proto2, proto3, Editions 2023 and 2024 and mixed schemas, one
//! descriptor set protoc compiled from them, and a list of JSON values and encoded messages.
//! `answers.txt` holds what the two said to each. Nothing in it was written by hand or by this
//! crate; `tests/oracle/README.md` says how to make it again.
//!
//! Where the two agree the adapter answers the same, unless [`DECIDED`] says otherwise and
//! why. Where they differ, [`DECIDED`] has to say which answer is right.
#![cfg(test)]
use std::collections::HashMap;

use openbindings::{JsonKind, JsonRef, JsonValue};
use prost::Message as _;
use prost_reflect::{DescriptorPool, MessageDescriptor};

use crate::{descriptor, editions, error::ResolveError, protojson};

const SET: &[u8] = include_bytes!("../tests/oracle/set.binpb");
const ANSWERS: &str = include_str!("../tests/oracle/answers.txt");
const DECIDED: &str = include_str!("../tests/oracle/decided.txt");
/// The input and output rows of the kind's own corpus, by `kind_rows.py`.
const KIND_ROWS: &str = include_str!("../tests/oracle/kind-rows.txt");
/// Rows this adapter does not pass, and why.
const GAPS: &[(&str, &str)] = &[
    ("G-060", "a missing import refuses the whole set"),
    ("G-169", "message sets"),
];

fn pool() -> DescriptorPool {
    let set = editions::Set::decode(SET).expect("a descriptor set");
    descriptor::build_files(set.file).expect("the set builds")
}

/// The encoded message a JSON value becomes, or the JSON value of an encoded message.
fn answer(message: &MessageDescriptor, direction: &str, payload: &str) -> String {
    let answer = match direction {
        "none" => protojson::no_input(message)
            .map(|message| hex(&message.encode_to_vec()))
            .map_err(|error| error.to_string()),
        "json" => {
            // C++ and Go read text; what the SDK does not even parse is refused before.
            JsonValue::parse(payload)
                .map_err(|error| error.to_string())
                .and_then(|value| {
                    protojson::input_message(message, &value).map_err(|error| error.to_string())
                })
                .map(|message| hex(&message.encode_to_vec()))
        }
        _ => protojson::json_from_message(message, unhex(payload).into())
            .map(|value| canonical(value.view()))
            .map_err(|error| error.to_string()),
    };
    answer.unwrap_or_else(|_| "refused".to_owned())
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

/// An oracle's answer in the form of [`answer`].
fn read(direction: &str, given: &str) -> String {
    match (direction, given) {
        (_, "refused" | "aborts") | ("json" | "none", _) => given.to_owned(),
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
        let [name, direction, payload, cpp, go] =
            <[&str; 5]>::try_from(line.split('\t').collect::<Vec<_>>()).expect("five columns");
        cases += 1;
        let case = format!("{name}\t{direction}\t{payload}");
        let (cpp, go) = (read(direction, cpp), read(direction, go));
        let message = pool.get_message_by_name(name).expect(name);
        let ours = answer(&message, direction, payload);
        let expected = match decided.remove(case.as_str()) {
            Some(answer) => {
                let answer = read(direction, answer);
                if cpp == go && answer == cpp {
                    wrong.push(format!("{case}: decided, and both oracles say the same"));
                }
                answer
            }
            None if cpp == go => cpp.clone(),
            None => "an answer in decided.txt".to_owned(),
        };
        if ours != expected {
            wrong.push(format!(
                "{case}\n  ours {ours}\n  want {expected}\n  c++  {cpp}\n  go   {go}"
            ));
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
        let ours = match (method, direction) {
            (Err(_), _) => "refused".to_owned(),
            (Ok(method), "wire") => answer(&method.output(), direction, payload),
            (Ok(method), _) => answer(&method.input(), direction, payload),
        };
        let passes = ours == read(direction, expected);
        if passes == GAPS.iter().any(|(gap, _)| *gap == id) {
            wrong.push(format!(
                "{id} {direction} {payload}\n  ours {ours}\n  want {expected}"
            ));
        }
    }
    assert!(rows > 200, "{rows} rows");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
