//! One mapping under three synthetic envelopes. No peer, socket or HTTP library is
//! involved; expected envelope bytes are written out by hand.
use openbindings::JsonValue;
use prost_reflect::{DescriptorPool, ReflectMessage as _, Value};
use protobuf_shared_trial::{
    Carried, CorrespondError, Side, Undeclared, correspond,
    framing::{FrameError, connect, grpc, grpc_web},
};

mod native {
    include!(concat!(env!("OUT_DIR"), "/local.shared.rs"));
}
use native::{Query, Reading};

const EXCHANGE: &str = "local.shared.Readings/Exchange";
const WATCH: &str = "local.shared.Readings/Watch";
/// Above 2^53: the first integer binary64 cannot hold.
const INEXACT_IN_BINARY64: i64 = 9_007_199_254_740_993;

fn pool() -> DescriptorPool {
    DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"), "/shared.fds")).as_slice())
        .unwrap()
}

fn sample() -> Reading {
    Reading {
        signed: i64::MIN,
        unsigned: u64::MAX,
        raw: vec![0x00, 0xff, 0xfe],
        maybe_signed: Some(0),
        maybe_raw: None,
        nested: Some(Box::new(Reading {
            signed: INEXACT_IN_BINARY64,
            maybe_raw: Some(Vec::new()),
            ..Reading::default()
        })),
        by_name: [(
            "max".to_owned(),
            Reading {
                signed: i64::MAX,
                ..Reading::default()
            },
        )]
        .into(),
    }
}

// The shared mapping.

#[test]
fn integers_and_bytes_are_exact_in_both_directions() {
    let pool = pool();
    let native = sample();
    let sent = correspond(&pool, EXCHANGE, Side::Request, Carried::Native(&native)).unwrap();
    assert_eq!(sent.native, native);
    assert!(sent.undeclared.is_empty());
    let field = |name: &str| sent.message.get_field_by_name(name).unwrap().into_owned();
    assert_eq!(field("signed"), Value::I64(i64::MIN));
    assert_eq!(field("unsigned"), Value::U64(u64::MAX));
    assert_eq!(field("raw"), Value::Bytes(native.raw.clone().into()));

    let received = correspond::<Reading>(
        &pool,
        EXCHANGE,
        Side::Response,
        Carried::Binary(&sent.payload),
    )
    .unwrap();
    assert_eq!(received.native, native);
    assert_eq!(received.message, sent.message);
}

#[test]
fn absent_and_explicit_default_stay_distinct() {
    let pool = pool();
    let absent = Reading::default();
    let explicit = Reading {
        maybe_signed: Some(0),
        maybe_raw: Some(Vec::new()),
        ..Reading::default()
    };
    for (native, payload, present) in [
        (absent, Vec::<u8>::new(), false),
        (explicit, vec![0x20, 0x00, 0x2a, 0x00], true),
    ] {
        let mapped = correspond(&pool, EXCHANGE, Side::Request, Carried::Native(&native)).unwrap();
        assert_eq!(mapped.payload, payload);
        assert_eq!(mapped.native, native);
        assert_eq!(mapped.message.has_field_by_name("maybe_signed"), present);
        assert_eq!(mapped.message.has_field_by_name("maybe_raw"), present);
        // No presence to report: a proto3 implicit field at its default is unset.
        assert!(!mapped.message.has_field_by_name("signed"));
    }
}

#[test]
fn selectors_match_byte_exactly() {
    let pool = pool();
    let resolve = |selector| {
        correspond::<Reading>(&pool, selector, Side::Request, Carried::Binary(&[])).unwrap_err()
    };
    for malformed in [
        "",
        "local.shared.Readings",
        "local.shared.Readings/",
        "/local.shared.Readings/Exchange",
        "local.shared.Readings/Exchange/",
    ] {
        assert!(
            matches!(resolve(malformed), CorrespondError::Selector(_)),
            "{malformed:?}"
        );
    }
    for unknown in [
        ".local.shared.Readings/Exchange",
        "local.shared.readings/Exchange",
        "local.shared.Readings/exchange",
        "Readings/Exchange",
        "local.shared.Readings/Missing",
    ] {
        assert!(
            matches!(resolve(unknown), CorrespondError::UnknownSelector(_)),
            "{unknown:?}"
        );
    }
}

