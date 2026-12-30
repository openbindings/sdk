use openbindings::{JsonKind, JsonValue};
use openbindings_kind_description::*;
use serde_json::Value;

fn exact(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn json(value: &Value) -> JsonValue {
    exact(&value.to_string())
}

#[test]
fn all_pinned_carrier_cases_keep_their_published_answers() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/kind-descriptor.json")).unwrap();
    let cases = fixture["tests"].as_array().unwrap();
    assert_eq!(cases.len(), 19);
    let mut mismatches = Vec::new();
    for case in cases {
        let valid = match case["operation"].as_str().unwrap() {
            "listKinds" => case["output"].as_array().is_some_and(|values| {
                values
                    .iter()
                    .all(|value| KindSummary::from_json(json(value)).is_ok())
            }),
            "describeKind" => {
                DescribeKindRequest::from_json(json(&case["input"])).is_ok()
                    && KindDescription::from_json(json(&case["output"])).is_ok()
            }
            "checkSource" => {
                CheckSourceRequest::from_json(json(&case["input"])).is_ok()
                    && CheckResult::from_json(json(&case["output"])).is_ok()
            }
            _ => panic!("unrecognized published operation"),
        };
        if valid != case["schemaValid"].as_bool().unwrap() {
            mismatches.push(case["description"].to_string());
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn open_output_members_and_exact_schema_data_survive_without_reconstruction() {
    let text = r#"{"kind":"example.k@1","description":"kind","supports":[],"sourceData":{"const":9007199254740993},"bindingData":false,"future":{"n":1e999999,"unit":"\ud800"}}"#;
    let description = KindDescription::from_json(exact(text)).unwrap();
    assert_eq!(description.value().value().text(), text);
    assert_eq!(
        description
            .source_data()
            .unwrap()
            .get("const")
            .unwrap()
            .number_text(),
        Some("9007199254740993")
    );
    assert_eq!(
        description.binding_data().unwrap().view().as_bool(),
        Some(false)
    );
    assert!(description.check().is_none());
    assert_eq!(description.supports().len(), 0);
    let retained = description.source_data().unwrap();
    drop(description);
    assert_eq!(retained.text(), r#"{"const":9007199254740993}"#);
}

#[test]
fn source_data_absence_null_and_runtime_context_remain_distinct() {
    let absent = CheckSourceRequest::from_json(exact(r#"{"kind":"example.k@1"}"#)).unwrap();
    assert!(absent.data().is_none());
    assert!(absent.context().is_none());
    let text = r#"{"kind":"example.k@1","data":null,"context":{"token":9007199254740993,"a":1}}"#;
    let request = CheckSourceRequest::from_json(exact(text)).unwrap();
    assert_eq!(request.data().unwrap().kind(), JsonKind::Null);
    assert_eq!(request.value().value().text(), text);
    assert_eq!(
        request
            .context()
            .unwrap()
            .value()
            .value()
            .get("token")
            .unwrap()
            .number_text(),
        Some("9007199254740993")
    );
    assert_eq!(
        SourceEntry::from_json(exact(text)).unwrap_err().kind(),
        CarrierErrorKind::UnexpectedMember
    );
    let source = r#"{"kind":"example.k@1","data":null,"x-proof":{"n":9007199254740993}}"#;
    assert_eq!(
        SourceEntry::from_json(exact(source))
            .unwrap()
            .value()
            .value()
            .text(),
        source
    );
    for data in [
        None,
        Some(JsonValue::null()),
        Some(exact(r#"{"n":1e999999,"unit":"\ud800","x":1,"x":2}"#)),
    ] {
        let context = request.context();
        let typed = CheckSourceRequest::new("example.k@1", data.clone(), context).unwrap();
        let admitted = CheckSourceRequest::from_json(typed.value().value().clone()).unwrap();
        assert_eq!(
            typed.data().as_ref().map(JsonValue::text),
            data.as_ref().map(JsonValue::text)
        );
        assert_eq!(
            admitted.data().as_ref().map(JsonValue::text),
            data.as_ref().map(JsonValue::text)
        );
        assert_eq!(
            typed.context().unwrap().value().value().text(),
            request.context().unwrap().value().value().text()
        );
    }
    let typed = CheckSourceRequest::new("example.k@1", None, None).unwrap();
    assert!(typed.data().is_none());
    assert!(typed.context().is_none());
}

#[test]
fn typed_kind_requests_escape_names_and_share_json_admission() {
    for kind in ["plain", "quote\" slash\\ newline\n", "東京"] {
        let described = DescribeKindRequest::new(kind).unwrap();
        let checked = CheckSourceRequest::new(kind, None, None).unwrap();
        assert_eq!(described.kind().as_str().as_deref(), Some(kind));
        assert_eq!(checked.kind().as_str().as_deref(), Some(kind));
        assert_eq!(
            DescribeKindRequest::from_json(described.value().value().clone())
                .unwrap()
                .kind()
                .as_str()
                .as_deref(),
            Some(kind)
        );
        assert_eq!(
            CheckSourceRequest::from_json(checked.value().value().clone())
                .unwrap()
                .kind()
                .as_str()
                .as_deref(),
            Some(kind)
        );
    }
    let expected = CarrierErrorKind::EmptyString("kind");
    assert_eq!(DescribeKindRequest::new("").unwrap_err().kind(), expected);
    assert_eq!(
        CheckSourceRequest::new("", None, None).unwrap_err().kind(),
        expected
    );
    assert_eq!(
        DescribeKindRequest::from_json(exact(r#"{"kind":""}"#))
            .unwrap_err()
            .kind(),
        expected
    );
    assert_eq!(
        CheckSourceRequest::from_json(exact(r#"{"kind":""}"#))
            .unwrap_err()
            .kind(),
        expected
    );
}

#[test]
fn support_is_per_operation_and_repeated_decoded_keys_are_rejected() {
    let summary = KindSummary::from_json(exact(r#"{"kind":"example.k@1","supports":["vendor.operation","openbindings.binding-invoker.invokeBinding"]}"#)).unwrap();
    assert_eq!(
        summary
            .supports()
            .map(|s| s.as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "vendor.operation",
            "openbindings.binding-invoker.invokeBinding"
        ]
    );
    assert_eq!(
        KindSummary::from_json(exact(r#"{"kind":"example.k@1","supports":["x","\u0078"]}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::DuplicateSupport
    );
    assert_eq!(
        KindSummary::from_json(exact(r#"{"kind":"example.k@1","supports":[""]}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::EmptyString("supports")
    );
}

#[test]
fn outer_ambiguity_is_rejected_without_interpreting_opaque_nested_values() {
    assert_eq!(
        DescribeKindRequest::from_json(exact(r#"{"kind":"a","\u006bind":"b"}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::DuplicateMember
    );
    assert_eq!(KindDescription::from_json(exact(r#"{"kind":"k","description":"d","supports":[],"check":{"description":"d","executes":false,"executes":true}}"#)).unwrap_err().kind(), CarrierErrorKind::DuplicateMember);
    let data = r#"{"kind":"k","data":{"duplicate":1,"duplicate":2,"properties":{"kind":false}}}"#;
    assert_eq!(
        SourceEntry::from_json(exact(data))
            .unwrap()
            .value()
            .value()
            .text(),
        data
    );
}

#[test]
fn source_check_requests_refuse_repeated_context_names_at_every_depth() {
    for context in [
        r#"{"PRIVATE":1,"\u0050RIVATE":2}"#,
        r#"{"n":{"PRIVATE":1,"PRIVATE":2}}"#,
        r#"{"a":[{"PRIVATE":1,"PRIVATE":2}]}"#,
    ] {
        let error =
            CheckSourceRequest::from_json(exact(&format!(r#"{{"kind":"k","context":{context}}}"#)))
                .unwrap_err();
        assert_eq!(error.kind(), CarrierErrorKind::DuplicateMember);
        assert!(!format!("{error} {error:?}").contains("PRIVATE"));
    }
}

#[test]
fn check_disclosure_is_owned_and_is_not_permission() {
    let description = KindDescription::from_json(exact(r#"{"kind":"k","description":"d","supports":["openbindings.kind-descriptor.checkSource"],"check":{"description":"starts a named program","executes":true,"future":null}}"#)).unwrap();
    let check = description.check().unwrap();
    drop(description);
    assert!(check.executes());
    assert_eq!(
        check.description().as_str().as_deref(),
        Some("starts a named program")
    );
    assert_eq!(
        check.value().value().get("future").unwrap().kind(),
        JsonKind::Null
    );
    assert!(format!("{check:?}").contains("CheckDescription"));
    assert!(!format!("{check:?}").contains("starts"));
}

#[test]
fn explicit_check_claims_and_disclosure_cannot_contradict_each_other() {
    for text in [
        r#"{"kind":"k","description":"d","supports":["openbindings.kind-descriptor.checkSource"]}"#,
        r#"{"kind":"k","description":"d","supports":[],"check":{"description":"reads","executes":false}}"#,
        r#"{"kind":"k","description":"d","supports":["vendor.check"],"check":{"description":"reads","executes":false}}"#,
    ] {
        assert_eq!(
            KindDescription::from_json(exact(text)).unwrap_err().kind(),
            CarrierErrorKind::InconsistentCheckSupport
        );
    }
    assert!(KindDescription::from_json(exact(r#"{"kind":"k","description":"d","supports":["openbindings.kind-descriptor.checkSource"],"check":{"description":"reads","executes":false}}"#)).is_ok());
}

#[test]
fn check_rejection_preserves_exact_message_data_and_kind_code() {
    let text = r#"{"rejection":{"code":"SOURCE_INVALID","message":"bad \ud800","data":{"n":9007199254740993}}}"#;
    let rejection = CheckRejection::from_json(exact(text)).unwrap();
    assert_eq!(rejection.value().value().text(), text);
    assert_eq!(rejection.code().as_str().as_deref(), Some("SOURCE_INVALID"));
    assert_eq!(rejection.message().utf16_units().last(), Some(0xd800));
    assert_eq!(
        rejection.data().unwrap().get("n").unwrap().number_text(),
        Some("9007199254740993")
    );
    assert!(!format!("{rejection:?}").contains("SOURCE_INVALID"));
    assert_eq!(
        CheckRejection::from_json(exact(
            r#"{"rejection":{"code":"CONTEXT_REQUIRED","message":"not a challenge"}}"#
        ))
        .unwrap()
        .code()
        .as_str()
        .as_deref(),
        Some("CONTEXT_REQUIRED")
    );
    let omitted =
        CheckRejection::from_json(exact(r#"{"rejection":{"code":"E","message":"failed"}}"#))
            .unwrap();
    let null = CheckRejection::from_json(exact(
        r#"{"rejection":{"code":"E","message":"failed","data":null}}"#,
    ))
    .unwrap();
    assert!(omitted.data().is_none());
    assert_eq!(null.data().unwrap().kind(), JsonKind::Null);
}

#[test]
fn exact_extension_prefixes_do_not_claim_document_unicode_conformance() {
    let text = r#"{"kind":"k","x-\ud800":{}}"#;
    let source = SourceEntry::from_json(exact(text)).unwrap();
    assert_eq!(source.value().value().text(), text);
    assert_eq!(
        SourceEntry::from_json(exact(r#"{"kind":"k","\ud800x-":{}}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::UnexpectedMember
    );
    let document = openbindings::Document::parse(format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{"s":{text}}}}}"#
    ))
    .unwrap();
    assert_eq!(
        document.validate().unwrap().report().rules["OBI-01"],
        openbindings::RuleStatus::Violated
    );
}

#[test]
fn pull_and_invocation_disclosures_match_exact_operation_claims() {
    for (field, operation) in [
        ("pull", "openbindings.source-puller.pullSource"),
        ("invoke", "openbindings.binding-invoker.invokeBinding"),
    ] {
        for (supports, disclosure, valid) in [
            (
                vec![operation],
                Some(serde_json::json!({"description":"Reads the named source.","executes":false})),
                true,
            ),
            (
                vec![operation],
                Some(serde_json::json!({"description":"Runs the named command.","executes":true})),
                true,
            ),
            (vec![operation], None, false),
            (
                vec![operation],
                Some(serde_json::json!({"description":"Reads."})),
                false,
            ),
            (vec!["future.operation"], None, true),
            (
                vec!["future.operation"],
                Some(serde_json::json!({"description":"Reads.","executes":false})),
                false,
            ),
        ] {
            let mut value = serde_json::json!({"kind":"k","description":"d","supports":supports});
            if let Some(disclosure) = disclosure {
                value[field] = disclosure;
            }
            let admitted = KindDescription::from_json(json(&value));
            assert_eq!(admitted.is_ok(), valid, "{value}");
            if valid && supports == [operation] {
                let admitted = admitted.unwrap();
                let executes = if field == "pull" {
                    admitted.pull().unwrap().executes()
                } else {
                    admitted.invoke().unwrap().executes()
                };
                assert_eq!(
                    Some(executes),
                    value[field]["executes"].as_bool(),
                    "{value}"
                );
            }
        }
    }
}

#[test]
fn a_field_name_several_carriers_share_says_which_one() {
    let missing = |field| CarrierErrorKind::MissingField(field);
    let description = |nested: &str| {
        format!(
            r#"{{"kind":"example.k@1","supports":["vendor.operation"],"sourceData":true,"bindingData":true{nested}}}"#
        )
    };
    let root = KindDescription::from_json(exact(&description(""))).unwrap_err();
    let nested = KindDescription::from_json(exact(&description(
        r#","description":"d","check":{"executes":false}"#,
    )))
    .unwrap_err();
    assert_eq!(root.kind(), missing("description"));
    assert_eq!(nested.kind(), missing("check/description"));
    assert_eq!(nested.to_string(), "a required carrier field is absent");
    let text = exact(r#"{"executes":false}"#);
    assert_eq!(
        PullDescription::from_json(text.clone()).unwrap_err().kind(),
        missing("pull/description")
    );
    assert_eq!(
        InvokeDescription::from_json(text).unwrap_err().kind(),
        missing("invoke/description")
    );
    assert_eq!(
        CheckDescription::from_json(exact(r#"{"description":"d"}"#))
            .unwrap_err()
            .kind(),
        missing("check/executes")
    );
    assert_eq!(
        CheckDescription::from_json(exact(r#"{"description":"","executes":false}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::EmptyString("check/description")
    );
    assert_eq!(
        PullDescription::from_json(exact(r#"{"description":"d","executes":1}"#))
            .unwrap_err()
            .kind(),
        CarrierErrorKind::FieldType("pull/executes")
    );
}

#[test]
fn optional_kind_and_source_descriptions_keep_the_published_string_shape() {
    let kind = |field: &str| {
        exact(&format!(
            r#"{{"kind":"example.reader@1","supports":[]{field}}}"#
        ))
    };
    let source = |field: &str| exact(&format!(r#"{{"kind":"example.reader@1"{field}}}"#));

    assert!(
        KindSummary::from_json(kind(""))
            .unwrap()
            .description()
            .is_none()
    );
    assert!(
        SourceEntry::from_json(source(""))
            .unwrap()
            .description()
            .is_none()
    );
    assert_eq!(
        KindSummary::from_json(kind(r#","description":"""#))
            .unwrap()
            .description()
            .and_then(|text| text.as_str())
            .as_deref(),
        Some("")
    );
    assert_eq!(
        SourceEntry::from_json(source(r#","description":"Reads entries.""#))
            .unwrap()
            .description()
            .and_then(|text| text.as_str())
            .as_deref(),
        Some("Reads entries.")
    );
    for field in [r#","description":null"#, r#","description":false"#] {
        assert!(KindSummary::from_json(kind(field)).is_err());
        assert!(SourceEntry::from_json(source(field)).is_err());
    }
}

#[test]
fn data_schemas_preserve_boolean_and_object_forms() {
    for field in ["sourceData", "bindingData"] {
        let descriptor = |schema: &str| {
            exact(&format!(
                r#"{{"kind":"example.reader@1","description":"Read entries","supports":[],"{field}":{schema}}}"#
            ))
        };
        for schema in ["false", r#"{"type":"object"}"#] {
            let kind = KindDescription::from_json(descriptor(schema)).unwrap();
            let retained = match field {
                "sourceData" => kind.source_data(),
                _ => kind.binding_data(),
            };
            assert_eq!(retained.unwrap().text(), schema);
        }
        for schema in ["null", "[]", r#""type""#] {
            assert!(
                KindDescription::from_json(descriptor(schema)).is_err(),
                "{field}: {schema}"
            );
        }
    }
}

/// Every combination of answer members, judged by the published output schema.
#[test]
fn a_check_answer_is_admitted_when_exactly_one_published_answer_fits() {
    let document = openbindings::Document::parse(include_str!("fixtures/kind-descriptor-0.1.json"))
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
    let schema = document
        .operation("openbindings.kind-descriptor.checkSource")
        .unwrap()
        .output()
        .unwrap()
        .prepare(
            &openbindings_json_schema_evaluator::DefaultEvaluator::new(),
            &openbindings::ExternalSchemas::default(),
        )
        .unwrap();
    // Per member, whether its answer fits with this value.
    let entry = [
        ("", false),
        (r#""kind":"k""#, true),
        (r#""kind":null"#, false),
        (r#""kind":"""#, false),
        (r#""kind":"k","description":null"#, false),
    ];
    let rejection = [
        ("", false),
        (r#""rejection":{"code":"NO","message":"m","data":1}"#, true),
        (r#""rejection":null"#, false),
        (r#""rejection":{"code":"","message":"m"}"#, false),
        (r#""rejection":{"code":"NO"}"#, false),
    ];
    let challenge = [
        ("", false),
        (r#""challenge":{"message":"m","schema":{}}"#, true),
        (r#""challenge":null"#, false),
        (r#""challenge":{"message":"m","schema":true}"#, false),
        (r#""challenge":{"message":"m","schema":{},"x":1}"#, false),
    ];
    let mut admitted = [0; 3];
    for (kind, entry_fits) in entry {
        for (reject, rejection_fits) in rejection {
            for (ask, challenge_fits) in challenge {
                let members: Vec<_> = [kind, reject, ask]
                    .into_iter()
                    .filter(|member| !member.is_empty())
                    .collect();
                let text = format!("{{{}}}", members.join(","));
                let fits = [entry_fits, rejection_fits, challenge_fits];
                let one = fits.iter().filter(|fits| **fits).count() == 1;
                assert_eq!(
                    matches!(
                        schema.evaluate(&exact(&text)),
                        openbindings::ValueOutcome::Satisfies
                    ),
                    one,
                    "{text}"
                );
                let answer = CheckResult::from_json(exact(&text));
                // A source entry carries no member that OpenBindings does not define.
                if one && !(entry_fits && members.len() > 1) {
                    let answer = answer.unwrap_or_else(|error| panic!("{text}: {error:?}"));
                    let index = match &answer {
                        CheckResult::Checked(_) => 0,
                        CheckResult::Rejected(_) => 1,
                        CheckResult::Challenge(_) => 2,
                        _ => panic!("unknown check answer"),
                    };
                    assert!(fits[index], "{text}");
                    assert_eq!(answer.value().value().text(), text);
                    admitted[index] += 1;
                } else {
                    let error = answer.expect_err(&text);
                    let written: Vec<_> = members
                        .iter()
                        .copied()
                        .filter(|member| !member.ends_with(":null") || member.contains(','))
                        .collect();
                    let expected = match (&members[..], &written[..]) {
                        ([_, _, ..], [meant]) if !entry_fits => {
                            // Members written as null do not hide what is wrong with the answer.
                            CheckResult::from_json(exact(&format!("{{{meant}}}"))).unwrap_err()
                        }
                        ([_, _, ..], _) => CarrierError::new(
                            CarrierErrorKind::UnexpectedMember,
                            Some("".parse().unwrap()),
                        ),
                        _ => continue,
                    };
                    assert_eq!(error, expected, "{text}");
                }
            }
        }
    }
    assert_eq!(admitted, [1, 16, 16]);

    // Repeated names leave open which answer a reader sees.
    for (text, expected) in [
        (
            r#"{"rejection":{"code":"NO","message":"m","data":{"a":1,"a":2}},"challenge":null}"#,
            CarrierErrorKind::DuplicateMember,
        ),
        (
            r#"{"kind":null,"kind":"k","rejection":{"code":"NO","message":"m"}}"#,
            CarrierErrorKind::DuplicateMember,
        ),
        (
            r#"{"rejection":{"code":"NO","message":"m"},"challenge":{"message":"m","message":"n","schema":{}}}"#,
            CarrierErrorKind::UnexpectedMember,
        ),
    ] {
        let error = CheckResult::from_json(exact(text)).expect_err(text);
        assert_eq!(error.kind(), expected, "{text}");
    }
}
