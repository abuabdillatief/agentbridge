use std::collections::HashMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::error::{AgentBridgeError, Result};
use crate::store::{ControllerConfig, ManualHost};
use crate::DEFAULT_COMPANION_PORT;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiscoverySource {
    Tailscale,
    SshConfig,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderStatus {
    pub provider: String,
    pub available: bool,
    pub running: bool,
    pub detail: String,
    pub self_ip: Option<String>,
    pub tailnet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveredMachine {
    pub id: String,
    pub name: String,
    pub dns_name: Option<String>,
    pub addresses: Vec<String>,
    pub primary_address: String,
    pub os: Option<String>,
    pub online: bool,
    pub is_self: bool,
    pub source: DiscoverySource,
    pub ssh_user: Option<String>,
    pub ssh_port: u16,
    pub companion_port: u16,
    pub paired: bool,
    pub paired_machine_id: Option<String>,
}

#[async_trait]
pub trait NetworkProvider: Send + Sync {
    fn name(&self) -> &'static str;
    async fn status(&self) -> ProviderStatus;
    async fn discover(&self) -> Result<Vec<DiscoveredMachine>>;
}

/// Discovers peers from the local Tailscale CLI (`tailscale status --json`).
pub struct TailscaleProvider {
    binary_override: Option<PathBuf>,
}

impl Default for TailscaleProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TailscaleProvider {
    pub fn new() -> Self {
        Self {
            binary_override: None,
        }
    }

    pub fn with_binary(path: impl Into<PathBuf>) -> Self {
        Self {
            binary_override: Some(path.into()),
        }
    }

    /// Locate the Tailscale CLI binary on macOS or Linux.
    pub fn find_binary(&self) -> Option<PathBuf> {
        if let Some(p) = &self.binary_override {
            return p.exists().then(|| p.clone());
        }
        let candidates = [
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/usr/local/bin/tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/bin/tailscale",
        ];
        for candidate in candidates {
            let p = Path::new(candidate);
            if p.exists() {
                return Some(p.to_path_buf());
            }
        }
        // Fallback: check PATH via `which`
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join("tailscale"))
                .find(|p| p.exists())
        })
    }

    async fn fetch_status_json(&self) -> Result<TailscaleStatusJson> {
        let bin = self.find_binary().ok_or_else(|| {
            AgentBridgeError::Discovery("Tailscale CLI not found on this machine".into())
        })?;

        let output = Command::new(&bin)
            .args(["status", "--json"])
            .output()
            .await
            .map_err(|e| {
                AgentBridgeError::Discovery(format!("failed to execute {}: {e}", bin.display()))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AgentBridgeError::Discovery(format!(
                "tailscale status failed: {}",
                stderr.trim()
            )));
        }

        let parsed: TailscaleStatusJson = serde_json::from_slice(&output.stdout)?;
        Ok(parsed)
    }

    /// Parse raw `tailscale status --json` payload into discovered machines.
    pub fn parse_status_json(raw: &str) -> Result<(ProviderStatus, Vec<DiscoveredMachine>)> {
        let status: TailscaleStatusJson = serde_json::from_str(raw)?;
        Ok(Self::convert_status(status))
    }

    fn convert_status(status: TailscaleStatusJson) -> (ProviderStatus, Vec<DiscoveredMachine>) {
        let running = status
            .backend_state
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("Running"))
            .unwrap_or(false);

        let self_ip = status
            .self_node
            .as_ref()
            .and_then(|s| pick_ipv4(&s.tailscale_ips));

        let tailnet = status
            .current_tailnet
            .as_ref()
            .and_then(|t| t.magic_dns_suffix.clone().or_else(|| t.name.clone()))
            .or_else(|| status.magic_dns_suffix.clone());

        let provider_status = ProviderStatus {
            provider: "tailscale".into(),
            available: true,
            running,
            detail: status
                .backend_state
                .clone()
                .unwrap_or_else(|| "Unknown".into()),
            self_ip,
            tailnet,
        };

        let mut machines = Vec::new();
        if let Some(self_node) = status.self_node {
            if let Some(m) = peer_to_machine(self_node, true) {
                machines.push(m);
            }
        }
        if let Some(peers) = status.peer {
            for peer in peers.into_values() {
                if let Some(m) = peer_to_machine(peer, false) {
                    machines.push(m);
                }
            }
        }

        machines.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.is_self.cmp(&b.is_self))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        (provider_status, machines)
    }
}

