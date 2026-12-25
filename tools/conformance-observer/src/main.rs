use base64::Engine;
use openbindings::*;
use serde_json::{Value, json};
use std::io::{self, BufRead};
fn observe(request: &Value) -> String {
    let given = &request["given"];
    let data = base64::engine::general_purpose::STANDARD
        .decode(given["documentBase64"].as_str().unwrap())
        .unwrap();
    let mut out = json!({"id":request["id"],"executed":true});
    #[cfg(feature = "native-qualification")]
    let draft = qualification::assess(
        &data,
        given["nativeResources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                if item["unavailable"] == true {
                    return None;
                }
                let bytes = (item["absent"] != true).then(|| {
                    base64::engine::general_purpose::STANDARD
                        .decode(item["documentBase64"].as_str().unwrap())
                        .unwrap()
                });
                Some((item["uri"].as_str().unwrap(), bytes))
            }),
    );
    #[cfg(feature = "native-qualification")]
    if request["action"] == "validate-document" {
        match draft {
            Ok(observed) => {
                out["outcome"] = json!(observed.conclusion);
                out["rules"] = json!(observed.rules);
                out["complete"] = json!(observed.complete());
                out["contradiction"] = json!(observed.contradiction);
                assert_eq!(
                    observed.proof.is_some(),
                    observed.conclusion == Conformance::Conformant
                );
            }
            Err(qualification::Refusal::Version(_)) => out["outcome"] = json!("not-assessed"),
            Err(qualification::Refusal::Registration(_)) => panic!("bad fixture registration"),
        }
        return out.to_string();
    }
    let proof = || {
        #[cfg(feature = "native-qualification")]
        {
            draft.unwrap().proof.expect("conformant native fixture")
        }
        #[cfg(not(feature = "native-qualification"))]
        {
            Document::parse(&data)
                .unwrap()
                .validate()
                .unwrap()
                .conformant()
                .expect("conformant fixture")
        }
    };
    match request["action"].as_str().unwrap() {
        #[cfg(not(feature = "native-qualification"))]
        "validate-document" => match validate_document(&data) {
            Ok(result) => {
                let report = result.report();
                out["outcome"] = json!(report.conclusion);
                // Translate SDK vocabulary to the frozen conformance-observation protocol.
                out["rules"] = json!(
                    report
                        .rules
                        .iter()
                        .map(|(rule, status)| {
                            (
                                *rule,
                                if *status == RuleStatus::Met {
                                    json!("satisfied")
                                } else {
                                    json!(status)
                                },
                            )
                        })
                        .collect::<std::collections::BTreeMap<_, _>>()
                );
                return with_findings(out, &report.findings);
            }
            Err(error) => {
                out["outcome"] = json!("not-assessed");
                out["refusal"] = json!(error);
            }
        },
        "compare-bindings" => {
            let proof = proof();
            let pair = [0, 1].map(|i| {
                let key = given["bindings"][i].as_str().unwrap();
                proof.binding(key).expect("fixture binding must exist")
            });
            let [a, b] = &pair;
            let stronger = match (a.preference(), b.preference()) {
                _ if a.operation_key() != b.operation_key() => None,
                (Some(x), Some(y)) if x > y => Some(a),
                (Some(x), Some(y)) if x < y => Some(b),
                _ => None,
            };
            if let Some(binding) = stronger {
                out["outcome"] = json!("stronger");
                out["bindingKey"] = json!(binding.key());
            } else {
                out["outcome"] = json!("no-order");
            }
            out["deprecatedKeys"] = json!(
                pair.iter()
                    .filter(|binding| binding.deprecated() == Some(true))
                    .map(Binding::key)
                    .collect::<Vec<_>>()
            );
        }
        // Supplemental §5.3 observation. No binding selection or execution.
        "compare-binding-preference" => {
            let proof = proof();
            let left = proof.binding(given["left"].as_str().unwrap()).unwrap();
            let right = proof.binding(given["right"].as_str().unwrap()).unwrap();
            let (a, b) = (left.preference(), right.preference());
            let order = if left.operation_key() != right.operation_key() {
                "different-operations"
            } else {
                match (a, b) {
                    (Some(x), Some(y)) if x > y => "left",
                    (Some(x), Some(y)) if x < y => "right",
                    (Some(_), Some(_)) => "equal",
                    _ => "unstated",
                }
            };
            out["signals"] = json!({
                "preference": [a, b],
                "deprecated": [left.deprecated(), right.deprecated()],
                "order": order
            });
        }
        "identify-operation" => {
            let proof = proof();
            match proof.operation_identified_by(given["name"].as_str().unwrap()) {
                Some(op) => {
                    out["outcome"] = json!("identified");
                    out["bindingKeys"] =
                        json!(op.bindings().iter().map(Binding::key).collect::<Vec<_>>());
                    out["operationKey"] = json!(op.key());
                }
                None => out["outcome"] = json!("not-found"),
            }
        }
        "check-dependency-kind" => {
            let proof = proof();
            let binding = proof.binding(given["binding"].as_str().unwrap()).unwrap();
            let dependency = proof
                .dependency(given["dependency"].as_str().unwrap())
                .unwrap();
            out["outcome"] = json!(if dependency.accepts_kind(&binding.source().kind()) {
                "meets"
            } else {
                "does-not-meet"
            });
        }
        "validate-operation-values" | "check-examples" => {
            let resources =
                ExternalSchemas::new(given["resources"].as_array().into_iter().flatten().map(
                    |r| ExternalSchema {
                        uri: r["uri"].as_str().unwrap().into(),
                        document: JsonValue::parse(r["documentJson"].as_str().unwrap()).unwrap(),
                    },
                ))
                .unwrap();
            let proof = proof();
            let evaluator = openbindings_json_schema_evaluator::DefaultEvaluator::new();
            let operation = given["operation"].as_str().unwrap();
            if request["action"] == "validate-operation-values" {
                let side = if given["side"] == "input" {
                    "input"
                } else {
                    "output"
                };
                let prepared = prepare(&proof, operation, side, &evaluator, &resources);
                let values: Vec<String> = given["valuesJson"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| {
                        observe_value(&prepared, &JsonValue::parse(v.as_str().unwrap()).unwrap())
                    })
                    .collect();
                return extended(
                    out.to_string(),
                    &[("values", format!("[{}]", values.join(",")))],
                );
            } else {
                let op = proof
                    .operation_identified_by(operation)
                    .expect("fixture operation must resolve");
                let mut results = Vec::new();
                if let Some(examples) = op.examples() {
                    for example in examples {
                        for (side, value) in
                            [("input", example.input()), ("output", example.output())]
                        {
                            if let Some(value) = value {
                                let result = observe_value(
                                    &prepare(&proof, operation, side, &evaluator, &resources),
                                    &value,
                                );
                                results.push(extended(
                                    result,
                                    &[
                                        ("example", json!(example.key()).to_string()),
                                        ("side", json!(side).to_string()),
                                    ],
                                ));
                            }
                        }
                    }
                }
                return extended(
                    out.to_string(),
                    &[("examples", format!("[{}]", results.join(",")))],
                );
            }
        }
        _ => {
            out["executed"] = json!(false);
            out["outcome"] = json!("not-implemented");
        }
    }
    out.to_string()
}
// Findings in the frozen protocol's vocabulary, with exact source pointers.
#[cfg(not(feature = "native-qualification"))]
fn with_findings(out: Value, findings: &[Finding]) -> String {
    let rows: Vec<String> = findings
        .iter()
        .map(|finding| {
            let status = if finding.status == RuleStatus::Met {
                json!("satisfied")
            } else {
                json!(finding.status)
            };
            let code = match (finding.rule, finding.code) {
                ("OBI-06" | "OBI-08", "unknown-operation") | ("OBI-07", "unknown-source") => {
                    "missing-target"
                }
                (_, code) => code,
            };
            // Preserve every current finding field, including schema facts,
            // while translating only the frozen protocol's status/code names.
            let mut row = serde_json::to_value(finding).unwrap();
            row["status"] = status;
            row["code"] = json!(code);
            if let Some(pointer) = finding
                .location
                .as_ref()
                .and_then(SourceLocation::pointer)
                .filter(|pointer| pointer.as_str().is_none())
            {
                // An unpaired unit must stay in a JSON text token.
                let mut location = row.as_object_mut().unwrap().remove("location").unwrap();
                location.as_object_mut().unwrap().remove("pointer");
                let location = extended(
                    location.to_string(),
                    &[("pointer", pointer.to_exact_json())],
                );
                return extended(row.to_string(), &[("location", location)]);
            }
            row.to_string()
        })
        .collect();
    extended(
        out.to_string(),
        &[("findings", format!("[{}]", rows.join(",")))],
    )
}
// A JSON object's text with fields of JSON text appended.
fn extended(object: String, fields: &[(&str, String)]) -> String {
    let mut text = object;
    assert_eq!(text.pop(), Some('}'), "an object's text");
    for (key, value) in fields {
        if !text.ends_with('{') {
            text.push(',');
        }
        text.push_str(&json!(key).to_string());
        text.push(':');
        text.push_str(value);
    }
    text.push('}');
    text
}
fn main() {
    for line in io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        println!("{}", observe(&request));
    }
}

