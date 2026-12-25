//! QUIC transport helpers shared by host and controller.
//!
//! One bidirectional stream carries the framed message stream
//! (`planetdesk_core::frame`); unreliable media will move to QUIC datagrams
//! once the codec pipeline is async.
//!
//! The host mints a self-signed certificate per run. A controller therefore has
//! to pin it by fingerprint: the host publishes the SHA-256 of that certificate
//! through the authenticated relay, and the client refuses any other
//! certificate. There is no "accept anything" verifier left in this crate.

use anyhow::{anyhow, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, Endpoint, ServerConfig};
use ring::digest::{digest, SHA256};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};
use std::net::SocketAddr;
use std::sync::Arc;

pub const ALPN: &[u8] = b"planetdesk/1";
/// SNI used for the self-signed LAN certificate.
pub const SERVER_NAME: &str = "planetdesk";
/// Length of a SHA-256 fingerprint in lowercase hex.
pub const HASH_HEX_LEN: usize = 64;

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// SHA-256 of a DER certificate, as lowercase hex.
pub fn cert_hash(cert: &CertificateDer<'_>) -> String {
    hash_hex(&digest(&SHA256, cert.as_ref()))
}

/// A raw SHA-256 digest as the lowercase hex the relay publishes.
pub fn hash_hex(digest: &impl AsRef<[u8]>) -> String {
    let mut out = String::with_capacity(HASH_HEX_LEN);
    for byte in digest.as_ref() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Parses a published fingerprint, rejecting anything that is not 64 hex
/// characters. Optional `:` separators and upper case are tolerated because
/// they are what certificate tooling prints.
pub fn parse_hash(text: &str) -> Option<[u8; 32]> {
    let cleaned: String = text
        .trim()
        .chars()
        .filter(|c| *c != ':' && *c != ' ')
        .collect::<String>()
        .to_ascii_lowercase();
    if cleaned.len() != HASH_HEX_LEN || !cleaned.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&cleaned[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// The identity a host presents on its LAN QUIC listener: a throwaway
/// self-signed certificate, its key, and the fingerprint a controller pins.
pub struct Identity {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    pub cert_hash: String,
}

impl Identity {
    /// Mints a fresh identity. The certificate is not an authority for
    /// anything: it only has to be unique per run and match the pinned hash.
    pub fn generate() -> Result<Self> {
        let generated = rcgen::generate_simple_self_signed(vec![SERVER_NAME.to_string()])?;
        let cert = CertificateDer::from(generated.cert.der().to_vec());
        let key = PrivateKeyDer::try_from(generated.key_pair.serialize_der())
            .map_err(|e| anyhow!("key: {e}"))?;
        let cert_hash = cert_hash(&cert);
        Ok(Self {
            cert,
            key,
            cert_hash,
        })
    }

    /// Loads the identity saved at `path`, or mints one and saves it. Keeping
    /// it across restarts means a phone that cached the pin before a host
    /// restart or update still reaches the PC over the LAN.
    pub fn load_or_generate(path: &std::path::Path) -> Result<Self> {
        if let Ok(bytes) = std::fs::read(path) {
            if let Some(identity) = Self::decode(&bytes) {
                return Ok(identity);
            }
        }
        let identity = Self::generate()?;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, identity.encode());
        Ok(identity)
    }

    /// `u32 LE cert length | cert DER | PKCS#8 key DER`.
    fn encode(&self) -> Vec<u8> {
        let cert = self.cert.as_ref();
        let key = self.key.secret_der();
        let mut out = Vec::with_capacity(4 + cert.len() + key.len());
        out.extend_from_slice(&(cert.len() as u32).to_le_bytes());
        out.extend_from_slice(cert);
        out.extend_from_slice(key);
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let len = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let cert = bytes.get(4..4usize.checked_add(len)?)?;
        let key = bytes.get(4 + len..)?;
        if cert.is_empty() || key.is_empty() {
            return None;
        }
        let cert = CertificateDer::from(cert.to_vec());
        let key = PrivateKeyDer::try_from(key.to_vec()).ok()?;
        // Reject a key that does not parse rather than failing at bind time.
        rustls::crypto::ring::sign::any_supported_type(&key).ok()?;
        let cert_hash = cert_hash(&cert);
        Some(Self {
            cert,
            key,
            cert_hash,
        })
    }
}

/// Builds a server endpoint around a caller-provided identity, so the same
/// fingerprint can be published before the listener starts.
pub fn server_endpoint(addr: SocketAddr, identity: &Identity) -> Result<Endpoint> {
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![identity.cert.clone()], identity.key.clone_key())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let quic = QuicServerConfig::try_from(tls)?;
    let mut cfg = ServerConfig::with_crypto(Arc::new(quic));
    // Self-signed LAN sessions carry interactive input; keep queues shallow.
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(std::time::Duration::from_secs(20).try_into()?));
    transport.keep_alive_interval(Some(std::time::Duration::from_secs(5)));
    // The default buffers megabytes of unsent video, which on weak Wi-Fi is
    // many seconds of old picture. A small window pushes back on the encoder,
    // which then skips frames and sends the live screen instead. 128 KiB still
    // carries 100 Mbps at a 10 ms round trip.
    transport.send_window(128 * 1024);
    transport.congestion_controller_factory(Arc::new(crate::congestion::VideoCongestionConfig));
    cfg.transport_config(Arc::new(transport));

    Ok(Endpoint::server(cfg, addr)?)
}