#[async_trait]
impl NetworkProvider for TailscaleProvider {
    fn name(&self) -> &'static str {
        "tailscale"
    }

    async fn status(&self) -> ProviderStatus {
        if self.find_binary().is_none() {
            return ProviderStatus {
                provider: "tailscale".into(),
                available: false,
                running: false,
                detail: "Tailscale CLI not installed".into(),
                self_ip: None,
                tailnet: None,
            };
        }
        match self.fetch_status_json().await {
            Ok(parsed) => Self::convert_status(parsed).0,
            Err(e) => ProviderStatus {
                provider: "tailscale".into(),
                available: true,
                running: false,
                detail: e.to_string(),
                self_ip: None,
                tailnet: None,
            },
        }
    }

    async fn discover(&self) -> Result<Vec<DiscoveredMachine>> {
        let parsed = self.fetch_status_json().await?;
        Ok(Self::convert_status(parsed).1)
    }
}

#[derive(Debug, Deserialize)]
struct TailscaleStatusJson {
    #[serde(rename = "BackendState")]
    backend_state: Option<String>,
    #[serde(rename = "MagicDNSSuffix")]
    magic_dns_suffix: Option<String>,
    #[serde(rename = "CurrentTailnet")]
    current_tailnet: Option<TailnetInfo>,
    #[serde(rename = "Self")]
    self_node: Option<TailscalePeerJson>,
    #[serde(rename = "Peer")]
    peer: Option<HashMap<String, TailscalePeerJson>>,
}

#[derive(Debug, Deserialize)]
struct TailnetInfo {
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "MagicDNSSuffix")]
    magic_dns_suffix: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TailscalePeerJson {
    #[serde(rename = "ID")]
    id: Option<String>,
    #[serde(rename = "HostName")]
    host_name: Option<String>,
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "OS")]
    os: Option<String>,
    #[serde(rename = "Online")]
    online: Option<bool>,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<String>,
}

fn pick_ipv4(ips: &[String]) -> Option<String> {
    ips.iter()
        .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
        .cloned()
        .or_else(|| ips.first().cloned())
}

fn peer_to_machine(peer: TailscalePeerJson, is_self: bool) -> Option<DiscoveredMachine> {
    let primary_address = pick_ipv4(&peer.tailscale_ips)?;
    let dns_clean = peer
        .dns_name
        .as_deref()
        .map(|d| d.trim_end_matches('.').to_string())
        .filter(|d| !d.is_empty());

    let friendly_name = peer
        .host_name
        .as_deref()
        .filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case("localhost"))
        .map(String::from)
        .or_else(|| {
            dns_clean
                .as_deref()
                .and_then(|d| d.split('.').next())
                .map(String::from)
        })
        .unwrap_or_else(|| primary_address.clone());

    let id = peer.id.unwrap_or_else(|| format!("ts-{primary_address}"));

    Some(DiscoveredMachine {
        id,
        name: friendly_name,
        dns_name: dns_clean,
        addresses: peer.tailscale_ips,
        primary_address,
        os: peer.os,
        online: peer.online.unwrap_or(false),
        is_self,
        source: DiscoverySource::Tailscale,
        ssh_user: None,
        ssh_port: 22,
        companion_port: DEFAULT_COMPANION_PORT,
        paired: false,
        paired_machine_id: None,
    })
}

/// Discovers remote machines from `~/.ssh/config` and manual host entries.
pub struct SshFallbackProvider {
    ssh_config_path: PathBuf,
    manual_hosts: Vec<ManualHost>,
}

