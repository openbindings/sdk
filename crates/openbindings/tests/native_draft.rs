//! Public integration contract. No qualification feature or SDK internals.
use openbindings::{
    Conformance, ConformantDocument, Document, Evidence, ExternalSchemas, NeverCancelled,
    PreparationLimits, native_draft::*,
};

const URI: &str = "urn:src?X";
const RAW: &[u8] = br#" {"openbindings":"0.2.0","operations":{"run":{"$ref":"urn:src?X#/op"}}} "#;
const GOOD: &[u8] = br##" {
    "op":{"aliases":["old"],"input":{"$ref":"#/op/output"},"output":true,
          "examples":{"e":{"$ref":"#/sample"}}},
    "sample":{"input":1.00}
} "##;
fn present(uri: &str, bytes: &[u8]) -> Resource {
    Resource::Present {
        uri: uri.into(),
        bytes: bytes.into(),
    }
}
fn supplied(bytes: &[u8]) -> Vec<Resource> {
    vec![present(URI, bytes)]
}
fn given(bytes: &[u8]) -> Assessment {
    assess(RAW, supplied(bytes), Limits::default()).unwrap()
}

#[test]
fn exact_input_and_parsed_paths_retain_separate_snapshots() {
    let mut text = RAW.to_vec();
    let initial = assess(&text, supplied(GOOD), Limits::default()).unwrap();
    text.fill(0);
    let document = initial.document().unwrap().clone();
    assert_eq!(initial.as_bytes(), RAW);
    assert!(document.validate().unwrap().conformant().is_none());
    let previous = initial.conformant().unwrap();
    drop(initial);
    let unavailable = document
        .assess_native_draft(vec![], Limits::default())
        .unwrap();
    assert!(unavailable.conformant().is_none());
    assert_eq!(unavailable.report().conclusion, Conformance::Undetermined);
    assert_eq!(
        unavailable.chain(Entry::Operation("run")).unwrap().stop(),
        Some(&Stop::Incomplete(Gap::Unavailable))
    );
    let changed = document
        .assess_native_draft(
            supplied(br#"{"op":{"aliases":["other"],"input":false}}"#),
            Limits::default(),
        )
        .unwrap()
        .conformant()
        .unwrap();
    assert_eq!(previous.as_bytes(), changed.as_bytes());
    assert!(changed.operation_identified_by("old").is_none());
    assert!(previous.operation_identified_by("other").is_none());
    let op = previous.operation_identified_by("old").unwrap();
    let schema = op.input().unwrap();
    let example = op.example("e").unwrap();
    drop((op, previous, document));
    assert_eq!(example.input().unwrap().text(), "1.00");
    assert_eq!(schema.native_uri(), Some(URI));
    assert_eq!(schema.location().retrieval_uri, None);
    assert_eq!(schema.location().pointer, "/op/input");
    let chain = schema
        .document()
        .native_chain(Entry::Example("run", "e"))
        .unwrap();
    let (address, terminal) = chain.sites().last().unwrap();
    assert_eq!(address, Some(URI));
    assert_eq!(terminal.location().pointer.unwrap(), "/sample");
    assert_eq!(terminal.original_source(), GOOD);
    let env = schema
        .environment(
            &ExternalSchemas::default(),
            &PreparationLimits::default(),
            &NeverCancelled,
        )
        .unwrap();
    assert_eq!(
        env.resolve(&env.root(), "#/op/output")
            .unwrap()
            .schema
            .value()
            .text(),
        "true"
    );
    assert!(env.resolve(&env.root(), URI).is_err());
}

#[test]
fn physical_identity_is_independent_of_pointer_and_schema_ids() {
    let raw=br#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:a#/op"},"b":{"$ref":"urn:b#/op"}}}"#;
    let proof = assess(
        raw,
        vec![
            present("urn:a", br#"{"op":{"input":true}}"#),
            present("urn:b", br#"{"op":{"input":false}}"#),
        ],
        Limits::default(),
    )
    .unwrap()
    .conformant()
    .unwrap();
    let a = proof.operation("a").unwrap().input().unwrap();
    let b = proof.operation("b").unwrap().input().unwrap();
    assert_eq!(a.location(), b.location());
    assert_eq!(a.native_uri(), Some("urn:a"));
    assert_eq!(b.native_uri(), Some("urn:b"));
    assert_ne!(a.json().text(), b.json().text());
}

#[test]
fn only_real_native_hops_require_transport() {
    let inline=br##"{"openbindings":"0.2.0","operations":{"go":{"input":{"$ref":"#/schemas/S"},"examples":{"ex":{"input":{"$ref":"#/opaque"}}}}},"schemas":{"S":true},"sources":{"s":{"kind":"k","data":{"$ref":"urn:kind"}}}}"##;
    let pinned = Document::parse(inline)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
    assert!(!pinned.is_native_draft() && !pinned.uses_native_references());
    assert_eq!(pinned.retained_bytes(), pinned.document().retained_bytes());
    let draft = assess(inline, supplied(b"bad"), Limits::default())
        .unwrap()
        .conformant()
        .unwrap();
    assert!(draft.is_native_draft() && !draft.uses_native_references());
    assert_eq!(
        draft
            .native_chain(Entry::Operation("go"))
            .unwrap()
            .sites()
            .len(),
        1
    );
    for local in [
        r##"{"openbindings":"0.2.0","operations":{"go":{"$ref":"#/x-op"}},"x-op":{}}"##,
        r##"{"openbindings":"0.2.0","operations":{"go":{}},"dependencies":{"d":{"$ref":"#/x-d"}},"x-d":{"operation":"go"}}"##,
        r##"{"openbindings":"0.2.0","operations":{"go":{"examples":{"ex":{"$ref":"#/x-e"}}}},"x-e":{}}"##,
    ] {
        let proof = assess(local.as_bytes(), vec![], Limits::default())
            .unwrap()
            .conformant()
            .unwrap();
        assert!(proof.is_native_draft() && proof.uses_native_references());
    }
}

#[test]
fn registration_version_absence_and_malformed_inputs_are_distinct() {
    for uri in ["relative", "urn:key#", "urn:key#/bad"] {
        assert_eq!(
            assess(RAW, vec![present(uri, b"")], Limits::default()).unwrap_err(),
            Error::Registration(RegistrationError::InvalidKey)
        );
    }
    let absent = || Resource::Absent { uri: URI.into() };
    assert_eq!(
        assess(RAW, vec![present(URI, GOOD), absent()], Limits::default()).unwrap_err(),
        Error::Registration(RegistrationError::RepeatedKey)
    );
    assert!(matches!(
        assess(
            br#"{"openbindings":"0.3.0","operations":{"bad":{"$ref":4}}}"#,
            supplied(b""),
            Limits::default()
        ),
        Err(Error::Version(_))
    ));
    let bad = assess(b"\xff", vec![], Limits::default()).unwrap();
    assert!(bad.document().is_none());
    assert_eq!(bad.as_bytes(), &b"\xff"[..]);
    assert_eq!(bad.report().evidence["OBI-01"], Evidence::Violated);
    let absent = assess(RAW, vec![absent()], Limits::default()).unwrap();
    assert_eq!(
        absent.chain(Entry::Operation("run")).unwrap().stop(),
        Some(&Stop::Invalid(Violation::AbsentResource))
    );
    for raw in [&b""[..], b"\xff", br#"{"a":0,"a":1}"#, br#"{"n":"\ud800"}"#] {
        let malformed = given(raw);
        let finding = &malformed.report().findings[0];
        assert_eq!(finding.rule, Some("OBI-01"));
        assert_eq!(finding.uri.as_deref(), Some(URI));
        assert!(finding.location.is_some());
        assert_eq!(malformed.report().conclusion, Conformance::NonConformant);
    }
    assert_eq!(
        given(b"null")
            .chain(Entry::Operation("run"))
            .unwrap()
            .stop(),
        Some(&Stop::Invalid(Violation::Missing))
    );
    let present_null = given(br#"{"op":null}"#);
    assert_eq!(present_null.report().evidence["OBI-02"], Evidence::Violated);
    assert_eq!(present_null.report().evidence["OBI-16"], Evidence::Met);
}

#[test]
fn inclusive_preflight_and_lookup_limits_leave_local_evidence_intact() {
    let mut exact = Limits::default();
    let bytes = br#"{"op":{}}"#;
    exact.max_resources = 1;
    exact.max_resource_bytes = URI.len() + bytes.len();
    exact.max_hops = 1;
    exact.max_reference_bytes = "urn:src?X#/op".len();
    exact.max_work_bytes = URI.len() + 2;
    assert!(
        assess(RAW, supplied(bytes), exact)
            .unwrap()
            .conformant()
            .is_some()
    );
    for gap in [
        Gap::ResourceLimit,
        Gap::ByteLimit,
        Gap::HopLimit,
        Gap::WorkLimit,
    ] {
        let mut limits = exact;
        match gap {
            Gap::ResourceLimit => limits.max_resource_bytes -= 1,
            Gap::ByteLimit => limits.max_reference_bytes -= 1,
            Gap::HopLimit => limits.max_hops -= 1,
            Gap::WorkLimit => limits.max_work_bytes -= 1,
            _ => unreachable!(),
        }
        let result = assess(RAW, supplied(bytes), limits).unwrap();
        assert_eq!(result.report().conclusion, Conformance::Undetermined);
        assert!(!result.report().complete);
        assert_eq!(
            result.chain(Entry::Operation("run")).unwrap().stop(),
            Some(&Stop::Incomplete(gap))
        );
    }
    exact.max_resources = 0;
    let preflight = assess(RAW, Resources::Limited, exact).unwrap();
    assert_eq!(
        assess(RAW, supplied(bytes), exact).unwrap().report(),
        preflight.report()
    );
    let bad=assess(br#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:src"}},"bindings":{"b":{"operation":"z","source":"s"}}}"#,Resources::Limited,exact).unwrap();
    assert!(!bad.report().complete);
    assert_eq!(bad.report().conclusion, Conformance::NonConformant);
    assert_eq!(bad.report().evidence["OBI-06"], Evidence::Violated);
}

#[test]
fn report_budgets_and_redaction_are_independent_of_verdict() {
    let raw =
        br#"{"openbindings":"0.2.0","operations":{"run":{"$ref":"urn:src?X#/op"},"other":{}}}"#;
    let bytes = br#"{"op":{"aliases":["other"]}}"#;
    let full = assess(raw, supplied(bytes), Limits::default()).unwrap();
    let finding = &full.report().findings[0];
    assert_eq!(finding.rule, Some("OBI-05"));
    assert_eq!(finding.uri.as_deref(), Some(URI));
    assert_eq!(
        finding.location.as_ref().unwrap().pointer.as_ref().unwrap(),
        "/op/aliases/0"
    );
    assert!(!format!("{finding:?}").contains(URI));
    let mut limits = Limits::default();
    limits.max_pointer_bytes = URI.len() + "/op/aliases/0".len();
    assert_eq!(
        assess(raw, supplied(bytes), limits).unwrap().report(),
        full.report()
    );
    limits.max_pointer_bytes -= 1;
    for limited in [limits, {
        let mut l = Limits::default();
        l.max_findings = 0;
        l
    }] {
        let result = assess(raw, supplied(bytes), limited).unwrap();
        assert!(result.report().findings.is_empty() && result.report().findings_truncated);
        assert_eq!(result.report().evidence, full.report().evidence);
        assert_eq!(result.report().conclusion, full.report().conclusion);
    }
    let impossible=assess(br#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:shared"}},"sources":{"s":{"$ref":"urn:shared#"}}}"#,vec![],Limits::default()).unwrap();
    let report = impossible.report();
    assert!(report.contradiction && !report.complete);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule.is_none() && f.status == Evidence::Violated)
    );
    assert!(!report.evidence.values().any(|v| *v == Evidence::Violated));
}

#[test]
fn retention_includes_unused_bytes_and_shared_owners_once() {
    fn proof(raw: &[u8], resource: &[u8]) -> ConformantDocument {
        assess(raw, supplied(resource), Limits::default())
            .unwrap()
            .conformant()
            .unwrap()
    }
    let unused = proof(
        br#"{"openbindings":"0.2.0","operations":{}}"#,
        &vec![0xff; 100000],
    );
    assert!(unused.retained_bytes() >= unused.document().retained_bytes() + 100000);
    let catalog = format!(
        r#"{{"op":{{"input":true,"examples":{{"e":{{}}}}}},"x-pad":"{}"}}"#,
        "x".repeat(200000)
    );
    let once = proof(RAW, catalog.as_bytes());
    let twice=proof(br#"{"openbindings":"0.2.0","operations":{"a":{"$ref":"urn:src?X#/op"},"b":{"$ref":"urn:src?X#/op"}}}"#,catalog.as_bytes());
    assert!(once.retained_bytes() >= catalog.len());
    assert!(twice.retained_bytes() < once.retained_bytes() + 50000);
    let result = given(GOOD);
    let before = result.retained_bytes();
    let retained = result.conformant().unwrap();
    let op = retained.operation_identified_by("old").unwrap();
    assert!(op.example("e").is_some());
    assert!(result.retained_bytes() > before);
    assert!(result.retained_bytes() > retained.retained_bytes());
    let after = retained.retained_bytes();
    drop(result);
    assert_eq!(retained.retained_bytes(), after);
    let _env = op
        .input()
        .unwrap()
        .environment(
            &ExternalSchemas::default(),
            &PreparationLimits::default(),
            &NeverCancelled,
        )
        .unwrap();
    assert!(retained.retained_bytes() > after);
}

#[test]
fn default_and_registered_reader_share_evidence_without_sharing_registrations() {
    use openbindings::{Conformance, Document, ValidationLimits};
    let doc = Document::parse(
        r#"{"openbindings":"0.2.0","operations":{},"dependencies":{"d":{"$ref":"urn:missing"}}}"#,
    )
    .unwrap();
    let mut limits = ValidationLimits::default();
    limits.max_findings = 0;
    let silent = doc.validate_with_limits(limits).unwrap();
    let visible = doc.validate().unwrap();
    let explicit = doc.assess_native_draft(vec![], Default::default()).unwrap();
    assert_eq!(visible.report().evidence, explicit.report().evidence);
    assert_eq!(silent.report().evidence, visible.report().evidence);
    assert_eq!(silent.report().conclusion, Conformance::NonConformant);
    assert!(silent.report().contradiction && !silent.report().complete);
    assert!(silent.report().findings_truncated);
    assert!(silent.report().observations.is_empty() && silent.report().findings.is_empty());
    assert!(
        visible
            .report()
            .observations
            .iter()
            .any(|f| f.code == "empty-operations")
    );
}

#[test]
fn repeated_bad_terminal_has_one_physical_schema_fact_at_exact_limits() {
    let doc = Document::parse(r##"{"openbindings":"0.2.0","operations":{},"sources":{"one":{"$ref":"#/x-source"},"two":{"$ref":"#/x-source"}},"x-source":{}}"##).unwrap();
    let mut limits = openbindings::ValidationLimits::default();
    limits.max_findings = 1;
    limits.max_pointer_bytes = "/x-source".len();
    let checked = doc.validate_with_limits(limits).unwrap();
    let report = checked.report();
    assert_eq!(report.conclusion, Conformance::NonConformant);
    assert_eq!(report.findings.len(), 1);
    assert!(!report.findings_truncated);
    let fact = &report.findings[0];
    assert_eq!(fact.keyword, Some("required"));
    assert_eq!(
        fact.location.as_ref().unwrap().pointer().unwrap(),
        "/x-source"
    );
    assert_eq!(
        fact.schema.as_ref().unwrap().pointer,
        "/$defs/SourceEntry/required"
    );
}

#[test]
fn non_object_entries_have_one_exact_role_failure_even_at_the_budget_boundary() {
    use openbindings::{ValidationLimits, ValueProblemDetails};
    let cases = [
        (r#""operations":{"op":null}"#, "/operations/op", "Operation"),
        (
            r#""operations":{},"sources":{"httpApi":[]}"#,
            "/sources/httpApi",
            "SourceEntry",
        ),
        (
            r#""operations":{},"bindings":{"b":false}"#,
            "/bindings/b",
            "BindingEntry",
        ),
        (
            r#""operations":{},"dependencies":{"d":"private"}"#,
            "/dependencies/d",
            "DependencyEntry",
        ),
        (
            r#""operations":{"op":{"examples":{"e":42}}}"#,
            "/operations/op/examples/e",
            "OperationExample",
        ),
        (
            r##""operations":{},"sources":{"a":{"$ref":"#/x-target"},"b":{"$ref":"#/x-target"}},"x-target":[] "##,
            "/x-target",
            "SourceEntry",
        ),
    ];
    for (fields, path, role) in cases {
        let doc = Document::parse(format!(r#"{{"openbindings":"0.2.0",{fields}}}"#)).unwrap();
        let baseline = doc.validate().unwrap();
        assert_eq!(baseline.report().findings.len(), 1, "{path}");
        let mut limits = ValidationLimits::default();
        limits.max_findings = 1;
        limits.max_pointer_bytes = path.len();
        let exact = doc.validate_with_limits(limits).unwrap();
        assert_eq!(baseline.report(), exact.report());
        let f = &exact.report().findings[0];
        assert_eq!(
            (f.rule, f.code, f.keyword),
            ("OBI-02", "schema-mismatch", Some("type"))
        );
        assert_eq!(
            f.details,
            Some(ValueProblemDetails::Type {
                expected: vec!["object".into()]
            })
        );
        assert_eq!(
            f.schema.as_ref().unwrap().pointer.as_str().unwrap(),
            format!("/$defs/{role}/type")
        );
        assert_eq!(f.location.as_ref().unwrap().pointer().unwrap(), path);
        assert_eq!(exact.report().evidence["OBI-02"], Evidence::Violated);
        assert!(!exact.report().findings_truncated);
        limits.max_pointer_bytes -= 1;
        let omitted = doc.validate_with_limits(limits).unwrap();
        assert_eq!(omitted.report().evidence, exact.report().evidence);
        assert!(omitted.report().findings_truncated && omitted.report().findings.is_empty());
    }
}

#[test]
fn non_object_reference_keeps_its_stop_reason_and_physical_coordinates() {
    let doc = Document::parse(
        r#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"$ref":"urn:data#/source"}}}"#,
    )
    .unwrap();
    let result = doc
        .assess_native_draft(
            vec![Resource::Present {
                uri: "urn:data".into(),
                bytes: br#"{"source":42}"#.to_vec(),
            }],
            Limits::default(),
        )
        .unwrap();
    assert_eq!(
        result.chain(Entry::Source("s")).unwrap().stop(),
        Some(&Stop::Invalid(Violation::ExpectedObject))
    );
    assert_eq!(result.report().findings.len(), 1);
    let f = &result.report().findings[0];
    assert_eq!(f.code, "expected-object");
    assert_eq!(f.uri.as_deref(), Some("urn:data"));
    assert_eq!(f.location.as_ref().unwrap().pointer().unwrap(), "/source");
    assert_eq!(f.keyword, Some("type"));
    assert_eq!(
        f.schema.as_ref().unwrap().pointer,
        "/$defs/SourceEntry/type"
    );
}
