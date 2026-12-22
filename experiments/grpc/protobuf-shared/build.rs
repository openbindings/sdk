// Generates the synthetic native types and descriptor set that the tests and the
// example include. The library includes neither.
use std::{env, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = PathBuf::from(env::var("OUT_DIR")?);
    prost_build::Config::new()
        .file_descriptor_set_path(out.join("shared.fds"))
        .compile_protos(&["proto/shared.proto"], &["proto"])?;
    Ok(())
}
