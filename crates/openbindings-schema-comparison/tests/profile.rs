use openbindings::{ConformantDocument, Document, JsonValue};
use openbindings_schema_comparison::*;
use std::{collections::BTreeSet, path::PathBuf};

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
fn document_identity(left: &JsonValue, right: &JsonValue) -> Result<bool, ComparisonFailure> {
    let left_operations = left.get("operations").unwrap();
    let right_operations = right.get("operations").unwrap();
    let left_keys: BTreeSet<_> = left_operations
        .members()
        .unwrap()
        .map(|m| m.name.as_str().unwrap())
        .collect();
    let right_keys: BTreeSet<_> = right_operations
        .members()
        .unwrap()
        .map(|m| m.name.as_str().unwrap())
        .collect();
    if left_keys != right_keys {
        return Ok(false);
    }
    let mut answer = true;
    for key in left_keys {
        for slot in ["input", "output"] {
            let a = left_operations
                .get(&key)
                .unwrap()
                .get(slot)
                .map(|schema| ComparisonContext::new(left.clone()).schema(schema.to_owned()));
            let b = right_operations
                .get(&key)
                .unwrap()
                .get(slot)
                .map(|schema| ComparisonContext::new(right.clone()).schema(schema.to_owned()));
            if !identical(a.as_ref(), b.as_ref(), &ComparisonLimits::default())? {
                answer = false;
            }
        }
    }
    Ok(answer)
}
#[test]
fn an_empty_intersection_discards_the_cycle_in_its_properties() {
    let root = json(
        r##"{"allOf":[{"type":"array","properties":{"child":{"$ref":"#"}}},{"type":"string"}]}"##,
    );
    let recursive = ComparisonContext::new(root.clone()).schema(root);
    let empty = json("false");
    let empty = ComparisonContext::new(empty.clone()).schema(empty);
    assert_eq!(
        identical(Some(&recursive), Some(&empty), &ComparisonLimits::default()),
        Ok(true)
    );
}
#[test]
fn ordinary_groups_preserve_the_published_verdicts() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/manifest.json")).unwrap();
    let mut identity = 0;
    let mut directional = 0;
    let mut mismatches = Vec::new();
    for record in manifest["files"].as_array().unwrap() {
        if record["mode"] != "identical" {
            directional += 1;
            let fixture = json(
                &std::fs::read_to_string(root.join(record["path"].as_str().unwrap())).unwrap(),
            );
            let left = fixture.get("left").unwrap().to_owned();
            let right = fixture.get("right").unwrap().to_owned();
            let expected = record["verdict"].as_str().unwrap();
            match document_directional(&left, &right) {
                Ok(found) if verdict(found) == expected => {}
                found => mismatches.push(format!(
                    "{}: {found:?}, expected {expected}",
                    record["path"]
                )),
            }
            assert_eq!(
                expected,
                fixture
                    .get("expected")
                    .unwrap()
                    .get("summary")
                    .unwrap()
                    .get("verdict")
                    .unwrap()
                    .as_str()
                    .unwrap()
            );
            // Every corpus document is a conformant OBI, so the public
            // interface fold must agree with the direct schema comparisons.
            let (required, provided) = (conformant(&left), conformant(&right));
            let report = check_interface(
                &required,
                &provided,
                &ComparisonContext::new(required.document().value().clone()),
                &ComparisonContext::new(provided.document().value().clone()),
                &|_| true,
                &|_, _| Some(OperationRole::Realized),
                &ComparisonLimits::default(),
            )
            .unwrap();
            assert_eq!(
                summary(&report),
                document_directional(required.document().value(), provided.document().value()),
                "{}",
                record["path"]
            );
            if record["path"] == "profile/reference-cycle-changed-indeterminate.json" {
                let finding = report.operations()[0].input().unwrap().as_ref().unwrap();
                assert_eq!(finding.finding(), Some("reference-cycle"));
                let decision = finding.decision().unwrap();
                assert_eq!(decision.keyword(), "reference-cycle");
                assert_eq!(decision.path().as_str(), Some("/properties/replies/items"));
            }
            continue;
        }
        identity += 1;
        let fixture =
            json(&std::fs::read_to_string(root.join(record["path"].as_str().unwrap())).unwrap());
        let (left, right) = (
            fixture.get("left").unwrap().to_owned(),
            fixture.get("right").unwrap().to_owned(),
        );
        conformant(&left);
        conformant(&right);
        let result = document_identity(&left, &right);
        let expected = record["verdict"] == "compatible";
        if result != Ok(expected) {
            mismatches.push(format!(
                "{}: {result:?}, expected {expected:?}",
                record["path"]
            ));
        }
    }
    assert_eq!(
        (identity, directional),
        (72, 226),
        "every identity and directional group ran"
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    println!(
        "ordinary corpus: {identity} identity and {directional} directional groups passed; 0 skipped"
    );
}
#[test]
fn json_text_groups_preserve_the_published_verdicts_and_errors() {
    let pack: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/exact-values.json")).unwrap();
    let mut identity = 0;
    let mut directional = 0;
    for case in pack["cases"].as_array().unwrap() {
        if case["mode"] != "identical" {
            directional += 1;
            let required = conformant(&json(case["leftJSON"].as_str().unwrap()));
            let provided = conformant(&json(case["rightJSON"].as_str().unwrap()));
            let report = check_interface(
                &required,
                &provided,
                &ComparisonContext::new(required.document().value().clone()),
                &ComparisonContext::new(provided.document().value().clone()),
                &|_| true,
                &|_, _| Some(OperationRole::Realized),
                &ComparisonLimits::default(),
            )
            .unwrap();
            assert_eq!(
                verdict(summary(&report).unwrap()),
                case["expected"]["verdict"].as_str().unwrap(),
                "{}",
                case["id"]
            );
            if let Some(reason) = case["reason"].as_str() {
                assert_eq!(
                    report.issues().next().unwrap().reason(),
                    Some(reason),
                    "{}",
                    case["id"]
                );
            }
            continue;
        }
        identity += 1;
        let left = json(case["leftJSON"].as_str().unwrap());
        let right = json(case["rightJSON"].as_str().unwrap());
        let result = document_identity(&left, &right);
        if case["expected"]["error"] == "schema" {
            conformant(&left);
            conformant(&right);
            assert_eq!(
                result.unwrap_err().kind(),
                ComparisonFailureKind::ReferenceCycle,
                "{}",
                case["id"]
            );
            continue;
        }
        let expected = case["expected"]["verdict"] == "compatible";
        assert_eq!(result, Ok(expected), "{}", case["id"]);
    }
    assert_eq!(
        (identity, directional),
        (15, 32),
        "every identity and directional group ran"
    );
    println!(
        "exact corpus: {identity} identity and {directional} directional groups passed; 0 skipped"
    );
}

