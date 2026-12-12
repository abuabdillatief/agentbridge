use std::fmt;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, SanType};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{AgentBridgeError, Result};

#[cfg(feature = "os-keyring")]
const KEYRING_SERVICE: &str = "dev.abuabdillatief.agentbridge";
const CONTROLLER_KEY_ACCOUNT: &str = "controller-ed25519-pkcs8";

/// Public summary of a local or remote device identity. Safe to log and serialize.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicIdentity {
    pub device_id: String,
    pub hostname: String,
    pub public_key_b64: String,
    pub cert_fingerprint: String,
}

/// Local Ed25519 device identity with X.509 certificate for mTLS.
///
/// Private key material is redacted in `Debug` output and never logged.
pub struct DeviceIdentity {
    signing_key: SigningKey,
    pkcs8_pem: SecretString,
    cert_pem: String,
    cert_der: Vec<u8>,
    public: PublicIdentity,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("public", &self.public)
            .field("signing_key", &"[REDACTED]")
            .finish()
    }
}

impl DeviceIdentity {
    /// Generate a brand-new Ed25519 device identity and self-signed mTLS certificate.
    pub fn generate(hostname_override: Option<String>) -> Result<Self> {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self::from_signing_key(signing_key, hostname_override)
    }

    /// Reconstruct a `DeviceIdentity` from a PKCS#8 PEM private key.
    pub fn from_pkcs8_pem(pem: &SecretString, hostname_override: Option<String>) -> Result<Self> {
        let mut cursor = std::io::Cursor::new(pem.expose_secret().as_bytes());
        let key_der = rustls_pemfile::pkcs8_private_keys(&mut cursor)
            .next()
            .ok_or_else(|| AgentBridgeError::Crypto("no PKCS#8 private key found in PEM".into()))?
            .map_err(|e| AgentBridgeError::Crypto(format!("failed to parse PKCS#8 PEM: {e}")))?;
        let signing_key = SigningKey::from_pkcs8_der(key_der.secret_pkcs8_der())
            .map_err(|e| AgentBridgeError::Crypto(format!("invalid Ed25519 PKCS#8 DER: {e}")))?;
        Self::from_signing_key(signing_key, hostname_override)
    }

    fn from_signing_key(
        signing_key: SigningKey,
        hostname_override: Option<String>,
    ) -> Result<Self> {
        let pkcs8_der = signing_key
            .to_pkcs8_der()
            .map_err(|e| AgentBridgeError::Crypto(format!("failed to encode PKCS#8 DER: {e}")))?;
        let b64 = BASE64.encode(pkcs8_der.as_bytes());
        let mut pem_lines = String::from("-----BEGIN PRIVATE KEY-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            pem_lines.push_str(std::str::from_utf8(chunk).unwrap_or(""));
            pem_lines.push('\n');
        }
        pem_lines.push_str("-----END PRIVATE KEY-----\n");
        let pkcs8_pem = SecretString::from(pem_lines);

        let verifying_key = signing_key.verifying_key();
        let pub_der = verifying_key
            .to_public_key_der()
            .map_err(|e| AgentBridgeError::Crypto(format!("failed to encode public key: {e}")))?;
        let public_key_b64 = BASE64.encode(verifying_key.as_bytes());

        let pub_hash = Sha256::digest(pub_der.as_bytes());
        let device_id = format!("ab_{}", hex::encode(&pub_hash[..8]));

        let host = hostname_override.unwrap_or_else(local_hostname);

        let key_pair = KeyPair::from_pem(pkcs8_pem.expose_secret())
            .map_err(|e| AgentBridgeError::Crypto(format!("rcgen keypair error: {e}")))?;

        let mut params = CertificateParams::default();
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, &device_id);
        dn.push(DnType::OrganizationName, "AgentBridge");
        params.distinguished_name = dn;
        params.subject_alt_names = vec![
            SanType::DnsName(
                format!("{device_id}.agentbridge.local")
                    .try_into()
                    .map_err(|e| AgentBridgeError::Crypto(format!("invalid SAN: {e}")))?,
            ),
            SanType::DnsName(
                "localhost"
                    .try_into()
                    .map_err(|e| AgentBridgeError::Crypto(format!("invalid SAN: {e}")))?,
            ),
            SanType::IpAddress(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        ];

        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| AgentBridgeError::Crypto(format!("failed to self-sign cert: {e}")))?;
        let cert_pem = cert.pem();
        let cert_der = cert.der().to_vec();
        let cert_fingerprint = sha256_hex(&cert_der);

