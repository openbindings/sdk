//! Relative type names behind public imports. `RELATIVE-NAMES.md` has the rule, the known
//! limitation and how to reproduce it.
//!
//! `case.proto` (package `shop.cart`) writes one name twice: as the type of `Ask.thing` and
//! as the input of `Probe/Take`. Two messages can answer to `Thing`: `shop.cart.Thing`
//! (`far.proto`, the inner scope) and `shop.Thing` (`outer.proto`, the outer one).
//!
//! Prefixes: `control_` holds before and after a fix; `known_limitation_` states the correct
//! answer, fails today and is ignored. No test requires a wrong binding. Nothing is dialed.
use grpc_kind_trial::{GrpcBinding, ResolveError};
use openbindings::{JsonLimits, JsonValue, validate_document};
use prost::Message as _;
use prost_reflect::{
    DescriptorPool, DynamicMessage, MessageDescriptor, MethodDescriptor, ReflectMessage as _, Value,
};
use prost_types::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    MethodDescriptorProto, ServiceDescriptorProto,
    field_descriptor_proto::{Label, Type},
};

// ---------------------------------------------------------------------------
// Expectations, written by hand: the type bound, then the request's bytes in hex.
// A key is `number << 3 | 2`: `note = 1` is 0a, `note = 2` and `thing = 2` are 12.

/// `shop.cart.Thing { note = 1 }`
const INNER: [&str; 2] = [
    // Call: Ask { thing: { note: "a" } }
    "shop.cart.Thing [12, 03, 0a, 01, 61]",
    // Take: Thing { note: "a" }
    "shop.cart.Thing [0a, 01, 61]",
];
/// `shop.Thing { note = 2 }`
const OUTER: [&str; 2] = [
    // Call: Ask { thing: { note: "a" } }
    "shop.Thing [12, 03, 12, 01, 61]",
    // Take: Thing { note: "a" }
    "shop.Thing [12, 01, 61]",
];

// ---------------------------------------------------------------------------
// Fixture

/// Files between `far.proto` and `case.proto`, imports first, `case.proto` last. `+` marks a
/// public import.
type Route = &'static [(&'static str, &'static [&'static str])];

const TWO_HOPS: Route = &[
    ("mid.proto", &["+far.proto"]),
    ("dep.proto", &["+mid.proto"]),
    ("case.proto", &["outer.proto", "dep.proto"]),
];
/// [`TWO_HOPS`] and a direct import, which adds nothing new to what is visible.
const DIRECT: Route = &[
    ("mid.proto", &["+far.proto"]),
    ("dep.proto", &["+mid.proto"]),
    ("case.proto", &["outer.proto", "dep.proto", "far.proto"]),
];
/// [`TWO_HOPS`] and a second public path to `mid.proto`, which adds nothing either.
const DIAMOND: Route = &[
    ("mid.proto", &["+far.proto"]),
    ("dep.proto", &["+mid.proto"]),
    ("dep2.proto", &["+mid.proto"]),
    ("case.proto", &["outer.proto", "dep.proto", "dep2.proto"]),
];
/// [`TWO_HOPS`] with `outer.proto` in the set but not imported.
const NO_OUTER: Route = &[
    ("mid.proto", &["+far.proto"]),
    ("dep.proto", &["+mid.proto"]),
    ("case.proto", &["dep.proto"]),
];
const ONE_HOP: Route = &[
    ("dep.proto", &["+far.proto"]),
    ("case.proto", &["outer.proto", "dep.proto"]),
];
const PRIVATE_FIRST: Route = &[
    ("mid.proto", &["+far.proto"]),
    ("dep.proto", &["mid.proto"]),
    ("case.proto", &["outer.proto", "dep.proto"]),
];
const PRIVATE_LAST: Route = &[
    ("mid.proto", &["far.proto"]),
    ("dep.proto", &["+mid.proto"]),
    ("case.proto", &["outer.proto", "dep.proto"]),
];

