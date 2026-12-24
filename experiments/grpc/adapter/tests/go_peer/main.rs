//! The adapter against an independent server, both ends compared. See `peer.rs` for how
//! the server is built, and `experiments/grpc/go-peer/main.go` for its scripts.
mod cancel;
mod complete;
mod connection;
mod deadline;
mod outcomes;
mod peer;
mod shapes;
