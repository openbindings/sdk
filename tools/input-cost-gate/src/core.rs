use super::*;
use openbindings::{
    Conformance, DocumentValidation, Edit, InputError, JsonLimits, JsonPrefixError, Pointer,
    VersionRefusal,
};
use std::fmt::Write;

pub(crate) fn padded_document(bytes: usize) -> Vec<u8> {
    let head = br#"{"openbindings":"0.2.0","operations":{},"description":""#;
    let tail = br#""}"#;
    let mut text = Vec::with_capacity(bytes);
    text.extend_from_slice(head);
    text.resize(bytes - tail.len(), b'a');
    text.extend_from_slice(tail);
    text
}

pub(crate) fn validation(result: Result<DocumentValidation, VersionRefusal>) -> Outcome {
    match result {
        Err(_) => Outcome::new("version-refused"),
        Ok(v) => {
            let report = v.report();
            let label = match report.conclusion {
                Conformance::Conformant => "conformant",
                Conformance::NonConformant => "nonconformant",
                Conformance::Undetermined => "undetermined",
            };
            let bytes = report
                .findings
                .iter()
                .filter_map(|f| f.location.as_ref()?.pointer.as_ref())
                .map(pointer_bytes)
                .sum();
            let limits = openbindings::ValidationLimits::default();
            Outcome::new(label)
                .count(report.findings.len())
                .complete(!report.findings_truncated)
                .bound("findings", report.findings.len(), limits.max_findings)
                .bound("finding-pointer-bytes", bytes, limits.max_pointer_bytes)
        }
    }
}

fn admitted<T>(result: Result<T, InputError>) -> Outcome {
    match result {
        Ok(_) => Outcome::new("parsed"),
        Err(e) => Outcome::new(e.code()),
    }
}

fn deep(n: usize) -> String {
    format!("{}null{}", "[".repeat(n), "]".repeat(n))
}

