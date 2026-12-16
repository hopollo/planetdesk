//! WebTransport endpoint for the browser controller.
//!
//! The same reliable bidirectional stream framing as the QUIC listener
//! (`planetdesk_core::frame`) travels here, including control envelopes,
//! H.264 access units and PCM audio. Browsers require a certificate chained to
//! a public CA or one pinned by `serverCertificateHashes`; we self-sign an
//! ECDSA P-256 certificate, persist it under `%ProgramData%\PlanetDesk`, and
//! publish its SHA-256 so the web client can pin it.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use planetdesk_core::SessionConfig;
use tracing::{info, warn};
use wtransport::tls::{Certificate, CertificateChain, PrivateKey};
use wtransport::{Endpoint, Identity, ServerConfig};

use crate::server;

pub const DEFAULT_PORT: u16 = 47822;

/// Certificate lifetime. WebTransport's `serverCertificateHashes` rejects
/// certificates valid for more than 14 days, so 13 leaves room for clock skew.
const CERT_VALID_DAYS: u32 = 13;
/// Renew once less than this remains, so a long-running host never serves an
/// expired certificate.
const RENEW_BEFORE_SECS: i64 = 2 * 24 * 60 * 60;

/// A loaded self-signed identity plus its pinned hash.
pub struct Tls {
    pub identity: Identity,
    /// Lowercase hex SHA-256 of the DER certificate, for
    /// `WebTransport({ serverCertificateHashes: [...] })`.
    pub cert_hash_hex: String,
}

/// Returns the persisted identity, regenerating it when missing, unreadable or
/// within two days of expiry.
pub fn load_or_create() -> Result<Tls> {
    let dir = data_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let cert_path = dir.join("webtransport-cert.pem");
    let key_path = dir.join("webtransport-key.pem");

    if let (Ok(cert_pem), Ok(key_pem)) = (
        fs::read_to_string(&cert_path),
        fs::read_to_string(&key_path),
    ) {
        match load_identity(&cert_pem, &key_pem) {
            Ok((identity, cert_der)) => {
                let remaining = remaining_secs(&cert_der).unwrap_or(-1);
                if remaining > RENEW_BEFORE_SECS {
                    let cert_hash_hex = sha256_hex(&cert_der);
                    info!(
                        cert = %cert_path.display(),
                        expires_in_hours = remaining / 3600,
                        cert_hash = %cert_hash_hex,
                        "webtransport certificate loaded"
                    );
                    return Ok(Tls {
                        identity,
                        cert_hash_hex,
                    });
                }
                info!(
                    remaining_hours = remaining / 3600,
                    "webtransport certificate near expiry"
                );
            }
            Err(e) => warn!(error = %e, "stored webtransport certificate is unusable"),
        }
    }

    let identity = Identity::self_signed_builder()
        .subject_alt_names(["localhost", "planetdesk"])
        .from_now_utc()
        .validity_days(CERT_VALID_DAYS)
        .build()
        .map_err(|e| anyhow!("generate webtransport certificate: {e}"))?;
    let cert_pem = identity
        .certificate_chain()
        .as_slice()
        .first()
        .ok_or_else(|| anyhow!("generated identity has no certificate"))?
        .to_pem();
    let key_pem = identity.private_key().to_secret_pem();
    fs::write(&cert_path, &cert_pem).with_context(|| format!("write {}", cert_path.display()))?;
    fs::write(&key_path, &key_pem).with_context(|| format!("write {}", key_path.display()))?;

    let cert_der = pem_der(&cert_pem)?;
    let cert_hash_hex = sha256_hex(&cert_der);
    info!(
        cert = %cert_path.display(),
        days = CERT_VALID_DAYS,
        cert_hash = %cert_hash_hex,
        "webtransport certificate generated"
    );
    Ok(Tls {
        identity,
        cert_hash_hex,
    })
}

/// Serves WebTransport on [`DEFAULT_PORT`]. Every session gets the same framed
/// stream handling as the QUIC listener.
pub async fn run(cfg: SessionConfig, tls: Tls) -> Result<()> {
    let addr = SocketAddr::from(([0, 0, 0, 0], DEFAULT_PORT));
    let config = ServerConfig::builder()
        .with_bind_address(addr)
        .with_identity(tls.identity)
        .build();
    let endpoint = Endpoint::server(config)?;
    info!(
        port = DEFAULT_PORT,
        cert_hash = %tls.cert_hash_hex,
        "host listening (webtransport)"
    );

    loop {
        let incoming = endpoint.accept().await;
        let request = match incoming.await {
            Ok(request) => request,
            Err(e) => {
                warn!(error = %e, "webtransport handshake failed");
                continue;
            }
        };
        // Any origin is accepted: controllers are LAN/web pages that cannot be
        // enumerated in advance. Access control is the controller's account
        // token, checked by the shared session handler after Hello.
        let conn = match request.accept().await {
            Ok(conn) => conn,
            Err(e) => {
                warn!(error = %e, "webtransport session refused");
                continue;
            }
        };
        match server::SessionIo::webtransport(conn).await {
            Ok(io) => server::spawn_session(io, cfg.clone()),
            Err(e) => warn!(error = %e, "webtransport stream setup failed"),
        }
    }
}

pub fn data_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        return Ok(base.join("PlanetDesk"));
    }
    #[cfg(not(windows))]
    {
        Ok(std::env::temp_dir().join("PlanetDesk"))
    }
}

fn load_identity(cert_pem: &str, key_pem: &str) -> Result<(Identity, Vec<u8>)> {
    let cert_der = pem_der(cert_pem)?;
    let key_der = pem_der(key_pem)?;
    let cert =
        Certificate::from_der(cert_der.clone()).map_err(|e| anyhow!("parse certificate: {e}"))?;
    let key = PrivateKey::from_der_pkcs8(key_der);
    Ok((Identity::new(CertificateChain::single(cert), key), cert_der))
}

fn pem_der(text: &str) -> Result<Vec<u8>> {
    let pem = pem::parse(text).map_err(|e| anyhow!("decode PEM: {e}"))?;
    Ok(pem.into_contents())
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, data);
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Seconds until the certificate expires, from the DER validity period.
fn remaining_secs(cert_der: &[u8]) -> Option<i64> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert_der).ok()?;
    let not_after = cert.validity().not_after.timestamp();
    Some(not_after - now_unix())
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_certificate_parses_and_matches_hash() {
        let identity = Identity::self_signed_builder()
            .subject_alt_names(["localhost"])
            .from_now_utc()
            .validity_days(CERT_VALID_DAYS)
            .build()
            .expect("self signed identity");
        let cert = &identity.certificate_chain().as_slice()[0];
        let der = cert.der().to_vec();
        assert!(remaining_secs(&der).unwrap_or(0) > RENEW_BEFORE_SECS);
        assert_eq!(sha256_hex(&der).len(), 64);
    }

    #[test]
    fn pem_round_trip() {
        let identity = Identity::self_signed_builder()
            .subject_alt_names(["localhost"])
            .from_now_utc()
            .validity_days(CERT_VALID_DAYS)
            .build()
            .expect("self signed identity");
        let cert_pem = identity.certificate_chain().as_slice()[0].to_pem();
        let key_pem = identity.private_key().to_secret_pem();
        assert!(pem_der(&cert_pem).is_ok());
        assert!(load_identity(&cert_pem, &key_pem).is_ok());
    }
}
