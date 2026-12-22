//! Synthetic envelopes, not peers. Each module lays out or reads the body bytes its
//! protocol defines, over opaque payloads held in memory. No HTTP is spoken, so nothing
//! here is evidence about a real gRPC, gRPC-Web or Connect implementation.
//!
//! The three protocols share only the five-byte prefix handled in this file. What ends a
//! response, and where its outcome is, belongs to each module.

pub mod connect;
pub mod grpc;
pub mod grpc_web;

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The body stops inside a prefix or a payload.
    Truncated,
    /// The compressed bit is set. Valid in all three protocols; not covered here.
    Compressed,
    /// A flag this protocol does not define at this point.
    Flag(u8),
    /// The body has no final frame where the protocol requires one.
    MissingEnd,
    /// Bytes follow the final frame.
    AfterEnd,
    /// `grpc-status` is absent or malformed.
    Status,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated frame"),
            Self::Compressed => f.write_str("compressed frame, which this trial does not cover"),
            Self::Flag(flags) => write!(f, "undefined frame flags {flags:#04x}"),
            Self::MissingEnd => f.write_str("no final frame"),
            Self::AfterEnd => f.write_str("bytes after the final frame"),
            Self::Status => f.write_str("absent or malformed grpc-status"),
        }
    }
}

impl std::error::Error for FrameError {}

const COMPRESSED: u8 = 0x01;

fn push(body: &mut Vec<u8>, flags: u8, payload: &[u8]) {
    let len = u32::try_from(payload.len()).expect("a synthetic payload fits the prefix");
    body.push(flags);
    body.extend_from_slice(&len.to_be_bytes());
    body.extend_from_slice(payload);
}

/// Message payloads in order, then the payload of the final frame, if any.
type Opened<'a> = (Vec<&'a [u8]>, Option<&'a [u8]>);

/// Split `body` into its frames. Only a frame flagged `end` is final.
fn open(mut body: &[u8], end: Option<u8>) -> Result<Opened<'_>, FrameError> {
    let mut payloads = Vec::new();
    while !body.is_empty() {
        let (&[flags, a, b, c, d], rest) =
            body.split_first_chunk::<5>().ok_or(FrameError::Truncated)?;
        let len = u32::from_be_bytes([a, b, c, d]) as usize;
        let (payload, rest) = rest.split_at_checked(len).ok_or(FrameError::Truncated)?;
        if flags & !(COMPRESSED | end.unwrap_or(0)) != 0 {
            return Err(FrameError::Flag(flags));
        }
        if flags & COMPRESSED != 0 {
            return Err(FrameError::Compressed);
        }
        if flags != 0 {
            return if rest.is_empty() {
                Ok((payloads, Some(payload)))
            } else {
                Err(FrameError::AfterEnd)
            };
        }
        payloads.push(payload);
        body = rest;
    }
    Ok((payloads, None))
}