fn file(name: &str, package: &str, imports: &[&str]) -> FileDescriptorProto {
    let mut file = FileDescriptorProto {
        name: Some(name.into()),
        package: Some(package.into()),
        syntax: Some("proto3".into()),
        ..Default::default()
    };
    for (import, index) in imports.iter().zip(0..) {
        if import.starts_with('+') {
            file.public_dependency.push(index);
        }
        let import = import.trim_start_matches('+');
        file.dependency.push(import.into());
    }
    file
}

fn message(name: &str, field: Vec<FieldDescriptorProto>) -> DescriptorProto {
    DescriptorProto {
        name: Some(name.into()),
        field,
        ..Default::default()
    }
}

/// A `string` field, or a message field when `type_name` is given.
fn field(name: &str, number: i32, type_name: Option<&str>) -> FieldDescriptorProto {
    let kind = type_name.map_or(Type::String, |_| Type::Message);
    FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(Label::Optional as i32),
        r#type: Some(kind as i32),
        type_name: type_name.map(Into::into),
        ..Default::default()
    }
}

/// The whole set, with `name` as both references.
fn set(route: Route, name: &str) -> FileDescriptorSet {
    let mut far = file("far.proto", "shop.cart", &[]);
    far.message_type = vec![message("Thing", vec![field("note", 1, None)])];
    let mut outer = file("outer.proto", "shop", &[]);
    outer.message_type = vec![message("Thing", vec![field("note", 2, None)])];

    let mut files = vec![far, outer];
    for (path, imports) in route {
        files.push(file(path, "shop.cart", imports));
    }
    let case = files.last_mut().expect("case.proto");
    case.message_type = vec![
        message("Ask", vec![field("thing", 2, Some(name))]),
        message("Reply", vec![]),
    ];
    let method = |method: &str, input: &str| MethodDescriptorProto {
        name: Some(method.into()),
        input_type: Some(input.into()),
        output_type: Some(".shop.cart.Reply".into()),
        ..Default::default()
    };
    case.service = vec![ServiceDescriptorProto {
        name: Some("Probe".into()),
        method: vec![method("Call", ".shop.cart.Ask"), method("Take", name)],
        ..Default::default()
    }];
    FileDescriptorSet { file: files }
}

// ---------------------------------------------------------------------------
// The same set through the adapter, and through prost-reflect with no adapter code

/// `shop.cart.Probe/<method>` of a conformant OBI that embeds `set` in canonical JSON.
fn bind(set: &FileDescriptorSet, method: &str) -> Result<GrpcBinding, ResolveError> {
    let content =
        JsonValue::from_native_with_limits(&set.transcode_to_dynamic(), JsonLimits::default())
            .expect("a descriptor set has a JSON value");
    let content = content.text();
    let text = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"probe":{{}}}},"sources":{{"rpc":{{"kind":"local.grpc.ac13","data":{{"location":"grpc://127.0.0.1:9","content":{content}}}}}}},"bindings":{{"probe":{{"operation":"probe","source":"rpc","data":{{"selector":"shop.cart.Probe/{method}"}}}}}}}}"#
    );
    let document = validate_document(text.as_bytes())
        .expect("supported version")
        .conformant()
        .expect("a conformant OBI");
    GrpcBinding::resolve(&document.binding("probe").expect("binding key"))
}

fn by_adapter(set: &FileDescriptorSet) -> Result<[String; 2], ResolveError> {
    let call = bind(set, "Call")?;
    let take = bind(set, "Take")?;
    Ok(requests(call.method(), take.method()))
}

fn by_library(set: &FileDescriptorSet) -> Result<[String; 2], String> {
    let pool =
        DescriptorPool::from_file_descriptor_set(set.clone()).map_err(|error| error.to_string())?;
    let probe = pool.get_service_by_name("shop.cart.Probe").expect("Probe");
    let methods: Vec<_> = probe.methods().collect();
    let [call, take] = methods.as_slice() else {
        panic!("Probe declares Call and Take");
    };
    Ok(requests(call, take))
}

