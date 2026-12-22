//! Synthetic gRPC-Web, binary form: gRPC message frames, then the trailers as a final
//! frame inside the body. The base64 text form and a status sent in the HTTP headers
//! are not covered.
use super::{FrameError, grpc, open, push};

const TRAILERS: u8 = 0x80;

pub fn frame_response(payloads: &[&[u8]], status: u32) -> Vec<u8> {
    let mut body = grpc::frame(payloads);
    push(
        &mut body,
        TRAILERS,
        format!("grpc-status:{status}\r\n").as_bytes(),
    );
    body
}

/// The message payloads and the `grpc-status` code.
pub fn unframe_response(body: &[u8]) -> Result<(Vec<&[u8]>, u32), FrameError> {
    let (payloads, trailers) = open(body, Some(TRAILERS))?;
    let trailers = std::str::from_utf8(trailers.ok_or(FrameError::MissingEnd)?)
        .map_err(|_| FrameError::Status)?;
    let fields = trailers
        .split_terminator("\r\n")
        .map(|line| {
            line.split_once(':')
                .map(|(name, value)| (name, value.trim()))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(FrameError::Status)?;
    Ok((payloads, grpc::status(fields)?))
}
