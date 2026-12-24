//! The code generated from `proto/stock.proto` for the synthetic test server. The adapter and
//! the bridge have no generated client: they reach every method through the descriptor the OBI
//! carries.
tonic::include_proto!("local.b1");

/// The schema, as `protoc` wrote it.
pub const DESCRIPTORS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stock.binpb"));
