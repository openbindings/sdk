//! Which `Shade` the enum fields of `Ask` bind to behind public imports. The enum counterpart
//! of `relative_names.rs`, over one small valid proto3 set:
//!
//! ```text
//! near.proto   demo.cart   enum Shade { UNKNOWN = 0; BLUE = 1; }
//! outer.proto  demo        enum Shade { UNKNOWN = 0; BLUE = 2; }
//! mid.proto    demo.cart   import public "near.proto";
//! dep.proto    demo.cart   import public "mid.proto";
//! case.proto   demo.cart   import "dep.proto"; import "outer.proto";
//!                          message Ask {
//!                            Shade tone = 1;
//!                            repeated Shade tones = 2;
//!                            map<string, Shade> named = 3;
//!                          }
//! ```
//!
//! Public imports are transitive and the innermost scope wins, so `Shade` in `case.proto` is
//! `demo.cart.Shade` and `BLUE` is 1.
//!
//! The spelling in the set decides how the published prost-reflect 0.16.5 fails here:
//!
//! - `Shade`, a relative name, binds `demo.Shade` with no error. This needs a set that still
//!   holds the relative name.
//! - `.demo.cart.Shade`, which `protoc` writes, is refused, and the whole set with it.
//!
//! `control_` tests hold before and after a fix. `known_limitation_` tests state the correct
//! answer and are ignored, because they fail with that version: three on the wrong enum and
//! one on the refusal. No test requires a wrong binding. To run only those four:
//! `cargo test --locked --offline --test enum_values -- --ignored`. "Enum values behind public
//! imports" in `README.md` has the exact failures; any other failure is a different problem.
//!
//! Nothing is dialed. The values that cross as JSON are in `mod enum_imports` of
//! `src/protojson.rs`, because the conversion is private to the crate.
use grpc_kind_trial::{GrpcBinding, PROTOTYPE_KIND};
use openbindings::{JsonLimits, JsonValue, validate_document};
use prost_reflect::{DescriptorPool, Kind, MethodDescriptor, ReflectMessage as _};
use prost_types::{
    DescriptorProto, EnumDescriptorProto, EnumValueDescriptorProto, FieldDescriptorProto,
    FileDescriptorProto, FileDescriptorSet, MessageOptions, MethodDescriptorProto,
    ServiceDescriptorProto,
    field_descriptor_proto::{Label, Type},
};

// ---------------------------------------------------------------------------
// Expectations, written by hand

const INNER: &str = "demo.cart.Shade { BLUE = 1 }";
const OUTER: &str = "demo.Shade { BLUE = 2 }";

const FIELDS: [&str; 3] = ["tone", "tones", "named"];

// ---------------------------------------------------------------------------
// Fixture

#[derive(Clone, Copy, Debug)]
struct Graph {
    /// The imports of `case.proto`.
    case: &'static [&'static str],
    /// Whether `dep.proto` imports `mid.proto` publicly.
    dep_is_public: bool,
}

const TWO_HOPS: Graph = Graph {
    case: &["dep.proto", "outer.proto"],
    dep_is_public: true,
};
/// [`TWO_HOPS`] and a direct import, which adds nothing new to what is visible.
const DIRECT: Graph = Graph {
    case: &["dep.proto", "outer.proto", "near.proto"],
    dep_is_public: true,
};
/// [`TWO_HOPS`] with a private link, which puts `near.proto` out of sight.
const PRIVATE: Graph = Graph {
    case: &["dep.proto", "outer.proto"],
    dep_is_public: false,
};

fn file(name: &str, package: &str, imports: &[&str]) -> FileDescriptorProto {
    FileDescriptorProto {
        name: Some(name.into()),
        package: Some(package.into()),
        dependency: imports.iter().map(|import| (*import).into()).collect(),
        syntax: Some("proto3".into()),
        ..Default::default()
    }
}

/// `enum Shade { UNKNOWN = 0; BLUE = <blue>; }`
fn shade(blue: i32) -> EnumDescriptorProto {
    let value = |name: &str, number: i32| EnumValueDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        ..Default::default()
    };
    EnumDescriptorProto {
        name: Some("Shade".into()),
        value: vec![value("UNKNOWN", 0), value("BLUE", blue)],
        ..Default::default()
    }
}

fn field(
    name: &str,
    number: i32,
    label: Label,
    r#type: Type,
    type_name: Option<&str>,
) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(label as i32),
        r#type: Some(r#type as i32),
        type_name: type_name.map(Into::into),
        ..Default::default()
    }
}

