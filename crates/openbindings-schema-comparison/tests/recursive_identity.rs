//! Soundness probes for guarded-cycle identity. Each probe pairs two OBI
//! documents and a witness value; the harness checks the witness separates the
//! two with the reference evaluator, then flags any identity or compatible
//! claim the witness refutes.
use ComparisonFailureKind::ReferenceCycle;
use Verdict::{Compatible, Incompatible, Indeterminate};
use openbindings::{
    ConformantDocument, ExternalSchemas, JsonValue, ValueOutcome, validate_document,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_schema_comparison::*;
use serde_json::{Value as J, json};

fn obi(schemas: J, input: J) -> String {
    json!({
        "openbindings": "0.2.0",
        "schemas": schemas,
        "operations": {"op": {"input": input}}
    })
    .to_string()
}
fn document(text: &str) -> ConformantDocument {
    validate_document(text)
        .unwrap()
        .conformant()
        .unwrap_or_else(|| panic!("conformant document: {text}"))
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
        other => panic!("no evaluator verdict for {value}: {other:?}"),
    }
}

// Check the profile verdict in both directions and independently check every
// successful claim against concrete instances evaluated in each document.
fn probe(
    name: &str,
    identity: Result<bool, ComparisonFailureKind>,
    inclusion: [Verdict; 2],
    left: &str,
    right: &str,
    witnesses: &[&str],
) {
    let (left, right) = (document(left), document(right));
    let (a, b) = (input(&left), input(&right));
    let limits = ComparisonLimits::default();
    for result in [
        identical(Some(&a), Some(&b), &limits),
        identical_with_references(Some(&a), Some(&b), &|_| false, &limits),
    ] {
        assert_eq!(result.map_err(|error| error.kind()), identity, "{name}");
    }
    for (i, (from, to)) in [(&a, &b), (&b, &a)].into_iter().enumerate() {
        for (direction, target, candidate) in
            [(Direction::Input, from, to), (Direction::Output, to, from)]
        {
            assert_eq!(
                compare(direction, target, candidate, &limits)
                    .unwrap()
                    .verdict(),
                inclusion[i],
                "{name}: {direction:?}"
            );
        }
    }
    for witness in witnesses {
        let (a, b) = (satisfies(&left, witness), satisfies(&right, witness));
        if a != b {
            assert_ne!(identity, Ok(true), "{name}: {witness}");
            let [forward, reverse] = inclusion;
            let refuted = if a { forward } else { reverse };
            assert_ne!(refuted, Compatible, "{name}: {witness}");
        }
    }
}

fn node(member: J) -> J {
    json!({"type":"object","properties":{"v":member,"next":{"$ref":"#/schemas/Node"}}})
}

fn selected_schemas(doc: &ConformantDocument, names: [&str; 2]) -> [SchemaInput; 2] {
    let document = doc.document().value();
    let context = ComparisonContext::new(document.clone());
    let schemas = document.get("schemas").unwrap();
    names.map(|name| context.schema(schemas.get(name).unwrap().to_owned()))
}

