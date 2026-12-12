use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme,
};
use secrecy::ExposeSecret;

use crate::error::{AgentBridgeError, Result};
use crate::identity::{extract_ed25519_pubkey_from_cert_der, sha256_hex, DeviceIdentity};

static CRYPTO_PROVIDER_INIT: OnceLock<()> = OnceLock::new();

#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub fn ensure_crypto_provider() {
    CRYPTO_PROVIDER_INIT.get_or_init(|| {
        let _ = ring_provider().install_default();
    });
}

fn load_cert_and_key(
    identity: &DeviceIdentity,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    let certs = vec![CertificateDer::from(identity.cert_der().to_vec())];
    let mut cursor = Cursor::new(identity.pkcs8_pem().expose_secret().as_bytes());
    let key = rustls_pemfile::private_key(&mut cursor)
        .map_err(|e| AgentBridgeError::Crypto(format!("failed to parse private key PEM: {e}")))?
        .ok_or_else(|| AgentBridgeError::Crypto("no private key found in PEM".into()))?;
    Ok((certs, key))
}

/// Client certificate verifier for the companion server:
/// requires a valid Ed25519 client certificate during TLS 1.3 handshake,
/// then lets the application layer enforce `authorized_controllers.json` or one-time pairing.
#[derive(Debug)]
struct Ed25519ClientCertVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ClientCertVerifier for Ed25519ClientCertVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        // Ensure the client presented a syntactically valid X.509 cert containing an Ed25519 key.
        extract_ed25519_pubkey_from_cert_der(end_entity.as_ref())
            .map_err(|e| rustls::Error::General(format!("invalid client cert: {e}")))?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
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
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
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

/// Server certificate verifier for the controller client:
/// verifies the companion's pinned SHA-256 certificate fingerprint when paired,
/// or permits TOFU strictly during the one-time token pairing handshake.
#[derive(Debug)]
struct PinnedServerCertVerifier {
    expected_fingerprint: Option<String>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        extract_ed25519_pubkey_from_cert_der(end_entity.as_ref())
            .map_err(|e| rustls::Error::General(format!("invalid companion cert: {e}")))?;

        if let Some(expected) = &self.expected_fingerprint {
            let actual = sha256_hex(end_entity.as_ref());
            if actual != *expected {
                return Err(rustls::Error::General(format!(
                    "companion certificate fingerprint mismatch (expected {expected}, got {actual})"
                )));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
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
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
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

/// Build a TLS 1.3 mTLS `ServerConfig` for `agentbridge-companion`.
pub fn build_server_tls_config(identity: &DeviceIdentity) -> Result<Arc<ServerConfig>> {
    ensure_crypto_provider();
    let provider = Arc::new(ring_provider());
    let (certs, key) = load_cert_and_key(identity)?;
    let verifier = Arc::new(Ed25519ClientCertVerifier {
        provider: provider.clone(),
    });
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| AgentBridgeError::Crypto(format!("TLS 1.3 setup error: {e}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(|e| AgentBridgeError::Crypto(format!("server cert error: {e}")))?;
    Ok(Arc::new(config))
}

/// Build a TLS 1.3 mTLS `ClientConfig` for the local controller.
/// Pass `Some(fingerprint)` for all normal paired sessions, or `None` strictly during `pair`.
pub fn build_client_tls_config(
    identity: &DeviceIdentity,
    pinned_cert_fingerprint: Option<&str>,
) -> Result<Arc<ClientConfig>> {
    ensure_crypto_provider();
    let provider = Arc::new(ring_provider());
    let (certs, key) = load_cert_and_key(identity)?;
    let verifier = Arc::new(PinnedServerCertVerifier {
        expected_fingerprint: pinned_cert_fingerprint.map(String::from),
        provider: provider.clone(),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| AgentBridgeError::Crypto(format!("TLS 1.3 setup error: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certs, key)
        .map_err(|e| AgentBridgeError::Crypto(format!("client cert error: {e}")))?;
    Ok(Arc::new(config))
}
