use super::*;
use crate::native::Resource;

fn given(text: &str) -> Resource {
    Resource::Representation(JsonValue::parse(text))
}
fn assess(doc: &Document, supplied: Option<Resource>) -> Assessment {
    Snapshot::new(doc.clone(), supplied.map(|r| ("urn:src", r)))
        .unwrap()
        .assess(Budget {
            hops: 64,
            reference_bytes: 8192,
        })
        .unwrap()
}

#[test]
fn one_consumer_several_independent_snapshots() {
    let raw = r#" {"openbindings":"0.2.0","operations":{},"sources":{"s":{"$ref":"urn:src#/entry","x-local":true}}} "#;
    let doc = Document::parse(raw).unwrap();
    let missing = assess(&doc, None);
    assert_eq!(missing.conclusion(), Conformance::Undetermined);
    assert!(missing.conformant().is_none());
    let absent = assess(&doc, Some(Resource::Absent));
    assert_eq!(absent.conclusion(), Conformance::NonConformant);
    assert_eq!(absent.findings.evidence["OBI-16"], RuleStatus::Violated);
    let published = " {\n \"entry\":{\"kind\":\"first\",\"data\":1.00}} ";
    let proof = assess(&doc, Some(given(published))).conformant().unwrap();
    let first = proof.source("s").unwrap();
    assert_eq!(first.kind(), "first");
    assert_eq!(first.data().unwrap().text(), "1.00");
    for (changed, rule) in [
        (r#"{"entry":{}}"#, "OBI-02"),
        ("{}", "OBI-16"),
        ("{", "OBI-01"),
    ] {
        let bad = assess(&doc, Some(given(changed)));
        assert!(bad.conformant().is_none());
        assert_eq!(bad.findings.evidence[rule], RuleStatus::Violated);
    }
    let other = assess(&doc, Some(given(r#"{"entry":{"kind":"second"}}"#)))
        .conformant()
        .unwrap();
    assert_eq!(other.source("s").unwrap().kind(), "second");
    assert_eq!(first.document().source("s").unwrap().kind(), "first");
    assert_eq!(proof.as_bytes(), raw.as_bytes());
    assert_eq!(other.as_bytes(), raw.as_bytes());
    assert!(doc.validate().unwrap().conformant().is_none());
    let path = &proof.effective.as_ref().unwrap().sources["s"].path;
    assert_eq!(path.len(), 2);
    assert_eq!(path[0].value.get("x-local").unwrap().as_bool(), Some(true));
    assert_eq!(path[1].uri.as_deref(), Some("urn:src"));
    assert_eq!(path[1].value.original_source(), published.as_bytes());
    assert_eq!(backend::exact_pointer(path[1].value.view()), "/entry");
}

fn local(raw: &str) -> Assessment {
    assess(&Document::parse(raw).unwrap(), None)
}

#[test]
fn unavailable_does_not_create_defaults_or_hide_known_failures() {
    let result = local(
        r#"{
        "openbindings":"0.2.0", "operations":{"ok":{}, "later":{"$ref":"urn:later"}},
        "sources":{"s":{"$ref":"urn:source"}},
        "bindings":{"broken":{"operation":"missing","source":"s"}},
        "dependencies":{"need":{"$ref":"urn:dep"}}
    }"#,
    );
    assert_eq!(result.conclusion(), Conformance::NonConformant);
    assert!(result.conformant().is_none());
    assert_eq!(result.findings.evidence["OBI-06"], RuleStatus::Violated);
    assert_eq!(result.findings.evidence["OBI-07"], RuleStatus::Met);
    assert_eq!(result.findings.evidence["OBI-08"], RuleStatus::Inconclusive);
    assert_eq!(result.findings.evidence["OBI-16"], RuleStatus::Inconclusive);
    assert_eq!(
        result.model.dependencies["need"].stop,
        Some(Stop::Incomplete(native::Gap::Unavailable))
    );
    assert!(
        result
            .findings
            .diagnostics
            .iter()
            .any(|d| d.rule == Some("OBI-06")
                && d.uri.is_none()
                && d.location.as_ref().unwrap().pointer.as_ref().unwrap()
                    == "/bindings/broken/operation")
    );
}

#[test]
fn impossible_completions_are_invalid_without_guessing_a_rule() {
    let result = local(
        r#"{"openbindings":"0.2.0","operations":{},"dependencies":{"d":{"$ref":"urn:dep"}}}"#,
    );
    assert_eq!(result.conclusion(), Conformance::NonConformant);
    assert!(
        !result
            .findings
            .evidence
            .values()
            .any(|s| *s == RuleStatus::Violated)
    );
    assert!(
        result
            .findings
            .diagnostics
            .iter()
            .any(|d| d.rule.is_none() && d.code == "empty-operations")
    );

    let consumer = |reference: &str| {
        local(&format!(
            r#"{{
      "openbindings":"0.2.0","operations":{{"read":{{"$ref":"urn:src?x#/a~1b"}}}},
      "sources":{{"s":{{"$ref":"{reference}"}}}}
    }}"#
        ))
    };
    let conflict = consumer("urn:src?x#%2Fa%7E1b");
    assert_eq!(conflict.conclusion(), Conformance::NonConformant);
    assert!(
        !conflict
            .findings
            .evidence
            .values()
            .any(|s| *s == RuleStatus::Violated)
    );
    assert!(
        conflict
            .findings
            .diagnostics
            .iter()
            .any(|d| d.rule.is_none() && d.code == "incompatible-roles")
    );
    for other in ["urn:src?x#/a/b", "urn:src?X#/a~1b", "URN:src?x#/a~1b"] {
        assert_eq!(consumer(other).conclusion(), Conformance::Undetermined);
    }
    let compatible = local(
        r#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:x"},"b":{"examples":{"e":{"$ref":"urn:x#"}}}}}"#,
    );
    assert_eq!(compatible.conclusion(), Conformance::Undetermined);
}

#[test]
fn adoption_preserves_nested_origins_claims_and_consumer_keys() {
    let doc = Document::parse(
        r#"{
        "openbindings":"0.2.0","operations":{"local":{"$ref":"urn:src#/alias","x-a":1}},
        "sources":{"api":{"$ref":"urn:src#/source"}},
        "dependencies":{"d":{"$ref":"urn:src#/need"}},
        "bindings":{"b":{"$ref":"urn:src#/bind"}}
    }"#,
    )
    .unwrap();
    let catalog = r##"{
        "alias":{"$ref":"#/actual","x-b":2},
        "actual":{"aliases":["old"],"examples":{"ex":{"$ref":"#/item","x-c":3}}},
        "source":{"kind":"demo","data":null},
        "bind":{"source":"api","operation":"local","idempotent":false,"preference":2.0},
        "need":{"operation":"local","kinds":["demo"]},
        "item":{"input":{"$ref":"#/literal"},"output":null}
    }"##;
    let proof = assess(&doc, Some(given(catalog))).conformant().unwrap();
    let op = proof.operation_identified_by("old").unwrap();
    assert_eq!(op.key(), "local");
    assert!(proof.operation_identified_by("actual").is_none());
    assert!(op.value().get("x-a").is_none());
    let binding = op.bindings().pop().unwrap();
    let dependency = proof.dependency("d").unwrap();
    assert_eq!(binding.operation().key(), dependency.operation().key());
    assert_eq!(binding.idempotent(), Some(false));
    assert_eq!(binding.preference(), Some(2));
    assert!(dependency.accepts_kind(&binding.source().kind()));
    assert_eq!(binding.source().data().unwrap().kind(), JsonKind::Null);
    let example = op.example("ex").unwrap();
    assert_eq!(example.input().unwrap().text(), r##"{"$ref":"#/literal"}"##);
    assert_eq!(example.output().unwrap().kind(), JsonKind::Null);
    let entries = &proof.effective.as_ref().unwrap().operations["local"];
    let [start, middle, target] = entries.path.as_slice() else {
        panic!("missing hop")
    };
    assert!(start.uri.is_none());
    assert_eq!(middle.uri.as_deref(), Some("urn:src"));
    assert_eq!(middle.value.get("x-b").unwrap().text(), "2");
    assert_eq!(target.value.location().line, 3);
    assert_eq!(target.value.location().pointer.unwrap(), "/actual");
    let [nested, item] = entries.operation.as_ref().unwrap().examples["ex"]
        .path
        .as_slice()
    else {
        panic!("missing nested path")
    };
    assert_eq!(nested.uri.as_deref(), Some("urn:src"));
    assert_eq!(
        nested.value.location().pointer.unwrap(),
        "/actual/examples/ex"
    );
    assert_eq!(item.value.location().pointer.unwrap(), "/item");
    assert_eq!(item.value.original_source(), catalog.as_bytes());
    assert_eq!(
        op.value()
            .at("/examples/ex/$ref")
            .unwrap()
            .as_str()
            .as_deref(),
        Some("#/item")
    );
    assert_eq!(
        proof
            .value()
            .at("/operations/local/$ref")
            .unwrap()
            .as_str()
            .as_deref(),
        Some("urn:src#/alias")
    );
    let bad = assess(&doc, Some(given(&catalog.replace("\"local\"", "\"old\""))));
    for rule in ["OBI-06", "OBI-08"] {
        assert_eq!(bad.findings.evidence[rule], RuleStatus::Violated);
    }
}