#[test]
fn closure_positions_and_mutual_recursion() {
    let root_ref = json!({"$ref": "#/schemas/Node"});

    // sanity: identical recursive schemas are identical and compatible
    let a = obi(
        json!({"Node": node(json!({"type":"string"}))}),
        root_ref.clone(),
    );
    probe(
        "self",
        Ok(true),
        [Compatible; 2],
        &a,
        &a,
        &["{\"v\":\"x\"}"],
    );

    // value type differs at every level
    let b = obi(
        json!({"Node": node(json!({"type":"integer"}))}),
        root_ref.clone(),
    );
    probe(
        "list value type",
        Ok(false),
        [Incompatible; 2],
        &a,
        &b,
        &["{\"v\":\"x\"}", "{\"next\":{\"v\":1}}"],
    );

    // difference only below the root: root wraps a recursive child
    let wrap = |v: J| {
        obi(
            json!({"Node": node(v)}),
            json!({"type":"object","properties":{"head":{"$ref":"#/schemas/Node"}}}),
        )
    };
    probe(
        "differ only below root",
        Ok(false),
        [Incompatible; 2],
        &wrap(json!({"type":"string"})),
        &wrap(json!({"type":"integer"})),
        &[
            "{\"head\":{\"v\":\"x\"}}",
            "{\"head\":{\"next\":{\"v\":1}}}",
        ],
    );
    // wider flowing below root (directional)
    probe(
        "wider below root",
        Ok(false),
        [Incompatible, Indeterminate],
        &wrap(json!({"type":["string","integer"]})),
        &wrap(json!({"type":"string"})),
        &["{\"head\":{\"next\":{\"v\":1}}}"],
    );

    // different depth of the same shape: alternate levels
    let alt = obi(
        json!({"Node": {"type":"object","properties":{"v":{"type":"string"},
            "next":{"type":"object","properties":{"v":{"type":"integer"},"next":{"$ref":"#/schemas/Node"}}}}}}),
        root_ref.clone(),
    );
    probe(
        "depth alternation",
        Ok(false),
        [Indeterminate; 2],
        &a,
        &alt,
        &["{\"next\":{\"v\":\"s\"}}"],
    );
    // same shape, two-level unrolled but same content (semantically equal)
    let unrolled = obi(
        json!({"Node": {"type":"object","properties":{"v":{"type":"string"},
            "next":{"type":"object","properties":{"v":{"type":"string"},"next":{"$ref":"#/schemas/Node"}}}}}}),
        root_ref.clone(),
    );
    probe(
        "unrolled equal",
        Ok(false),
        [Indeterminate; 2],
        &a,
        &unrolled,
        &["{\"next\":{\"v\":1}}"],
    );

    // mutual recursion A->B->A versus A->A
    let mutual = obi(
        json!({
            "A": {"type":"object","properties":{"t":{"type":"string"},"x":{"$ref":"#/schemas/B"}}},
            "B": {"type":"object","properties":{"t":{"type":"integer"},"x":{"$ref":"#/schemas/A"}}}
        }),
        json!({"$ref":"#/schemas/A"}),
    );
    let selfrec = obi(
        json!({
            "A": {"type":"object","properties":{"t":{"type":"string"},"x":{"$ref":"#/schemas/A"}}}
        }),
        json!({"$ref":"#/schemas/A"}),
    );
    probe(
        "mutual vs self",
        Ok(false),
        [Indeterminate; 2],
        &mutual,
        &selfrec,
        &["{\"x\":{\"t\":\"s\"}}"],
    );

    // mutual recursion where B is identical in content to A (semantically equal)
    let mutual_same = obi(
        json!({
            "A": {"type":"object","properties":{"t":{"type":"string"},"x":{"$ref":"#/schemas/B"}}},
            "B": {"type":"object","properties":{"t":{"type":"string"},"x":{"$ref":"#/schemas/A"}}}
        }),
        json!({"$ref":"#/schemas/A"}),
    );
    probe(
        "mutual same content",
        Ok(false),
        [Indeterminate; 2],
        &mutual_same,
        &selfrec,
        &["{\"x\":{\"t\":1}}"],
    );

    // two marks, back-references swapped
    let two = |bp: &str, bq: &str| {
        obi(
            json!({
                "A": {"type":"object","properties":{"p":{"$ref":"#/schemas/A"},"q":{"$ref":"#/schemas/B"}}},
                "B": {"type":"object","required":["k"],"properties":{"p":{"$ref":format!("#/schemas/{bp}")},"q":{"$ref":format!("#/schemas/{bq}")}}}
            }),
            json!({"$ref":"#/schemas/A"}),
        )
    };
    probe(
        "swapped back-references",
        Ok(false),
        [Indeterminate; 2],
        &two("A", "B"),
        &two("B", "A"),
        &["{\"q\":{\"k\":1,\"p\":{}}}", "{\"q\":{\"k\":1,\"q\":{}}}"],
    );

    // closes to outer versus inner target
    let oi = |target: &str| {
        obi(
            json!({"R": {"type":"object","properties":{
                "c":{"type":"integer"},
                "a":{"type":"object","properties":{"c":{"type":"string"},"b":{"$ref":target}}}}}}),
            json!({"$ref":"#/schemas/R"}),
        )
    };
    probe(
        "outer vs inner target",
        Ok(false),
        [Indeterminate; 2],
        &oi("#/schemas/R"),
        &oi("#/schemas/R/properties/a"),
        &["{\"a\":{\"b\":{\"c\":1}}}"],
    );
}