/// `Ask`, with `spelling` as every reference to the enum. The map is lowered as `protoc` does.
fn ask(spelling: &str) -> DescriptorProto {
    let shade = Some(spelling);
    let entry = Some(".demo.cart.Ask.NamedEntry");
    DescriptorProto {
        name: Some("Ask".into()),
        field: vec![
            field("tone", 1, Label::Optional, Type::Enum, shade),
            field("tones", 2, Label::Repeated, Type::Enum, shade),
            field("named", 3, Label::Repeated, Type::Message, entry),
        ],
        nested_type: vec![DescriptorProto {
            name: Some("NamedEntry".into()),
            field: vec![
                field("key", 1, Label::Optional, Type::String, None),
                field("value", 2, Label::Optional, Type::Enum, shade),
            ],
            options: Some(MessageOptions {
                map_entry: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// The whole set, imports first.
fn set(graph: Graph, spelling: &str) -> FileDescriptorSet {
    let mut near = file("near.proto", "demo.cart", &[]);
    near.enum_type = vec![shade(1)];
    let mut outer = file("outer.proto", "demo", &[]);
    outer.enum_type = vec![shade(2)];
    let mut mid = file("mid.proto", "demo.cart", &["near.proto"]);
    mid.public_dependency = vec![0];
    let mut dep = file("dep.proto", "demo.cart", &["mid.proto"]);
    if graph.dep_is_public {
        dep.public_dependency = vec![0];
    }

    let mut case = file("case.proto", "demo.cart", graph.case);
    case.message_type = vec![
        ask(spelling),
        DescriptorProto {
            name: Some("Reply".into()),
            ..Default::default()
        },
    ];
    case.service = vec![ServiceDescriptorProto {
        name: Some("Shop".into()),
        method: vec![MethodDescriptorProto {
            name: Some("Pick".into()),
            input_type: Some(".demo.cart.Ask".into()),
            output_type: Some(".demo.cart.Reply".into()),
            ..Default::default()
        }],
        ..Default::default()
    }];
    FileDescriptorSet {
        file: vec![near, outer, mid, dep, case],
    }
}

// ---------------------------------------------------------------------------
// The same set through the adapter, and through prost-reflect with no adapter code

/// `demo.cart.Shop/Pick` of a conformant OBI that embeds `set` in canonical JSON.
fn by_adapter(set: &FileDescriptorSet, field: &str) -> Result<String, String> {
    let content =
        JsonValue::from_native_with_limits(&set.transcode_to_dynamic(), JsonLimits::default())
            .expect("a descriptor set has a JSON value");
    let content = content.text();
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"pick":{{}}}},"sources":{{"rpc":{{"kind":"{PROTOTYPE_KIND}","data":{{"location":"grpc://127.0.0.1:9","content":{content}}}}}}},"bindings":{{"pick":{{"operation":"pick","source":"rpc","data":{{"selector":"demo.cart.Shop/Pick"}}}}}}}}"#
    );
    let document = validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI");
    let binding = GrpcBinding::resolve(&document.binding("pick").expect("binding key"))
        .map_err(|error| error.to_string())?;
    Ok(bound(binding.method(), field))
}

fn by_library(set: &FileDescriptorSet, field: &str) -> Result<String, String> {
    let pool =
        DescriptorPool::from_file_descriptor_set(set.clone()).map_err(|error| error.to_string())?;
    let shop = pool.get_service_by_name("demo.cart.Shop").expect("Shop");
    let pick = shop.methods().next().expect("Pick");
    Ok(bound(&pick, field))
}

/// The enum `Ask.<field>` holds, as [`INNER`] and [`OUTER`] spell it.
fn bound(pick: &MethodDescriptor, field: &str) -> String {
    let field = pick.input().get_field_by_name(field).expect("a field");
    let kind = match field.kind() {
        Kind::Message(entry) if field.is_map() => entry.map_entry_value_field().kind(),
        kind => kind,
    };
    let Kind::Enum(shade) = kind else {
        panic!("{} holds no enum", field.full_name());
    };
    let blue = shade
        .values()
        .find(|value| value.name() == "BLUE")
        .expect("BLUE")
        .number();
    format!("{} {{ BLUE = {blue} }}", shade.full_name())
}

/// One assertion over both, so a failure shows whether the library alone does the same.
#[track_caller]
fn assert_binds(graph: Graph, spelling: &str, field: &str, expected: &str) {
    let set = set(graph, spelling);
    let expected: Result<_, String> = Ok(expected.to_owned());
    assert_eq!(
        [
            ("adapter", by_adapter(&set, field)),
            ("prost-reflect alone", by_library(&set, field)),
        ],
        [
            ("adapter", expected.clone()),
            ("prost-reflect alone", expected),
        ],
        "Ask.{field} as {spelling} through {graph:?}"
    );
}

// ---------------------------------------------------------------------------
// Controls

/// `DIRECT` sees exactly the files `TWO_HOPS` sees, so the answer must be the same there.
#[test]
fn control_a_direct_import_binds_the_inner_enum() {
    for spelling in ["Shade", ".demo.cart.Shade"] {
        for field in FIELDS {
            assert_binds(DIRECT, spelling, field, INNER);
        }
    }
}

/// `near.proto` is out of sight here, so the outer enum is the correct answer. Guards a fix
/// that follows private imports.
#[test]
fn control_a_private_import_hides_the_inner_enum() {
    for field in FIELDS {
        assert_binds(PRIVATE, "Shade", field, OUTER);
    }
}

// ---------------------------------------------------------------------------
// Two public hops: the correct answers, which prost-reflect 0.16.5 does not give

#[test]
#[ignore = "known limitation: prost-reflect 0.16.5 misses the second public import and binds demo.Shade"]
fn known_limitation_two_public_hops_singular_binds_the_inner_enum() {
    assert_binds(TWO_HOPS, "Shade", "tone", INNER);
}

#[test]
#[ignore = "known limitation: prost-reflect 0.16.5 misses the second public import and binds demo.Shade"]
fn known_limitation_two_public_hops_repeated_binds_the_inner_enum() {
    assert_binds(TWO_HOPS, "Shade", "tones", INNER);
}

#[test]
#[ignore = "known limitation: prost-reflect 0.16.5 misses the second public import and binds demo.Shade"]
fn known_limitation_two_public_hops_map_binds_the_inner_enum() {
    assert_binds(TWO_HOPS, "Shade", "named", INNER);
}

/// The spelling `protoc` writes. It cannot reach the outer enum, so the failure with 0.16.5 is
/// a refusal of this valid set and not a wrong value. All three fields use the spelling, so the
/// refusal is not specific to `tone`, the only field asserted here.
#[test]
#[ignore = "known limitation: prost-reflect 0.16.5 misses the second public import and refuses the set"]
fn known_limitation_two_public_hops_fully_qualified_binds_the_inner_enum() {
    assert_binds(TWO_HOPS, ".demo.cart.Shade", "tone", INNER);
}