        let public = PublicIdentity {
            device_id,
            hostname: host,
            public_key_b64,
            cert_fingerprint,
        };

        Ok(Self {
            signing_key,
            pkcs8_pem,
            cert_pem,
            cert_der,
            public,
        })
    }

    /// Load existing identity from `store` or generate and persist a new one.
    pub fn load_or_create(
        store: &dyn SecretStore,
        account: &str,
        hostname_override: Option<String>,
    ) -> Result<Self> {
        if let Some(pem) = store.get_secret(account)? {
            return Self::from_pkcs8_pem(&pem, hostname_override);
        }
        let identity = Self::generate(hostname_override)?;
        store.set_secret(account, &identity.pkcs8_pem)?;
        Ok(identity)
    }

    /// Load or create the default local controller identity.
    pub fn load_or_create_controller(store: &dyn SecretStore) -> Result<Self> {
        Self::load_or_create(store, CONTROLLER_KEY_ACCOUNT, None)
    }

    pub fn public(&self) -> &PublicIdentity {
        &self.public
    }

    pub fn device_id(&self) -> &str {
        &self.public.device_id
    }

    pub fn public_key_b64(&self) -> &str {
        &self.public.public_key_b64
    }

    pub fn cert_fingerprint(&self) -> &str {
        &self.public.cert_fingerprint
    }

    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    pub fn pkcs8_pem(&self) -> &SecretString {
        &self.pkcs8_pem
    }

    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.signing_key.sign(message).to_bytes().to_vec()
    }
}

/// Verify an Ed25519 signature given a base64-encoded 32-byte public key.
pub fn verify_ed25519_signature(
    public_key_b64: &str,
    message: &[u8],
    signature_bytes: &[u8],
) -> Result<()> {
    let key_bytes = BASE64
        .decode(public_key_b64)
        .map_err(|e| AgentBridgeError::Crypto(format!("invalid public key base64: {e}")))?;
    let key_arr: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| AgentBridgeError::Crypto("Ed25519 public key must be 32 bytes".into()))?;
    let vk = VerifyingKey::from_bytes(&key_arr)
        .map_err(|e| AgentBridgeError::Crypto(format!("invalid Ed25519 public key: {e}")))?;
    let sig_arr: [u8; 64] = signature_bytes
        .try_into()
        .map_err(|_| AgentBridgeError::Crypto("Ed25519 signature must be 64 bytes".into()))?;
    let sig = Signature::from_bytes(&sig_arr);
    vk.verify(message, &sig)
        .map_err(|e| AgentBridgeError::Auth(format!("signature verification failed: {e}")))
}

/// Extract the raw 32-byte Ed25519 public key (base64) from an X.509 DER certificate.
pub fn extract_ed25519_pubkey_from_cert_der(cert_der: &[u8]) -> Result<String> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert_der)
        .map_err(|e| AgentBridgeError::Crypto(format!("failed to parse X.509 cert: {e}")))?;
    let raw_key = cert.public_key().subject_public_key.data.as_ref();
    if raw_key.len() != 32 {
        return Err(AgentBridgeError::Crypto(format!(
            "expected 32-byte Ed25519 key in cert, got {} bytes",
            raw_key.len()
        )));
    }
    Ok(BASE64.encode(raw_key))
}

/// Compute lowercase hex SHA-256 digest.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Generate a high-entropy URL-safe pairing token (256 bits).
pub fn generate_pairing_token() -> SecretString {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let token = format!(
        "abp_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    );
    SecretString::from(token)
}

pub fn local_hostname() -> String {
    hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_string())
}