impl SshFallbackProvider {
    pub fn new(manual_hosts: Vec<ManualHost>) -> Self {
        let ssh_config_path = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".ssh")
            .join("config");
        Self {
            ssh_config_path,
            manual_hosts,
        }
    }

    pub fn with_ssh_config_path(path: impl Into<PathBuf>, manual_hosts: Vec<ManualHost>) -> Self {
        Self {
            ssh_config_path: path.into(),
            manual_hosts,
        }
    }

    /// Parse an OpenSSH config file into discovered machine entries.
    pub fn parse_ssh_config(content: &str) -> Vec<DiscoveredMachine> {
        let mut results = Vec::new();
        let mut current_aliases: Vec<String> = Vec::new();
        let mut hostname: Option<String> = None;
        let mut user: Option<String> = None;
        let mut port: u16 = 22;

        let flush = |aliases: &mut Vec<String>,
                     hostname: &mut Option<String>,
                     user: &mut Option<String>,
                     port: &mut u16,
                     out: &mut Vec<DiscoveredMachine>| {
            for alias in aliases.drain(..) {
                if alias.contains('*') || alias.contains('?') || alias.starts_with('!') {
                    continue;
                }
                let addr = hostname.clone().unwrap_or_else(|| alias.clone());
                out.push(DiscoveredMachine {
                    id: format!("ssh-{alias}"),
                    name: alias,
                    dns_name: None,
                    addresses: vec![addr.clone()],
                    primary_address: addr,
                    os: None,
                    online: true, // SSH config hosts are reachable on demand
                    is_self: false,
                    source: DiscoverySource::SshConfig,
                    ssh_user: user.clone(),
                    ssh_port: *port,
                    companion_port: DEFAULT_COMPANION_PORT,
                    paired: false,
                    paired_machine_id: None,
                });
            }
            *hostname = None;
            *user = None;
            *port = 22;
        };

        for raw_line in content.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(key) = parts.next() else {
                continue;
            };
            let rest: Vec<&str> = parts.collect();
            if rest.is_empty() {
                continue;
            }
            match key.to_ascii_lowercase().as_str() {
                "host" => {
                    flush(
                        &mut current_aliases,
                        &mut hostname,
                        &mut user,
                        &mut port,
                        &mut results,
                    );
                    current_aliases = rest.into_iter().map(String::from).collect();
                }
                "hostname" => {
                    hostname = Some(rest[0].to_string());
                }
                "user" => {
                    user = Some(rest[0].to_string());
                }
                "port" => {
                    if let Ok(p) = rest[0].parse::<u16>() {
                        port = p;
                    }
                }
                _ => {}
            }
        }
        flush(
            &mut current_aliases,
            &mut hostname,
            &mut user,
            &mut port,
            &mut results,
        );
        results
    }
}

#[async_trait]
impl NetworkProvider for SshFallbackProvider {
    fn name(&self) -> &'static str {
        "ssh-fallback"
    }

    async fn status(&self) -> ProviderStatus {
        let ssh_exists = self.ssh_config_path.exists();
        ProviderStatus {
            provider: "ssh-fallback".into(),
            available: true,
            running: true,
            detail: format!(
                "~/.ssh/config: {}, manual hosts: {}",
                if ssh_exists { "present" } else { "none" },
                self.manual_hosts.len()
            ),
            self_ip: None,
            tailnet: None,
        }
    }

    async fn discover(&self) -> Result<Vec<DiscoveredMachine>> {
        let mut machines = Vec::new();
        if self.ssh_config_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&self.ssh_config_path) {
                machines.extend(Self::parse_ssh_config(&content));
            }
        }
        for host in &self.manual_hosts {
            machines.push(DiscoveredMachine {
                id: format!("manual-{}", host.alias),
                name: host.alias.clone(),
                dns_name: None,
                addresses: vec![host.host.clone()],
                primary_address: host.host.clone(),
                os: None,
                online: true,
                is_self: false,
                source: DiscoverySource::Manual,
                ssh_user: host.ssh_user.clone(),
                ssh_port: host.ssh_port,
                companion_port: host.companion_port,
                paired: false,
                paired_machine_id: None,
            });
        }
        Ok(machines)
    }
}

/// Aggregated discovery snapshot returned to the UI and CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverySnapshot {
    pub tailscale: ProviderStatus,
    pub ssh_fallback: ProviderStatus,
    pub machines: Vec<DiscoveredMachine>,
}

