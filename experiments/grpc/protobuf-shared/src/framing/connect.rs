//! Synthetic Connect. Unary has no frame at all; streaming ends with a JSON frame.
//!
//! With protobuf binary payloads this is evidence about the Connect *protocol* only.
//! The current `openbindings.connect` candidate covers the JSON codec and excludes the
//! binary one.
use super::{FrameError, grpc, open, push};

const END_STREAM: u8 = 0x02;

/// A unary response: the bare message at HTTP 200, otherwise the JSON error body.
pub fn unary(http_status: u16, body: &[u8]) -> Result<&[u8], &[u8]> {
    if http_status == 200 {
        Ok(body)
    } else {
        Err(body)
    }
}

/// A streaming response body. `end` is the end-of-stream JSON.
pub fn frame_response(payloads: &[&[u8]], end: &[u8]) -> Vec<u8> {
    let mut body = grpc::frame(payloads);
    push(&mut body, END_STREAM, end);
    body
}

/// The message payloads and the end-of-stream JSON. The caller reads its `error`
/// member: this crate parses no JSON.
pub fn unframe_response(body: &[u8]) -> Result<(Vec<&[u8]>, &[u8]), FrameError> {
    let (payloads, end) = open(body, Some(END_STREAM))?;
    Ok((payloads, end.ok_or(FrameError::MissingEnd)?))
}
