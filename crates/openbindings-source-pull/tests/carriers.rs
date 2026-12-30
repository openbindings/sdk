use openbindings::JsonValue;
use openbindings_source_pull::*;
fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn result(additions: &str, report: &str) -> JsonValue {
    json(&format!(r#"{{"additions":{additions},"report":{report}}}"#))
}

#[test]
fn all_pinned_pull_report_cases_keep_shape_and_complete_answers() {
    let pack = json(include_str!("fixtures/pull-report.json"));
    let mut positive = 0;
    let mut negative = 0;
    let mut mismatches = Vec::new();
    for case in pack.get("tests").unwrap().elements().unwrap() {
        let value = result(
            &case.get("additions").unwrap().text(),
            &case.get("report").unwrap().text(),
        );
        let admitted = PullResult::from_json(value.clone());
        let expected = case.get("schemaValid").unwrap().as_bool().unwrap();
        if admitted.is_ok() != expected {
            mismatches.push(format!(
                "{}: {admitted:?}",
                case.get("description").unwrap().text()
            ));
        }
        if expected {
            positive += 1;
            let Ok(admitted) = admitted else { continue };
            assert_eq!(
                admitted.report().is_complete(),
                case.get("completePull").unwrap().as_bool().unwrap()
            );
            assert_eq!(admitted.value().value().text(), value.text());
        } else {
            negative += 1;
        }
    }
    assert_eq!((positive, negative), (34, 12));
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
#[test]
fn published_pull_examples_carry_six_reports_and_a_source_challenge() {
    let publication = json(include_str!("fixtures/source-puller.json"));
    let examples = publication
        .get("operations")
        .unwrap()
        .get("openbindings.source-puller.pullSource")
        .unwrap()
        .get("examples")
        .unwrap();
    let mut reports = 0;
    let mut challenges = 0;
    for example in examples.members().unwrap() {
        let input = example.value.get("input").unwrap().to_owned();
        let request = PullRequest::from_json(&input).unwrap();
        assert_eq!(
            request.key_prefix(),
            input.get("keyPrefix").and_then(|value| value.as_string())
        );
        let value = example.value.get("output").unwrap().to_owned();
        let answer = PullOutcome::from_json(value.clone()).unwrap();
        let admitted = match &answer {
            PullOutcome::Pulled(result) => {
                reports += 1;
                result.value()
            }
            PullOutcome::Challenge(result) => {
                challenges += 1;
                result.value()
            }
            _ => panic!("unknown pull answer"),
        };
        assert_eq!(admitted.value().text(), value.text());
    }
    assert_eq!((reports, challenges), (6, 1));
}
#[test]
fn opaque_output_fields_and_owned_children_keep_exact_values_after_parent_drop() {
    let report = {
        let value = json(
            r#"{"additions":{"x-note":{"n":1e999999}},"report":{"exhaustive":true,"added":[],"application":{"wide":9007199254740993,"units":"\ud800"},"existing":[{"source":"s","status":"stale","change":"dangerous","proposal":{"data":null,"application":{"n":9007199254740993}}}]},"app":false}"#,
        );
        let result = PullResult::from_json(value.clone()).unwrap();
        assert_eq!(result.value().value().text(), value.text());
        result.report()
    };
    assert_eq!(
        report
            .value()
            .value()
            .get("application")
            .unwrap()
            .get("wide")
            .unwrap()
            .number_text(),
        Some("9007199254740993")
    );
    let entry = report.existing().unwrap().next().unwrap();
    let proposal = entry.proposal().unwrap();
    drop(entry);
    drop(report);
    let Proposal::Source(proposal) = proposal else {
        panic!("source proposal")
    };
    assert_eq!(proposal.data().unwrap().text(), "null");
    assert_eq!(
        proposal
            .value()
            .value()
            .get("application")
            .unwrap()
            .get("n")
            .unwrap()
            .number_text(),
        Some("9007199254740993")
    );
}
#[test]
fn proposal_authority_is_target_local_and_unknown_metadata_never_gains_edit_power() {
    for name in [
        "operation",
        "source",
        "description",
        "preference",
        "idempotent",
        "deprecated",
        "aliases",
        "examples",
        "tags",
    ] {
        let proposal = json(&format!(r#"{{"data":null,"{name}":null}}"#));
        assert_eq!(
            BindingProposal::from_json(proposal).unwrap_err().kind(),
            CarrierErrorKind::ProposalAuthority
        );
    }
    for name in ["kind", "description"] {
        assert_eq!(
            SourceProposal::from_json(json(&format!(r#"{{"data":null,"{name}":"new"}}"#)))
                .unwrap_err()
                .kind(),
            CarrierErrorKind::ProposalAuthority
        );
    }
    assert!(
        BindingProposal::from_json(json(
            r#"{"data":null,"dependencies":{"application":"metadata"}}"#
        ))
        .is_ok()
    );
    let data = r#"{"data":{"description":"opaque","operation":"opaque","source":"opaque","preference":1,"idempotent":true},"application":{"description":"metadata"}}"#;
    assert!(BindingProposal::from_json(json(data)).is_ok());
    assert!(SourceProposal::from_json(json(data)).is_ok());
    let entry=ExistingEntry::from_json(json(r#"{"schema":"S","status":"stale","change":"dangerous","proposal":{"schema":{"description":"schema annotation","uses":["opaque", "opaque"],"type":"string"}}}"#)).unwrap();
    assert!(matches!(entry.proposal(), Some(Proposal::Schema(_))));
    for schema in ["true", "false", "{}"] {
        assert!(
            ExistingEntry::from_json(json(&format!(
                r#"{{"schema":"S","status":"stale","change":"dangerous","proposal":{{"schema":{schema}}}}}"#
            )))
            .is_ok()
        );
    }
}
#[test]
fn absence_null_and_removal_only_drift_are_not_interchangeable() {
    let proposal = BindingProposal::from_json(json(r#"{"input":true}"#)).unwrap();
    assert!(proposal.data().is_none());
    assert!(proposal.output().is_none());
    let proposal = BindingProposal::from_json(json(r#"{"data":null}"#)).unwrap();
    assert_eq!(proposal.data().unwrap().text(), "null");
    assert_eq!(
        BindingProposal::from_json(json(r#"{"uses":[]}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::EmptyBindingProposal
    );
    for proposal in [r#"{"input":null}"#, r#"{"output":null}"#] {
        assert!(BindingProposal::from_json(json(proposal)).is_err());
    }
    assert_eq!(
        SourceProposal::from_json(json("{}")).unwrap_err().kind(),
        CarrierErrorKind::MissingField("data")
    );
    let absent = PullReport::from_json(json(r#"{"exhaustive":true,"added":[]}"#)).unwrap();
    assert!(absent.existing().is_none());
    assert!(absent.omitted().is_none());
    let empty = PullReport::from_json(json(
        r#"{"exhaustive":true,"added":[],"existing":[],"omitted":[]}"#,
    ))
    .unwrap();
    assert_eq!(empty.existing().unwrap().len(), 0);
    assert_eq!(empty.omitted().unwrap().len(), 0);
}
#[test]
fn complete_pull_checks_exhaustive_and_all_assessment_gaps() {
    for status in [
        "excluded",
        "invalid",
        "conflict",
        "implementation-unsupported",
    ] {
        let conflict = if status == "conflict" {
            r#", "existing":"operations/o", "offered":{}"#
        } else {
            ""
        };
        let report = format!(
            r#"{{"exhaustive":true,"added":[{{"binding":"b","operation":"o","lossy":[{{"reasonCode":"approximation","message":""}}]}}],"omitted":[{{"status":"{status}","reasonCode":"kind.reason","message":"","rule":"kind.rule@1"{conflict}}}]}}"#
        );
        assert_eq!(
            PullReport::from_json(json(&report)).unwrap().is_complete(),
            status != "implementation-unsupported"
        );
    }
    assert!(PullLimitation::from_json(json(r#"{"code":"code","message":""}"#)).is_err());
    assert!(
        ExistingEntry::from_json(json(r#"{"binding":"b","status":"current","message":""}"#))
            .is_err()
    );
    assert!(
        ExistingEntry::from_json(json(r#"{"binding":"b","status":"unmatched","message":""}"#))
            .is_ok()
    );
}
#[test]
fn source_facts_round_trip_on_each_existing_status() {
    use serde_json::json;
    let notices = json!([
        {"code": "kind.deprecated", "message": "The source marks the target deprecated.",
         "details": {"revision": 9007199254740993_i64}},
        {"code": "kind.successor", "message": "The source names a successor."}
    ]);
    for (status, mut row) in [
        (ExistingStatus::Current, json!({"status":"current"})),
        (
            ExistingStatus::Stale,
            json!({"status":"stale", "change":"breaking", "proposal":{"output":false}}),
        ),
        (ExistingStatus::Unmatched, json!({"status":"unmatched"})),
        (
            ExistingStatus::Unassessed,
            json!({"status":"unassessed", "reasonCode":"kind.external", "message":"The output schema is external."}),
        ),
    ] {
        row["binding"] = json!("b");
        let original = ExistingEntry::from_json(json(&row.to_string())).unwrap();
        assert!(!original.judged_parts_current());
        assert!(original.notices().is_none());
        row["notices"] = notices.clone();
        if status == ExistingStatus::Unassessed {
            row["judgedPartsCurrent"] = json!(true);
        }
        let value = json(&json!({"exhaustive":true, "added":[], "existing":[row]}).to_string());
        let report = PullReport::from_json(value.clone()).unwrap();
        assert_eq!(report.value().value().text(), value.text());
        assert_eq!(report.is_complete(), status != ExistingStatus::Unassessed);
        let entry = report.existing().unwrap().next().unwrap();
        assert_eq!(entry.status(), status);
        assert_eq!(
            entry.judged_parts_current(),
            status == ExistingStatus::Unassessed
        );
        assert_eq!(entry.reason_code(), original.reason_code());
        let mut read = entry.notices().unwrap();
        assert_eq!(read.len(), 2);
        let first = read.next().unwrap();
        assert_eq!(first.code().as_str().as_deref(), Some("kind.deprecated"));
        assert_eq!(
            first.message().as_str().as_deref(),
            Some("The source marks the target deprecated.")
        );
        assert_eq!(
            first
                .details()
                .unwrap()
                .get("revision")
                .unwrap()
                .number_text(),
            Some("9007199254740993")
        );
        let second = read.next().unwrap();
        assert_eq!(second.code().as_str().as_deref(), Some("kind.successor"));
        assert!(second.details().is_none());

        if status != ExistingStatus::Unassessed {
            row["judgedPartsCurrent"] = json!(true);
            assert_eq!(
                ExistingEntry::from_json(json(&row.to_string()))
                    .unwrap_err()
                    .kind(),
                CarrierErrorKind::StatusFields
            );
        }
    }
}
#[test]
fn added_bindings_expose_source_facts_in_report_order() {
    let report = PullReport::from_json(json(r#"{"exhaustive":true,"added":[
        {"binding":"b","operation":"op"},
        {"binding":"c","operation":"op","notices":[
            {"code":"kind.deprecated","message":"The source marks the target deprecated."},
            {"code":"kind.successor","message":"The source names a successor.","details":{"target":"new"}}
        ]}
    ]}"#)).unwrap();
    let mut added = report.added();
    assert!(added.next().unwrap().notices().is_none());
    let entry = added.next().unwrap();
    let mut notices = entry.notices().unwrap();
    assert_eq!(notices.len(), 2);
    let first = notices.next().unwrap();
    assert_eq!(first.code().as_str().as_deref(), Some("kind.deprecated"));
    assert_eq!(
        first.message().as_str().as_deref(),
        Some("The source marks the target deprecated.")
    );
    assert!(first.details().is_none());
    let second = notices.next().unwrap();
    assert_eq!(second.code().as_str().as_deref(), Some("kind.successor"));
    assert_eq!(
        second
            .details()
            .unwrap()
            .get("target")
            .unwrap()
            .as_str()
            .as_deref(),
        Some("new")
    );
}
#[test]
fn source_facts_require_their_published_shapes() {
    use serde_json::json;
    let notice =
        json!({"code":"kind.deprecated", "message":"The source marks the target deprecated."});
    for invalid in [
        json!(null),
        json!([]),
        notice.clone(),
        json!([null]),
        json!([{}]),
        json!([{"message":"m"}]),
        json!([{"code":"c"}]),
        json!([{"code":"", "message":"m"}]),
        json!([{"code":"c", "message":""}]),
        json!([notice, {"code":"c", "message":"m", "details":null}]),
    ] {
        let entry = json!({"binding":"b", "status":"current", "notices":invalid});
        let added = json!({"binding":"b", "operation":"op", "notices":invalid});
        assert_eq!(
            AddedEntry::from_json(json(&added.to_string()))
                .unwrap_err()
                .kind(),
            ExistingEntry::from_json(json(&entry.to_string()))
                .unwrap_err()
                .kind()
        );
    }
    for (name, value) in [
        ("reasonCode", json!("c")),
        ("message", json!("m")),
        ("details", json!({})),
    ] {
        let entry = json!({"binding":"b", "status":"current", "notices":[notice], name:value});
        assert_eq!(
            ExistingEntry::from_json(json(&entry.to_string()))
                .unwrap_err()
                .kind(),
            CarrierErrorKind::StatusFields
        );
    }
    for invalid in [json!(false), json!("true"), json!(null)] {
        let entry = json!({"source":"s", "status":"unassessed", "reasonCode":"kind.external", "message":"m", "judgedPartsCurrent":invalid});
        assert_eq!(
            ExistingEntry::from_json(json(&entry.to_string()))
                .unwrap_err()
                .kind(),
            CarrierErrorKind::FieldType("judgedPartsCurrent")
        );
    }
}
#[test]
fn duplicate_members_and_uses_are_rejected_without_rewriting_nested_opaque_data() {
    assert_eq!(
        PullReport::from_json(json(r#"{"exhaustive":true,"added":[],"\u0061dded":[]}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::DuplicateMember
    );
    assert_eq!(
        AddedEntry::from_json(json(
            r#"{"binding":"b","operation":"o","uses":["schemas/A","schemas/\u0041"]}"#
        ))
        .unwrap_err()
        .kind(),
        CarrierErrorKind::DuplicateUse
    );
    let proposal = BindingProposal::from_json(json(r#"{"data":{"x":1,"x":2}}"#)).unwrap();
    assert!(proposal.data().unwrap().has_duplicate_names());
}
#[test]
fn binding_carrier_preferences_use_exact_integer_and_safe_range_rules() {
    for (number, valid) in [
        ("1.0", true),
        ("9007199254740991", true),
        ("-9007199254740991", true),
        ("9007199254740992", false),
        ("-9007199254740992", false),
        ("1.0000000000000000001", false),
        ("0e999999", true),
    ] {
        let value = json(&format!(
            r#"{{"bindings":{{"b":{{"operation":"o","source":"s","preference":{number}}}}}}}"#
        ));
        assert_eq!(PullAdditions::from_json(value).is_ok(), valid, "{number}");
    }
}

#[test]
fn added_binding_flags_are_boolean_when_present() {
    for field in ["idempotent", "deprecated"] {
        let additions = |value: &str| {
            json(&format!(
                r#"{{"bindings":{{"catalog":{{"operation":"read","source":"catalog","{field}":{value}}}}}}}"#
            ))
        };
        for value in ["true", "false"] {
            assert!(PullAdditions::from_json(additions(value)).is_ok());
        }
        for value in ["null", "0", r#""true""#] {
            assert!(
                PullAdditions::from_json(additions(value)).is_err(),
                "{field}: {value}"
            );
        }
    }
}

#[test]
fn removal_lists_and_schema_proposals_keep_absence_distinct_from_null() {
    for text in [
        r#"{"remove":[]}"#,
        r#"{"remove":["output","output"]}"#,
        r#"{"remove":["output"],"output":true}"#,
        r#"{"remove":["description"]}"#,
    ] {
        assert!(BindingProposal::from_json(json(text)).is_err(), "{text}");
    }
    let proposal =
        BindingProposal::from_json(json(r#"{"remove":["data","input","output"]}"#)).unwrap();
    assert_eq!(proposal.remove().unwrap().len(), 3);
    for text in [
        r#"{"remove":[]}"#,
        r#"{"remove":["data","data"]}"#,
        r#"{"remove":["input"]}"#,
        r#"{"data":null,"remove":["data"]}"#,
    ] {
        assert!(SourceProposal::from_json(json(text)).is_err(), "{text}");
    }
    let proposal = SourceProposal::from_json(json(r#"{"remove":["data"]}"#)).unwrap();
    assert!(proposal.data().is_none());
    assert_eq!(
        proposal
            .remove()
            .unwrap()
            .next()
            .unwrap()
            .as_str()
            .as_deref(),
        Some("data")
    );
    let proposal =
        SchemaProposal::from_json(json(r#"{"schema":false,"uses":["schemas/S"]}"#)).unwrap();
    assert_eq!(proposal.schema().view().as_bool(), Some(false));
}

#[test]
fn published_closed_status_sets_and_open_metadata_are_distinct() {
    assert!(ExistingEntry::from_json(json(r#"{"binding":"b","status":"future"}"#)).is_err());
    assert!(
        ExistingEntry::from_json(json(
            r#"{"binding":"b","status":"stale","change":"future","proposal":{"data":null}}"#
        ))
        .is_err()
    );
    assert!(
        OmittedEntry::from_json(json(r#"{"status":"future","reasonCode":"r","message":""}"#))
            .is_err()
    );
    assert!(
        PullReport::from_json(json(
            r#"{"exhaustive":true,"added":[],"limitation":{"code":"r","message":"reason"}}"#
        ))
        .is_err()
    );
    for text in [
        r#"{"binding":"b","operation":"o","lossy":[]}"#,
        r#"{"binding":"b","operation":"o","lossy":{"reasonCode":"r","message":""}}"#,
    ] {
        assert!(AddedEntry::from_json(json(text)).is_err());
    }
    let entry = AddedEntry::from_json(json(r#"{"binding":"b","operation":"o","lossy":[{"reasonCode":"a","message":""},{"reasonCode":"b","message":"","future":true}]}"#)).unwrap();
    assert_eq!(entry.lossy().unwrap().len(), 2);
    let entry = ExistingEntry::from_json(json(r#"{"binding":"b","status":"unassessed","reasonCode":"r","message":"","references":["schemas/S"],"future":true}"#)).unwrap();
    assert_eq!(entry.status(), ExistingStatus::Unassessed);
    assert_eq!(entry.references().unwrap().len(), 1);
    for text in [
        r#"{"schema":"S","status":"current","references":["schemas/T"]}"#,
        r#"{"binding":"b","status":"current","references":[]}"#,
        r#"{"status":"invalid","reasonCode":"r","message":"","offered":true}"#,
    ] {
        let admitted = if text.contains("invalid") {
            OmittedEntry::from_json(json(text)).is_ok()
        } else {
            ExistingEntry::from_json(json(text)).is_ok()
        };
        assert!(!admitted, "{text}");
    }
}

#[test]
fn optional_omission_labels_are_nonempty_strings_when_present() {
    for field in ["item", "existing"] {
        let row = |value: &str| {
            json(&format!(
                r#"{{"status":"invalid","reasonCode":"example.invalid","message":"Invalid item","{field}":{value}}}"#
            ))
        };
        assert!(OmittedEntry::from_json(row(r#""operations/read""#)).is_ok());
        for value in [r#""""#, "false"] {
            assert!(
                OmittedEntry::from_json(row(value)).is_err(),
                "{field}: {value}"
            );
        }
    }
}

#[test]
fn schema_proposal_uses_is_only_retained_unknown_metadata() {
    // The open proposal carrier retains additional members without treating
    // them as binding data needs, even when they are not a label list.
    for uses in [
        "null",
        "42",
        r#"["schemas/S","schemas/S"]"#,
        r#"["missing"]"#,
    ] {
        let value = json(&format!(r#"{{"schema":false,"uses":{uses}}}"#));
        let proposal = SchemaProposal::from_json(value.clone()).unwrap();
        assert_eq!(proposal.schema().view().as_bool(), Some(false));
        assert_eq!(proposal.value().value().text(), value.text());
        let entry = ExistingEntry::from_json(json(&format!(
            r#"{{"schema":"S","status":"stale","change":"dangerous","proposal":{}}}"#,
            value.text()
        )))
        .unwrap();
        let Proposal::Schema(proposal) = entry.proposal().unwrap() else {
            panic!("schema proposal")
        };
        assert_eq!(proposal.value().value().text(), value.text());
    }
}

#[test]
fn a_field_name_several_carriers_share_says_which_one() {
    let missing = |field| CarrierErrorKind::MissingField(field);
    assert_eq!(
        PullLoss::from_json(json(r#"{"reasonCode":"r"}"#))
            .unwrap_err()
            .kind(),
        missing("lossy/message")
    );
    assert_eq!(
        PullLimitation::from_json(json(r#"{"code":"c"}"#))
            .unwrap_err()
            .kind(),
        missing("limitation/message")
    );
    assert_eq!(
        ExistingEntry::from_json(json(r#"{"binding":"b"}"#))
            .unwrap_err()
            .kind(),
        missing("existing/status")
    );
    assert_eq!(
        ExistingEntry::from_json(json(
            r#"{"binding":"b","status":"unassessed","reasonCode":"r"}"#
        ))
        .unwrap_err()
        .kind(),
        missing("existing/message")
    );
    assert_eq!(
        OmittedEntry::from_json(json(r#"{"status":"invalid","reasonCode":"r"}"#))
            .unwrap_err()
            .kind(),
        missing("omitted/message")
    );
    assert_eq!(
        OmittedEntry::from_json(json(r#"{"status":"nope","reasonCode":"r","message":"m"}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::FieldType("omitted/status")
    );
    assert_eq!(
        OmittedEntry::from_json(json(
            r#"{"status":"conflict","reasonCode":"r","message":"m","offered":true}"#
        ))
        .unwrap_err()
        .kind(),
        missing("omitted/existing")
    );
    assert_eq!(
        ExistingEntry::from_json(json(r#"{"binding":"b","status":"current","details":1}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::StatusFields
    );
    assert_eq!(
        ExistingEntry::from_json(json(r#"{"binding":"b","status":"unmatched","details":1}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::FieldType("existing/details")
    );
    // The same message from a whole result, as the kind implementer would see it.
    let error = PullResult::from_json(json(
        r#"{"additions":{},"report":{"exhaustive":true,"added":[],"existing":[{"binding":"b","status":"unassessed","reasonCode":"r"}]}}"#,
    ))
    .unwrap_err();
    assert_eq!(error.to_string(), "a required carrier field is absent");
}

#[test]
fn a_pull_request_takes_a_source_key_in_the_usual_string_forms() {
    let document = openbindings::Document::parse(
        r#"{"openbindings":"0.2.0","operations":{},"sources":{"s":{"kind":"example@1"}}}"#,
    )
    .unwrap()
    .validate()
    .unwrap()
    .conformant()
    .unwrap();
    let key = String::from("s");
    assert_eq!(PullRequest::new(document.clone(), &key).source(), "s");
    assert_eq!(PullRequest::new(document.clone(), "s").source(), "s");
    assert_eq!(PullRequest::new(document, key).source(), "s");
}

#[test]
fn omitted_entry_borrows_all_contract_fields_without_losing_exact_data() {
    let entry = OmittedEntry::from_json(json(
        r#"{
        "status":"conflict","reasonCode":"example.conflict","message":"",
        "item":"operations/offered","existing":"operations/first",
        "alsoIdentifies":["operations/second","operations/third"],
        "offered":{"input":{"const":9007199254740993},"x-unit":"\ud800"},
        "through":["schemas/S","operations/other/output"],"identifier":"urn:example:S"
    }"#,
    ))
    .unwrap();
    assert_eq!(
        entry.item().unwrap().as_str().as_deref(),
        Some("operations/offered")
    );
    assert_eq!(
        entry.existing().unwrap().as_str().as_deref(),
        Some("operations/first")
    );
    assert_eq!(
        entry
            .also_identifies()
            .unwrap()
            .map(|s| s.as_str().unwrap())
            .collect::<Vec<_>>(),
        ["operations/second", "operations/third"]
    );
    assert_eq!(
        entry
            .through()
            .unwrap()
            .map(|s| s.as_str().unwrap())
            .collect::<Vec<_>>(),
        ["schemas/S", "operations/other/output"]
    );
    assert_eq!(
        entry.identifier().unwrap().as_str().as_deref(),
        Some("urn:example:S")
    );
    let offered = entry.offered().unwrap();
    assert_eq!(
        offered
            .get("input")
            .unwrap()
            .get("const")
            .unwrap()
            .number_text(),
        Some("9007199254740993")
    );
    assert_eq!(
        offered
            .get("x-unit")
            .unwrap()
            .as_string()
            .unwrap()
            .utf16_units()
            .collect::<Vec<_>>(),
        [0xd800]
    );
    // The borrowed view points at the original carrier's bytes, not a copy.
    let offered_text = offered.text();
    let carrier_text = entry.value().value().get("offered").unwrap().text();
    assert_eq!(offered_text.as_ptr(), carrier_text.as_ptr());
    let minimal = OmittedEntry::from_json(json(
        r#"{"status":"invalid","reasonCode":"r","message":""}"#,
    ))
    .unwrap();
    assert!(minimal.item().is_none());
    assert!(minimal.existing().is_none());
    assert!(minimal.also_identifies().is_none());
    assert!(minimal.offered().is_none());
    assert!(minimal.through().is_none());
    assert!(minimal.identifier().is_none());
    let boolean = OmittedEntry::from_json(json(r#"{"status":"conflict","reasonCode":"r","message":"","existing":"schemas/S","offered":false}"#)).unwrap();
    assert_eq!(boolean.offered().unwrap().as_bool(), Some(false));
}

/// Every combination of answer members, judged by the published output schema.
#[test]
fn a_pull_answer_is_admitted_when_exactly_one_published_answer_fits() {
    let document = openbindings::Document::parse(include_str!("fixtures/source-puller.json"))
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
    let schema = document
        .operation("openbindings.source-puller.pullSource")
        .unwrap()
        .output()
        .unwrap()
        .prepare(
            &openbindings_json_schema_evaluator::DefaultEvaluator::new(),
            &openbindings::ExternalSchemas::default(),
        )
        .unwrap();
    #[derive(Clone, Copy, PartialEq)]
    enum Fit {
        No,
        Yes,
        /// The schema admits it and the SDK refuses it for a reason of its own.
        SchemaOnly,
    }
    let additions = [
        ("", Fit::No),
        (r#""additions":{}"#, Fit::Yes),
        (r#""additions":null"#, Fit::No),
        (r#""additions":{"operations":null}"#, Fit::No),
    ];
    let report = [
        ("", Fit::No),
        (r#""report":{"exhaustive":true,"added":[]}"#, Fit::Yes),
        (r#""report":null"#, Fit::No),
        (r#""report":{"exhaustive":false,"added":null}"#, Fit::No),
        (r#""report":{"exhaustive":false,"added":[]}"#, Fit::No),
        (
            r#""report":{"exhaustive":true,"added":[{"binding":"b","operation":"o","uses":["a","a"]}]}"#,
            Fit::SchemaOnly,
        ),
        (
            r#""report":{"exhaustive":true,"added":[],"existing":[{"binding":"b","status":"stale","change":"dangerous","proposal":{"data":1,"operation":"o"}}]}"#,
            Fit::SchemaOnly,
        ),
        (
            r#""report":{"exhaustive":true,"added":[],"existing":[{"binding":"b","status":"stale","change":"dangerous","proposal":{"data":1,"remove":["data"]}}]}"#,
            Fit::SchemaOnly,
        ),
    ];
    let challenge = [
        ("", false),
        (r#""challenge":{"message":"m","schema":{}}"#, true),
        (r#""challenge":null"#, false),
        (r#""challenge":{"message":"","schema":{}}"#, false),
    ];
    let mut admitted = [0; 2];
    for (add, additions_fit) in additions {
        for (told, report_fits) in report {
            for (ask, challenge_fits) in challenge {
                let members: Vec<_> = [add, told, ask]
                    .into_iter()
                    .filter(|member| !member.is_empty())
                    .collect();
                let text = format!("{{{}}}", members.join(","));
                let result_fits = additions_fit == Fit::Yes && report_fits != Fit::No;
                assert_eq!(
                    matches!(
                        schema.evaluate(&json(&text)),
                        openbindings::ValueOutcome::Satisfies
                    ),
                    result_fits != challenge_fits,
                    "{text}"
                );
                let answer = PullOutcome::from_json(json(&text));
                if result_fits != challenge_fits && !(result_fits && report_fits != Fit::Yes) {
                    match answer.unwrap_or_else(|error| panic!("{text}: {error:?}")) {
                        PullOutcome::Pulled(result) => {
                            assert!(result_fits, "{text}");
                            assert_eq!(result.value().value().text(), text);
                            admitted[0] += 1;
                        }
                        PullOutcome::Challenge(result) => {
                            assert!(challenge_fits, "{text}");
                            assert_eq!(result.value().value().text(), text);
                            admitted[1] += 1;
                        }
                        _ => panic!("unknown pull answer"),
                    }
                } else {
                    let error = answer.expect_err(&text);
                    let result = [add, told]
                        .into_iter()
                        .filter(|member| !member.is_empty())
                        .collect::<Vec<_>>();
                    if !result.is_empty() && !ask.is_empty() {
                        let result_written = result.iter().any(|member| !member.ends_with(":null"));
                        let expected = match (result_written, ask.ends_with(":null")) {
                            // Members written as null do not hide what is wrong with the answer.
                            (true, true) => {
                                PullOutcome::from_json(json(&format!("{{{}}}", result.join(","))))
                                    .unwrap_err()
                            }
                            (false, false) => {
                                PullOutcome::from_json(json(&format!("{{{ask}}}"))).unwrap_err()
                            }
                            _ => CarrierErrorKind::UnexpectedMember.into(),
                        };
                        assert_eq!(error, expected, "{text}");
                    }
                }
            }
        }
    }
    assert_eq!(admitted, [3, 28]);

    // Repeated names leave open which answer a reader sees.
    for (text, expected) in [
        (
            r#"{"additions":{},"report":{"exhaustive":true,"added":[],"x":{"a":1,"a":2}},"challenge":null}"#,
            CarrierErrorKind::DuplicateMember,
        ),
        (
            r#"{"additions":{"x":{"a":1,"a":2}},"report":null,"challenge":{"message":"m","schema":{}}}"#,
            CarrierErrorKind::UnexpectedMember,
        ),
        (
            r#"{"additions":null,"additions":{},"report":null,"challenge":{"message":"m","schema":{}}}"#,
            CarrierErrorKind::DuplicateMember,
        ),
    ] {
        let error = PullOutcome::from_json(json(text)).expect_err(text);
        assert_eq!(error.kind(), expected, "{text}");
    }
    // Without its report, no reader takes the additions for a result.
    let half = r#"{"additions":{"x":1,"x":2},"challenge":{"message":"m","schema":{}}}"#;
    assert!(matches!(
        PullOutcome::from_json(json(half)),
        Ok(PullOutcome::Challenge(_))
    ));
}
