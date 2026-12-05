use super::*;
use openbindings::{
    ExternalSchema, ExternalSchemaErrorKind, ExternalSchemas, PreparationFailure,
    PreparationFailureKind, PreparationLimits, PreparedSchema, ReferenceLimits, ReferenceReport,
    Schema, ValueOutcome, ValueProblem, ValueProblemDetails,
};
use openbindings_json_schema_evaluator::{DefaultEvaluator, DefaultValidator, Limits};
use openbindings_schema_comparison as comparison;

fn contained(schema: &Value) -> Schema {
    let input = serde_json::to_vec(&document(json!({"run":{"input":schema}}))).unwrap();
    proof(&input).operation("run").unwrap().input().unwrap()
}

fn links(n: usize, path: &str, cycles: bool) -> Value {
    object(n, |i| {
        if !cycles && i + 1 == n {
            return json!(true);
        }
        let next = if cycles { i ^ 1 } else { i + 1 };
        json!({"$ref": format!("{path}{}", named(next))})
    })
}

fn references(id: &str, n: usize) -> Value {
    let mut input = document(json!({"run":{"input":{"$ref":"#/schemas/field000000"}}}));
    input["schemas"] = links(n, "#/schemas/", id == "references-cycle");
    let doc = Document::from_json(exact(&input));
    let polls = Polls::default();
    let external = ExternalSchemas::default();
    let mut limits = ReferenceLimits::default();
    if id == "references-report-limit" {
        limits.max_report_bytes = 256;
    }
    let max_text = limits.max_report_bytes;
    measured(
        doc.as_bytes().len(),
        Some(&polls),
        || doc.references_with_resources_and_limits(external, limits, &polls),
        |r| {
            let (out, entries) = match r {
                ReferenceReport::Complete { references } => {
                    (Outcome::new("complete").complete(true), references)
                }
                ReferenceReport::Incomplete {
                    retained,
                    limitation,
                } => (Outcome::new(limitation.code).complete(false), retained),
            };
            out.count(entries.len()).bound(
                "reference-text-bytes",
                entries.iter().map(reference_bytes).sum(),
                max_text,
            )
        },
    )
}

fn origin_bytes(at: &openbindings::SchemaOrigin) -> usize {
    pointer_bytes(&at.pointer) + at.retrieval_uri.as_ref().map_or(0, String::len)
}

fn reference_bytes(entry: &openbindings::Reference) -> usize {
    use openbindings::ReferenceResolution;
    let resolution = match &entry.resolution {
        ReferenceResolution::Located { target, .. } => origin_bytes(target),
        ReferenceResolution::Unresolved { detail } => {
            use openbindings::ResolutionFailureKind as Cause;
            let cause_bytes = match &detail.reason {
                Cause::ResourceUnavailable { uri } | Cause::UnsupportedDialect { uri } => uri.len(),
                Cause::UnsupportedCapability { capability } => capability.len(),
                Cause::LimitExceeded { resource } => resource.len(),
                _ => 0,
            };
            detail.code.len()
                + detail.message.len()
                + detail.location.as_ref().map_or(0, origin_bytes)
                + cause_bytes
        }
    };
    origin_bytes(&entry.location)
        + entry.resource_root.as_ref().map_or(0, origin_bytes)
        + entry.keyword.len()
        + entry.spelling.as_ref().map_or(0, String::len)
        + resolution
}

fn register(n: usize) -> Value {
    let root = JsonValue::boolean(true);
    let inputs: Vec<_> = (0..n)
        .map(|i| ExternalSchema {
            uri: format!("urn:example:schema:{i:06}"),
            document: root.clone(),
        })
        .collect();
    let extent = inputs
        .iter()
        .map(|r| r.uri.len() + r.document.bytes().len())
        .sum();
    let polls = Polls::default();
    measured(
        extent,
        Some(&polls),
        || ExternalSchemas::new_with_limits(inputs, &Default::default(), &polls),
        |r| match r {
            Ok(set) => Outcome::new("registered").count(set.iter().len()),
            Err(e) => match e.kind {
                ExternalSchemaErrorKind::Limit { resource } => Outcome::new(resource),
                other => Outcome::new(format!("{other:?}")),
            },
        },
    )
}

