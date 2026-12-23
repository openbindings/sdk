//! The two-public-hop enum case of `enum_values.rs`, over a set that `protoc` wrote.
//!
//! `fixtures/public_enum/` holds the five `.proto` files and `compiled.hex`, a hex dump of the
//! 523 bytes that libprotoc 33.4 wrote for them. The dump is compiled in, so these tests never
//! run `protoc`. "Enum values behind public imports" in `README.md` has the commands to run
//! these tests and to regenerate the dump.
//!
//! `Shade` in `case.proto` is `demo.cart.Shade` (`BLUE = 1`), reached through `dep.proto` and
//! `mid.proto`. `demo.Shade` (`BLUE = 2`) is also visible, and is the wrong answer.
//!
//! `protoc` writes `.demo.cart.Shade`, which cannot fall back to the outer enum. Published
//! prost-reflect 0.16.5 misses the second public import, so it refuses this whole valid set. The
//! silent binding to `demo.Shade` needs a relative name, which only the hand-written sets in
//! `enum_values.rs` have.
//!
//! The `control_` tests hold before and after a fix. The `known_limitation_` test states the
//! correct answer and is ignored, because it fails with that version, with `Err` on both routes.
//! An `Ok` holding `demo.Shade` or a wire with 2 would be a silently wrong value. That fails the
//! second control too, so the two kinds of failure cannot be confused.
//!
//! Nothing is dialed. The adapter route ends at the method it binds; prost-reflect encodes the
//! values, so the adapter's own JSON conversion is not exercised here.
use std::collections::HashMap;

use grpc_kind_trial::{GrpcBinding, PROTOTYPE_KIND, ResolveError};
use openbindings::{JsonLimits, JsonValue, validate_document};
use prost::Message as _;
use prost_reflect::{
    DescriptorPool, DynamicMessage, Kind, MapKey, MethodDescriptor, ReflectMessage as _, Value,
};
use prost_types::{DescriptorProto, EnumDescriptorProto, FileDescriptorProto, FileDescriptorSet};

/// `od -An -v -tx1` of the file `protoc` wrote.
const COMPILED: &str = include_str!("fixtures/public_enum/compiled.hex");

/// What one field of `Ask` binds to, and the bytes of an `Ask` holding only `BLUE` there.
#[derive(Clone, Debug, PartialEq)]
struct Crossing {
    field: &'static str,
    shade: String,
    wire: Vec<u8>,
}

/// `Err` is a refusal of the set, with the library's reason.
type Outcome = Result<Vec<Crossing>, String>;

/// The correct answers. The wires are written by hand from the schema.
fn correct() -> Vec<Crossing> {
    let crossing = |field, wire: &[u8]| Crossing {
        field,
        shade: "demo.cart.Shade".into(),
        wire: wire.into(),
    };
    vec![
        crossing("tone", &[0x08, 1]),
        crossing("tones", &[0x12, 1, 1]),
        crossing("named", &[0x1a, 5, 0x0a, 1, b'k', 0x10, 1]),
    ]
}

fn compiled() -> Vec<u8> {
    COMPILED
        .split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("a hex byte"))
        .collect()
}

fn typed(bytes: &[u8]) -> FileDescriptorSet {
    FileDescriptorSet::decode(bytes).expect("protoc wrote a FileDescriptorSet")
}

// ---------------------------------------------------------------------------
// Both routes

/// The set in canonical JSON inside a conformant OBI, bound by the adapter.
fn by_adapter(bytes: &[u8]) -> Outcome {
    let content = JsonValue::from_native_with_limits(
        &typed(bytes).transcode_to_dynamic(),
        JsonLimits::default(),
    )
    .expect("a descriptor set has a JSON value");
    let content = content.text();
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"pick":{{}}}},"sources":{{"rpc":{{"kind":"{PROTOTYPE_KIND}","data":{{"location":"grpc://127.0.0.1:9","content":{content}}}}}}},"bindings":{{"pick":{{"operation":"pick","source":"rpc","data":{{"selector":"demo.cart.Shop/Pick"}}}}}}}}"#
    );
    let document = validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI");
    match GrpcBinding::resolve(&document.binding("pick").expect("binding key")) {
        Ok(binding) => Ok(crossings(binding.method())),
        Err(ResolveError::Descriptor(why)) => Err(why),
        Err(other) => panic!("refused for something other than the set: {other}"),
    }
}

/// The file's own bytes, given to prost-reflect with no adapter code.
fn by_library(bytes: &[u8]) -> Outcome {
    let pool = DescriptorPool::decode(bytes).map_err(|error| error.to_string())?;
    let shop = pool.get_service_by_name("demo.cart.Shop").expect("Shop");
    let pick = shop.methods().next().expect("Pick");
    Ok(crossings(&pick))
}

fn crossings(pick: &MethodDescriptor) -> Vec<Crossing> {
    ["tone", "tones", "named"]
        .map(|name| crossing(pick, name))
        .into()
}