fn conformant(value: &JsonValue) -> ConformantDocument {
    Document::from_json(value.clone())
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant corpus document")
}
fn verdict(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Compatible => "compatible",
        Verdict::Incompatible => "incompatible",
        Verdict::Indeterminate => "indeterminate",
    }
}

fn summary(report: &InterfaceComparison) -> Result<Verdict, ComparisonFailure> {
    let mut verdicts = Vec::new();
    for operation in report.operations() {
        if operation.is_missing() {
            verdicts.push(Verdict::Incompatible);
        }
        for slot in [operation.output(), operation.input()]
            .into_iter()
            .flatten()
        {
            verdicts.push(slot.as_ref().map_err(Clone::clone)?.verdict());
        }
    }
    Ok(Verdict::collapse(verdicts))
}

fn document_directional(left: &JsonValue, right: &JsonValue) -> Result<Verdict, ComparisonFailure> {
    let mut outcomes = Vec::new();
    let operations = right.get("operations").unwrap();
    for member in left.get("operations").unwrap().members().unwrap() {
        let name = member.name.as_str().unwrap();
        let identifiers = |value: openbindings::JsonRef<'_>| {
            value
                .get("aliases")
                .into_iter()
                .flat_map(|v| v.elements().unwrap())
                .filter_map(|v| v.as_str())
                .map(std::borrow::Cow::into_owned)
                .collect::<Vec<_>>()
        };
        let mut names = identifiers(member.value);
        names.push(name.into_owned());
        let candidates: Vec<_> = operations
            .members()
            .unwrap()
            .filter(|m| {
                names.iter().any(|name| {
                    m.name.as_str().as_deref() == Some(name.as_str())
                        || identifiers(m.value).iter().any(|alias| alias == name)
                })
            })
            .collect();
        if candidates.is_empty() {
            outcomes.push(Verdict::Incompatible);
            continue;
        }
        for candidate in candidates {
            for (slot, direction) in [("output", Direction::Output), ("input", Direction::Input)] {
                if let (Some(t), Some(c)) = (member.value.get(slot), candidate.value.get(slot)) {
                    outcomes.push(
                        compare(
                            direction,
                            &ComparisonContext::new(left.clone()).schema(t.to_owned()),
                            &ComparisonContext::new(right.clone()).schema(c.to_owned()),
                            &ComparisonLimits::default(),
                        )?
                        .verdict(),
                    );
                }
            }
        }
    }
    Ok(Verdict::collapse(outcomes))
}
