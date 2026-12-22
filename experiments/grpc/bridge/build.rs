// Generates only the synthetic loopback test server, from the adapter's own proto
// (read in place, never copied or edited). The bridge has no generated client.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure()
        .build_client(false)
        .build_server(true)
        .compile_protos(&["../adapter/proto/stock.proto"], &["../adapter/proto"])?;
    Ok(())
}