#[test]
fn the_side_selects_the_message_type() {
    let pool = pool();
    let query = Query {
        name: "a".to_owned(),
    };
    let mapped = correspond(&pool, WATCH, Side::Request, Carried::Native(&query)).unwrap();
    assert_eq!(
        mapped.message.descriptor().full_name(),
        "local.shared.Query"
    );
    assert!(mapped.method.is_server_streaming());

    // Field 1 is a string in Query and an int64 in Reading.
    let wrong = correspond(&pool, WATCH, Side::Response, Carried::Native(&query));
    assert!(matches!(wrong, Err(CorrespondError::Message(_))));
    let wrong = correspond::<Query>(&pool, WATCH, Side::Response, Carried::Binary(&[0x08, 0x01]));
    assert!(matches!(wrong, Err(CorrespondError::Native(_))));
}

#[test]
fn undeclared_fields_are_reported_where_they_can_be_seen() {
    let pool = pool();
    let undeclared = |binary: &[u8]| {
        correspond::<Reading>(&pool, EXCHANGE, Side::Response, Carried::Binary(binary))
            .unwrap()
            .undeclared
    };
    let at = |within: &str| {
        vec![Undeclared {
            within: within.to_owned(),
            number: 15,
        }]
    };
    // Field 15 (varint 7) at the root, in `nested`, and in a `by_name` value.
    assert_eq!(undeclared(&[0x78, 7]), at(""));
    assert_eq!(undeclared(&[0x32, 2, 0x78, 7]), at("nested"));
    let in_value = [0x3a, 7, 0x0a, 1, b'k', 0x12, 2, 0x78, 7];
    assert_eq!(undeclared(&in_value), at("by_name"));
    // Limit: prost-reflect 0.16.5 discards one in the map entry itself.
    let in_entry = [0x3a, 7, 0x0a, 1, b'k', 0x12, 0, 0x78, 7];
    assert!(undeclared(&in_entry).is_empty());
}

#[test]
fn a_native_type_older_than_the_descriptor_loses_what_the_message_keeps() {
    #[derive(Clone, PartialEq, prost::Message)]
    struct Older {
        #[prost(int64, tag = "1")]
        signed: i64,
    }
    let pool = pool();
    let binary = [0x08, 1, 0x10, 2];
    let mapped =
        correspond::<Older>(&pool, EXCHANGE, Side::Response, Carried::Binary(&binary)).unwrap();
    assert_eq!(mapped.native, Older { signed: 1 });
    assert_eq!(mapped.payload, binary);
    assert!(mapped.undeclared.is_empty());
}

/// One way only: the SDK value is printed from the message, never parsed back.
#[test]
fn the_sdk_reads_the_message_without_json_text() {
    let native = Reading {
        nested: None,
        ..sample()
    };
    let mapped = correspond(&pool(), EXCHANGE, Side::Response, Carried::Native(&native)).unwrap();
    let value = JsonValue::from_native(&mapped.message).unwrap();
    let text = |name: &str| value.get(name).and_then(|member| member.as_str());
    assert_eq!(text("signed").as_deref(), Some("-9223372036854775808"));
    assert_eq!(text("unsigned").as_deref(), Some("18446744073709551615"));
    assert_eq!(text("raw").as_deref(), Some("AP/+"));
    assert_eq!(text("maybeSigned").as_deref(), Some("0"));
    assert!(value.get("maybeRaw").is_none());
}

// The synthetic envelopes.

const MESSAGE: &[u8] = &[0x08, 0x01];
const FRAMED: &[u8] = &[0, 0, 0, 0, 2, 0x08, 0x01];

#[test]
fn synthetic_envelopes_have_the_documented_bytes() {
    assert_eq!(grpc::frame(&[MESSAGE]), FRAMED);
    assert_eq!(
        grpc_web::frame_response(&[MESSAGE], 0),
        [FRAMED, &[0x80, 0, 0, 0, 15], b"grpc-status:0\r\n"].concat()
    );
    assert_eq!(
        connect::frame_response(&[MESSAGE], b"{}"),
        [FRAMED, &[0x02, 0, 0, 0, 2], b"{}"].concat()
    );
    assert_eq!(connect::unary(200, MESSAGE), Ok(MESSAGE));
}