#[test]
fn closing_siblings_merges_and_applicators() {
    let root_ref = json!({"$ref": "#/schemas/Node"});
    let with_next = |next: J| {
        obi(
            json!({"Node": {"type":"object","properties":{"next": next}}}),
            root_ref.clone(),
        )
    };
    // annotation sibling versus constraining sibling on the closing reference
    let plain = with_next(json!({"$ref":"#/schemas/Node"}));
    probe(
        "closing ref + constraining sibling",
        Err(ReferenceCycle),
        [Indeterminate; 2],
        &plain,
        &with_next(json!({"$ref":"#/schemas/Node","minProperties":1})),
        &["{\"next\":{}}"],
    );
    probe(
        "closing ref + annotation sibling",
        Ok(true),
        [Compatible; 2],
        &plain,
        &with_next(json!({"$ref":"#/schemas/Node","title":"t","x-k":1,"$comment":"c"})),
        &["{\"next\":{}}", "{\"next\":1}"],
    );
    probe(
        "closing ref + unknown keyword sibling",
        Err(ReferenceCycle),
        [Indeterminate; 2],
        &plain,
        &with_next(json!({"$ref":"#/schemas/Node","maxProperties":0})),
        &["{\"next\":{\"next\":{}}}"],
    );
    probe(
        "closing ref + $anchor sibling",
        Ok(false),
        [Indeterminate; 2],
        &plain,
        &with_next(json!({"$ref":"#/schemas/Node","$anchor":"nx"})),
        &["{\"next\":{}}", "{\"next\":1}"],
    );
    let idnode = |next: J| {
        obi(
            json!({"Node": {"$id":"urn:example:node","type":"object","properties":{"next": next}}}),
            root_ref.clone(),
        )
    };
    probe(
        "closing ref + $id sibling",
        Ok(false),
        [Indeterminate; 2],
        &idnode(json!({"$ref":"urn:example:node"})),
        &idnode(json!({"$ref":"urn:example:node","$id":"urn:example:nx"})),
        &["{\"next\":{}}", "{\"next\":1}"],
    );
    probe(
        "closing ref + type sibling",
        Err(ReferenceCycle),
        [Indeterminate; 2],
        &plain,
        &with_next(json!({"$ref":"#/schemas/Node","type":"object"})),
        &["{\"next\":{}}", "{\"next\":1}"],
    );

    // allOf with a recursive branch
    let node = json!({"type":"object","properties":{"v":{"type":"string"},"next":{"$ref":"#/schemas/Node"}}});
    probe(
        "allOf recursive branch + required",
        Err(ReferenceCycle),
        [Indeterminate, Incompatible],
        &obi(
            json!({"Node": node}),
            json!({"allOf":[{"$ref":"#/schemas/Node"},{"required":["v"]}]}),
        ),
        &obi(json!({"Node": node}), json!({"$ref":"#/schemas/Node"})),
        &["{}"],
    );
    // member moves intact through merge (semantically equal) and a changed required
    let merged = |req: &str| {
        obi(
            json!({"Node": {"allOf":[{"type":"object","properties":{"next":{"$ref":"#/schemas/Node"}}},{"required":[req]}]}}),
            root_ref.clone(),
        )
    };
    let flat = obi(
        json!({"Node": {"type":"object","required":["v"],"properties":{"next":{"$ref":"#/schemas/Node"}}}}),
        root_ref.clone(),
    );
    probe(
        "allOf intact member (equal)",
        Ok(true),
        [Compatible; 2],
        &merged("v"),
        &flat,
        &["{}"],
    );
    probe(
        "allOf intact member (changed)",
        Ok(false),
        [Incompatible; 2],
        &merged("w"),
        &flat,
        &[
            "{\"w\":1}",
            "{\"v\":1}",
            "{\"v\":1,\"w\":1,\"next\":{\"v\":1}}",
        ],
    );
    // allOf merge reaching into the recursive member
    probe(
        "allOf merge into recursive member",
        Err(ReferenceCycle),
        [Indeterminate; 2],
        &obi(
            json!({"Node": {"allOf":[{"type":"object","properties":{"next":{"$ref":"#/schemas/Node"}}},{"properties":{"next":{"required":["v"]}}}]}}),
            root_ref.clone(),
        ),
        &plain,
        &["{\"next\":{}}"],
    );

    // anyOf containing the cycle
    let union = |other: &str| {
        obi(
            json!({"Node": {"anyOf":[{"type":other},{"type":"object","required":["n"],"properties":{"n":{"$ref":"#/schemas/Node"}}}]}}),
            root_ref.clone(),
        )
    };
    probe(
        "anyOf with cycle variant",
        Ok(false),
        [Incompatible; 2],
        &union("null"),
        &union("string"),
        &["null", "{\"n\":null}"],
    );
    let union_swapped = obi(
        json!({"Node": {"anyOf":[{"type":"object","required":["n"],"properties":{"n":{"$ref":"#/schemas/Node"}}},{"type":"null"}]}}),
        root_ref.clone(),
    );
    probe(
        "anyOf order swapped (equal)",
        Ok(true),
        [Compatible; 2],
        &union("null"),
        &union_swapped,
        &["null"],
    );
    // two variants each recursing; swap which variant recursion closes to
    let two_var = |a: &str, b: &str| {
        obi(
            json!({
                "Node": {"anyOf":[
                    {"type":"object","required":["a"],"properties":{"a":{"$ref":a}}},
                    {"type":"array","items":{"$ref":b}}
                ]},
                "Leaf": {"type":"string"}
            }),
            root_ref.clone(),
        )
    };
    probe(
        "anyOf variant closes vs leaves",
        Ok(false),
        [Indeterminate; 2],
        &two_var("#/schemas/Node", "#/schemas/Leaf"),
        &two_var("#/schemas/Leaf", "#/schemas/Node"),
        &["{\"a\":[\"x\"]}", "[\"x\"]"],
    );

    // additionalProperties versus properties step
    probe(
        "additionalProperties vs properties",
        Ok(false),
        [Indeterminate; 2],
        &obi(
            json!({"Node": {"type":"object","additionalProperties":{"$ref":"#/schemas/Node"}}}),
            root_ref.clone(),
        ),
        &obi(
            json!({"Node": {"type":"object","properties":{"x":{"$ref":"#/schemas/Node"}}}}),
            root_ref.clone(),
        ),
        &["{\"y\":1}"],
    );
    probe(
        "items vs additionalProperties",
        Ok(false),
        [Indeterminate; 2],
        &obi(
            json!({"Node": {"type":["object","array"],"items":{"$ref":"#/schemas/Node"}}}),
            root_ref.clone(),
        ),
        &obi(
            json!({"Node": {"type":["object","array"],"additionalProperties":{"$ref":"#/schemas/Node"}}}),
            root_ref.clone(),
        ),
        &["{\"y\":1}", "[1]"],
    );

    // boolean schemas inside the cycle
    let boolean = |b: bool| {
        obi(
            json!({"Node": {"type":"object","properties":{"a":{"$ref":"#/schemas/Node"},"b":b}}}),
            root_ref.clone(),
        )
    };
    probe(
        "boolean member in cycle",
        Ok(false),
        [Incompatible, Indeterminate],
        &boolean(true),
        &boolean(false),
        &["{\"a\":{\"b\":1}}"],
    );
    probe(
        "additionalProperties false vs closure",
        Ok(false),
        [Indeterminate, Incompatible],
        &obi(
            json!({"Node": {"type":"object","properties":{"a":{"$ref":"#/schemas/Node"}},"additionalProperties":false}}),
            root_ref.clone(),
        ),
        &obi(
            json!({"Node": {"type":"object","properties":{"a":{"$ref":"#/schemas/Node"}}}}),
            root_ref.clone(),
        ),
        &["{\"a\":{\"z\":1}}"],
    );

    // not through the cycle
    probe(
        "not through cycle",
        Ok(false),
        [Indeterminate; 2],
        &obi(
            json!({"Node": {"type":"object","properties":{"a":{"not":{"$ref":"#/schemas/Node"}}}}}),
            root_ref.clone(),
        ),
        &obi(
            json!({"Node": {"type":"object","properties":{"a":{"$ref":"#/schemas/Node"}}}}),
            root_ref.clone(),
        ),
        &["{\"a\":{}}"],
    );
    probe(
        "double negation parity",
        Ok(false),
        [Indeterminate; 2],
        &obi(
            json!({"Node": {"type":"object","properties":{"a":{"not":{"$ref":"#/schemas/Node"}}}}}),
            root_ref.clone(),
        ),
        &obi(
            json!({"Node": {"type":"object","properties":{"a":{"not":{"not":{"not":{"$ref":"#/schemas/Node"}}}}}}}),
            root_ref.clone(),
        ),
        &["{\"a\":{}}"],
    );
    // retained not containing a structural recursion back to the root
    probe(
        "retained not with structural closure",
        Ok(false),
        [Indeterminate; 2],
        &obi(
            json!({"Node": {"type":"object","not":{"properties":{"a":{"$ref":"#/schemas/Node"}},"required":["a"]}}}),
            root_ref.clone(),
        ),
        &obi(
            json!({"Node": {"type":"object","not":{"properties":{"a":{"$ref":"#/schemas/Node"}},"required":["b"]}}}),
            root_ref.clone(),
        ),
        &["{\"a\":{\"b\":1}}"],
    );
}

