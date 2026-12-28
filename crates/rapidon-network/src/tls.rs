//! TLS client plumbing shared by the WebSocket client (`wss://`) and
//! HTTPS proxies. HTTP(S) requests themselves go through reqwest's
//! rustls stack; this module exists for the raw-stream paths reqwest
//! does not expose. Same trust roots (webpki) and the same rule:
//! verification is never disabled — extra roots are added explicitly
//! via PEM, exactly like `ClientConfig::root_certificates_pem`.

use std::sync::Arc;

use base64::Engine as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig as RustlsClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use crate::error::{NetworkError, Result};

/// Parse every `-----BEGIN CERTIFICATE-----` block in a PEM blob.
pub(crate) fn parse_pem_certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    let text = String::from_utf8_lossy(pem);
    let mut certs = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("-----BEGIN CERTIFICATE-----") {
        let after = &rest[start + "-----BEGIN CERTIFICATE-----".len()..];
        let end = after.find("-----END CERTIFICATE-----").ok_or_else(|| {
            NetworkError::Tls("unterminated PEM certificate block".to_string())
        })?;
        let b64: String = after[..end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let der = base64::engine::general_purpose::STANDARD
            .decode(b64.as_bytes())
            .map_err(|e| NetworkError::Tls(format!("invalid PEM base64: {e}")))?;
        certs.push(CertificateDer::from(der));
        rest = &after[end + "-----END CERTIFICATE-----".len()..];
    }
    if certs.is_empty() {
        return Err(NetworkError::Tls(
            "no CERTIFICATE block found in PEM input".to_string(),
        ));
    }
    Ok(certs)
}

pub(crate) fn client_config(
    extra_roots_pem: &[Vec<u8>],
    alpn: &[&[u8]],
) -> Result<Arc<RustlsClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for pem in extra_roots_pem {
        for cert in parse_pem_certificates(pem)? {
            roots
                .add(cert)
                .map_err(|e| NetworkError::Tls(format!("invalid root certificate: {e}")))?;
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = RustlsClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| NetworkError::Tls(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    if !alpn.is_empty() {
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    }
    Ok(Arc::new(config))
}

/// Wrap an already-connected stream in TLS to `server_name`.
pub(crate) async fn connect<S>(
    stream: S,
    server_name: &str,
    extra_roots_pem: &[Vec<u8>],
    alpn: &[&[u8]],
) -> Result<TlsStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let config = client_config(extra_roots_pem, alpn)?;
    let name = ServerName::try_from(server_name.to_string())
        .map_err(|e| NetworkError::Tls(format!("invalid TLS server name {server_name:?}: {e}")))?;
    TlsConnector::from(config)
        .connect(name, stream)
        .await
        .map_err(|e| NetworkError::Tls(format!("TLS handshake with {server_name} failed: {e}")))
}