/// Builds a client endpoint that trusts exactly one certificate: the one whose
/// SHA-256 the caller learned from the authenticated relay.
pub fn client_endpoint(cert_hash: &str) -> Result<Endpoint> {
    let expected = parse_hash(cert_hash).ok_or_else(|| {
        anyhow!("no usable host certificate fingerprint; refusing an unverified direct connection")
    })?;
    let mut tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCertificate {
            expected,
            provider: provider(),
        }))
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let quic = QuicClientConfig::try_from(tls)?;
    let mut cfg = ClientConfig::new(Arc::new(quic));
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(std::time::Duration::from_secs(5)));
    // Some Android Wi-Fi drivers refuse batched UDP sends with EIO. The refused
    // batch is the one carrying Hello, so the session stalled until the link was
    // declared lost. A controller sends little data and gains nothing from it.
    transport.enable_segmentation_offload(false);
    cfg.transport_config(Arc::new(transport));

    let mut endpoint = Endpoint::client("0.0.0.0:0".parse()?)?;
    endpoint.set_default_client_config(cfg);
    Ok(endpoint)
}

/// Accepts a server certificate only when its fingerprint matches the pin.
/// Signatures are still verified against the presented key, so pinning does not
/// hand the handshake to anyone.
#[derive(Debug)]
struct PinnedCertificate {
    expected: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented = digest(&SHA256, end_entity.as_ref());
        // Constant time: never leak how much of the fingerprint matched to a
        // peer that is guessing it.
        let mut diff = 0u8;
        for (a, b) in presented.as_ref().iter().zip(self.expected.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 || presented.as_ref().len() != self.expected.len() {
            return Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identity_publishes_the_hash_of_its_own_certificate() {
        let identity = Identity::generate().unwrap();
        assert_eq!(identity.cert_hash.len(), HASH_HEX_LEN);
        assert_eq!(identity.cert_hash, cert_hash(&identity.cert));
        assert!(identity
            .cert_hash
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn two_identities_never_share_a_fingerprint() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        assert_ne!(a.cert_hash, b.cert_hash);
    }

    #[test]
    fn a_published_hash_is_parsed_loosely_but_only_when_complete() {
        let hash = "00ff10".repeat(10) + "abcd";
        let parsed = parse_hash(&hash).unwrap();
        assert_eq!(parsed[0], 0x00);
        assert_eq!(parsed[1], 0xff);
        assert_eq!(parsed[31], 0xcd);
        // Upper case and the colons certificate tools print are fine.
        let spaced = hash
            .to_ascii_uppercase()
            .as_bytes()
            .chunks(2)
            .map(|c| String::from_utf8_lossy(c).to_string())
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(parse_hash(&spaced).unwrap(), parsed);
        // Anything short, long or non-hex is refused instead of guessed at.
        assert!(parse_hash("").is_none());
        assert!(parse_hash(&hash[..62]).is_none());
        assert!(parse_hash(&(hash.clone() + "00")).is_none());
        assert!(parse_hash(&("zz".repeat(32))).is_none());
    }

    #[test]
    fn a_client_without_a_pin_refuses_to_build() {
        assert!(client_endpoint("").is_err());
        assert!(client_endpoint("not-a-hash").is_err());
    }

    #[tokio::test]
    async fn a_pinned_client_endpoint_builds() {
        let identity = Identity::generate().unwrap();
        assert!(client_endpoint(&identity.cert_hash).is_ok());
    }

    #[test]
    fn a_saved_identity_keeps_its_fingerprint_and_junk_is_replaced() {
        let path = std::env::temp_dir().join(format!("pd-lan-id-{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let first = Identity::load_or_generate(&path).unwrap();
        let again = Identity::load_or_generate(&path).unwrap();
        assert_eq!(first.cert_hash, again.cert_hash);
        std::fs::write(&path, b"garbage").unwrap();
        let fresh = Identity::load_or_generate(&path).unwrap();
        assert_ne!(fresh.cert_hash, first.cert_hash);
        assert_eq!(
            Identity::load_or_generate(&path).unwrap().cert_hash,
            fresh.cert_hash
        );
        let _ = std::fs::remove_file(&path);
    }
}
