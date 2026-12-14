//! rustls configuration for FTPS with FileZilla-style certificate handling:
//! certificates that fail normal validation are shown to the user, who can trust
//! them once or permanently.

use std::sync::Arc;

use anyhow::Result;
use tokio_rustls::rustls::{
    self, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::WebPkiServerVerifier,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

use crate::backend::{Backend, LogLevel, Prompt};
use crate::config::TrustDecision;

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The trusted roots: the built-in list plus the OS store (corporate / private CAs). Read
/// once per session: loading the OS store for every FTPS connection was slow.
fn root_store() -> Arc<RootCertStore> {
    static ROOTS: std::sync::OnceLock<Arc<RootCertStore>> = std::sync::OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            for cert in rustls_native_certs::load_native_certs().certs {
                let _ = roots.add(cert);
            }
            Arc::new(roots)
        })
        .clone()
}

pub fn sha256_hex(data: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, data);
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

#[derive(Debug)]
struct PromptingVerifier {
    inner: Arc<WebPkiServerVerifier>,
    host_key: String,
    accept_all: bool,
    be: BackendRef,
    provider: Arc<CryptoProvider>,
}

/// Backend isn't Debug; wrap it.
#[derive(Clone)]
struct BackendRef(Backend);
impl std::fmt::Debug for BackendRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Backend")
    }
}

/// Best-effort extraction of the subject CN from a DER certificate without a full X.509 parser.
fn rough_subject(der: &[u8]) -> String {
    // OID 2.5.4.3 (commonName) = 06 03 55 04 03, followed by a string type and length
    let oid = [0x06, 0x03, 0x55, 0x04, 0x03];
    let mut names = Vec::new();
    let mut i = 0;
    while i + oid.len() + 2 < der.len() {
        if der[i..i + oid.len()] == oid {
            let len = der[i + oid.len() + 1] as usize;
            let start = i + oid.len() + 2;
            if start + len <= der.len() {
                names.push(String::from_utf8_lossy(&der[start..start + len]).to_string());
            }
            i = start + len;
        } else {
            i += 1;
        }
    }
    // issuer CN comes first in the DER, subject CN second
    match names.len() {
        0 => "(unknown)".into(),
        1 => format!("CN={}", names[0]),
        _ => format!("CN={} (issued by CN={})", names[names.len() - 1], names[0]),
    }
}

impl ServerCertVerifier for PromptingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now) {
            Ok(v) => Ok(v),
            Err(err) => {
                if self.accept_all {
                    return Ok(ServerCertVerified::assertion());
                }
                let fp = sha256_hex(end_entity.as_ref());
                if self.be.0.trust.lock().cert_trusted(&self.host_key, &fp) {
                    return Ok(ServerCertVerified::assertion());
                }
                let be = &self.be.0;
                be.log(LogLevel::Status, &self.host_key, format!("Certificate could not be verified: {err}"));
                let decision = be
                    .ask_blocking(|reply| Prompt::Certificate {
                        host: self.host_key.clone(),
                        fingerprint: fp.clone(),
                        subject: rough_subject(end_entity.as_ref()),
                        error: err.to_string(),
                        reply,
                    })
                    .unwrap_or(TrustDecision::Reject);
                match decision {
                    TrustDecision::Reject => Err(err),
                    d => {
                        be.trust.lock().trust_cert(&self.host_key, &fp, d == TrustDecision::AcceptAlways);
                        Ok(ServerCertVerified::assertion())
                    }
                }
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

pub fn client_config(host_key: &str, accept_all: bool, be: &Backend) -> Result<Arc<ClientConfig>> {
    let provider = provider();
    let inner = WebPkiServerVerifier::builder_with_provider(root_store(), provider.clone()).build()?;
    let verifier = PromptingVerifier {
        inner,
        host_key: host_key.to_string(),
        accept_all,
        be: BackendRef(be.clone()),
        provider: provider.clone(),
    };
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The OS store is read once, not for every FTPS connection.
    #[test]
    fn the_trusted_roots_are_loaded_once() {
        let first = root_store();
        assert!(!first.is_empty());
        assert!(Arc::ptr_eq(&first, &root_store()));
    }
}