#[test]
fn aliases_count_per_use_even_with_an_unavailable_sibling() {
    let doc = Document::parse(r#"{"openbindings":"0.2.0","operations":{"one":{"$ref":"urn:src"},"two":{"$ref":"urn:src#"},"three":{"$ref":"urn:unknown"}}}"#).unwrap();
    for name in ["shared", "three"] {
        let result = assess(&doc, Some(given(&format!(r#"{{"aliases":["{name}"]}}"#))));
        assert_eq!(result.conclusion(), Conformance::NonConformant);
        assert_eq!(result.findings.evidence["OBI-05"], RuleStatus::Violated);
        assert_eq!(result.findings.evidence["OBI-16"], RuleStatus::Inconclusive);
    }
}

#[test]
fn schema_environments_and_names_never_cross_snapshots() {
    let doc = Document::parse(r#"{"openbindings":"0.2.0","operations":{"local":{"$ref":"urn:src#/operations/pub"}},"schemas":{"T":{"$anchor":"anchor","type":"null"}}}"#).unwrap();
    let catalog = r##"{"openbindings":"0.2.7+build","operations":{"pub":{"aliases":["first"],"input":{"$ref":"#anchor"}}},"schemas":{"T":{"$anchor":"anchor","type":"string"}},"bindings":{"bad":{}}}"##;
    let first = assess(&doc, Some(given(catalog))).conformant().unwrap();
    let second = assess(
        &doc,
        Some(given(
            &catalog
                .replace("first", "second")
                .replace("string", "integer"),
        )),
    )
    .conformant()
    .unwrap();
    let external = ExternalSchemas::new([ExternalSchema {
        uri: "urn:external".to_owned(),
        document: JsonValue::boolean(true),
    }])
    .unwrap();
    let environment = |proof: &ConformantDocument, name: &str| {
        let schema = proof
            .operation_identified_by(name)
            .unwrap()
            .input()
            .unwrap();
        assert_eq!(schema.location().pointer, "/operations/pub/input");
        schema
            .environment(&external, &PreparationLimits::default(), &NeverCancelled)
            .unwrap()
    };
    let before = environment(&first, "first");
    let after = environment(&second, "second");
    assert!(first.operation_identified_by("second").is_none());
    assert!(second.operation_identified_by("first").is_none());
    assert!(after.resolve(&before.root(), "#anchor").is_err());
    for (env, kind) in [(&after, "integer"), (&before, "string")] {
        let target = env.resolve(&env.root(), "#anchor").unwrap().schema;
        assert_eq!(
            target.value().get("type").unwrap().as_str().as_deref(),
            Some(kind)
        );
    }
    for version in ["0.3.0", "0.2.0-rc.1"] {
        let invalid = assess(&doc, Some(given(&catalog.replace("0.2.7+build", version))));
        assert_eq!(invalid.findings.evidence["OBI-12"], RuleStatus::Violated);
        assert!(
            invalid
                .findings
                .diagnostics
                .iter()
                .any(|finding| finding.uri.as_deref() == Some("urn:src")
                    && finding.rule == Some("OBI-12")
                    && finding.location.as_ref().unwrap().pointer.as_ref().unwrap()
                        == "/operations/pub/input/$ref")
        );
    }
}

#[test]
fn limits_configuration_and_version_are_separate_from_violations() {
    let doc = Document::parse(r#"{"openbindings":"0.2.0","operations":{"op":{"$ref":"urn:src"}}}"#)
        .unwrap();
    assert!(matches!(
        Snapshot::new(doc.clone(), [("bad", given("{}"))]),
        Err(native::RegistrationError::InvalidKey)
    ));
    assert!(matches!(
        Snapshot::new(
            doc.clone(),
            [("urn:src", given("{}")), ("urn:src", Resource::Absent)]
        ),
        Err(native::RegistrationError::RepeatedKey)
    ));
    let mut limits = JsonLimits::default();
    limits.max_bytes = 1;
    let limited = Resource::Representation(JsonValue::parse_with_limits("{}", limits));
    let admission = assess(&doc, Some(limited));
    assert_eq!(admission.conclusion(), Conformance::Undetermined);
    assert_eq!(
        admission.model.operations["op"].stop,
        Some(Stop::Incomplete(native::Gap::AdmissionLimit))
    );
    let none = || Budget {
        hops: 0,
        reference_bytes: 0,
    };
    let cutoff = Snapshot::new(doc, [("urn:src", Resource::Absent)])
        .unwrap()
        .assess(none())
        .unwrap();
    assert_eq!(cutoff.conclusion(), Conformance::Undetermined);
    let foreign =
        Document::parse(r#"{"openbindings":"0.3.0","operations":{"op":{"$ref":123}}}"#).unwrap();
    assert!(Snapshot::new(foreign, []).unwrap().assess(none()).is_err());
    let bad =
        Document::parse(r##"{"openbindings":"0.2.0","operations":{"op":{"$ref":"urn:src#bad"}}}"##)
            .unwrap();
    let invalid = Snapshot::new(bad, []).unwrap().assess(none()).unwrap();
    assert_eq!(invalid.findings.evidence["OBI-15"], RuleStatus::Violated);
    assert_eq!(invalid.findings.evidence["OBI-02"], RuleStatus::Met);
}

#[test]
fn sharing_keeps_use_paths_and_reuses_only_the_same_embedding() {
    let doc = Document::parse(
        r#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:src"},"b":{"$ref":"urn:src#"}}}"#,
    )
    .unwrap();
    let catalog = r##"{"input":true,"examples":{"e":{"$ref":"#/x-e"}},"x-e":{"input":1}}"##;
    let result = assess(&doc, Some(given(catalog)));
    let proof = result.conformant().unwrap();
    let a = &result.model.operations["a"];
    let b = &result.model.operations["b"];
    assert!(Arc::ptr_eq(
        a.operation.as_ref().unwrap(),
        b.operation.as_ref().unwrap()
    ));
    assert_eq!(a.path[0].value.location().pointer.unwrap(), "/operations/a");
    assert_eq!(b.path[0].value.location().pointer.unwrap(), "/operations/b");
    for op in proof.operations() {
        assert_eq!(op.example("e").unwrap().input().unwrap().text(), "1");
    }
    // Without a version declaration only the inline use has carrier scope.
    // Reuse by physical node alone would lose the second OBI-12 finding.
    let missing_version = local(
        r##"{"operations":{"a":{"input":{"$ref":"#/schemas/T"}},"b":{"$ref":"#/operations/a"}},"schemas":{"T":true}}"##,
    );
    assert_eq!(
        missing_version.findings.evidence["OBI-03"],
        RuleStatus::Violated
    );
    assert_eq!(
        missing_version.findings.evidence["OBI-12"],
        RuleStatus::Violated
    );
}

#[test]
fn separate_catalog_environments_cannot_pool_anchors_or_schema_addresses() {
    let doc = Document::parse(r#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:src#/a"},"b":{"$ref":"urn:src#/b"}}}"#).unwrap();
    let catalog = r##"{
        "a":{"input":{"$ref":"#n"},"output":{"$anchor":"n","const":1}},
        "b":{"input":{"$ref":"#n"},"output":{"$anchor":"n","const":2}},
        "x-other":{"$anchor":"n","const":3}
    }"##;
    let proof = assess(&doc, Some(given(catalog))).conformant().unwrap();
    for (key, number) in [("a", "1"), ("b", "2")] {
        let schema = proof.operation(key).unwrap().input().unwrap();
        let env = schema
            .environment(
                &ExternalSchemas::default(),
                &PreparationLimits::default(),
                &NeverCancelled,
            )
            .unwrap();
        let target = env.resolve(&env.root(), "#n").unwrap().schema;
        assert_eq!(target.value().get("const").unwrap().text(), number);
        assert_eq!(target.source().original_source(), catalog.as_bytes());
        assert!(env.resolve(&env.root(), "urn:src").is_err());
    }
    let broken = catalog.replace("#n", "#/a/output");
    let invalid = assess(&doc, Some(given(&broken)));
    assert_eq!(invalid.findings.evidence["OBI-12"], RuleStatus::Violated);
}

#[cfg(feature = "native-qualification")]
#[test]
fn observer_can_inspect_partial_and_retained_chains_without_substitution() {
    use qualification::Entry;
    let raw = br#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:src"}}}"#;
    let incomplete = qualification::assess(raw, []).unwrap();
    assert!(!incomplete.complete());
    let partial = incomplete.chain(Entry::Operation("a")).unwrap();
    assert_eq!(
        partial.stop(),
        Some(&Stop::Incomplete(native::Gap::Unavailable))
    );
    assert_eq!(
        partial.sites().next().unwrap().1.original_source(),
        &raw[..]
    );
    let catalog = br##" {"examples":{"t":{"$ref":"#/x-t"}},"x-t":{"input":null}} "##;
    let proof = qualification::assess(raw, [("urn:src", Some(catalog.to_vec()))])
        .unwrap()
        .proof
        .unwrap();
    let chain = qualification::chain(&proof, Entry::Example("a", "t")).unwrap();
    let (uri, terminal) = chain.sites().last().unwrap();
    assert_eq!(uri, Some("urn:src"));
    assert_eq!(terminal.original_source(), &catalog[..]);
    assert_eq!(terminal.location().pointer.unwrap(), "/x-t");
    assert_eq!(proof.as_bytes(), &raw[..]);
}

#[test]
fn identifiers_have_one_consumer_owner_and_preserve_occurrences() {
    let doc = Document::parse(r#"{"openbindings":"0.2.0","operations":{"a/input":{"$ref":"urn:src"},"a":{},"é":{},"e\u0301":{},"$ref":{}},"sources":{" /":{"kind":"k"}},"bindings":{"-":{"operation":"a/input","source":" /"}}}"#).unwrap();
    let resource = given(r#"{"aliases":["a/input","~1","~1","\u0000"],"examples":{"\n":{}}}"#);
    let proof = assess(&doc, Some(resource)).conformant().unwrap();
    let op = proof.operation_identified_by("~1").unwrap();
    assert_eq!(op.key(), "a/input");
    assert_eq!(
        op.aliases().unwrap().collect::<Vec<_>>(),
        ["a/input", "~1", "~1", "\0"]
    );
    assert_eq!(
        proof.operation_identified_by("\0").unwrap().key(),
        "a/input"
    );
    assert_eq!(proof.operations().len(), 5);
    assert_eq!(op.bindings().len(), 1);
    for key in ["é", "e\u{301}", "$ref", "a"] {
        assert_eq!(proof.operation_identified_by(key).unwrap().key(), key);
    }
    // Ordinary assessment has no registration for urn:src.
    assert!(doc.validate().unwrap().conformant().is_none());
}

#[test]
fn repeated_owner_cannot_hide_a_different_owner() {
    for ops in [
        r#""one":{"aliases":["x","x"]},"two":{"aliases":["x"]}"#,
        r#""two":{"aliases":["x"]},"one":{"aliases":["x","x"]}"#,
    ] {
        let doc = Document::parse(format!(
            r#"{{"openbindings":"0.2.0","operations":{{{ops},"other":{{"$ref":"urn:unknown"}}}}}}"#
        ))
        .unwrap();
        let result = assess(&doc, None);
        assert_eq!(result.findings.evidence["OBI-05"], RuleStatus::Violated);
        assert_eq!(result.findings.evidence["OBI-16"], RuleStatus::Inconclusive);
    }
}

// A native consumer whose operations each have one alias: Ok for byte-backed
// octets, Err for scalar text.
fn byte_backed(aliases: [(&str, Result<&[u8], &str>); 2]) -> Assessment {
    use openbindings_internal_json::{JsonLimits, NativeBuilder};
    let mut b = NativeBuilder::for_iterative_events(JsonLimits::default());
    b.begin_object().unwrap();
    b.key("openbindings").unwrap();
    b.string("0.2.0").unwrap();
    b.key("operations").unwrap();
    b.begin_object().unwrap();
    for (key, alias) in aliases {
        b.key(key).unwrap();
        b.begin_object().unwrap();
        b.key("aliases").unwrap();
        b.begin_array().unwrap();
        match alias {
            Ok(octets) => b.bytes(octets).unwrap(),
            Err(text) => b.string(text).unwrap(),
        }
        b.end().unwrap();
        b.end().unwrap();
    }
    b.end().unwrap();
    b.end().unwrap();
    assess(&Document::from_json(b.finish().unwrap()), None)
}

#[test]
fn byte_backed_aliases_are_unique_by_their_base64_text() {
    // 50 octets span two 48-octet hash chunks.
    let octets: Vec<u8> = (0..50).collect();
    let text = String::from_utf8(backend::base64_bytes(&octets).collect()).unwrap();
    for (aliases, expected) in [
        (
            [("one", Ok(&octets[..])), ("two", Err(&text[..]))],
            RuleStatus::Violated,
        ),
        (
            [("one", Err(&text[..])), ("two", Ok(&octets[..]))],
            RuleStatus::Violated,
        ),
        (
            [("one", Ok(&octets[..])), ("two", Ok(&octets[..]))],
            RuleStatus::Violated,
        ),
        (
            [("aGk=", Err("x")), ("two", Ok(&b"hi"[..]))],
            RuleStatus::Violated,
        ),
        (
            [("one", Ok(&octets[..])), ("two", Ok(&octets[..49]))],
            RuleStatus::Met,
        ),
        // The Base64 of the first 48 octets ends exactly at a chunk.
        (
            [("one", Ok(&octets[..])), ("two", Err(&text[..64]))],
            RuleStatus::Met,
        ),
        (
            [("one", Ok(&octets[..48])), ("two", Err(&text[..64]))],
            RuleStatus::Violated,
        ),
    ] {
        let result = byte_backed(aliases);
        assert_eq!(result.findings.evidence["OBI-05"], expected, "{aliases:?}");
    }
}

#[test]
fn consumer_shape_covers_only_direct_entries() {
    let doc = Document::parse(
        r##"{"openbindings":"0.2.0","operations":{"ok":{},"selected":{"$ref":"#/x-op"}},"x-op":{"tags":0}}"##,
    )
    .unwrap();
    // The extension is outside the consumer's operation checks. Even a
    // zero-sized diagnostic budget must preserve the target violation.
    for max_findings in [0, 8] {
        let result = Snapshot::new(doc.clone(), None::<(&str, Resource)>)
            .unwrap()
            .assess_with(api::Limits {
                max_findings,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(result.findings.evidence["OBI-02"], RuleStatus::Violated);
        assert!(result.conformant().is_none());
        if max_findings == 0 {
            assert!(result.findings.diagnostics.is_empty());
        } else {
            assert!(result.findings.diagnostics.iter().any(|d| {
                d.rule == Some("OBI-02")
                    && d.location.as_ref().unwrap().pointer.as_ref().unwrap() == "/x-op/tags"
            }));
        }
    }
    let invalid = local(r#"{"openbindings":"0.2.0","operations":{"bad":{"tags":0}}}"#);
    assert!(invalid.findings.diagnostics.iter().any(|d| {
        d.rule == Some("OBI-02")
            && d.location.as_ref().unwrap().pointer.as_ref().unwrap() == "/operations/bad/tags"
    }));
}

#[test]
fn consumer_shape_does_not_replace_semantic_or_adopted_example_checks() {
    let mixed = local(
        r##"{"openbindings":"0.2.0","operations":{
          "a":{"aliases":["same"],"input":{"type":17}},
          "b":{"aliases":["same"]},"c":{"$ref":"#/x-op"}},
          "x-op":{},"bindings":{"b":{"operation":"a","source":"missing"}}}"##,
    );
    assert_eq!(mixed.findings.evidence["OBI-02"], RuleStatus::Met);
    for rule in ["OBI-05", "OBI-07", "OBI-10"] {
        assert_eq!(
            mixed.findings.evidence[rule],
            RuleStatus::Violated,
            "{rule}"
        );
    }
    let example = local(
        r##"{"openbindings":"0.2.0","operations":{"a":{},"b":{"$ref":"#/x-op"}},
          "x-op":{"examples":{"e":{"description":42}}}}"##,
    );
    assert!(example.findings.diagnostics.iter().any(|d| {
        d.rule == Some("OBI-02")
            && d.location.as_ref().unwrap().pointer.as_ref().unwrap()
                == "/x-op/examples/e/description"
    }));
}
