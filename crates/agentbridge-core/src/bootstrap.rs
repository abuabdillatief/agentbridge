use tokio::process::Command;

use crate::client::CompanionClient;
use crate::error::{AgentBridgeError, Result};
use crate::identity::DeviceIdentity;
use crate::protocol::MachineInfo;
use crate::store::{PairedMachine, TransportKind};

/// Options for one-time SSH-assisted companion bootstrap & pairing.
#[derive(Debug, Clone)]
pub struct SshBootstrapOptions {
    pub host: String,
    pub ssh_user: Option<String>,
    pub ssh_port: u16,
    pub companion_address: String,
    pub companion_port: u16,
    pub friendly_name: Option<String>,
    pub transport: TransportKind,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SshProbeResult {
    pub reachable: bool,
    pub companion_installed: bool,
    pub companion_version: Option<String>,
    pub remote_os: Option<String>,
}

fn ssh_target(opts: &SshBootstrapOptions) -> String {
    match &opts.ssh_user {
        Some(u) if !u.is_empty() => format!("{u}@{}", opts.host),
        _ => opts.host.clone(),
    }
}

async fn run_ssh(opts: &SshBootstrapOptions, remote_cmd: &str) -> Result<String> {
    let target = ssh_target(opts);
    let output = Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-p",
            &opts.ssh_port.to_string(),
            &target,
            remote_cmd,
        ])
        .output()
        .await?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AgentBridgeError::RemoteExec(format!(
            "ssh command failed on {target}: {}",
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Probe whether a remote machine is reachable via SSH and has `agentbridge-companion` installed.
pub async fn probe_remote_companion(opts: &SshBootstrapOptions) -> SshProbeResult {
    let cmd = "uname -s && (command -v agentbridge-companion >/dev/null 2>&1 && agentbridge-companion --version || echo NOT_INSTALLED)";
    match run_ssh(opts, cmd).await {
        Ok(out) => {
            let mut lines = out.lines();
            let remote_os = lines.next().map(|s| s.trim().to_string());
            let ver_line = lines.next().map(|s| s.trim().to_string());
            let installed = ver_line.as_deref().is_some_and(|v| v != "NOT_INSTALLED");
            SshProbeResult {
                reachable: true,
                companion_installed: installed,
                companion_version: if installed { ver_line } else { None },
                remote_os,
            }
        }
        Err(_) => SshProbeResult {
            reachable: false,
            companion_installed: false,
            companion_version: None,
            remote_os: None,
        },
    }
}

/// Guided one-time SSH bootstrap:
/// 1. Ensures `agentbridge-companion init` has run.
/// 2. Requests a fresh single-use pairing token via SSH.
/// 3. Pairs over mTLS directly with the companion (no repeated SSH needed after this).
pub async fn bootstrap_and_pair_via_ssh(
    identity: &DeviceIdentity,
    opts: &SshBootstrapOptions,
) -> Result<(PairedMachine, MachineInfo)> {
    let token_out = run_ssh(
        opts,
        "agentbridge-companion init >/dev/null 2>&1 || true; agentbridge-companion pair-token --raw",
    )
    .await?;

    let token = token_out
        .lines()
        .last()
        .map(str::trim)
        .filter(|t| t.starts_with("abp_"))
        .ok_or_else(|| {
            AgentBridgeError::Auth(
                "remote companion did not return a valid one-time pairing token".into(),
            )
        })?;

    CompanionClient::pair(
        identity,
        &opts.companion_address,
        opts.companion_port,
        token,
        opts.friendly_name.clone(),
        opts.transport.clone(),
        opts.ssh_user.clone(),
        Some(opts.ssh_port),
    )
    .await
}

/// Generate a Linux `systemd --user` unit file for unprivileged `agentbridge-companion`.
pub fn systemd_user_unit(binary_path: &str) -> String {
    format!(
        r#"[Unit]
Description=AgentBridge Remote Companion Daemon
After=network-online.target

[Service]
Type=simple
ExecStart={binary_path} serve
Restart=on-failure
RestartSec=3
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=default.target
"#
    )
}

/// Generate a macOS `launchd` LaunchAgent plist for unprivileged `agentbridge-companion`.
pub fn launchd_agent_plist(binary_path: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>dev.abuabdillatief.agentbridge.companion</string>
    <key>ProgramArguments</key>
    <array>
        <string>{binary_path}</string>
        <string>serve</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
</dict>
</plist>
"#
    )
}