#[test]
fn one_payload_maps_identically_out_of_every_synthetic_envelope() {
    let pool = pool();
    let native = sample();
    let sent = correspond(&pool, EXCHANGE, Side::Response, Carried::Native(&native)).unwrap();
    let payload = sent.payload.as_slice();

    let grpc_body = grpc::frame(&[payload]);
    let web_body = grpc_web::frame_response(&[payload], 0);
    let stream_body = connect::frame_response(&[payload], b"{}");
    for (envelope, opened) in [
        ("gRPC", grpc::unframe(&grpc_body).unwrap()),
        ("gRPC-Web", grpc_web::unframe_response(&web_body).unwrap().0),
        ("Connect unary", vec![connect::unary(200, payload).unwrap()]),
        (
            "Connect streaming",
            connect::unframe_response(&stream_body).unwrap().0,
        ),
    ] {
        assert_eq!(opened, [payload], "{envelope}");
        let received =
            correspond::<Reading>(&pool, EXCHANGE, Side::Response, Carried::Binary(opened[0]))
                .unwrap();
        assert_eq!(received.native, native, "{envelope}");
    }
}

#[test]
fn each_protocol_puts_its_failure_somewhere_else() {
    // gRPC: outside the body, which alone looks like success.
    assert_eq!(grpc::unframe(FRAMED), Ok(vec![MESSAGE]));
    assert_eq!(grpc::status([("grpc-status", "5")]), Ok(5));
    // gRPC-Web: in the body's trailer frame.
    let body = grpc_web::frame_response(&[MESSAGE], 5);
    assert_eq!(grpc_web::unframe_response(&body), Ok((vec![MESSAGE], 5)));
    // Connect unary: the HTTP status, with a JSON body that is not a message.
    let error = br#"{"code":"not_found"}"#;
    assert_eq!(connect::unary(404, error), Err(&error[..]));
    // Connect streaming: a JSON member in the final frame, under HTTP 200.
    let body = connect::frame_response(&[MESSAGE], br#"{"error":{"code":"not_found"}}"#);
    let (payloads, end) = connect::unframe_response(&body).unwrap();
    assert_eq!(payloads, [MESSAGE]);
    assert!(JsonValue::parse(end).unwrap().get("error").is_some());
}

#[test]
fn malformed_envelopes_are_framing_errors() {
    assert_eq!(grpc::unframe(&FRAMED[..3]), Err(FrameError::Truncated));
    assert_eq!(grpc::unframe(&FRAMED[..6]), Err(FrameError::Truncated));
    assert_eq!(grpc::unframe(&[1, 0, 0, 0, 0]), Err(FrameError::Compressed));
    assert_eq!(grpc::status([]), Err(FrameError::Status));
    assert_eq!(
        grpc::status([("grpc-status", "+5")]),
        Err(FrameError::Status)
    );

    // Each protocol's final frame is undefined in the others.
    let web = [0x80, 0, 0, 0, 0];
    let connect_end = [0x02, 0, 0, 0, 0];
    assert_eq!(grpc::unframe(&web), Err(FrameError::Flag(0x80)));
    assert_eq!(connect::unframe_response(&web), Err(FrameError::Flag(0x80)));
    assert_eq!(grpc::unframe(&connect_end), Err(FrameError::Flag(0x02)));
    assert_eq!(
        grpc_web::unframe_response(&connect_end),
        Err(FrameError::Flag(0x02))
    );

    assert_eq!(
        grpc_web::unframe_response(FRAMED),
        Err(FrameError::MissingEnd)
    );
    assert_eq!(
        connect::unframe_response(FRAMED),
        Err(FrameError::MissingEnd)
    );
    assert_eq!(grpc_web::unframe_response(&web), Err(FrameError::Status));
    let late = [&connect::frame_response(&[], b"{}")[..], FRAMED].concat();
    assert_eq!(connect::unframe_response(&late), Err(FrameError::AfterEnd));
}

#[test]
fn a_malformed_message_in_a_sound_envelope_is_a_mapping_error() {
    // Field 1, then no varint.
    let body = grpc::frame(&[&[0x08][..]]);
    let payloads = grpc::unframe(&body).unwrap();
    let mapped = correspond::<Reading>(
        &pool(),
        EXCHANGE,
        Side::Response,
        Carried::Binary(payloads[0]),
    );
    assert!(matches!(mapped, Err(CorrespondError::Message(_))));
}