/// Pluggable secret storage backed by OS Keychain with a safe 0600 file fallback
/// for headless/CI environments.
pub trait SecretStore: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn get_secret(&self, account: &str) -> Result<Option<SecretString>>;
    fn set_secret(&self, account: &str, value: &SecretString) -> Result<()>;
    fn delete_secret(&self, account: &str) -> Result<()>;
}

/// OS Keychain secret store (macOS Keychain / Linux Secret Service).
#[cfg(feature = "os-keyring")]
pub struct OsKeyringStore {
    service: String,
}

#[cfg(feature = "os-keyring")]
impl Default for OsKeyringStore {
    fn default() -> Self {
        Self {
            service: KEYRING_SERVICE.to_string(),
        }
    }
}

#[cfg(feature = "os-keyring")]
impl OsKeyringStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }
}

#[cfg(feature = "os-keyring")]
impl SecretStore for OsKeyringStore {
    fn backend_name(&self) -> &'static str {
        #[cfg(target_os = "macos")]
        {
            "macos-keychain"
        }
        #[cfg(target_os = "linux")]
        {
            "linux-secret-service"
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            "os-keyring"
        }
    }

    fn get_secret(&self, account: &str) -> Result<Option<SecretString>> {
        let entry = keyring::Entry::new(&self.service, account)
            .map_err(|e| AgentBridgeError::SecretStore(e.to_string()))?;
        match entry.get_password() {
            Ok(val) => Ok(Some(SecretString::from(val))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(AgentBridgeError::SecretStore(e.to_string())),
        }
    }

    fn set_secret(&self, account: &str, value: &SecretString) -> Result<()> {
        let entry = keyring::Entry::new(&self.service, account)
            .map_err(|e| AgentBridgeError::SecretStore(e.to_string()))?;
        entry
            .set_password(value.expose_secret())
            .map_err(|e| AgentBridgeError::SecretStore(e.to_string()))
    }

    fn delete_secret(&self, account: &str) -> Result<()> {
        let entry = keyring::Entry::new(&self.service, account)
            .map_err(|e| AgentBridgeError::SecretStore(e.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(AgentBridgeError::SecretStore(e.to_string())),
        }
    }
}

/// Safe file-based secret store (0700 dir, 0600 files) used in headless/CI environments
/// or when `AGENTBRIDGE_SECRET_BACKEND=file` is explicitly configured.
pub struct FileSecretStore {
    dir: PathBuf,
}

impl FileSecretStore {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
        }
    }

    fn secret_path(&self, account: &str) -> Result<PathBuf> {
        if account.is_empty()
            || account.contains('/')
            || account.contains('\\')
            || account.contains("..")
        {
            return Err(AgentBridgeError::SecretStore(
                "invalid secret account name".into(),
            ));
        }
        Ok(self.dir.join(format!("{account}.secret")))
    }
}

impl SecretStore for FileSecretStore {
    fn backend_name(&self) -> &'static str {
        "file-0600"
    }

    fn get_secret(&self, account: &str) -> Result<Option<SecretString>> {
        let path = self.secret_path(account)?;
        if !path.exists() {
            return Ok(None);
        }
        let content = std::fs::read_to_string(&path)?;
        Ok(Some(SecretString::from(content)))
    }

    fn set_secret(&self, account: &str, value: &SecretString) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let path = self.secret_path(account)?;
        std::fs::write(&path, value.expose_secret().as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    fn delete_secret(&self, account: &str) -> Result<()> {
        let path = self.secret_path(account)?;
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }
}

/// Automatically selects OS Keychain when available, falling back to a 0600 file store
/// in headless/CI environments or when `AGENTBRIDGE_SECRET_BACKEND=file` is set.
pub struct AutoSecretStore {
    fallback_dir: PathBuf,
    #[cfg(feature = "os-keyring")]
    force_file: bool,
}

impl AutoSecretStore {
    pub fn new(fallback_dir: impl AsRef<Path>) -> Self {
        #[cfg(feature = "os-keyring")]
        let force_file = std::env::var("AGENTBRIDGE_SECRET_BACKEND")
            .map(|v| v.eq_ignore_ascii_case("file"))
            .unwrap_or(false)
            || std::env::var("CI").is_ok();
        Self {
            fallback_dir: fallback_dir.as_ref().to_path_buf(),
            #[cfg(feature = "os-keyring")]
            force_file,
        }
    }

