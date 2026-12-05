//! Original-schema preparation retains one graph and resolves dynamic scope at
//! evaluation time. These preserved workloads test reuse and actual work/storage
//! limits without assuming projected copies or compiler-derived stack depths.
use openbindings::*;
use openbindings_json_schema_evaluator::{DefaultEvaluator, Limits};

fn prepare_with(
    text: &str,
    resources: &ExternalSchemas,
) -> Result<PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>, PreparationFailure>
{
    prepare_within(text, resources, Limits::default())
}
fn prepare_within(
    text: &str,
    resources: &ExternalSchemas,
    limits: Limits,
) -> Result<PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>, PreparationFailure>
{
    let proof = Document::parse(text)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant document");
    proof
        .operation_identified_by("op")
        .expect("declared operation")
        .input()
        .expect("declared input")
        .prepare(&DefaultEvaluator::with_limits(limits), resources)
}
fn prepare(
    text: &str,
) -> Result<PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>, PreparationFailure>
{
    prepare_with(text, &ExternalSchemas::default())
}
fn document(schemas: &[String], input: &str) -> String {
    format!(
        r#"{{"openbindings":"0.2.0","schemas":{{{}}},"operations":{{"op":{{"input":{input}}}}}}}"#,
        schemas.join(",")
    )
}
fn resources(entries: Vec<(String, String)>) -> ExternalSchemas {
    ExternalSchemas::new(entries.into_iter().map(|(uri, text)| ExternalSchema {
        uri,
        document: JsonValue::parse(text).unwrap(),
    }))
    .unwrap()
}
// d0 -> d1 -> ... -> d(links), each a same-document reference; the last is an integer.
fn chain(links: usize) -> String {
    let mut schemas: Vec<_> = (0..links)
        .map(|i| format!(r##""d{i}":{{"$ref":"#/schemas/d{}"}}"##, i + 1))
        .collect();
    schemas.push(format!(r#""d{links}":{{"type":"integer"}}"#));
    document(&schemas, r##"{"$ref":"#/schemas/d0"}"##)
}
// The same chain through contained resources, one `$id` per link.
fn resource_chain(links: usize) -> String {
    let mut schemas: Vec<_> = (0..links)
        .map(|i| {
            format!(
                r#""d{i}":{{"$id":"https://chain.test/d{i}","$ref":"https://chain.test/d{}"}}"#,
                i + 1
            )
        })
        .collect();
    schemas.push(format!(
        r#""d{links}":{{"$id":"https://chain.test/d{links}","type":"integer"}}"#
    ));
    document(&schemas, r##"{"$ref":"#/schemas/d0"}"##)
}
// Each level is a contained resource whose two branches, each its own resource,
// both reference the next level: every level doubles the resource paths to it.
// `last` is the final level's body.
fn diamonds_ending(levels: usize, last: &str) -> String {
    let mut schemas = Vec::new();
    for i in 0..levels {
        schemas.push(format!(
            r#""r{i}":{{"$id":"https://diamond.test/r{i}","allOf":[{{"$ref":"https://diamond.test/a{i}"}},{{"$ref":"https://diamond.test/b{i}"}}]}}"#
        ));
        for branch in ["a", "b"] {
            schemas.push(format!(
                r#""{branch}{i}":{{"$id":"https://diamond.test/{branch}{i}","$ref":"https://diamond.test/r{}"}}"#,
                i + 1
            ));
        }
    }
    schemas.push(format!(
        r#""r{levels}":{{"$id":"https://diamond.test/r{levels}",{last}}}"#
    ));
    document(&schemas, r##"{"$ref":"#/schemas/r0"}"##)
}
fn diamonds(levels: usize) -> String {
    diamonds_ending(levels, r#""type":"integer""#)
}
// The same ladder, its last level an integer reached through a dynamic anchor.
fn dynamic_diamonds(levels: usize) -> String {
    diamonds_ending(
        levels,
        r##""$dynamicRef":"#leaf","$defs":{"leaf":{"$dynamicAnchor":"leaf","type":"integer"}}"##,
    )
}
// `scopes` resources that each reference one shared resource requiring `names`
// property names. With `dynamic`, the root declares a dynamic anchor that one of
// its own properties resolves, so the build compiles the shared resource once per
// resource path; otherwise once.
fn required_fan(scopes: usize, names: usize, dynamic: bool) -> String {
    let mut properties: Vec<_> = (0..scopes)
        .map(|i| format!(r#""p{i}":{{"$ref":"https://fan.test/m{i}"}}"#))
        .collect();
    let anchor = if dynamic {
        properties.push(r##""self":{"$dynamicRef":"#node"}"##.into());
        r#""$dynamicAnchor":"node","#
    } else {
        ""
    };
    let mut schemas = vec![format!(
        r#""top":{{"$id":"https://fan.test/top",{anchor}"type":"object","properties":{{{}}}}}"#,
        properties.join(",")
    )];
    for i in 0..scopes {
        schemas.push(format!(
            r#""m{i}":{{"$id":"https://fan.test/m{i}","$ref":"https://fan.test/leaf"}}"#
        ));
    }
    let required: Vec<_> = (0..names).map(|n| format!(r#""n{n}""#)).collect();
    schemas.push(format!(
        r#""leaf":{{"$id":"https://fan.test/leaf","required":[{}]}}"#,
        required.join(",")
    ));
    document(&schemas, r##"{"$ref":"#/schemas/top"}"##)
}
// A domain model in `layers` layers of `width` object schemas, each with six
// string properties and, above the last layer, `fan_out` properties referencing
// schemas of the next layer. `uri(layer, schema)` names each schema.
fn layered(
    layers: usize,
    fan_out: usize,
    width: usize,
    uri: &dyn Fn(usize, usize) -> String,
    with_id: bool,
) -> Vec<(String, String)> {
    let mut schemas = Vec::new();
    for layer in 0..layers {
        for schema in 0..width {
            let mut properties: Vec<_> = (0..6)
                .map(|p| format!(r#""s{p}":{{"type":"string"}}"#))
                .collect();
            if layer + 1 < layers {
                for c in 0..fan_out {
                    properties.push(format!(
                        r#""c{c}":{{"$ref":"{}"}}"#,
                        uri(layer + 1, (schema + c) % width)
                    ));
                }
            }
            let id = if with_id {
                format!(r#""$id":"{}","#, uri(layer, schema))
            } else {
                String::new()
            };
            schemas.push((
                uri(layer, schema),
                format!(
                    r#"{{{id}"type":"object","properties":{{{}}}}}"#,
                    properties.join(",")
                ),
            ));
        }
    }
    schemas
}
fn model_uri(layer: usize, schema: usize) -> String {
    format!("https://model.test/l{layer}/s{schema}")
}
// A value nested along the first reference of every layer; `wrong` puts a
// number where the deepest layer expects a string.
fn model_value(layers: usize, wrong: bool) -> JsonValue {
    let mut value = if wrong {
        r#"{"s0":7}"#.to_owned()
    } else {
        r#"{"s0":"x"}"#.to_owned()
    };
    for _ in 1..layers {
        value = format!(r#"{{"s1":"y","c0":{value}}}"#);
    }
    JsonValue::parse(value).unwrap()
}
fn decides(contract: &PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>) {
    assert!(matches!(
        contract.evaluate(&JsonValue::parse("7").unwrap()),
        ValueOutcome::Satisfies
    ));
    assert!(matches!(
        contract.evaluate(&JsonValue::parse("\"7\"").unwrap()),
        ValueOutcome::Fails { .. }
    ));
}
fn decides_model(
    contract: &PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>,
    layers: usize,
) {
    assert!(matches!(
        contract.evaluate(&model_value(layers, false)),
        ValueOutcome::Satisfies
    ));
    assert!(matches!(
        contract.evaluate(&model_value(layers, true)),
        ValueOutcome::Fails { .. }
    ));
}

// A thread stack far smaller than one frame per compiled link would need.
const SMALL_STACK: usize = 512 * 1024;
#[test]
fn reference_chains_prepare_and_release_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(|| {
            let contract = prepare(&chain(5_000)).unwrap();
            drop(contract);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn concrete_alias_chains_decide_without_compiler_stack_bounds() {
    for links in [500, 1_000, 1_500] {
        decides(&prepare(&chain(links)).unwrap());
    }
    decides(&prepare(&resource_chain(100)).unwrap());
}

fn expects_limit(outcome: ValueOutcome, code: &str) {
    let ValueOutcome::NoVerdict { detail } = outcome else {
        panic!("expected {code}, got {outcome:?}")
    };
    assert_eq!(detail.reason, NoVerdictReason::LimitExceeded);
    assert_eq!(detail.code, code);
}

#[test]
fn resource_diamonds_reuse_completed_applications() {
    for levels in [4, 12] {
        decides(&prepare(&diamonds(levels)).unwrap());
    }
    let text = diamonds(24);
    // The old compiler followed 2^24 paths. The original plan reuses completed
    // applications and now decides this unchanged workload under the old cap.
    decides(
        &prepare_within(&text, &ExternalSchemas::default(), {
            let mut limits = Limits::default();
            limits.evaluation_sdk_work_units = Some(1_000_000);
            limits
        })
        .unwrap(),
    );
    let capped = prepare_within(&text, &ExternalSchemas::default(), {
        let mut limits = Limits::default();
        limits.evaluation_sdk_work_units = Some(0);
        limits
    })
    .unwrap();
    expects_limit(
        capped.evaluate(&JsonValue::parse("7").unwrap()),
        "evaluation-work-limit",
    );
}

#[test]
fn default_resource_diamonds_at_hostile_depths_finish_without_a_work_cap() {
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        for levels in [40, 64] {
            for (leaf, yes, no) in [
                (r#""type":"object""#, "{}", "1"),
                (r#""type":"integer","minimum":0"#, "1", "-1"),
                (r#""enum":["a","b"]"#, "\"a\"", "\"c\""),
            ] {
                let contract = prepare(&diamonds_ending(levels, leaf)).unwrap();
                assert!(matches!(
                    contract.evaluate(&JsonValue::parse(yes).unwrap()),
                    ValueOutcome::Satisfies
                ));
                assert!(matches!(
                    contract.evaluate(&JsonValue::parse(no).unwrap()),
                    ValueOutcome::Fails { .. }
                ));
            }
        }
        send.send(()).unwrap();
    });
    // A missing admission guard must fail, never join an exponential pass.
    receive
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("default-limits resource diamonds exceeded 20 seconds");
    worker.join().unwrap();
}

#[test]
fn layered_models_reuse_original_schemas_across_resources() {
    // Supplied as separate resources, or as `$id` resources in the document,
    // a layered model reaches its deepest schemas along hundreds of paths.
    let (layers, fan_out, width) = (7, 3, 6);
    let supplied = resources(layered(layers, fan_out, width, &model_uri, false));
    let input = format!(r#"{{"$ref":"{}"}}"#, model_uri(0, 0));
    let contract = prepare_with(&document(&[], &input), &supplied).unwrap();
    decides_model(&contract, layers);

    let supplied = resources(layered(10, 2, 4, &model_uri, false));
    let contract = prepare_with(&document(&[], &input), &supplied).unwrap();
    decides_model(&contract, 10);

    let contained: Vec<_> = layered(layers, fan_out, width, &model_uri, true)
        .into_iter()
        .enumerate()
        .map(|(i, (_, schema))| format!(r#""m{i}":{schema}"#))
        .collect();
    let contract = prepare(&document(&contained, &input)).unwrap();
    decides_model(&contract, layers);
}

#[test]
fn dynamic_anchors_resolve_per_scope() {
    // One list resource, its items resolved through a dynamic anchor that two
    // resources referencing it override: the list is specialized per scope.
    let supplied = resources(vec![
        (
            "https://lists.test/list".into(),
            r##"{"type":"array","items":{"$dynamicRef":"#item"},"$defs":{"item":{"$dynamicAnchor":"item"}}}"##.into(),
        ),
        (
            "https://lists.test/integers".into(),
            r#"{"$ref":"list","$defs":{"item":{"$dynamicAnchor":"item","type":"integer"}}}"#.into(),
        ),
        (
            "https://lists.test/strings".into(),
            r#"{"$ref":"list","$defs":{"item":{"$dynamicAnchor":"item","type":"string"}}}"#.into(),
        ),
    ]);
    let input = r#"{"properties":{"i":{"$ref":"https://lists.test/integers"},"s":{"$ref":"https://lists.test/strings"},"any":{"$ref":"https://lists.test/list"}}}"#;
    let contract = prepare_with(&document(&[], input), &supplied).unwrap();
    for (value, satisfies) in [
        (r#"{"i":[1,2],"s":["x"],"any":[1,"x",null]}"#, true),
        (r#"{"i":["x"]}"#, false),
        (r#"{"s":[1]}"#, false),
        (r#"{"any":[{}],"s":[],"i":[]}"#, true),
    ] {
        let outcome = contract.evaluate(&JsonValue::parse(value).unwrap());
        if satisfies {
            assert!(matches!(outcome, ValueOutcome::Satisfies), "{value}");
        } else {
            assert!(matches!(outcome, ValueOutcome::Fails { .. }), "{value}");
        }
    }
    // Each path through the diamonds enters the same resources, so one
    // dynamic context reaches the leaf: 24 levels prepare as 4 do.
    decides(&prepare(&dynamic_diamonds(4)).unwrap());
    assert!(prepare(&dynamic_diamonds(24)).is_ok());
}

// `levels` levels, each a resource whose two branches reference the next level:
// the first branch also declares the dynamic anchor `n<level>`, the second does
// not.
// The last level resolves every name dynamically, so each of the 2^levels
// paths reaches it in a dynamic context of its own.
fn dynamic_choices(levels: usize) -> String {
    let uri = |name: String| format!("https://choices.test/{name}");
    let mut schemas = Vec::new();
    for i in 0..levels {
        let next = uri(format!("l{}", i + 1));
        schemas.push(format!(
            r#""l{i}":{{"$id":"{}","anyOf":[{{"$ref":"{}"}},{{"$ref":"{}"}}]}}"#,
            uri(format!("l{i}")),
            uri(format!("a{i}")),
            uri(format!("b{i}"))
        ));
        schemas.push(format!(
            r#""a{i}":{{"$id":"{}","$ref":"{next}","$defs":{{"n":{{"$dynamicAnchor":"n{i}","minimum":0}}}}}}"#,
            uri(format!("a{i}"))
        ));
        schemas.push(format!(
            r#""b{i}":{{"$id":"{}","$ref":"{next}"}}"#,
            uri(format!("b{i}"))
        ));
    }
    let anchors: Vec<_> = (0..levels)
        .map(|i| format!(r#""n{i}":{{"$dynamicAnchor":"n{i}"}}"#))
        .collect();
    let references: Vec<_> = (0..levels)
        .map(|i| format!(r##"{{"$dynamicRef":"#n{i}"}}"##))
        .collect();
    schemas.push(format!(
        r#""l{levels}":{{"$id":"{}","type":"integer","allOf":[{}],"$defs":{{{}}}}}"#,
        uri(format!("l{levels}")),
        references.join(","),
        anchors.join(",")
    ));
    document(&schemas, r##"{"$ref":"#/schemas/l0"}"##)
}
#[test]
fn dynamic_scope_is_prepared_once_and_runtime_work_remains_bounded() {
    decides(&prepare(&dynamic_choices(8)).unwrap());
    let text = dynamic_choices(17);
    assert!(prepare(&text).is_ok());
    // Scope choices no longer make exponentially many projected definitions.
    // The value call still honors its own work cap before exploring them all.
    let capped = prepare_within(&text, &ExternalSchemas::default(), {
        let mut limits = Limits::default();
        limits.evaluation_sdk_work_units = Some(1_000_000);
        limits
    })
    .unwrap();
    for value in ["7", "\"7\""] {
        expects_limit(
            capped.evaluate(&JsonValue::parse(value).unwrap()),
            "evaluation-work-limit",
        );
    }
}

#[test]
fn dynamic_choice_proofs_respect_evaluation_reservations_and_allow_healthy_retries() {
    for (levels, evaluation_sdk_reservation_bytes) in
        [(8, 4 << 20), (8, 8 << 20), (9, 8 << 20), (9, 16 << 20)]
    {
        let mut limits = Limits::default();
        limits.evaluation_sdk_reservation_bytes = evaluation_sdk_reservation_bytes;
        decides(
            &prepare_within(
                &dynamic_choices(levels),
                &ExternalSchemas::default(),
                limits,
            )
            .unwrap(),
        );
    }
    // Even a plan with no dynamic scope needs storage for its value call.
    let contract = prepare_within(&chain(3), &ExternalSchemas::default(), {
        let mut limits = Limits::default();
        limits.evaluation_sdk_reservation_bytes = 0;
        limits
    })
    .unwrap();
    expects_limit(
        contract.evaluate(&JsonValue::parse("7").unwrap()),
        "semantic-analysis-memory-limit",
    );
    decides(&prepare(&chain(3)).unwrap());
}

#[test]
fn the_program_storage_boundary_names_the_actual_proof_budget() {
    let text = dynamic_choices(3);
    let within = |evaluation_sdk_reservation_bytes| {
        let mut limits = Limits::default();
        limits.evaluation_sdk_reservation_bytes = evaluation_sdk_reservation_bytes;
        prepare_within(&text, &ExternalSchemas::default(), limits)
            .unwrap()
            .evaluate(&JsonValue::parse("7").unwrap())
    };
    let mut low = 0;
    let mut high = Limits::default().evaluation_sdk_reservation_bytes;
    assert!(matches!(within(high), ValueOutcome::Satisfies));
    while low < high {
        let middle = low + (high - low) / 2;
        match within(middle) {
            ValueOutcome::Satisfies => high = middle,
            outcome => {
                expects_limit(outcome, "semantic-analysis-memory-limit");
                low = middle + 1;
            }
        }
    }
    assert!(low > 0);
    assert!(matches!(within(low), ValueOutcome::Satisfies));
    expects_limit(within(low - 1), "semantic-analysis-memory-limit");
    decides(&prepare(&text).unwrap());
}

#[test]
fn long_required_lists_are_shared_across_resource_paths() {
    // A shared resource requiring 20,000 names, reached through 1,000
    // resources, compiles once: with no dynamic anchor, and with one that
    // every path resolves alike.
    for dynamic in [false, true] {
        let contract = prepare(&required_fan(1_000, 20_000, dynamic)).unwrap();
        assert!(matches!(
            contract.evaluate(&JsonValue::parse(r#"{"p0":{}}"#).unwrap()),
            ValueOutcome::Fails { .. }
        ));
    }
}

// Generated contracts whose `unevaluatedProperties` and `unevaluatedItems` walks
// cross resources through `patternProperties`, `allOf`, `oneOf` and conditionals.
// Compiled once per path through resources they took seconds to over a minute;
// compiled once per location they prepare in milliseconds.
#[derive(serde::Deserialize)]
struct GeneratedCase {
    id: String,
    // Raw text keeps each schema's keyword order, which decides what compiles first.
    document: Box<serde_json::value::RawValue>,
    resources: Vec<GeneratedResource>,
    values: Vec<Box<serde_json::value::RawValue>>,
    expected: Vec<String>,
}
#[derive(serde::Deserialize)]
struct GeneratedResource {
    uri: String,
    schema: Box<serde_json::value::RawValue>,
}
fn generated_cases() -> Vec<GeneratedCase> {
    serde_json::from_str(include_str!("fixtures/preparation-generated-walks.json")).unwrap()
}
fn generated_resources(case: &GeneratedCase) -> ExternalSchemas {
    resources(
        case.resources
            .iter()
            .map(|r| (r.uri.clone(), r.schema.get().to_owned()))
            .collect(),
    )
}

#[test]
fn generated_annotation_walks_preserve_original_results() {
    for case in generated_cases() {
        let contract = prepare_with(case.document.get(), &generated_resources(&case))
            .unwrap_or_else(|detail| panic!("{}: {detail:?}", case.id));
        for (value, expected) in case.values.iter().zip(&case.expected) {
            let value = JsonValue::parse(value.get()).unwrap();
            let label = format!("{} {}", case.id, value.text());
            for outcome in [contract.evaluate(&value), contract.explain(&value)] {
                let verdict = match outcome {
                    ValueOutcome::Satisfies => "S",
                    ValueOutcome::Fails { .. } => "F",
                    _ => "neither",
                };
                assert_eq!(verdict, expected, "{label}");
            }
        }
    }
}

#[test]
fn generated_annotation_walks_with_dynamic_meta_anchors_preserve_results() {
    // A property holding a 2020-12 schema reaches the meta-schema's dynamic
    // anchor; the walks still prepare and decide as before.
    for case in generated_cases() {
        let mut document: serde_json::Value = serde_json::from_str(case.document.get()).unwrap();
        let input = document["operations"]["op"]["input"].take();
        document["operations"]["op"]["input"] = serde_json::json!({"allOf": [
            input,
            {"properties": {"schema": {"$ref": "https://json-schema.org/draft/2020-12/schema"}}}
        ]});
        let contract = prepare_with(&document.to_string(), &generated_resources(&case))
            .unwrap_or_else(|detail| panic!("{}: {detail:?}", case.id));
        for (value, expected) in case.values.iter().zip(&case.expected) {
            let value = JsonValue::parse(value.get()).unwrap();
            let verdict = match contract.evaluate(&value) {
                ValueOutcome::Satisfies => "S",
                ValueOutcome::Fails { .. } => "F",
                _ => "neither",
            };
            assert_eq!(verdict, expected, "{} {}", case.id, value.text());
        }
    }
}

// Prepare the input schema of a document admitted under `limits`.
fn prepare_admitted(
    text: &str,
    limits: JsonLimits,
) -> Result<PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>, PreparationFailure>
{
    validate_document_with_limits(text, limits)
        .unwrap()
        .conformant()
        .expect("conformant document")
        .operation_identified_by("op")
        .expect("declared operation")
        .input()
        .expect("declared input")
        .prepare(
            &DefaultEvaluator::new(),
            &openbindings::ExternalSchemas::default(),
        )
}

#[test]
fn admitted_large_documents_and_resources_keep_required_capabilities() {
    // Each empty `allOf` member projects to a reference and a definition, so
    // the projection is many times the document; admitting the document at its
    // own size or node count does not bound it.
    let text = document(
        &[],
        &format!(r#"{{"allOf":[{}]}}"#, vec!["{}"; 20_000].join(",")),
    );
    // The root, three members and their values, `op`, `input`, `allOf` and the
    // members: 20,013 nodes, the document's own count.
    let nodes = 20_013;
    let mut fewer = JsonLimits::default();
    fewer.max_nodes = nodes - 1;
    assert!(JsonValue::parse_with_limits(&text, fewer).is_err());
    for limits in [
        {
            let mut limits = JsonLimits::default();
            limits.max_bytes = text.len();
            limits
        },
        {
            let mut limits = JsonLimits::default();
            limits.max_nodes = nodes;
            limits
        },
        JsonLimits::default(),
    ] {
        assert!(
            validate_document_with_limits(&text, limits)
                .unwrap()
                .conformant()
                .is_some()
        );
        assert!(prepare_admitted(&text, limits).is_ok(), "{limits:?}");
    }
    // Supplied resources together past the document's byte limit prepare.
    let pad = "a".repeat(17 << 20);
    let resource = |uri: &str, body: &str| ExternalSchema {
        uri: uri.into(),
        document: JsonValue::parse(format!(
            r#"{{"$schema":"https://json-schema.org/draft/2020-12/schema",{body},"x-pad":"{pad}"}}"#
        ))
        .unwrap(),
    };
    let supplied = ExternalSchemas::new([
        resource(
            "https://e.test/a",
            r#""allOf":[{"$ref":"https://e.test/b"}]"#,
        ),
        resource("https://e.test/b", r#""type":"string""#),
    ])
    .unwrap();
    let small = document(&[], r#"{"$ref":"https://e.test/a"}"#);
    let contract = prepare_with(&small, &supplied).unwrap();
    assert!(matches!(
        contract.evaluate(&JsonValue::parse(r#""x""#).unwrap()),
        ValueOutcome::Satisfies
    ));
    // A document admitted past the default byte limit prepares a contract whose
    // projection passes that limit, and decides a value.
    let default = JsonLimits::default().max_bytes;
    let literal = format!(r#""{}""#, "a".repeat(default));
    let large = document(&[], &format!(r#"{{"const":{literal}}}"#));
    let mut raised = JsonLimits::default();
    raised.max_bytes = 2 * default;
    let contract = prepare_admitted(&large, raised).unwrap();
    let value = JsonValue::parse_with_limits(&literal, raised).unwrap();
    assert!(matches!(contract.evaluate(&value), ValueOutcome::Satisfies));
}

// Preparation refuses a reached schema nested more than
// `PreparationLimits::max_schema_depth` (256 by default) schemas below the
// schema position or supplied resource root that holds it, whatever `Limits`
// sets, and names that limit. The levels are schemas, not JSON containers: a
// `properties` level nests two containers. Raising the limit admits them.
#[test]
fn a_schema_nested_past_max_schema_depth_refuses_until_it_is_raised() {
    fn not(levels: usize) -> String {
        (0..levels).fold("{}".to_owned(), |inner, _| format!(r#"{{"not":{inner}}}"#))
    }
    fn properties(levels: usize) -> String {
        (0..levels).fold("{}".to_owned(), |inner, _| {
            format!(r#"{{"properties":{{"a":{inner}}}}}"#)
        })
    }
    let mut raised = Limits::default();
    raised.evaluation_sdk_reservation_bytes = 256 << 20;
    let refused = |result: Result<
        PreparedSchema<openbindings_json_schema_evaluator::DefaultValidator>,
        PreparationFailure,
    >| {
        let detail = result.expect_err("refused");
        assert_eq!(
            detail.kind,
            PreparationFailureKind::LimitExceeded {
                resource: "schema-depth-limit".into()
            }
        );
        assert!(
            detail
                .to_string()
                .contains("PreparationLimits::max_schema_depth")
        );
    };
    let mut deeper = PreparationLimits::default();
    deeper.max_schema_depth = 257;
    let prepare_deeper = |text: &str, resources: &ExternalSchemas| {
        Document::parse(text)
            .unwrap()
            .validate()
            .unwrap()
            .conformant()
            .unwrap()
            .operation_identified_by("op")
            .unwrap()
            .input()
            .unwrap()
            .prepare_with_control(
                &DefaultEvaluator::new(),
                resources,
                &deeper,
                &NeverCancelled,
            )
    };
    for schema in [not, properties] {
        let deepest = prepare(&document(&[], &schema(256))).unwrap();
        assert!(matches!(
            deepest.evaluate(&JsonValue::parse("{}").unwrap()),
            ValueOutcome::Satisfies | ValueOutcome::Fails { .. }
        ));
        for limits in [Limits::default(), raised.clone()] {
            refused(prepare_within(
                &document(&[], &schema(257)),
                &ExternalSchemas::default(),
                limits,
            ));
        }
        let raised = prepare_deeper(&document(&[], &schema(257)), &ExternalSchemas::default());
        assert!(matches!(
            raised.unwrap().evaluate(&JsonValue::parse("{}").unwrap()),
            ValueOutcome::Satisfies | ValueOutcome::Fails { .. }
        ));
        refused(prepare_deeper(
            &document(&[], &schema(258)),
            &ExternalSchemas::default(),
        ));
    }
    // Inspection has its own inventory and representation allowances. Both
    // references remain visible across preparation's independent depth bound.
    let inspect = |levels: usize| {
        let inner = (0..levels).fold(
            r#"{"$ref":"https://depth.test/inner"}"#.to_owned(),
            |inner, _| format!(r#"{{"not":{inner}}}"#),
        );
        let input = format!(r#"{{"$ref":"https://depth.test/r","allOf":[{inner}]}}"#);
        Document::parse(document(&[], &input)).unwrap().references()
    };
    for levels in [255, 256] {
        let ReferenceReport::Complete {
            references: observations,
        } = inspect(levels)
        else {
            panic!("complete inventory required")
        };

        assert_eq!(observations.len(), 2);
        assert_eq!(
            observations[1].spelling.as_deref(),
            Some("https://depth.test/inner")
        );
    }
    // A supplied resource counts from its own root.
    let input = document(&[], r#"{"$ref":"https://depth.test/r"}"#);
    let supplied = |levels| resources(vec![("https://depth.test/r".into(), not(levels))]);
    assert!(prepare_with(&input, &supplied(256)).is_ok());
    refused(prepare_with(&input, &supplied(257)));
    assert!(prepare_deeper(&input, &supplied(257)).is_ok());
    refused(prepare_deeper(&input, &supplied(258)));
}
