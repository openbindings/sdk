# Handle every outcome of a call

Resolve `repeat` to `echo`, pass a count to a local provider and read the
reply as a Rust value. A successful run prints `count: 7`. Compare the
[program](src/main.rs) with its tests to see what the caller can recover
when the input or reply fails validation.

The complete program is printed in [the walkthrough](../../docs/document-to-typed-result.md).
This external crate uses only public SDK APIs. From this directory run
`cargo run --locked` or `cargo test --locked`. Its path dependencies select the
adjacent unpublished SDK checkout. The snippet verifier checks the guide against
`src/main.rs`, runs the program and tests its failure boundaries.
