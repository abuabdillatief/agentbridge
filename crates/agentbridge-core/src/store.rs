use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::DEFAULT_COMPANION_PORT;

/// Transport used to reach a remote machine's companion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    Tailscale,
    SshTunnel,
    Direct,
}

/// A paired remote machine pinned by its Ed25519 public key and TLS certificate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairedMachine {
    pub machine_id: String,
    pub name: String,
    pub address: String,
    pub companion_port: u16,
    pub pinned_public_key_b64: String,
    pub pinned_cert_fingerprint: String,
    pub transport: TransportKind,
    #[serde(default)]
    pub ssh_user: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    pub paired_at: DateTime<Utc>,
}

/// User-configured manual SSH/direct host entry (for environments without Tailscale).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManualHost {
    pub alias: String,
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub ssh_port: u16,
    #[serde(default)]
    pub ssh_user: Option<String>,
    #[serde(default = "default_companion_port")]
    pub companion_port: u16,
}

fn default_ssh_port() -> u16 {
    22
}

fn default_companion_port() -> u16 {
    DEFAULT_COMPANION_PORT
}

/// Persistent local controller configuration (`controller.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ControllerConfig {
    #[serde(default)]
    pub paired_machines: Vec<PairedMachine>,
    #[serde(default)]
    pub manual_hosts: Vec<ManualHost>,
    #[serde(default)]
    pub mount_root: Option<PathBuf>,
}

impl ControllerConfig {
    /// Default base directory for AgentBridge state (`$AGENTBRIDGE_HOME` or `~/.config/agentbridge`).
    pub fn default_home_dir() -> PathBuf {
        if let Ok(env_dir) = std::env::var("AGENTBRIDGE_HOME") {
            if !env_dir.trim().is_empty() {
                return PathBuf::from(env_dir);
            }
        }
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("agentbridge")
    }

    pub fn default_config_path() -> PathBuf {
        Self::default_home_dir().join("controller.json")
    }

    pub fn default_secrets_dir() -> PathBuf {
        Self::default_home_dir().join("secrets")
    }

    pub fn effective_mount_root(&self) -> PathBuf {
        if let Some(root) = &self.mount_root {
            return root.clone();
        }
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("AgentBridge")
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)?;
        let cfg: Self = serde_json::from_str(&raw)?;
        Ok(cfg)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn load_default() -> Result<Self> {
        Self::load_from(&Self::default_config_path())
    }

    pub fn save_default(&self) -> Result<()> {
        self.save_to(&Self::default_config_path())
    }

    pub fn upsert_paired_machine(&mut self, machine: PairedMachine) {
        if let Some(existing) = self
            .paired_machines
            .iter_mut()
            .find(|m| m.machine_id == machine.machine_id || m.address == machine.address)
        {
            *existing = machine;
        } else {
            self.paired_machines.push(machine);
        }
    }

    pub fn remove_paired_machine(&mut self, machine_id_or_name: &str) -> bool {
        let before = self.paired_machines.len();
        self.paired_machines
            .retain(|m| m.machine_id != machine_id_or_name && m.name != machine_id_or_name);
        self.paired_machines.len() != before
    }

    pub fn find_paired(&self, id_or_name_or_addr: &str) -> Option<&PairedMachine> {
        self.paired_machines.iter().find(|m| {
            m.machine_id == id_or_name_or_addr
                || m.name.eq_ignore_ascii_case(id_or_name_or_addr)
                || m.address == id_or_name_or_addr
        })
    }

    pub fn upsert_manual_host(&mut self, host: ManualHost) {
        if let Some(existing) = self
            .manual_hosts
            .iter_mut()
            .find(|h| h.alias.eq_ignore_ascii_case(&host.alias))
        {
            *existing = host;
        } else {
            self.manual_hosts.push(host);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn config_roundtrip_and_upsert() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("controller.json");

        let mut cfg = ControllerConfig::default();
        cfg.upsert_paired_machine(PairedMachine {
            machine_id: "ab_1234".into(),
            name: "ubuntu-dev".into(),
            address: "100.64.0.10".into(),
            companion_port: DEFAULT_COMPANION_PORT,
            pinned_public_key_b64: "AAAA".into(),
            pinned_cert_fingerprint: "deadbeef".into(),
            transport: TransportKind::Tailscale,
            ssh_user: Some("ubuntu".into()),
            ssh_port: Some(22),
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            paired_at: Utc::now(),
        });
        cfg.save_to(&path).unwrap();

        let loaded = ControllerConfig::load_from(&path).unwrap();
        assert_eq!(loaded.paired_machines.len(), 1);
        assert_eq!(
            loaded.find_paired("ubuntu-dev").unwrap().address,
            "100.64.0.10"
        );
    }
}