#[test]
fn resource_scopes_and_shared_targets() {
    let root_ref = json!({"$ref": "#/schemas/Node"});
    // closure into an allOf branch that is then merged with a required sibling
    probe(
        "closure to allOf branch",
        Err(ReferenceCycle),
        [Indeterminate; 2],
        &obi(
            json!({"Node": {"allOf":[
                {"type":"object","properties":{"a":{"$ref":"#/schemas/Node/allOf/0"}}},
                {"required":["b"]}]}}),
            root_ref.clone(),
        ),
        &obi(
            json!({"Node": {"type":"object","required":["b"],"properties":{"a":{"$ref":"#/schemas/Node"}}}}),
            root_ref.clone(),
        ),
        &["{\"b\":1,\"a\":{}}"],
    );
    // generic list specialised through $dynamicRef; identical $ids, different override
    let list = |item: &str| {
        obi(
            json!({
                "List": {"$id":"urn:example:list","type":"object",
                    "properties":{"head":{"$dynamicRef":"#item"},"tail":{"$ref":"#"}},
                    "$defs":{"default":{"$dynamicAnchor":"item"}}},
                "Spec": {"$id":"urn:example:spec","$ref":"urn:example:list",
                    "$defs":{"item":{"$dynamicAnchor":"item","type":item}}}
            }),
            json!({"$ref":"urn:example:spec"}),
        )
    };
    probe(
        "dynamic generic list",
        Ok(false),
        [Indeterminate; 2],
        &list("integer"),
        &list("string"),
        &["{\"tail\":{\"tail\":{\"head\":1}}}", "{\"head\":1}"],
    );
    // the override is reached only below the first closure (Wrapper entered on recursion)
    let deep = |override_type: &str| {
        obi(
            json!({
                "Node": {"$id":"urn:example:node","type":"object","properties":{
                    "value":{"$dynamicRef":"urn:example:base#v"},
                    "next":{"$ref":"urn:example:wrapper#/$defs/back"}}},
                "Base": {"$id":"urn:example:base","$dynamicAnchor":"v","type":"boolean"},
                "Wrapper": {"$id":"urn:example:wrapper","$defs":{
                    "back":{"type":"object","properties":{"inner":{"$ref":"urn:example:node"}}},
                    "override":{"$dynamicAnchor":"v","type":override_type}}}
            }),
            json!({"$ref":"urn:example:node"}),
        )
    };
    probe(
        "override entered only by recursion",
        Ok(false),
        [Indeterminate; 2],
        &deep("string"),
        &deep("integer"),
        &[
            "{\"next\":{\"inner\":{\"value\":\"s\"}}}",
            "{\"next\":{\"inner\":{\"next\":{\"inner\":{\"value\":\"s\"}}}}}",
        ],
    );
    // three-cycle orientation A->B->C->A versus A->C->B->A with distinct content
    let tri = |order: [&str; 3]| {
        let mut schemas = serde_json::Map::new();
        let types = [("A", "string"), ("B", "integer"), ("C", "boolean")];
        for (i, name) in order.iter().enumerate() {
            let next = order[(i + 1) % 3];
            let ty = types.iter().find(|(n, _)| n == name).unwrap().1;
            schemas.insert(
                name.to_string(),
                json!({"type":"object","properties":{"t":{"type":ty},"x":{"$ref":format!("#/schemas/{next}")}}}),
            );
        }
        obi(J::Object(schemas), json!({"$ref":"#/schemas/A"}))
    };
    probe(
        "three-cycle orientation",
        Ok(false),
        [Incompatible; 2],
        &tri(["A", "B", "C"]),
        &tri(["A", "C", "B"]),
        &["{\"x\":{\"t\":1}}", "{\"x\":{\"t\":true}}"],
    );
    // two inputs in one document (shared normalization cache), recursive in both
    let same_doc = obi(
        json!({
            "P": {"type":"object","properties":{"v":{"type":"string"},"n":{"$ref":"#/schemas/P"}}},
            "Q": {"type":"object","properties":{"v":{"type":"string"},"n":{"$ref":"#/schemas/R"}}},
            "R": {"type":"object","properties":{"v":{"type":"integer"},"n":{"$ref":"#/schemas/Q"}}}
        }),
        json!({"type":"object","properties":{"left":{"$ref":"#/schemas/P"},"right":{"$ref":"#/schemas/Q"}}}),
    );
    {
        let d = document(&same_doc);
        let [left, right] = selected_schemas(&d, ["P", "Q"]);
        let limits = ComparisonLimits::default();
        assert!(!identical(Some(&left), Some(&right), &limits).unwrap());
        for (target, candidate) in [(&left, &right), (&right, &left)] {
            for direction in [Direction::Input, Direction::Output] {
                assert_eq!(
                    compare(direction, target, candidate, &limits)
                        .unwrap()
                        .verdict(),
                    Indeterminate
                );
            }
        }
    }
    // reference-rule identity with a non-reference root closing to itself
    let acc = |next_target: &str| {
        obi(
            json!({
                "S": {"type":"string"},
                "T": {"type":"integer"},
                "M": {"type":"object","properties":{"s":{"$ref":"#/schemas/T"},"n":{"$ref":"#/operations/op/input"}}}
            }),
            json!({"type":"object","properties":{"s":{"$ref":"#/schemas/S"},"n":{"$ref":next_target}}}),
        )
    };
    {
        let (l, r) = (
            document(&acc("#/operations/op/input")),
            document(&acc("#/schemas/M")),
        );
        let limits = ComparisonLimits::default();
        let witness = r#"{"n":{"s":1}}"#;
        assert!(!satisfies(&l, witness));
        assert!(satisfies(&r, witness));
        for accounted in [false, true] {
            assert!(
                !identical_with_references(
                    Some(&input(&l)),
                    Some(&input(&r)),
                    &|_| accounted,
                    &limits
                )
                .unwrap()
            );
        }
    }
    // closure through $dynamicRef itself (tree / extended tree), extension differs
    let tree = |ext_extra: J| {
        let mut ext =
            json!({"$id":"urn:example:ext","$dynamicAnchor":"node","$ref":"urn:example:tree"});
        for (k, v) in ext_extra.as_object().unwrap() {
            ext.as_object_mut().unwrap().insert(k.clone(), v.clone());
        }
        obi(
            json!({
                "Tree": {"$id":"urn:example:tree","$dynamicAnchor":"node","type":"object",
                    "properties":{"kids":{"type":"array","items":{"$dynamicRef":"#node"}}}},
                "Ext": ext
            }),
            json!({"$ref":"urn:example:ext"}),
        )
    };
    probe(
        "$dynamicRef closure, extension differs",
        Err(ReferenceCycle),
        [Indeterminate; 2],
        &tree(json!({"required":["kids"]})),
        &tree(json!({"required":["name"]})),
        &[
            "{\"kids\":[{\"kids\":[]}]}",
            "{\"name\":1,\"kids\":[{\"name\":1}]}",
        ],
    );
    // unevaluatedProperties at every level of a guarded cycle
    let uneval = |extra: J| {
        obi(
            json!({"Node": {"type":"object","properties":{"a":{"$ref":"#/schemas/Node"}},
                "allOf":[{"properties": extra}],"unevaluatedProperties":false}}),
            root_ref.clone(),
        )
    };
    probe(
        "unevaluatedProperties through cycle",
        Ok(false),
        [Indeterminate; 2],
        &uneval(json!({"b":true})),
        &uneval(json!({"c":true})),
        &["{\"a\":{\"b\":1}}", "{\"a\":{\"c\":1}}"],
    );
    // directional: flowing recursive union wider below the first level
    let ulist = |leaf: J| {
        obi(
            json!({"Node": {"anyOf":[leaf, {"type":"array","items":{"$ref":"#/schemas/Node"}}]}}),
            root_ref.clone(),
        )
    };
    probe(
        "recursive union, wider leaf",
        Ok(false),
        [Incompatible, Indeterminate],
        &ulist(json!({"type":["string","integer"]})),
        &ulist(json!({"type":"string"})),
        &["[[1]]", "1"],
    );
    // recursion through items vs prefixItems
    probe(
        "items vs prefixItems recursion",
        Err(ReferenceCycle),
        [Indeterminate; 2],
        &obi(
            json!({"Node": {"type":"array","items":{"$ref":"#/schemas/Node"}}}),
            root_ref.clone(),
        ),
        &obi(
            json!({"Node": {"type":"array","prefixItems":[{"$ref":"#/schemas/Node"}]}}),
            root_ref.clone(),
        ),
        &["[[],1]"],
    );
    // same recursive member reached through two references, one target differs deep
    let two_refs = |second: &str| {
        obi(
            json!({
                "Node": {"type":"object","properties":{"v":{"type":"string"},"n":{"$ref":"#/schemas/Node"}}},
                "Other": {"type":"object","properties":{"v":{"type":"integer"},"n":{"$ref":"#/schemas/Other"}}}
            }),
            json!({"type":"object","properties":{"a":{"$ref":"#/schemas/Node"},"b":{"$ref":second}}}),
        )
    };
    probe(
        "sibling recursive members",
        Ok(false),
        [Incompatible; 2],
        &two_refs("#/schemas/Node"),
        &two_refs("#/schemas/Other"),
        &["{\"b\":{\"v\":\"s\"}}"],
    );
}

