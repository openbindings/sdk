//! HTTP discovery constants, also exported through tools/emit-discovery.rs.
/// Fixed HTTP discovery route, `/.well-known/openbindings`.
pub const WELL_KNOWN_PATH: &str = "/.well-known/openbindings";
/// OpenBindings discovery media type, `application/vnd.openbindings+json`.
pub const MEDIA_TYPE: &str = "application/vnd.openbindings+json";
/// Request Accept value for the companion route, including JSON fallback.
pub const ACCEPT: &str = "application/vnd.openbindings+json, application/json";
/// Applied HTTP discovery companion version, independent of the SDK crate version.
pub const COMPANION_VERSION: &str = "0.1.0";
/// Exact specification revision defining this companion's behavior.
pub const APPLIED_COMPANION_REVISION: &str = "424df1ab89a2092d27be92c62ec532baa7e278ae";
/// Default decoded discovery-body limit: 1 MiB (1,048,576 bytes).
pub const DEFAULT_MAX_DOCUMENT_BYTES: usize = 1 << 20;

/// Maximum number of redirects followed by the checked native and portable paths.
pub const MAX_REDIRECTS: usize = 10;
