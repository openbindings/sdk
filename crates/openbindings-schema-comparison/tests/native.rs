use openbindings::{ConformantDocument, native_references as nd};
use openbindings_schema_comparison::{
    ComparisonContext, ComparisonFailureKind, ComparisonLimits, ComparisonSide, Direction,
    SchemaInput, check_interface, compare, identical, identical_with_references,
};

fn proof(op: &str) -> ConformantDocument {
    let consumer = format!(
        r##"{{
        "openbindings":"0.2.0",
        "operations":{{"read":{op}}},
        "schemas":{{"X":false}},
        "sources":{{"s":{{"$ref":"urn:other#/source"}}}},
        "x-local":{{"input":true}}
    }}"##
    );
    let carrier = br##"{
        "openbindings":"0.2.0",
        "operations":{"read":{"aliases":["also"],"input":{"$ref":"#/schemas/X"}}},
        "schemas":{"X":true},
        "source":{"kind":"fixture"}
    }"##;
    nd::assess(
        consumer.as_bytes(),
        vec![nd::NativeResource::Present {
            uri: "urn:other".into(),
            bytes: carrier.to_vec(),
        }],
        nd::Limits::default(),
    )
    .unwrap()
    .conformant()
    .unwrap()
}

#[test]
fn typed_input_never_uses_a_consumer_lookalike_for_a_foreign_environment() {
    let limits = ComparisonLimits::default();
    for op in [
        r#"{"$ref":"urn:other#/operations/read"}"#,
        r##"{"$ref":"#/x-local"}"##,
    ] {
        let proof = proof(op);
        let schema = proof.operation("read").unwrap().input().unwrap();
        let input = SchemaInput::from(&schema);
        let own = SchemaInput::from(&proof.schema("X").unwrap());
        assert!(identical(Some(&own), Some(&own), &limits).unwrap());
        for (failure, side) in [
            (
                identical(Some(&input), Some(&own), &limits).unwrap_err(),
                ComparisonSide::Left,
            ),
            (
                compare(Direction::Input, &own, &input, &limits).unwrap_err(),
                ComparisonSide::Candidate,
            ),
            (
                identical_with_references(
                    Some(&input),
                    Some(&input),
                    &|_| panic!("accounted"),
                    &limits,
                )
                .unwrap_err(),
                ComparisonSide::Left,
            ),
        ] {
            assert_eq!(failure.kind(), ComparisonFailureKind::UnsupportedCapability);
            assert_eq!(failure.side(), Some(side));
        }
    }
}

#[test]
fn referenced_operations_fail_before_matching_or_skipping_a_slot() {
    let local = proof(r#"{"input":false}"#);
    let remote = proof(r#"{"$ref":"urn:other#/operations/read"}"#);
    let check = |left: &ConformantDocument, right: &ConformantDocument, allow: bool| {
        check_interface(
            left,
            right,
            &ComparisonContext::new(left.document().value().clone()),
            &ComparisonContext::new(right.document().value().clone()),
            &|_| {
                assert!(allow);
                true
            },
            &|_, _| Some(openbindings_schema_comparison::OperationRole::Realized),
            &ComparisonLimits::default(),
        )
    };
    for (failure, side) in [
        (
            check(&remote, &local, false).unwrap_err(),
            ComparisonSide::Required,
        ),
        (
            check(&local, &remote, false).unwrap_err(),
            ComparisonSide::Provided,
        ),
    ] {
        assert_eq!(failure.kind(), ComparisonFailureKind::UnsupportedCapability);
        assert_eq!(failure.side(), Some(side));
    }
    // A source reference alone does not change operation schema scope.
    assert!(
        check(&local, &local, true).unwrap().operations()[0]
            .input()
            .unwrap()
            .is_ok()
    );
}