fn register_identity(n: usize) -> Value {
    let head = "urn:example:";
    let schema = ExternalSchema {
        uri: format!("{head}{}", "a".repeat(n - head.len())),
        document: JsonValue::boolean(true),
    };
    measured(
        n,
        None,
        || ExternalSchemas::new([schema]),
        |r| match r {
            Ok(v) => Outcome::new("registered").count(v.iter().len()),
            Err(e) => match e.kind {
                ExternalSchemaErrorKind::Limit { resource } => Outcome::new(resource),
                other => Outcome::new(format!("{other:?}")),
            },
        },
    )
}

fn environment(id: &str, n: usize) -> Value {
    let root = contained(
        &json!({"$id":"urn:example:anchors","properties":object(n, |i| json!({"$dynamicAnchor":named(i),"type":"string"}))}),
    );
    let bytes = root.json().bytes().len();
    let external = ExternalSchemas::default();
    let limits = PreparationLimits::default();
    let polls = Polls::default();
    if id == "environment" {
        return measured(
            bytes,
            Some(&polls),
            || root.environment(&external, &limits, &polls),
            |result| {
                result.expect("fixture must inventory");
                Outcome::new("ready")
            },
        );
    }
    let env = root
        .environment(
            &external,
            &limits,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
    let node = env.root();
    let name = named(n - 1);
    match id {
        "resolve" => {
            let reference = format!("#{name}");
            measured(
                bytes,
                Some(&polls),
                || env.resolve_with_control(&node, &reference, &polls),
                |r| {
                    r.expect("registered anchor");
                    Outcome::new("resolved")
                },
            )
        }
        "dynamic-anchor" => {
            let resource = node.resource();
            measured(
                bytes,
                Some(&polls),
                || env.dynamic_anchor_with_control(&resource, &name, &polls),
                |r| {
                    assert!(r.unwrap().is_some());
                    Outcome::new("resolved")
                },
            )
        }
        _ => {
            let pointer = format!("/properties/{name}").parse().unwrap();
            measured(
                bytes,
                None,
                || node.subschema_at(&pointer),
                |r| {
                    r.expect("named subschema");
                    Outcome::new("resolved")
                },
            )
        }
    }
}

fn schema_depth(id: &str, n: usize) -> Value {
    let text = format!("{}true{}", r#"{"items":"#.repeat(n), "}".repeat(n));
    let polls = Polls::default();
    if id == "prepare-depth" {
        let wrapper = [
            r#"{"openbindings":"0.2.0","operations":{"run":{"input":"#,
            &text,
            "}}}",
        ]
        .concat();
        let root = proof(wrapper.as_bytes())
            .operation("run")
            .unwrap()
            .input()
            .unwrap();
        let external = ExternalSchemas::default();
        let evaluator = DefaultEvaluator::new();
        return measured(
            text.len(),
            Some(&polls),
            || root.prepare_with_control(&evaluator, &external, &Default::default(), &polls),
            prepared,
        );
    }
    let input = || {
        let tree = JsonValue::parse(&text).unwrap();
        comparison::ComparisonContext::new(tree.clone()).schema(tree)
    };
    let left = input();
    let right = input();
    measured(
        2 * text.len(),
        Some(&polls),
        || {
            comparison::identical_with_control(
                Some(&left),
                Some(&right),
                &Default::default(),
                &polls,
            )
        },
        |r| match r {
            Ok(true) => Outcome::new("identical"),
            Ok(false) => Outcome::new("different"),
            Err(e) => comparison_error(e),
        },
    )
}

fn prepared(r: Result<PreparedSchema<DefaultValidator>, PreparationFailure>) -> Outcome {
    match r {
        Ok(value) => {
            let mut out = Outcome::new("ready");
            out.count = value.retained_bytes();
            out
        }
        Err(e) => match e.kind {
            PreparationFailureKind::LimitExceeded { resource } => Outcome::new(resource),
            other => Outcome::new(format!("{other:?}")),
        },
    }
}

fn prepare(id: &str, n: usize) -> Value {
    let polls = Polls::default();
    let evaluator = DefaultEvaluator::new();
    if id == "prepare-cycle" {
        let mut properties = object(n, |_| json!({"type":"integer"}));
        properties["next"] = json!({"$ref":"#"});
        let root = exact(&json!({"type":"object","properties":properties}));
        let size = root.bytes().len();
        let uri = "urn:example:record";
        let resources = ExternalSchemas::new([ExternalSchema {
            uri: uri.to_owned(),
            document: root,
        }])
        .unwrap();
        return measured(size, None, || resources.prepare(uri, &evaluator), prepared);
    }
    if id == "prepare-chain" {
        let root =
            exact(&json!({"$ref":"#/$defs/field000000","$defs":links(n, "#/$defs/", false)}));
        let size = root.bytes().len();
        let uri = "urn:example:root";
        let resources = ExternalSchemas::new([ExternalSchema {
            uri: uri.into(),
            document: root,
        }])
        .unwrap();
        return measured(
            size,
            Some(&polls),
            || resources.prepare_with_control(uri, &evaluator, &Default::default(), &polls),
            prepared,
        );
    }
    let root =
        contained(&json!({"type":"object","properties":object(n, |_| json!({"type":"string"}))}));
    let mut opts = PreparationLimits::default();
    opts.max_sdk_work_units = (id == "prepare-work-limit").then_some(128);
    let empty = ExternalSchemas::default();
    measured(
        root.json().bytes().len(),
        Some(&polls),
        || root.prepare_with_control(&evaluator, &empty, &opts, &polls),
        prepared,
    )
}

fn records(n: usize) -> Value {
    Value::Array(
        (0..n)
            .map(|i| json!({"name":named(i),"fields":[true, null, 7]}))
            .collect(),
    )
}

fn schema_and_value(id: &str, n: usize) -> (Value, Value) {
    match id {
        "eval-all" => (
            json!({"allOf":(0..n).map(|i| json!({"minimum":i})).collect::<Vec<_>>()}),
            json!(n),
        ),
        "eval-any" | "eval-one" => {
            let keyword = if id == "eval-one" { "oneOf" } else { "anyOf" };
            let choices: Vec<_> = (0..n).map(|i| json!({"const":i})).collect();
            (
                json!({keyword:choices}),
                json!(if id == "eval-one" { n - 1 } else { n }),
            )
        }
        "eval-enum" | "explain-enum" => (
            json!({"enum":records(n)}),
            json!({"name":"missing","fields":[true,null,7]}),
        ),
        "eval-const" => {
            let value = records(n);
            (json!({"const":&value}), value)
        }
        "eval-wide-choices" => {
            let rows = records(n);
            (
                json!({"enum":[{"rows":&rows,"tag":0},{"rows":&rows,"tag":1}]}),
                json!({"rows":rows,"tag":1}),
            )
        }
        "eval-unique" | "eval-unique-repeat" => {
            let mut v: Vec<_> = (0..n).collect();
            if id == "eval-unique-repeat" {
                v[n - 1] = 0;
            }
            (json!({"uniqueItems":true}), json!(v))
        }
        "eval-pattern" => (
            json!({"pattern":"^[a-z]+$"}),
            json!(format!("{}!", "a".repeat(n))),
        ),
        "eval-names" => (
            json!({"propertyNames":{"pattern":"^field[0-9]+$"}}),
            object(n, |_| json!(1)),
        ),
        "eval-dependencies" => (
            json!({"dependentSchemas":object(n, |_| json!({"type":"object"}))}),
            object(n, |_| json!(1)),
        ),
        "eval-mixed" | "eval-work-limit" => (
            json!({"type":"array","items":{"type":"object","propertyNames":{"pattern":"^[a-z]+$"},"properties":{"status":{"enum":["on","off"]}}}}),
            Value::Array((0..n).map(|_| json!({"status":"on"})).collect()),
        ),
        "explain-required" => (
            json!({"type":"object","required":(0..n).map(named).collect::<Vec<_>>()}),
            json!({}),
        ),
        "explain-any-wide" => (
            json!({"anyOf":(0..n).map(|i| json!({"const":i})).collect::<Vec<_>>()}),
            json!(n),
        ),
        "explain-any-deep" => {
            let mut value = json!("leaf");
            for _ in 0..n {
                value = json!([value]);
            }
            (
                json!({"$id":"https://cost.invalid/node","anyOf":[{"type":"integer"},{"type":"array","items":{"$ref":"#"}}]}),
                value,
            )
        }
        _ => unreachable!("unknown evaluation fixture"),
    }
}

fn verdict(v: ValueOutcome) -> Outcome {
    match v {
        ValueOutcome::Satisfies => Outcome::new("satisfies"),
        ValueOutcome::Fails {
            problems,
            problems_complete,
            ..
        } => Outcome::new("fails")
            .count(problems.len())
            .complete(problems_complete)
            .bound("explanation-problems", problems.len(), 100)
            .bound(
                "nested-explanation-problems",
                nested_problems(&problems),
                100,
            ),
        ValueOutcome::NoVerdict { detail } => Outcome::new(detail.code.into_owned()),
        ValueOutcome::Undefined { detail } => Outcome::new(detail.code),
    }
}

// Every problem, counting those nested in a failed anyOf or oneOf's alternatives.
fn nested_problems(problems: &[ValueProblem]) -> usize {
    let mut pending: Vec<&ValueProblem> = problems.iter().collect();
    let mut count = 0;
    while let Some(problem) = pending.pop() {
        count += 1;
        if let Some(ValueProblemDetails::Alternatives { problems }) = &problem.details {
            pending.extend(problems.iter().flatten());
        }
    }
    count
}

fn evaluate(id: &str, n: usize) -> Value {
    let (schema, value) = schema_and_value(id, n);
    let root = contained(&schema);
    let input = exact(&value);
    let mut opts = Limits::default();
    opts.evaluation_sdk_work_units = (id == "eval-work-limit").then_some(64);
    let evaluator = DefaultEvaluator::with_limits(opts);
    let prepared = root
        .prepare(&evaluator, &ExternalSchemas::default())
        .expect("fixture must prepare");
    let polls = Polls::default();
    let mut row = measured(
        input.bytes().len(),
        Some(&polls),
        || {
            if id.starts_with("explain-") {
                prepared.explain_with_control(&input, &polls)
            } else {
                prepared.evaluate_with_control(&input, &polls)
            }
        },
        verdict,
    );
    row["schema_bytes"] = json!(root.json().bytes().len());
    row
}

fn comparison_error(e: comparison::ComparisonFailure) -> Outcome {
    match e.kind() {
        comparison::ComparisonFailureKind::LimitExceeded(resource) => Outcome::new(resource),
        other => Outcome::new(format!("{other:?}")),
    }
}

fn schema_input(v: &Value) -> comparison::SchemaInput {
    let exact = exact(v);
    comparison::ComparisonContext::new(exact.clone()).schema(exact)
}

fn compare(id: &str, n: usize) -> Value {
    let limits = comparison::ComparisonLimits::default();
    let polls = Polls::default();
    if id == "compare-interface" {
        let bytes = serde_json::to_vec(&document(object(
            n,
            |_| json!({"input":{"type":"integer"},"output":{"type":"string"}}),
        )))
        .unwrap();
        let a = proof(&bytes);
        let b = proof(&bytes);
        let ca = comparison::ComparisonContext::new(a.document().value().clone());
        let cb = comparison::ComparisonContext::new(b.document().value().clone());
        return measured(
            bytes.len() * 2,
            Some(&polls),
            || {
                comparison::check_interface_with_control(
                    &a,
                    &b,
                    &ca,
                    &cb,
                    &|_| true,
                    &|_, _| Some(comparison::OperationRole::Realized),
                    &limits,
                    &polls,
                )
            },
            |r| match r {
                Ok(v) => Outcome::new(if v.issues().count() == 0 {
                    "compatible"
                } else {
                    "issues"
                })
                .count(v.operations().len()),
                Err(e) => comparison_error(e),
            },
        );
    }
    let (a, b) = match id {
        "compare-enum" => {
            let values: Vec<_> = (0..n).map(named).collect();
            let mut reversed = values.clone();
            reversed.reverse();
            (json!({"enum":values}), json!({"enum":reversed}))
        }
        "compare-identity" => {
            let a = json!({"properties":object(n, |_| json!({"type":"integer"}))});
            (a.clone(), a)
        }
        "compare-refs" => {
            let a = json!({"properties":object(n, |_| json!({"$ref":"#/$defs/item"})),"$defs":{"item":{"type":"integer"}}});
            (a.clone(), a)
        }
        _ => unreachable!(),
    };
    let left = schema_input(&a);
    let right = schema_input(&b);
    let size = left.schema().bytes().len() + right.schema().bytes().len();
    if id == "compare-enum" {
        return measured(
            size,
            Some(&polls),
            || {
                comparison::compare_with_control(
                    comparison::Direction::Input,
                    &left,
                    &right,
                    &limits,
                    &polls,
                )
            },
            |r| match r {
                Ok(v) => Outcome::new(match v.verdict() {
                    comparison::Verdict::Compatible => "compatible",
                    comparison::Verdict::Indeterminate => "indeterminate",
                    comparison::Verdict::Incompatible => "incompatible",
                }),
                Err(e) => comparison_error(e),
            },
        );
    }
    measured(
        size,
        Some(&polls),
        || {
            if id == "compare-refs" {
                comparison::identical_with_references_and_control(
                    Some(&left),
                    Some(&right),
                    &|_| true,
                    &limits,
                    &polls,
                )
            } else {
                comparison::identical_with_control(Some(&left), Some(&right), &limits, &polls)
            }
        },
        |r| match r {
            Ok(equal) => Outcome::new(if equal { "identical" } else { "different" }),
            Err(e) => comparison_error(e),
        },
    )
}

pub fn sample(id: &str, n: usize) -> Value {
    match id {
        "compare-collapse" => {
            use comparison::Verdict;
            let mut values = vec![Verdict::Compatible; n];
            values[n - 1] = Verdict::Incompatible;
            measured(
                std::mem::size_of_val(values.as_slice()),
                None,
                || Verdict::collapse(values.iter().copied()),
                |r| {
                    assert_eq!(r, Verdict::Incompatible);
                    Outcome::new("incompatible")
                },
            )
        }
        "heap-cheap" | "heap-referenced" | "heap-capped" => qualified_heap(id, n),
        "external-locate" => external_locate(n),
        "compare-external" => compare_external(n),
        "environment" | "resolve" | "dynamic-anchor" | "subschema" => environment(id, n),
        "prepare-depth" | "compare-depth" => schema_depth(id, n),
        id if id.starts_with("references-") => references(id, n),
        "register-shared" => register(n),
        "register-identity" => register_identity(n),
        id if id.starts_with("prepare-") => prepare(id, n),
        id if id.starts_with("compare-") => compare(id, n),
        _ => evaluate(id, n),
    }
}

// Reproduce the published default-value shapes and their measurement boundary.
// The upstream heap ceiling is specified only at the two published sizes.
fn qualified_heap(id: &str, n: usize) -> Value {
    let types = json!({"anyOf":[{"type":"string"},{"items":{"type":"string"}}]});
    let schema = match id {
        "heap-cheap" => types,
        "heap-referenced" => {
            json!({"$defs":{"types":types},"allOf":[{"$ref":"#/operations/check/input/$defs/types"}]})
        }
        _ => json!({"type":"array","items":{"type":"integer"}}),
    };
    let mut opts = Limits::default();
    opts.evaluation_sdk_work_units = (id == "heap-capped").then_some(1000);
    let bytes = serde_json::to_vec(&document(json!({"check":{"input":schema}}))).unwrap();
    let owner = proof(&bytes)
        .operation_identified_by("check")
        .unwrap()
        .input()
        .unwrap()
        .prepare(
            &DefaultEvaluator::with_limits(opts),
            &ExternalSchemas::default(),
        )
        .unwrap();
    let value = JsonValue::parse(format!("[{}0]", "0,".repeat(n - 1))).unwrap();
    let mut row = measured(
        value.bytes().len(),
        None,
        || owner.evaluate(&value),
        verdict,
    );
    if matches!(n, 1000 | 50_000) {
        let peak = row["overlap_peak"].clone();
        row["bounds"]
            .as_array_mut()
            .unwrap()
            .push(json!(["qualified-heap-bytes", peak, 65536]));
    }
    row
}

/// One independent trial with a finite public work allowance. Only the named
/// work-limit refusal counts as insufficient. All other outcomes are checked.
pub(crate) fn work_trial(id: &str, n: usize, cap: usize) -> bool {
    let control = std::sync::atomic::AtomicBool::new(false);
    match id {
        "compare-depth" | "compare-enum" => {
            let (a, b) = if id == "compare-depth" {
                let text = format!("{}true{}", r#"{"items":"#.repeat(n), "}".repeat(n));
                let make = || {
                    let exact = JsonValue::parse(&text).unwrap();
                    comparison::ComparisonContext::new(exact.clone()).schema(exact)
                };
                (make(), make())
            } else {
                let names: Vec<_> = (0..n).map(named).collect();
                let reversed: Vec<_> = names.iter().rev().collect();
                (
                    schema_input(&json!({"enum":names})),
                    schema_input(&json!({"enum":reversed})),
                )
            };
            let mut limits = comparison::ComparisonLimits::default();
            limits.max_work = Some(cap);
            let result = if id == "compare-depth" {
                comparison::identical(Some(&a), Some(&b), &limits)
            } else {
                comparison::compare(comparison::Direction::Input, &a, &b, &limits)
                    .map(|v| v.verdict() == comparison::Verdict::Compatible)
            };
            match result {
                Ok(true) => true,
                Err(e)
                    if matches!(
                        e.kind(),
                        comparison::ComparisonFailureKind::LimitExceeded("work")
                    ) =>
                {
                    false
                }
                other => panic!("unexpected comparison ledger outcome: {other:?}"),
            }
        }
        "prepare-record" => {
            let root = contained(
                &json!({"type":"object","properties":object(n, |_| json!({"type":"string"}))}),
            );
            let mut limits = PreparationLimits::default();
            limits.max_sdk_work_units = Some(cap);
            match root.prepare_with_control(
                &DefaultEvaluator::new(),
                &ExternalSchemas::default(),
                &limits,
                &control,
            ) {
                Ok(_) => true,
                Err(e) if matches!(e.kind, PreparationFailureKind::LimitExceeded { ref resource } if resource == "preparation-sdk-work-units") => {
                    false
                }
                Err(e) => panic!("unexpected preparation ledger refusal: {e:?}"),
            }
        }
        "register-shared" => {
            let root = JsonValue::boolean(true);
            let inputs = (0..n).map(|i| ExternalSchema {
                uri: format!("urn:example:schema:{i:06}"),
                document: root.clone(),
            });
            let mut limits = PreparationLimits::default();
            limits.max_sdk_work_units = Some(cap);
            match ExternalSchemas::new_with_limits(inputs, &limits, &control) {
                Ok(_) => true,
                Err(e) if matches!(e.kind, ExternalSchemaErrorKind::Limit { ref resource } if resource == "preparation-sdk-work-units") => {
                    false
                }
                Err(e) => panic!("unexpected registration ledger refusal: {e:?}"),
            }
        }
        "eval-mixed" => {
            let (schema, value) = schema_and_value(id, n);
            let evaluator = DefaultEvaluator::with_limits({
                let mut limits = Limits::default();
                limits.evaluation_sdk_work_units = Some(cap);
                limits
            });
            let prepared = contained(&schema)
                .prepare(&evaluator, &ExternalSchemas::default())
                .unwrap();
            match prepared.evaluate(&exact(&value)) {
                ValueOutcome::Satisfies => true,
                ValueOutcome::NoVerdict { detail } if detail.code == "evaluation-work-limit" => {
                    false
                }
                other => panic!("unexpected evaluation ledger outcome: {other:?}"),
            }
        }
        _ => unreachable!(),
    }
}

fn external_locate(n: usize) -> Value {
    let resource = exact(&json!({"type":"string"}));
    let uri = |i| format!("urn:example:source:{i:06}");
    let inputs = (0..n).map(|i| ExternalSchema {
        uri: uri(i),
        document: resource.clone(),
    });
    let external = ExternalSchemas::new(inputs).unwrap();
    let at = openbindings::SchemaOrigin::new(Some(uri(n - 1)), "/type".parse().unwrap());
    measured(
        n * (uri(0).len() + resource.bytes().len()),
        None,
        || external.locate(&at),
        |r| Outcome::new("located").count(r.unwrap().byte_offset),
    )
}

fn compare_external(n: usize) -> Value {
    let uri = "https://example.invalid/record";
    let reference = json!({"$ref":uri});
    let record = json!({"type":"object","properties":object(n, |_| json!({"type":"integer"}))});
    let make = || {
        let schema = exact(&reference);
        comparison::ComparisonContext::new(schema.clone())
            .with_base("https://example.invalid/main")
            .with_resource(uri, exact(&record))
            .schema(schema)
    };
    let a = make();
    let b = make();
    measured(
        2 * (a.schema().bytes().len() + serde_json::to_vec(&record).unwrap().len()),
        None,
        || comparison::compare(comparison::Direction::Output, &a, &b, &Default::default()),
        |r| match r {
            Ok(result) => {
                assert_eq!(result.verdict(), comparison::Verdict::Compatible);
                Outcome::new("compatible")
            }
            Err(e) => comparison_error(e),
        },
    )
}