/// Each reference as [`INNER`] and [`OUTER`] spell it.
fn requests(call: &MethodDescriptor, take: &MethodDescriptor) -> [String; 2] {
    let field = call.input().get_field_by_name("thing").expect("thing");
    let thing = field.kind().as_message().expect("a message field").clone();
    let mut ask = DynamicMessage::new(call.input());
    ask.set_field_by_name("thing", Value::Message(noted(thing.clone())));
    let input = take.input();
    [
        format!("{} {:02x?}", thing.full_name(), ask.encode_to_vec()),
        format!(
            "{} {:02x?}",
            input.full_name(),
            noted(input.clone()).encode_to_vec()
        ),
    ]
}

/// `{ note: "a" }`
fn noted(descriptor: MessageDescriptor) -> DynamicMessage {
    let mut message = DynamicMessage::new(descriptor);
    message.set_field_by_name("note", Value::String("a".into()));
    message
}

/// One assertion over both, so a failure shows whether the library alone does the same.
#[track_caller]
fn assert_binds(route: Route, name: &str, expected: [&str; 2]) {
    let set = set(route, name);
    let adapter = by_adapter(&set).map_err(|error| error.to_string());
    let expected: Result<_, String> = Ok(expected.map(String::from));
    assert_eq!(
        [
            ("adapter", adapter),
            ("prost-reflect alone", by_library(&set)),
        ],
        [
            ("adapter", expected.clone()),
            ("prost-reflect alone", expected),
        ],
        "{name} through {route:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests

/// `DIRECT` and `DIAMOND` see exactly the files `TWO_HOPS` sees, so they also show that the
/// fixture's public links are sound.
#[test]
fn control_the_innermost_visible_type_wins() {
    for route in [DIRECT, ONE_HOP, DIAMOND] {
        assert_binds(route, "Thing", INNER);
    }
}

/// `far.proto` is out of sight here, so the outer type is right. Guards a fix that follows
/// private imports.
#[test]
fn control_a_private_import_hides_the_inner_type() {
    for route in [PRIVATE_FIRST, PRIVATE_LAST] {
        assert_binds(route, "Thing", OUTER);
    }
}

#[test]
fn control_a_leading_dot_names_exactly_one_type() {
    assert_binds(DIRECT, ".shop.cart.Thing", INNER);
    assert_binds(TWO_HOPS, ".shop.Thing", OUTER);
}

/// Valid sets that prost-reflect 0.16.5 refuses. Binding the inner type is right and a
/// refusal is safe, so either passes; anything else fails.
#[test]
fn control_two_public_hops_with_no_other_candidate_are_bound_correctly_or_refused() {
    for (route, name) in [
        (TWO_HOPS, ".shop.cart.Thing"),
        (TWO_HOPS, "cart.Thing"),
        (NO_OUTER, "Thing"),
    ] {
        let set = set(route, name);
        match by_adapter(&set) {
            Ok(bound) => assert_eq!(bound, INNER, "{name}"),
            Err(error) => assert!(
                matches!(
                    error,
                    ResolveError::Descriptor(_) | ResolveError::NotCovered(_)
                ),
                "{name}: {error:?}"
            ),
        }
        match by_library(&set) {
            Ok(bound) => assert_eq!(bound, INNER, "{name}"),
            Err(error) => assert!(error.contains("'shop.cart.Thing'"), "{name}: {error}"),
        }
    }
}

/// The correct answer. Today both columns bind `shop.Thing` with no error, so a request
/// carries `note` under the wrong number.
#[test]
#[ignore = "known limitation: prost-reflect 0.16.5 misses the second public import and binds shop.Thing; see RELATIVE-NAMES.md"]
fn known_limitation_two_public_hops_bind_the_inner_type() {
    assert_binds(TWO_HOPS, "Thing", INNER);
}
