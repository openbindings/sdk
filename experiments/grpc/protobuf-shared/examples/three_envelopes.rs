//! Offline: maps one native value once, then prints it inside each synthetic envelope
//! and maps it back. Nothing is sent and no peer is involved.
use prost_reflect::DescriptorPool;
use protobuf_shared_trial::{
    Carried, Side, correspond,
    framing::{connect, grpc, grpc_web},
};

#[allow(dead_code)]
mod native {
    include!(concat!(env!("OUT_DIR"), "/local.shared.rs"));
}

const SELECTOR: &str = "local.shared.Readings/Exchange";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pool =
        DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"), "/shared.fds")).as_slice())?;
    let native = native::Reading {
        signed: i64::MAX,
        raw: vec![0x00, 0xff],
        maybe_signed: Some(0),
        ..Default::default()
    };
    let sent = correspond(&pool, SELECTOR, Side::Response, Carried::Native(&native))?;
    let payload = sent.payload.as_slice();
    println!("payload            {payload:02x?}");

    let grpc_body = grpc::frame(&[payload]);
    let web_body = grpc_web::frame_response(&[payload], 0);
    let stream_body = connect::frame_response(&[payload], b"{}");
    for (envelope, body, opened) in [
        ("gRPC", &grpc_body[..], grpc::unframe(&grpc_body)?),
        (
            "gRPC-Web",
            &web_body[..],
            grpc_web::unframe_response(&web_body)?.0,
        ),
        ("Connect unary", payload, vec![payload]),
        (
            "Connect streaming",
            &stream_body[..],
            connect::unframe_response(&stream_body)?.0,
        ),
    ] {
        println!("{envelope:<18} {body:02x?}");
        for payload in opened {
            let received = correspond::<native::Reading>(
                &pool,
                SELECTOR,
                Side::Response,
                Carried::Binary(payload),
            )?;
            assert_eq!(received.native, native);
        }
    }
    println!("every synthetic envelope mapped back to the same native value");
    Ok(())
}
