//! Synthetic native gRPC: message frames only, with the outcome outside the body in
//! HTTP/2 trailers.
use super::{FrameError, open, push};

/// A request or response body. gRPC-Web and Connect streaming *request* bodies have the
/// same bytes.
pub fn frame(payloads: &[&[u8]]) -> Vec<u8> {
    let mut body = Vec::new();
    for payload in payloads {
        push(&mut body, 0, payload);
    }
    body
}

pub fn unframe(body: &[u8]) -> Result<Vec<&[u8]>, FrameError> {
    open(body, None).map(|(payloads, _)| payloads)
}

/// The `grpc-status` code from trailers the caller holds apart from the body.
pub fn status<'a>(
    trailers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<u32, FrameError> {
    trailers
        .into_iter()
        .find(|(name, _)| *name == "grpc-status")
        .map(|(_, code)| code)
        .filter(|code| code.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|code| code.parse().ok())
        .ok_or(FrameError::Status)
}
