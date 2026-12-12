use std::fs::OpenOptions;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use agentbridge_core::discovery::TailscaleProvider;
use agentbridge_core::error::{AgentBridgeError, Result};
use agentbridge_core::identity::{generate_pairing_token, sha256_hex, PublicIdentity};
use agentbridge_core::protocol::WorkspaceInfo;
use agentbridge_core::DEFAULT_COMPANION_PORT;
use chrono::{DateTime, Duration, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceEntry {
    pub name: String,
    pub root_path: PathBuf,
    #[serde(default)]
    pub read_only: bool,
}

impl WorkspaceEntry {
    pub fn to_info(&self) -> WorkspaceInfo {
        WorkspaceInfo {
            name: self.name.clone(),
            remote_path: self.root_path.display().to_string(),
            read_only: self.read_only,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanionConfig {
    pub bind_addr: Option<String>,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceEntry>,
}

fn default_port() -> u16 {
    DEFAULT_COMPANION_PORT
}

impl Default for CompanionConfig {
    fn default() -> Self {
        Self {
            bind_addr: None,
            port: DEFAULT_COMPANION_PORT,
            workspaces: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthorizedController {
    pub device_id: String,
    pub hostname: String,
    pub public_key_b64: String,
    pub cert_fingerprint: String,
    pub paired_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingToken {
    token_hash: String,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

/// Manages companion state directory (`config.json`, `authorized_controllers.json`,
/// `pending_tokens.json`, `secrets/`, and `audit.log`).
#[derive(Debug, Clone)]
pub struct CompanionStore {
    home: PathBuf,
}

impl CompanionStore {
    pub fn default_home() -> PathBuf {
        if let Ok(env_dir) = std::env::var("AGENTBRIDGE_COMPANION_HOME") {
            if !env_dir.trim().is_empty() {
                return PathBuf::from(env_dir);
            }
        }
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("agentbridge-companion")
    }

    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn secrets_dir(&self) -> PathBuf {
        self.home.join("secrets")
    }

    fn config_path(&self) -> PathBuf {
        self.home.join("config.json")
    }

    fn authorized_path(&self) -> PathBuf {
        self.home.join("authorized_controllers.json")
    }

    fn tokens_path(&self) -> PathBuf {
        self.home.join("pending_tokens.json")
    }

    fn audit_log_path(&self) -> PathBuf {
        self.home.join("audit.log")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(&self.home)?;
        std::fs::create_dir_all(self.secrets_dir())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.home, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::set_permissions(
                self.secrets_dir(),
                std::fs::Permissions::from_mode(0o700),
            );
        }
        Ok(())
    }

    pub fn load_config(&self) -> Result<CompanionConfig> {
        let p = self.config_path();
        if !p.exists() {
            return Ok(CompanionConfig::default());
        }
        let raw = std::fs::read_to_string(&p)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save_config(&self, cfg: &CompanionConfig) -> Result<()> {
        self.ensure_dirs()?;
        let json = serde_json::to_string_pretty(cfg)?;
        std::fs::write(self.config_path(), json)?;
        Ok(())
    }

    pub fn load_authorized(&self) -> Result<Vec<AuthorizedController>> {
        let p = self.authorized_path();
        if !p.exists() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&p)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save_authorized(&self, list: &[AuthorizedController]) -> Result<()> {
        self.ensure_dirs()?;
        let json = serde_json::to_string_pretty(list)?;
        std::fs::write(self.authorized_path(), json)?;
        Ok(())
    }

    pub fn is_authorized(&self, public_key_b64: &str, cert_fingerprint: &str) -> Result<bool> {
        let list = self.load_authorized()?;
        Ok(list
            .iter()
            .any(|c| c.public_key_b64 == public_key_b64 && c.cert_fingerprint == cert_fingerprint))
    }

    pub fn authorize_controller(&self, id: &PublicIdentity) -> Result<AuthorizedController> {
        let mut list = self.load_authorized()?;
        let entry = AuthorizedController {
            device_id: id.device_id.clone(),
            hostname: id.hostname.clone(),
            public_key_b64: id.public_key_b64.clone(),
            cert_fingerprint: id.cert_fingerprint.clone(),
            paired_at: Utc::now(),
        };
        list.retain(|c| c.device_id != id.device_id && c.public_key_b64 != id.public_key_b64);
        list.push(entry.clone());
        self.save_authorized(&list)?;
        self.audit(
            "controller_paired",
            serde_json::json!({
                "device_id": id.device_id,
                "hostname": id.hostname,
            }),
        );
        Ok(entry)
    }

    pub fn revoke_controller(&self, device_id: &str) -> Result<bool> {
        let mut list = self.load_authorized()?;
        let before = list.len();
        list.retain(|c| c.device_id != device_id);
        let removed = list.len() != before;
        if removed {
            self.save_authorized(&list)?;
            self.audit(
                "controller_revoked",
                serde_json::json!({ "device_id": device_id }),
            );
        }
        Ok(removed)
    }

    /// Generate a single-use pairing token, storing only its SHA-256 hash on disk.
    pub fn issue_pairing_token(&self, ttl_secs: i64) -> Result<SecretString> {
        self.ensure_dirs()?;
        let token = generate_pairing_token();
        let hash = sha256_hex(token.expose_secret().as_bytes());
        let now = Utc::now();

        let mut tokens = self.load_tokens()?;
        tokens.retain(|t| t.expires_at > now);
        tokens.push(PendingToken {
            token_hash: hash,
            created_at: now,
            expires_at: now + Duration::seconds(ttl_secs),
        });
        self.save_tokens(&tokens)?;
        self.audit(
            "pairing_token_issued",
            serde_json::json!({ "ttl_secs": ttl_secs }),
        );
        Ok(token)
    }

    /// Verify and consume a single-use pairing token. Returns `true` if valid.
    pub fn consume_pairing_token(&self, plaintext: &str) -> Result<bool> {
        let now = Utc::now();
        let hash = sha256_hex(plaintext.as_bytes());
        let mut tokens = self.load_tokens()?;
        tokens.retain(|t| t.expires_at > now);
        let before = tokens.len();
        tokens.retain(|t| t.token_hash != hash);
        let matched = tokens.len() != before;
        self.save_tokens(&tokens)?;
        Ok(matched)
    }

    fn load_tokens(&self) -> Result<Vec<PendingToken>> {
        let p = self.tokens_path();
        if !p.exists() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&p)?;
        Ok(serde_json::from_str(&raw)?)
    }

    fn save_tokens(&self, tokens: &[PendingToken]) -> Result<()> {
        let json = serde_json::to_string_pretty(tokens)?;
        let p = self.tokens_path();
        std::fs::write(&p, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn add_workspace(&self, name: String, root_path: PathBuf, read_only: bool) -> Result<()> {
        let canonical = std::fs::canonicalize(&root_path).map_err(|e| {
            AgentBridgeError::Config(format!(
                "workspace path '{}' does not exist or cannot be canonicalized: {e}",
                root_path.display()
            ))
        })?;
        if !canonical.is_dir() {
            return Err(AgentBridgeError::Config(format!(
                "workspace path '{}' is not a directory",
                canonical.display()
            )));
        }
        let mut cfg = self.load_config()?;
        cfg.workspaces.retain(|w| w.name != name);
        cfg.workspaces.push(WorkspaceEntry {
            name: name.clone(),
            root_path: canonical.clone(),
            read_only,
        });
        self.save_config(&cfg)?;
        self.audit(
            "workspace_added",
            serde_json::json!({
                "name": name,
                "path": canonical.display().to_string(),
                "read_only": read_only,
            }),
        );
        Ok(())
    }

    pub fn remove_workspace(&self, name: &str) -> Result<bool> {
        let mut cfg = self.load_config()?;
        let before = cfg.workspaces.len();
        cfg.workspaces.retain(|w| w.name != name);
        let removed = cfg.workspaces.len() != before;
        if removed {
            self.save_config(&cfg)?;
            self.audit("workspace_removed", serde_json::json!({ "name": name }));
        }
        Ok(removed)
    }

    pub fn find_workspace(&self, name: &str) -> Result<WorkspaceEntry> {
        let cfg = self.load_config()?;
        cfg.workspaces
            .into_iter()
            .find(|w| w.name == name)
            .ok_or_else(|| AgentBridgeError::NotFound(format!("unknown workspace '{name}'")))
    }

    pub fn audit(&self, event: &str, data: serde_json::Value) {
        let _ = self.ensure_dirs();
        let entry = serde_json::json!({
            "ts": Utc::now().to_rfc3339(),
            "event": event,
            "data": data,
        });
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.audit_log_path())
        {
            let _ = writeln!(file, "{entry}");
        }
    }
}

/// Resolve the default private bind address:
/// 1. Explicit `--bind` or config override (refuses `0.0.0.0` / `::` unless `allow_insecure_bind`).
/// 2. Local Tailscale IPv4 (`100.x.y.z`) if Tailscale is running.
/// 3. `127.0.0.1` loopback (for SSH-tunneled fallback).
pub async fn resolve_bind_addr(
    explicit: Option<String>,
    allow_insecure_bind: bool,
) -> Result<String> {
    if let Some(addr) = explicit {
        if let Ok(ip) = addr.parse::<IpAddr>() {
            if ip.is_unspecified() && !allow_insecure_bind {
                return Err(AgentBridgeError::Config(
                    "refusing to bind to wildcard address (0.0.0.0 / ::); bind to a Tailscale IP or 127.0.0.1, or pass --allow-insecure-bind explicitly".into(),
                ));
            }
        }
        return Ok(addr);
    }

    let ts = TailscaleProvider::new();
    let status =
        <TailscaleProvider as agentbridge_core::discovery::NetworkProvider>::status(&ts).await;
    if status.running {
        if let Some(ip) = status.self_ip {
            return Ok(ip);
        }
    }

    Ok("127.0.0.1".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn pairing_token_is_single_use_and_hashed() {
        let tmp = TempDir::new().unwrap();
        let store = CompanionStore::new(tmp.path());
        let token = store.issue_pairing_token(600).unwrap();

        // Plaintext token must never appear on disk
        let raw_file = std::fs::read_to_string(tmp.path().join("pending_tokens.json")).unwrap();
        assert!(!raw_file.contains(token.expose_secret()));

        assert!(store.consume_pairing_token(token.expose_secret()).unwrap());
        // Second use must fail
        assert!(!store.consume_pairing_token(token.expose_secret()).unwrap());
    }

    #[tokio::test]
    async fn refuses_wildcard_bind_by_default() {
        let err = resolve_bind_addr(Some("0.0.0.0".into()), false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("refusing to bind"));
        let ok = resolve_bind_addr(Some("127.0.0.1".into()), false)
            .await
            .unwrap();
        assert_eq!(ok, "127.0.0.1");
    }
}
