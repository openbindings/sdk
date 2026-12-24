//! The grant's TLS side: which certificate authorities are trusted, the client's own
//! identity and the name to verify. The certificate is always verified. Material is
//! checked when it is granted, so a call finds it usable or absent.
use std::{
    fmt,
    sync::{Arc, OnceLock},
};

use rustls_platform_verifier::BuilderVerifierExt as _;
use tokio_rustls::rustls::{
    ClientConfig, RootCertStore,
    crypto::{CryptoProvider, aws_lc_rs},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject as _},
    sign::{CertifiedKey, SingleCertAndKey},
};

use crate::{address::Host, error::Refusal};

/// The only protocol offered, and required, in the TLS handshake.
pub(crate) const H2: &[u8] = b"h2";

/// What a grant holds for TLS. Certificates and names are public, the key is not:
/// `Debug` shows only what is present.
#[derive(Clone, Default)]
pub(crate) struct Material {
    /// TLS was elected without material.
    pub(crate) elected: bool,
    pub(crate) name: Option<ServerName<'static>>,
    roots: Option<Arc<RootCertStore>>,
    identity: Option<Arc<CertifiedKey>>,
    /// Built at the first TLS call and shared by later ones and by clones.
    config: Arc<OnceLock<Result<Arc<ClientConfig>, String>>>,
}

/// The TLS side of a dial: trust, identity and the name to verify.
#[derive(Clone)]
pub(crate) struct Tls {
    pub(crate) config: Arc<ClientConfig>,
    pub(crate) name: ServerName<'static>,
}

impl Material {
    /// Whether the grant asks for TLS by itself, whatever the location says. Whom to trust
    /// is the host's own setting and asks for nothing (GRPC-P-49).
    pub(crate) fn elects(&self) -> bool {
        self.elected || self.identity.is_some() || self.name.is_some()
    }

    pub(crate) fn trust(&mut self, pem: &[u8]) -> Result<(), String> {
        let mut roots = RootCertStore::empty();
        for certificate in certificates(pem)? {
            roots
                .add(certificate)
                .map_err(|error| format!("a CA certificate cannot be used: {error}"))?;
        }
        self.roots = Some(Arc::new(roots));
        self.config = Arc::default();
        Ok(())
    }

    pub(crate) fn identify(&mut self, chain: &[u8], key: &[u8]) -> Result<(), String> {
        let chain = certificates(chain)?;
        // The parser's own text could quote what was read, so it is left out.
        let key = PrivateKeyDer::from_pem_slice(key).map_err(|_| "no private key in the PEM")?;
        let identity = CertifiedKey::from_der(chain, key, &provider())
            .map_err(|_| "the certificate and the private key cannot be used together")?;
        self.identity = Some(Arc::new(identity));
        self.config = Arc::default();
        Ok(())
    }

    pub(crate) fn name(&mut self, name: &str) -> Result<(), String> {
        let name = ServerName::try_from(name.to_owned())
            .map_err(|_| format!("{name:?} is not a DNS name or an address"))?;
        self.name = Some(name);
        Ok(())
    }

    /// TLS to `host`, verified against the granted name or `host` itself.
    pub(crate) fn to(&self, host: &Host) -> Result<Tls, Refusal> {
        let name = match (&self.name, host) {
            (Some(name), _) => name.clone(),
            (None, Host::Ip(ip)) => ServerName::from(*ip),
            (None, Host::Dns(name)) => ServerName::try_from(name.clone()).map_err(|_| {
                Refusal::DestinationNotAuthorized(format!("no certificate can name {name:?}"))
            })?,
        };
        let config = (self.config.get_or_init(|| self.configure()))
            .clone()
            .map_err(Refusal::TrustUnavailable)?;
        Ok(Tls { config, name })
    }

    /// TLS 1.2 and 1.3 with HTTP/2 only.
    fn configure(&self) -> Result<Arc<ClientConfig>, String> {
        let builder = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?;
        let builder = match &self.roots {
            Some(roots) => builder.with_root_certificates(roots.clone()),
            // As the operating system decides for other programs of this user.
            None => (builder.with_platform_verifier()).map_err(|error| error.to_string())?,
        };
        let mut config = match &self.identity {
            Some(identity) => builder
                .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(identity.clone()))),
            None => builder.with_no_client_auth(),
        };
        config.alpn_protocols = vec![H2.to_vec()];
        Ok(Arc::new(config))
    }
}

impl fmt::Debug for Material {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Material")
            .field("elected", &self.elected)
            .field("ca", &self.roots.is_some())
            .field("identity", &self.identity.is_some())
            .field("name", &self.name)
            .finish()
    }
}

/// Every certificate in `pem`: at least one, and none that does not parse.
fn certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, String> {
    let certificates: Vec<_> = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<_, _>>()
        .map_err(|_| "the certificates are not valid PEM")?;
    if certificates.is_empty() {
        return Err("no certificate in the PEM".into());
    }
    Ok(certificates)
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}