// Corpus observation format predates setup/value separation. Preserve its wire
// categories explicitly without manufacturing a compiled contract or value verdict.
enum Preparation {
    OperationMissing,
    NoContract,
    Prepared(
        Result<
            PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>,
            PreparationFailure,
        >,
    ),
}
fn prepare(
    proof: &ConformantDocument,
    operation: &str,
    side: &str,
    evaluator: &openbindings_json_schema_evaluator::DefaultEvaluator,
    resources: &ExternalSchemas,
) -> Preparation {
    let Some(operation) = proof.operation_identified_by(operation) else {
        return Preparation::OperationMissing;
    };
    let contract = if side == "input" {
        operation.input()
    } else {
        operation.output()
    };
    match contract {
        Some(contract) => Preparation::Prepared(contract.prepare(evaluator, resources)),
        None => Preparation::NoContract,
    }
}
// Outcomes and refusals carry exact pointers, so they are written as JSON text.
fn observe_value(preparation: &Preparation, value: &JsonValue) -> String {
    match preparation {
        Preparation::Prepared(Ok(contract)) => {
            serde_json::to_string(&contract.evaluate(value)).unwrap()
        }
        Preparation::NoContract => json!({"status":"no-schema"}).to_string(),
        Preparation::OperationMissing => json!({"status":"operation-missing"}).to_string(),
        Preparation::Prepared(Err(detail)) => extended(
            json!({"status":"preparation-refused"}).to_string(),
            &[("failure", serde_json::to_string(detail).unwrap())],
        ),
    }
}