#[test]
fn entering_a_cached_mutual_cycle_at_another_member_closes_to_the_active_ancestor() {
    // B and Copy have the same body, but A points back to B. From Copy the
    // finite form closes at A; from B it closes at the root instead.
    let body = json!({"properties":{"a":{"$ref":"#/schemas/A"}}});
    let source = document(&obi(
        json!({
            "A":{"properties":{"b":{"$ref":"#/schemas/B"}}},
            "B":body, "Copy":body
        }),
        json!(true),
    ));
    let [copied, original] = selected_schemas(&source, ["Copy", "B"]);
    let limits = ComparisonLimits::default();
    for (a, b) in [(&copied, &original), (&original, &copied)] {
        assert!(!identical(Some(a), Some(b), &limits).unwrap());
        assert_eq!(
            compare(Direction::Input, a, b, &limits).unwrap().verdict(),
            Indeterminate
        );
    }
}

#[test]
fn sharing_a_recursive_leaf_across_siblings_pairs_each_occurrence_locally() {
    let leaf = |binder: &str| json!({"properties":{"next":{"$ref":format!("#/schemas/{binder}")}}});
    let root = |second: &str| json!({"properties":{"a":{"$ref":"#/schemas/N"},"b":{"$ref":format!("#/schemas/{second}")}}});
    let source = document(&obi(
        json!({"N":leaf("N"),"Alias":leaf("Alias"),
        "Shared":root("N"),"Separate":root("Alias")}),
        json!(true),
    ));
    let [a, b] = selected_schemas(&source, ["Shared", "Separate"]);
    let limits = ComparisonLimits::default();
    assert!(identical(Some(&a), Some(&b), &limits).unwrap());
    assert_eq!(
        compare(Direction::Input, &a, &b, &limits)
            .unwrap()
            .verdict(),
        Compatible
    );
}