    fn file_store(&self) -> FileSecretStore {
        FileSecretStore::new(&self.fallback_dir)
    }
}

#[cfg(feature = "os-keyring")]
impl SecretStore for AutoSecretStore {
    fn backend_name(&self) -> &'static str {
        if self.force_file {
            "file-0600"
        } else {
            OsKeyringStore::default().backend_name()
        }
    }

    fn get_secret(&self, account: &str) -> Result<Option<SecretString>> {
        if self.force_file {
            return self.file_store().get_secret(account);
        }
        let keyring = OsKeyringStore::default();
        match keyring.get_secret(account) {
            Ok(Some(v)) => Ok(Some(v)),
            Ok(None) => self.file_store().get_secret(account),
            Err(e) => {
                tracing::debug!(
                    "OS keyring unavailable ({e}); falling back to 0600 file secret store"
                );
                self.file_store().get_secret(account)
            }
        }
    }

    fn set_secret(&self, account: &str, value: &SecretString) -> Result<()> {
        if self.force_file {
            return self.file_store().set_secret(account, value);
        }
        let keyring = OsKeyringStore::default();
        match keyring.set_secret(account, value) {
            Ok(()) => Ok(()),
            Err(e) => {
                tracing::debug!(
                    "OS keyring write unavailable ({e}); falling back to 0600 file secret store"
                );
                self.file_store().set_secret(account, value)
            }
        }
    }

    fn delete_secret(&self, account: &str) -> Result<()> {
        let _ = self.file_store().delete_secret(account);
        if !self.force_file {
            let _ = OsKeyringStore::default().delete_secret(account);
        }
        Ok(())
    }
}

#[cfg(not(feature = "os-keyring"))]
impl SecretStore for AutoSecretStore {
    fn backend_name(&self) -> &'static str {
        "file-0600"
    }

    fn get_secret(&self, account: &str) -> Result<Option<SecretString>> {
        self.file_store().get_secret(account)
    }

    fn set_secret(&self, account: &str, value: &SecretString) -> Result<()> {
        self.file_store().set_secret(account, value)
    }

    fn delete_secret(&self, account: &str) -> Result<()> {
        self.file_store().delete_secret(account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn identity_roundtrip_and_signature_verification() {
        let tmp = TempDir::new().unwrap();
        let store = FileSecretStore::new(tmp.path().join("secrets"));

        let id1 =
            DeviceIdentity::load_or_create(&store, "test-device", Some("devbox".into())).unwrap();
        let id2 =
            DeviceIdentity::load_or_create(&store, "test-device", Some("devbox".into())).unwrap();

        assert_eq!(id1.device_id(), id2.device_id());
        assert_eq!(id1.public_key_b64(), id2.public_key_b64());
        assert!(id1.device_id().starts_with("ab_"));

        // Verify pubkey extraction from generated X.509 cert
        let extracted = extract_ed25519_pubkey_from_cert_der(id1.cert_der()).unwrap();
        assert_eq!(extracted, id1.public_key_b64());

        // Verify signing & verification
        let msg = b"agentbridge-pairing-challenge";
        let sig = id1.sign(msg);
        verify_ed25519_signature(id1.public_key_b64(), msg, &sig).unwrap();
        assert!(verify_ed25519_signature(id1.public_key_b64(), b"tampered", &sig).is_err());

        // Verify Debug redacts private key material
        let dbg = format!("{id1:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("BEGIN PRIVATE KEY"));
    }

    #[test]
    fn pairing_token_has_high_entropy_and_prefix() {
        let t1 = generate_pairing_token();
        let t2 = generate_pairing_token();
        assert!(t1.expose_secret().starts_with("abp_"));
        assert!(t1.expose_secret().len() >= 40);
        assert_ne!(t1.expose_secret(), t2.expose_secret());
    }
}
