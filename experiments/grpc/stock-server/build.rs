// Needs `protoc`. The adapter and the bridge use this crate in their tests only, so whoever
// builds them needs neither `protoc` nor what generates code.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR")?);
    tonic_prost_build::configure()
        .file_descriptor_set_path(out.join("stock.binpb"))
        .build_client(false)
        .build_server(true)
        .compile_protos(&["proto/stock.proto"], &["proto"])?;
    Ok(())
}
