// Generates only the synthetic loopback test server. The adapter has no generated
// client: it reaches every method through the descriptor the OBI carries.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure()
        .build_client(false)
        .build_server(true)
        .compile_protos(&["proto/stock.proto"], &["proto"])?;
    Ok(())
}