fn keyed(n: usize, reverse: bool) -> String {
    let mut text = String::from("{");
    for index in 0..n {
        if index > 0 {
            text.push(',');
        }
        let i = if reverse { n - 1 - index } else { index };
        write!(text, r#""common_prefix_for_the_entire_record_{i:06}":0"#).unwrap();
    }
    text.push('}');
    text
}

fn parse(id: &str, n: usize) -> Value {
    let text = match id {
        "json-depth" => deep(n),
        "json-nodes" => format!("[{}0]", "0,".repeat(n - 1)),
        "json-keys" => keyed(n, true),
        "json-escapes" => format!(r#""{}""#, r#"\/\u0061\uD83D\uDE03\uD800x"#.repeat(n)),
        _ => unreachable!(),
    };
    measured(
        text.len(),
        None,
        || JsonValue::parse(text.as_bytes()),
        admitted,
    )
}

fn prefix(id: &str, n: usize) -> Value {
    let text = match id {
        "prefix-tail" => format!("123 {}", "x".repeat(n)),
        "prefix-incomplete" => format!("[{}", "0,".repeat(n)),
        _ => unreachable!(),
    };
    measured(
        text.len(),
        None,
        || JsonValue::parse_prefix(&text),
        |result| match result {
            Ok((_, end)) => Outcome::new("parsed").count(end),
            Err(JsonPrefixError::Incomplete) => Outcome::new("incomplete"),
            Err(JsonPrefixError::Invalid(e)) => Outcome::new(e.code()),
            Err(_) => Outcome::new("other-prefix-refusal"),
        },
    )
}

fn sequence(id: &str, n: usize) -> Value {
    if id == "sequence-frames" {
        let bytes = b" [0]".repeat(n);
        return measured(
            bytes.len(),
            None,
            || {
                let mut rest = bytes.as_slice();
                let mut frames = 0;
                while !rest.is_empty() {
                    let (_, consumed) = JsonValue::parse_prefix(rest)?;
                    rest = &rest[consumed..];
                    frames += 1;
                }
                Ok::<_, JsonPrefixError>(frames)
            },
            |result| Outcome::new("frames").count(result.expect("complete fixed frames")),
        );
    }
    let text = format!(r#""{}""#, "a".repeat(n));
    measured(
        text.len(),
        None,
        || {
            let mut end = 8;
            let mut attempts = 0;
            loop {
                attempts += 1;
                match JsonValue::parse_prefix_with_limits(
                    &text.as_bytes()[..end],
                    JsonLimits::default(),
                ) {
                    Ok((_, consumed)) => break (attempts, consumed),
                    Err(JsonPrefixError::Incomplete) if end < text.len() => {
                        end = (2 * end).min(text.len())
                    }
                    _ => panic!("geometric fixture should complete at EOF"),
                }
            }
        },
        |(attempts, consumed)| {
            assert_eq!(consumed, text.len());
            Outcome::new("parsed").count(attempts)
        },
    )
}

fn validate(id: &str, n: usize) -> Value {
    if id == "validate-duplicates" {
        let mut text = String::from(r#"{"openbindings":"0.2.0","operations":{"#);
        for i in 0..n {
            write!(text, r#""field{i:06}":{{}},"#).unwrap();
        }
        text.push_str(r#""\u0066ield000000":{}}}"#);
        let doc = Document::parse(&text).unwrap();
        return measured(text.len(), None, || doc.validate(), validation);
    }
    let ops = if id == "validate-findings" {
        object(n, |_| Value::Null)
    } else {
        object(n, |_| json!({"input":{"type":"integer"}}))
    };
    let bytes = serde_json::to_vec(&document(ops)).unwrap();
    let admission = JsonLimits {
        max_bytes: 2048,
        ..Default::default()
    };
    match id {
        "validate-limited" => measured(
            bytes.len(),
            None,
            || openbindings::validate_document_with_limits(&bytes, admission),
            validation,
        ),
        "validate-limited-owned" => measured(
            bytes.len(),
            None,
            || openbindings::validate_document_owned_with_limits(bytes, admission),
            validation,
        ),
        "validate-bytes" => measured(
            bytes.len(),
            None,
            || openbindings::validate_document(&bytes),
            validation,
        ),
        "validate-owned" => measured(
            bytes.len(),
            None,
            || openbindings::validate_document_owned(bytes),
            validation,
        ),
        "validate-findings" => {
            let doc = Document::parse_owned(bytes).unwrap();
            measured(
                doc.as_bytes().len(),
                None,
                || doc.validate_with_limits(Default::default()),
                validation,
            )
        }
        _ => unreachable!(),
    }
}

fn edit(id: &str, n: usize) -> Value {
    if id == "edit-batch" {
        let doc = Document::new();
        let empty = JsonValue::parse("{}").unwrap();
        let edits: Vec<_> = (0..n)
            .map(|i| Edit::set(&["operations", &named(i)], empty.clone()))
            .collect();
        // Input extent here is the sum of unescaped pointer text and value bytes.
        let extent = n * ("/operations/field000000".len() + 2);
        return measured(
            extent,
            None,
            || doc.edit(&edits),
            |r| {
                Outcome::new("edited")
                    .count(r.unwrap().value().get("operations").unwrap().len().unwrap())
            },
        );
    }
    let mut value = document(object(n, |_| json!({})));
    value["description"] = json!("old");
    let doc = Document::from_json(exact(&value));
    if id == "edit-remove" {
        let pointer: Pointer = format!("/operations/{}", named(n - 1)).parse().unwrap();
        return measured(
            doc.as_bytes().len(),
            None,
            || doc.remove(&pointer),
            |r| {
                Outcome::new("edited")
                    .count(r.unwrap().value().get("operations").unwrap().len().unwrap())
            },
        );
    }
    let new = JsonValue::string("new").unwrap();
    measured(
        doc.as_bytes().len(),
        None,
        || doc.set("/description", &new),
        |r| Outcome::new("edited").count(r.unwrap().as_bytes().len()),
    )
}

fn lookup(id: &str, n: usize) -> Value {
    match id {
        "lookup-location" => {
            let text = deep(n);
            let value = JsonValue::parse(&text).unwrap();
            let pointer: Pointer = "/0".repeat(n).parse().unwrap();
            measured(
                text.len(),
                None,
                || value.locate(&pointer),
                |r| Outcome::new("located").count(r.unwrap().byte_offset),
            )
        }
        "json-equal" => {
            let a = JsonValue::parse(keyed(n, true)).unwrap();
            let b = JsonValue::parse(keyed(n, false)).unwrap();
            measured(
                a.bytes().len() + b.bytes().len(),
                None,
                || a.semantic_eq(&b),
                |r| {
                    assert_eq!(r, Some(true));
                    Outcome::new("equal")
                },
            )
        }
        "lookup-member" => {
            let text = keyed(n, true);
            let obj = JsonValue::parse(&text).unwrap().as_object().unwrap();
            measured(
                text.len(),
                None,
                || obj.member("common_prefix_for_the_entire_record_000000"),
                |r| {
                    assert!(r.unwrap().is_some());
                    Outcome::new("located")
                },
            )
        }
        "doc-lookup" => {
            let text = serde_json::to_vec(&document(object(
                n,
                |i| json!({"aliases":[format!("alias{i:06}")]}),
            )))
            .unwrap();
            let doc = proof(&text);
            let needle = format!("alias{:06}", n - 1);
            measured(
                text.len(),
                None,
                || doc.resolve_operation(&needle),
                |r| {
                    assert_eq!(r.unwrap().key(), named(n - 1));
                    Outcome::new("located")
                },
            )
        }
        _ => unreachable!(),
    }
}

pub fn sample(id: &str, n: usize) -> Value {
    match id {
        "number-eof" | "prefix-number" => {
            let mut input = vec![b' '; n - 1];
            input.push(b'7');
            if id == "number-eof" {
                return measured(
                    n,
                    None,
                    || JsonValue::parse_with_limits(&input, JsonLimits::default()),
                    admitted,
                );
            }
            input.push(b' ');
            measured(
                input.len(),
                None,
                || JsonValue::parse_prefix_with_limits(&input, JsonLimits::default()),
                |r| match r {
                    Ok((_, end)) => {
                        assert_eq!(end, n);
                        Outcome::new("parsed").count(end)
                    }
                    Err(JsonPrefixError::Invalid(e)) => Outcome::new(e.code()),
                    Err(e) => panic!("unexpected complete number result: {e:?}"),
                },
            )
        }
        "exact-owned" => {
            let bytes = padded_document(n);
            measured(
                n,
                None,
                || JsonValue::parse_owned_with_limits(bytes, JsonLimits::default()),
                admitted,
            )
        }
        "exact-deserialize" => {
            let text = format!("[{}0]", "0,".repeat(n - 1));
            measured(
                text.len(),
                None,
                || serde_json::from_str::<JsonValue>(&text),
                |r| Outcome::new("parsed").count(r.unwrap().view().len().unwrap()),
            )
        }
        "validate-limited" | "validate-limited-owned" => validate(id, n),
        "canonical-entries" => canonical(n),
        "serde-depth" => {
            let mut v = Value::Null;
            for _ in 0..n {
                v = Value::Array(vec![v]);
            }
            measured(
                2 * n + 4,
                None,
                || JsonValue::from_serializable_with_limits(&v, Default::default()),
                |r| match r {
                    Ok(_) => Outcome::new("parsed"),
                    Err(e) if e.kind() == openbindings::ValueConversionErrorKind::Limit => {
                        Outcome::new("conversion-limit")
                    }
                    Err(e) => Outcome::new(format!("{:?}", e.kind())),
                },
            )
        }
        "version-name" => {
            let name = format!("0.2.0+{}", "a".repeat(n));
            measured(
                name.len(),
                None,
                || openbindings::check_version(&name),
                |r| {
                    assert!(matches!(r, openbindings::VersionDecision::Supported));
                    Outcome::new("supported")
                },
            )
        }
        "valid-key" => {
            let name = "a".repeat(n);
            measured(
                name.len(),
                None,
                || openbindings::is_valid_name(&name),
                |valid| {
                    assert!(valid);
                    Outcome::new("valid")
                },
            )
        }
        "pointer-units" => {
            let units = [0x2f, 0x7e, 0x30, 0xd800].repeat(n);
            measured(
                units.len() * 2,
                None,
                || Pointer::from_utf16(&units),
                |r| Outcome::new("pointer").count(r.unwrap().utf16_units().count()),
            )
        }
        "json-invalid-utf8" => {
            let mut bytes = vec![b' '; n];
            bytes.push(0xff);
            measured(bytes.len(), None, || JsonValue::parse(&bytes), admitted)
        }
        "json-to-document" => {
            let value = exact(&document(object(n, |_| json!({}))));
            measured(
                value.bytes().len(),
                None,
                || Document::from_json(value),
                |doc| Outcome::new("document").count(doc.as_bytes().len()),
            )
        }
        "json-depth" | "json-nodes" | "json-keys" | "json-escapes" => parse(id, n),
        "json-convert" => {
            let values: Vec<_> = (0..n).map(named).collect();
            measured(
                serde_json::to_vec(&values).unwrap().len(),
                None,
                || JsonValue::from_serializable(&values),
                |r| Outcome::new("parsed").count(r.unwrap().view().len().unwrap()),
            )
        }
        "json-string" => {
            let s = "a\n\"é".repeat(n);
            measured(s.len(), None, || JsonValue::string(&s), admitted)
        }
        "prefix-tail" | "prefix-incomplete" => prefix(id, n),
        "sequence-frames" | "sequence-geometric" => sequence(id, n),
        "doc-borrow" | "doc-owned" => {
            let bytes = padded_document(n);
            match id {
                "doc-owned" => measured(n, None, || Document::parse_owned(bytes), admitted),
                _ => measured(n, None, || Document::parse(&bytes), admitted),
            }
        }
        "validate-bytes" | "validate-owned" | "validate-duplicates" | "validate-findings" => {
            validate(id, n)
        }
        "edit-batch" | "edit-replace" | "edit-remove" => edit(id, n),
        _ => lookup(id, n),
    }
}

fn canonical(n: usize) -> Value {
    let mut doc = document(object(n, |i| {
        json!({
            "aliases":[format!("alias{i:06}")],"examples":{"sample":{"input":0,"output":true}},
            "input":{"type":"integer"},"output":{"type":"boolean"}
        })
    }));
    doc["sources"] = json!({"s":{"kind":"example"}});
    doc["bindings"] = object(n, |i| json!({"source":"s","operation":named(i)}));
    doc["dependencies"] = object(n, |i| json!({"operation":named(i),"kinds":["example"]}));
    doc["schemas"] = object(n, |_| json!(true));
    let bytes = serde_json::to_vec(&doc).unwrap();
    let proof = proof(&bytes);
    let last = named(n - 1);
    measured(
        bytes.len(),
        None,
        || {
            let op = proof.operation(&last).unwrap();
            let example = op.example("sample").unwrap();
            let binding = proof.binding(&last).unwrap();
            let dependency = proof.dependency(&last).unwrap();
            assert!(dependency.accepts_kind("example") && proof.schema(&last).is_some());
            assert!(proof.source("s").is_some() && binding.operation().key() == last);
            assert!(example.input().is_some() && example.output().is_some());
            proof.operations().len()
                + proof.bindings().unwrap().len()
                + proof.dependencies().unwrap().len()
                + proof.schemas().unwrap().len()
                + proof.sources().unwrap().len()
                + op.bindings().len()
                + op.examples().unwrap().len()
        },
        |count| {
            assert_eq!(count, 4 * n + 3);
            Outcome::new("located").count(count)
        },
    )
}