/// Runs all configured `NetworkProvider`s and overlays local pairing state.
pub async fn discover_all(config: &ControllerConfig) -> DiscoverySnapshot {
    let ts = TailscaleProvider::new();
    let ssh = SshFallbackProvider::new(config.manual_hosts.clone());

    let (ts_status, ssh_status) = tokio::join!(ts.status(), ssh.status());
    let mut machines = Vec::new();

    if ts_status.running {
        if let Ok(ts_machines) = ts.discover().await {
            machines.extend(ts_machines);
        }
    }
    if let Ok(ssh_machines) = ssh.discover().await {
        for m in ssh_machines {
            let duplicate = machines.iter().any(|existing| {
                existing.primary_address == m.primary_address
                    || existing.name.eq_ignore_ascii_case(&m.name)
            });
            if !duplicate {
                machines.push(m);
            }
        }
    }

    // Ensure paired machines not currently returned by a provider still show up (e.g. offline/direct)
    for paired in &config.paired_machines {
        if let Some(existing) = machines.iter_mut().find(|m| {
            m.primary_address == paired.address
                || m.addresses.contains(&paired.address)
                || m.name.eq_ignore_ascii_case(&paired.name)
        }) {
            existing.paired = true;
            existing.paired_machine_id = Some(paired.machine_id.clone());
            existing.companion_port = paired.companion_port;
            if existing.ssh_user.is_none() {
                existing.ssh_user = paired.ssh_user.clone();
            }
            if existing.os.is_none() {
                existing.os = paired.os.clone();
            }
        } else {
            machines.push(DiscoveredMachine {
                id: paired.machine_id.clone(),
                name: paired.name.clone(),
                dns_name: None,
                addresses: vec![paired.address.clone()],
                primary_address: paired.address.clone(),
                os: paired.os.clone(),
                online: false,
                is_self: false,
                source: DiscoverySource::Manual,
                ssh_user: paired.ssh_user.clone(),
                ssh_port: paired.ssh_port.unwrap_or(22),
                companion_port: paired.companion_port,
                paired: true,
                paired_machine_id: Some(paired.machine_id.clone()),
            });
        }
    }

    DiscoverySnapshot {
        tailscale: ts_status,
        ssh_fallback: ssh_status,
        machines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_tailscale_status_json() {
        let fixture = r#"{
            "BackendState": "Running",
            "MagicDNSSuffix": "tail9aaa72.ts.net",
            "Self": {
                "ID": "nSelf1",
                "HostName": "mac-mini",
                "DNSName": "mac-mini.tail9aaa72.ts.net.",
                "OS": "macOS",
                "Online": true,
                "TailscaleIPs": ["100.101.153.52", "fd7a:115c::1"]
            },
            "Peer": {
                "nodekey:1": {
                    "ID": "nPeer1",
                    "HostName": "ubuntu-dev",
                    "DNSName": "ubuntu-dev.tail9aaa72.ts.net.",
                    "OS": "linux",
                    "Online": true,
                    "TailscaleIPs": ["100.77.22.10", "fd7a:115c::2"]
                },
                "nodekey:2": {
                    "ID": "nPeer2",
                    "HostName": "localhost",
                    "DNSName": "build-box.tail9aaa72.ts.net.",
                    "OS": "linux",
                    "Online": false,
                    "TailscaleIPs": ["100.77.22.11"]
                }
            }
        }"#;

        let (status, machines) = TailscaleProvider::parse_status_json(fixture).unwrap();
        assert!(status.running);
        assert_eq!(status.self_ip.as_deref(), Some("100.101.153.52"));
        assert_eq!(status.tailnet.as_deref(), Some("tail9aaa72.ts.net"));
        assert_eq!(machines.len(), 3);

        // Online peers come first (non-self before self)
        assert_eq!(machines[0].name, "ubuntu-dev");
        assert_eq!(machines[0].primary_address, "100.77.22.10");
        assert!(machines[0].online);
        assert!(!machines[0].is_self);

        // "localhost" falls back to DNSName first label
        let offline = machines.iter().find(|m| m.id == "nPeer2").unwrap();
        assert_eq!(offline.name, "build-box");
        assert!(!offline.online);
    }

    #[test]
    fn parses_ssh_config_entries_and_skips_wildcards() {
        let ssh_cfg = r#"
# Comment line
Host *
    ServerAliveInterval 60

Host dev-ubuntu
    HostName 192.168.1.42
    User ubuntu
    Port 2222

Host gpu-box
    HostName 10.0.0.8
    User ml
"#;
        let machines = SshFallbackProvider::parse_ssh_config(ssh_cfg);
        assert_eq!(machines.len(), 2);
        assert_eq!(machines[0].name, "dev-ubuntu");
        assert_eq!(machines[0].primary_address, "192.168.1.42");
        assert_eq!(machines[0].ssh_user.as_deref(), Some("ubuntu"));
        assert_eq!(machines[0].ssh_port, 2222);
        assert_eq!(machines[1].name, "gpu-box");
        assert_eq!(machines[1].ssh_port, 22);
    }
}