#[test]
fn merging_across_a_cached_binder_keeps_its_closure_unresolved() {
    let doc = document(&obi(
        json!({
            "Node":{"properties":{"next":{"$ref":"#/schemas/Node"}}},
            "Merged":{"allOf":[{"$ref":"#/schemas/Node"},{"required":["v"]}]}
        }),
        json!({"$ref":"#/schemas/Merged"}),
    ));
    let schema = input(&doc);
    let limits = ComparisonLimits::default();
    assert_eq!(
        identical(Some(&schema), Some(&schema), &limits)
            .unwrap_err()
            .kind(),
        ReferenceCycle
    );
    assert_eq!(
        compare(Direction::Input, &schema, &schema, &limits)
            .unwrap()
            .verdict(),
        Indeterminate
    );
}

#[test]
fn shared_dags_over_a_recursive_leaf_finish_with_fixed_limits() {
    let mut work_limit = ComparisonLimits::default();
    work_limit.max_work = Some(1 << 18);
    for (width, depth) in [(2, 16), (3, 7)] {
        let mut schemas = serde_json::Map::new();
        for i in 0..depth {
            let properties: serde_json::Map<_, _> = (0..width)
                .map(|p| {
                    (
                        format!("p{p}"),
                        json!({"$ref":format!("#/schemas/D{}", i + 1)}),
                    )
                })
                .collect();
            schemas.insert(
                format!("D{i}"),
                json!({"type":"object","properties":properties}),
            );
        }
        schemas.insert(
            format!("D{depth}"),
            json!({"type":"object","properties":{"next":{"$ref":format!("#/schemas/D{depth}")}}}),
        );
        let doc = document(&obi(J::Object(schemas), json!({"$ref":"#/schemas/D0"})));
        let schema = input(&doc);
        for limits in [ComparisonLimits::default(), work_limit] {
            assert!(identical(Some(&schema), Some(&schema), &limits).unwrap());
            assert_eq!(
                compare(Direction::Input, &schema, &schema, &limits)
                    .unwrap()
                    .verdict(),
                Compatible
            );
        }
    }
}
