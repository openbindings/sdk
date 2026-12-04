use openbindings::{
    ConformantDocument, ExternalSchemas, JsonValue, ValueOutcome, validate_document,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_schema_comparison::*;

fn document(text: &str) -> ConformantDocument {
    validate_document(text)
        .unwrap()
        .conformant()
        .expect("conformant document")
        .clone()
}
fn input(document: &ConformantDocument) -> SchemaInput {
    SchemaInput::from(&document.operation("op").unwrap().input().unwrap())
}
fn satisfies(document: &ConformantDocument, value: &str) -> bool {
    let prepared = document
        .operation("op")
        .unwrap()
        .input()
        .unwrap()
        .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
        .unwrap();
    match prepared.evaluate(&JsonValue::parse(value).unwrap()) {
        ValueOutcome::Satisfies => true,
        ValueOutcome::Fails { .. } => false,
        outcome => panic!("no verdict for {value}: {outcome:?}"),
    }
}
// The witness is accepted by the first schema and refused by the second, so
// neither identity nor any compatible verdict can be sound for the pair.
fn assert_separated(left: &str, right: &str, witness: &str) {
    let (left, right) = (document(left), document(right));
    assert!(satisfies(&left, witness) && !satisfies(&right, witness));
    let limits = ComparisonLimits::default();
    assert_eq!(
        identical(Some(&input(&left)), Some(&input(&right)), &limits),
        Ok(false)
    );
    for (target, candidate) in [(&left, &right), (&right, &left)] {
        for direction in [Direction::Input, Direction::Output] {
            let result = compare(direction, &input(target), &input(candidate), &limits).unwrap();
            assert_eq!(result.verdict(), Verdict::Indeterminate, "{direction:?}");
            assert_eq!(result.finding(), Some("outside-profile"));
        }
    }
}
fn assert_identical(left: &str, right: &str) {
    let (left, right) = (document(left), document(right));
    let limits = ComparisonLimits::default();
    assert_eq!(
        identical(Some(&input(&left)), Some(&input(&right)), &limits),
        Ok(true)
    );
    for direction in [Direction::Input, Direction::Output] {
        let result = compare(direction, &input(&left), &input(&right), &limits).unwrap();
        assert_eq!(result.verdict(), Verdict::Compatible);
    }
}

#[test]
fn a_reference_beside_unevaluated_keywords_keeps_their_view_of_its_annotations() {
    let referenced = |sibling: &str, target: &str| {
        format!(
            r##"{{"openbindings":"0.2.0","schemas":{{"T":{target}}},"operations":{{"op":{{"input":{{"$ref":"#/schemas/T",{sibling}}}}}}}}}"##
        )
    };
    let split = |sibling: &str, target: &str| {
        format!(
            r##"{{"openbindings":"0.2.0","operations":{{"op":{{"input":{{"allOf":[{target},{{{sibling}}}]}}}}}}}}"##
        )
    };
    let properties = (
        r#""unevaluatedProperties":false"#,
        r#"{"properties":{"x":true}}"#,
    );
    let items = (r#""unevaluatedItems":false"#, r#"{"prefixItems":[true]}"#);
    for ((sibling, target), witness) in [(properties, r#"{"x":1}"#), (items, "[1]")] {
        assert_separated(
            &referenced(sibling, target),
            &split(sibling, target),
            witness,
        );
        assert_identical(&referenced(sibling, target), &referenced(sibling, target));
    }
    // The reference keeps its target in identity, not only its spelling.
    assert_separated(
        &referenced(properties.0, properties.1),
        &referenced(properties.0, r#"{"properties":{"y":true}}"#),
        r#"{"x":1}"#,
    );
}

#[test]
fn a_dynamic_reference_compares_the_target_its_dynamic_scope_selects() {
    // Entering W, whose `v` overrides B's, selects W's override as the target.
    let resources = |overriding: &str, initial: &str| {
        format!(
            r##""W":{{"$id":"urn:example:w","$defs":{{"entry":{{"$dynamicRef":"urn:example:b#v"}},"other":{{"type":"string"}},"override":{{"$dynamicAnchor":"v","type":"{overriding}"}}}}}},"X":{{"$id":"urn:example:x","$defs":{{"entry":{{"$dynamicRef":"urn:example:b#v"}}}}}},"B":{{"$id":"urn:example:b","$dynamicAnchor":"v","type":"{initial}"}}"##
        )
    };
    let through = |resource: &str, overriding: &str, initial: &str| {
        format!(
            r##"{{"openbindings":"0.2.0","schemas":{{{}}},"operations":{{"op":{{"input":{{"$ref":"urn:example:{resource}#/$defs/entry"}}}}}}}}"##,
            resources(overriding, initial)
        )
    };
    assert_separated(
        &through("w", "string", "boolean"),
        &through("w", "integer", "boolean"),
        r#""a""#,
    );
    assert_identical(
        &through("w", "string", "boolean"),
        &through("w", "string", "boolean"),
    );
    // An overridden initial target does not take part in the comparison.
    assert_identical(
        &through("w", "string", "boolean"),
        &through("w", "string", "null"),
    );
    // Without an override in scope, the initial target still decides.
    assert_separated(
        &through("x", "string", "boolean"),
        &through("x", "string", "null"),
        "true",
    );
    // W is reachable on both sides, but only the left reaches `p` through it.
    let paths = |resource: &str| {
        format!(
            r##"{{"openbindings":"0.2.0","schemas":{{{}}},"operations":{{"op":{{"input":{{"properties":{{"p":{{"$ref":"urn:example:{resource}#/$defs/entry"}},"q":{{"$ref":"urn:example:w#/$defs/other"}}}}}}}}}}}}"##,
            resources("string", "boolean")
        )
    };
    assert_separated(&paths("w"), &paths("x"), r#"{"p":"a"}"#);
}

#[test]
fn a_recursive_target_keeps_the_dynamic_scope_of_each_visit() {
    let contract = |override_type| {
        serde_json::json!({
            "openbindings": "0.2.0",
            "schemas": {
                "Node": {
                    "$id": "urn:example:node",
                    "properties": {
                        "value": {"$dynamicRef": "urn:example:base#v"},
                        "next": {"$ref": "urn:example:wrapper#/$defs/back"}
                    }
                },
                "Base": {"$id": "urn:example:base", "$dynamicAnchor": "v", "type": "boolean"},
                "Wrapper": {"$id": "urn:example:wrapper", "$defs": {
                    "back": {"$ref": "urn:example:node"},
                    "override": {"$dynamicAnchor": "v", "type": override_type}
                }}
            },
            "operations": {"op": {"input": {"$ref": "urn:example:node"}}}
        })
        .to_string()
    };
    // Only the child has entered Wrapper. Closing at the first visit to
    // Node would conceal the different overrides for its value property.
    assert_separated(
        &contract("string"),
        &contract("integer"),
        r#"{"next":{"value":"ok"}}"#,
    );
}