/// `BLUE` is looked up by name in whichever enum was bound, so a wrong enum gives wrong bytes.
fn crossing(pick: &MethodDescriptor, name: &'static str) -> Crossing {
    let field = pick.input().get_field_by_name(name).expect("a field");
    let kind = match field.kind() {
        Kind::Message(entry) if field.is_map() => entry.map_entry_value_field().kind(),
        kind => kind,
    };
    let Kind::Enum(shade) = kind else {
        panic!("{} holds no enum", field.full_name());
    };
    let blue = shade.get_value_by_name("BLUE").expect("BLUE").number();
    let blue = Value::EnumNumber(blue);
    let value = if field.is_map() {
        Value::Map(HashMap::from([(MapKey::String("k".into()), blue)]))
    } else if field.is_list() {
        Value::List(vec![blue])
    } else {
        blue
    };
    let mut ask = DynamicMessage::new(pick.input());
    ask.set_field(&field, value);
    Crossing {
        field: name,
        shade: shade.full_name().into(),
        wire: ask.encode_to_vec(),
    }
}

// ---------------------------------------------------------------------------
// Controls: these hold whether or not public imports are followed

/// What `protoc` wrote, read with prost-types only: every import is present, and each reference
/// to the enum is fully qualified.
#[test]
fn control_protoc_wrote_the_whole_graph_with_qualified_names() {
    let bytes = compiled();
    assert_eq!(bytes.len(), 523, "not the whole file protoc wrote");
    let set = typed(&bytes);
    assert_eq!(
        set.encoded_len(),
        bytes.len(),
        "the typed set the adapter route starts from lost something"
    );

    let mut graph: Vec<_> = set
        .file
        .iter()
        .map(|file| {
            format!(
                "{} package={} imports={:?} public={:?}",
                file.name(),
                file.package(),
                file.dependency,
                file.public_dependency
            )
        })
        .collect();
    graph.sort();
    assert_eq!(
        graph,
        [
            r#"case.proto package=demo.cart imports=["dep.proto", "outer.proto"] public=[]"#,
            r#"dep.proto package= imports=["mid.proto"] public=[0]"#,
            r#"mid.proto package= imports=["near.proto"] public=[0]"#,
            r#"near.proto package=demo.cart imports=[] public=[]"#,
            r#"outer.proto package=demo imports=[] public=[]"#,
        ]
    );

    let file = |name: &str| -> &FileDescriptorProto {
        let mut files = set.file.iter();
        files.find(|file| file.name() == name).expect(name)
    };
    let values = |shade: &EnumDescriptorProto| -> Vec<String> {
        let value = shade.value.iter();
        value
            .map(|value| format!("{}.{} = {}", shade.name(), value.name(), value.number()))
            .collect()
    };
    let near = &file("near.proto").enum_type;
    let outer = &file("outer.proto").enum_type;
    assert_eq!((near.len(), outer.len()), (1, 1));
    assert_eq!(values(&near[0]), ["Shade.UNKNOWN = 0", "Shade.BLUE = 1"]);
    assert_eq!(values(&outer[0]), ["Shade.UNKNOWN = 0", "Shade.BLUE = 2"]);

    let fields = |message: &DescriptorProto| -> Vec<String> {
        let field = message.field.iter();
        field
            .map(|field| {
                let kind = field.r#type();
                format!("{} {kind:?} {}", field.name(), field.type_name())
            })
            .collect()
    };
    let ask = &file("case.proto").message_type[0];
    assert_eq!(ask.name(), "Ask");
    assert_eq!(
        fields(ask),
        [
            "tone Enum .demo.cart.Shade",
            "tones Enum .demo.cart.Shade",
            "named Message .demo.cart.Ask.NamedEntry",
        ]
    );
    assert_eq!(ask.nested_type.len(), 1);
    assert_eq!(
        fields(&ask.nested_type[0]),
        ["key String ", "value Enum .demo.cart.Shade"]
    );
}

/// Either every value is right, or the set is refused over the inner enum's name. Passing here
/// does not mean the set binds.
#[test]
fn control_the_routes_agree_and_no_value_is_silently_wrong() {
    let bytes = compiled();
    let library = by_library(&bytes);
    assert_eq!(by_adapter(&bytes), library, "adapter, then prost-reflect");
    match library {
        Ok(crossings) => assert_eq!(crossings, correct(), "SILENTLY WRONG"),
        Err(why) => assert!(
            why.contains("'demo.cart.Shade'"),
            "refused for another reason: {why}"
        ),
    }
}

// ---------------------------------------------------------------------------
// The correct answer, which prost-reflect 0.16.5 does not give

#[test]
#[ignore = "known limitation: prost-reflect 0.16.5 misses the second public import and refuses the set"]
fn known_limitation_two_public_hops_compiled_set_binds_the_inner_enum() {
    let bytes = compiled();
    assert_eq!(
        [
            ("adapter", by_adapter(&bytes)),
            ("prost-reflect alone", by_library(&bytes)),
        ],
        [
            ("adapter", Ok(correct())),
            ("prost-reflect alone", Ok(correct())),
        ],
        "Err is a refusal of the set; Ok with other values is silently wrong"
    );
}
