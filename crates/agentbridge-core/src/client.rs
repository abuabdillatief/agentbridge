use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::Utc;
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use crate::error::{AgentBridgeError, Result};
use crate::identity::{extract_ed25519_pubkey_from_cert_der, sha256_hex, DeviceIdentity};
use crate::protocol::{
    read_frame, write_frame, ExecStream, MachineInfo, RequestEnvelope, ResponseEnvelope,
    RpcErrorCode, RpcRequest, RpcResponse, VfsDirEntry, VfsNodeAttr, WorkspaceInfo,
};
use crate::store::{PairedMachine, TransportKind};
use crate::tls::build_client_tls_config;

/// Result of a remote command execution.
#[derive(Debug, Clone)]
pub struct ExecOutcome {
    pub exec_id: String,
    pub exit_code: i32,
    pub timed_out: bool,
    pub cancelled: bool,
    pub duration_ms: u64,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Authenticated mTLS RPC client to a remote `agentbridge-companion` daemon.
pub struct CompanionClient {
    stream: Mutex<TlsStream<TcpStream>>,
    next_id: AtomicU64,
    peer_cert_fingerprint: String,
    peer_public_key_b64: String,
}

impl CompanionClient {
    /// Connect to a paired companion verifying its pinned TLS certificate fingerprint.
    pub async fn connect_paired(
        identity: &DeviceIdentity,
        machine: &PairedMachine,
    ) -> Result<Self> {
        Self::connect_raw(
            identity,
            &machine.address,
            machine.companion_port,
            Some(&machine.pinned_cert_fingerprint),
        )
        .await
    }

    /// Connect to an unpaired companion to exchange a one-time pairing token.
    #[allow(clippy::too_many_arguments)]
    pub async fn pair(
        identity: &DeviceIdentity,
        address: &str,
        port: u16,
        pairing_token: &str,
        friendly_name: Option<String>,
        transport: TransportKind,
        ssh_user: Option<String>,
        ssh_port: Option<u16>,
    ) -> Result<(PairedMachine, MachineInfo)> {
        let client = Self::connect_raw(identity, address, port, None).await?;
        let resp = client
            .call(RpcRequest::Pair {
                pairing_token: pairing_token.to_string(),
                controller_identity: identity.public().clone(),
            })
            .await?;

        match resp {
            RpcResponse::Paired {
                companion_identity,
                machine_info,
            } => {
                // Verify the identity claimed in JSON matches the TLS peer certificate.
                if companion_identity.cert_fingerprint != client.peer_cert_fingerprint
                    || companion_identity.public_key_b64 != client.peer_public_key_b64
                {
                    return Err(AgentBridgeError::Auth(
                        "companion TLS certificate does not match claimed identity".into(),
                    ));
                }

                let paired = PairedMachine {
                    machine_id: companion_identity.device_id,
                    name: friendly_name.unwrap_or_else(|| machine_info.hostname.clone()),
                    address: address.to_string(),
                    companion_port: port,
                    pinned_public_key_b64: client.peer_public_key_b64.clone(),
                    pinned_cert_fingerprint: client.peer_cert_fingerprint.clone(),
                    transport,
                    ssh_user,
                    ssh_port,
                    os: Some(machine_info.os.clone()),
                    arch: Some(machine_info.arch.clone()),
                    paired_at: Utc::now(),
                };
                Ok((paired, machine_info))
            }
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected pair response: {other:?}"
            ))),
        }
    }

    async fn connect_raw(
        identity: &DeviceIdentity,
        address: &str,
        port: u16,
        pinned_fingerprint: Option<&str>,
    ) -> Result<Self> {
        let tls_cfg = build_client_tls_config(identity, pinned_fingerprint)?;
        let connector = TlsConnector::from(tls_cfg);

        let tcp = TcpStream::connect((address, port)).await?;
        let _ = tcp.set_nodelay(true);

        let server_name = ServerName::try_from("localhost")
            .map_err(|e| AgentBridgeError::Crypto(format!("invalid server name: {e}")))?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| AgentBridgeError::Auth(format!("mTLS handshake failed: {e}")))?;

        let peer_certs =
            tls.get_ref().1.peer_certificates().ok_or_else(|| {
                AgentBridgeError::Auth("companion presented no certificate".into())
            })?;
        let leaf = peer_certs
            .first()
            .ok_or_else(|| AgentBridgeError::Auth("companion certificate chain empty".into()))?;
        let peer_cert_fingerprint = sha256_hex(leaf.as_ref());
        let peer_public_key_b64 = extract_ed25519_pubkey_from_cert_der(leaf.as_ref())?;

        Ok(Self {
            stream: Mutex::new(tls),
            next_id: AtomicU64::new(1),
            peer_cert_fingerprint,
            peer_public_key_b64,
        })
    }

    pub async fn call(&self, request: RpcRequest) -> Result<RpcResponse> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let env = RequestEnvelope { id, request };
        let mut guard = self.stream.lock().await;
        write_frame(&mut *guard, &env).await?;
        let resp: ResponseEnvelope = read_frame(&mut *guard)
            .await?
            .ok_or_else(|| AgentBridgeError::Protocol("connection closed by companion".into()))?;
        if resp.id != id {
            return Err(AgentBridgeError::Protocol(format!(
                "mismatched response id: expected {id}, got {}",
                resp.id
            )));
        }
        Ok(resp.response)
    }

    pub async fn ping(&self) -> Result<i64> {
        match self.call(RpcRequest::Ping).await? {
            RpcResponse::Pong { timestamp_ms } => Ok(timestamp_ms),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected ping response: {other:?}"
            ))),
        }
    }

    pub async fn machine_info(&self) -> Result<MachineInfo> {
        match self.call(RpcRequest::GetMachineInfo).await? {
            RpcResponse::MachineInfo(info) => Ok(info),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected machine_info response: {other:?}"
            ))),
        }
    }

    pub async fn list_workspaces(&self) -> Result<Vec<WorkspaceInfo>> {
        match self.call(RpcRequest::ListWorkspaces).await? {
            RpcResponse::Workspaces { workspaces } => Ok(workspaces),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected workspaces response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_stat(&self, workspace: &str, path: &str) -> Result<VfsNodeAttr> {
        match self
            .call(RpcRequest::VfsStat {
                workspace: workspace.into(),
                path: path.into(),
            })
            .await?
        {
            RpcResponse::VfsAttr(attr) => Ok(attr),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_stat response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_readdir(&self, workspace: &str, path: &str) -> Result<Vec<VfsDirEntry>> {
        match self
            .call(RpcRequest::VfsReadDir {
                workspace: workspace.into(),
                path: path.into(),
            })
            .await?
        {
            RpcResponse::VfsDirEntries { entries } => Ok(entries),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_readdir response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_read(
        &self,
        workspace: &str,
        path: &str,
        offset: u64,
        len: u32,
    ) -> Result<(Vec<u8>, bool)> {
        match self
            .call(RpcRequest::VfsRead {
                workspace: workspace.into(),
                path: path.into(),
                offset,
                len,
            })
            .await?
        {
            RpcResponse::VfsData { data_b64, eof } => {
                let bytes = BASE64
                    .decode(&data_b64)
                    .map_err(|e| AgentBridgeError::Protocol(format!("invalid base64: {e}")))?;
                Ok((bytes, eof))
            }
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_read response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_write(
        &self,
        workspace: &str,
        path: &str,
        offset: u64,
        data: &[u8],
        truncate: bool,
    ) -> Result<(u32, VfsNodeAttr)> {
        match self
            .call(RpcRequest::VfsWrite {
                workspace: workspace.into(),
                path: path.into(),
                offset,
                data_b64: BASE64.encode(data),
                truncate,
            })
            .await?
        {
            RpcResponse::VfsWritten { written, attr } => Ok((written, attr)),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_write response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_create(&self, workspace: &str, path: &str, mode: u32) -> Result<VfsNodeAttr> {
        match self
            .call(RpcRequest::VfsCreate {
                workspace: workspace.into(),
                path: path.into(),
                mode,
            })
            .await?
        {
            RpcResponse::VfsAttr(attr) => Ok(attr),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_create response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_mkdir(&self, workspace: &str, path: &str, mode: u32) -> Result<VfsNodeAttr> {
        match self
            .call(RpcRequest::VfsMkdir {
                workspace: workspace.into(),
                path: path.into(),
                mode,
            })
            .await?
        {
            RpcResponse::VfsAttr(attr) => Ok(attr),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_mkdir response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_remove(&self, workspace: &str, path: &str) -> Result<()> {
        match self
            .call(RpcRequest::VfsRemove {
                workspace: workspace.into(),
                path: path.into(),
            })
            .await?
        {
            RpcResponse::Ok => Ok(()),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_remove response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_rmdir(&self, workspace: &str, path: &str) -> Result<()> {
        match self
            .call(RpcRequest::VfsRmdir {
                workspace: workspace.into(),
                path: path.into(),
            })
            .await?
        {
            RpcResponse::Ok => Ok(()),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_rmdir response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_rename(&self, workspace: &str, from: &str, to: &str) -> Result<()> {
        match self
            .call(RpcRequest::VfsRename {
                workspace: workspace.into(),
                from: from.into(),
                to: to.into(),
            })
            .await?
        {
            RpcResponse::Ok => Ok(()),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_rename response: {other:?}"
            ))),
        }
    }

    pub async fn vfs_setattr(
        &self,
        workspace: &str,
        path: &str,
        size: Option<u64>,
        mode: Option<u32>,
        mtime_secs: Option<i64>,
    ) -> Result<VfsNodeAttr> {
        match self
            .call(RpcRequest::VfsSetAttr {
                workspace: workspace.into(),
                path: path.into(),
                size,
                mode,
                mtime_secs,
            })
            .await?
        {
            RpcResponse::VfsAttr(attr) => Ok(attr),
            RpcResponse::Error { code, message } => Err(map_rpc_error(code, message)),
            other => Err(AgentBridgeError::Protocol(format!(
                "unexpected vfs_setattr response: {other:?}"
            ))),
        }
    }

    /// Execute a command remotely inside `workspace`, streaming output chunks via `on_chunk`.
    pub async fn exec_run<F>(
        &self,
        workspace: &str,
        cwd: Option<String>,
        argv: Vec<String>,
        env: BTreeMap<String, String>,
        timeout_secs: Option<u64>,
        mut on_chunk: F,
    ) -> Result<ExecOutcome>
    where
        F: FnMut(ExecStream, &[u8]),
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let env_req = RequestEnvelope {
            id,
            request: RpcRequest::ExecRun {
                workspace: workspace.into(),
                cwd,
                argv,
                env,
                timeout_secs,
            },
        };
        let mut guard = self.stream.lock().await;
        write_frame(&mut *guard, &env_req).await?;

        let mut exec_id = String::new();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();

        loop {
            let resp: ResponseEnvelope = read_frame(&mut *guard).await?.ok_or_else(|| {
                AgentBridgeError::Protocol("connection closed during remote exec".into())
            })?;
            match resp.response {
                RpcResponse::ExecStarted { exec_id: eid } => {
                    exec_id = eid;
                }
                RpcResponse::ExecChunk {
                    stream, data_b64, ..
                } => {
                    let bytes = BASE64
                        .decode(&data_b64)
                        .map_err(|e| AgentBridgeError::Protocol(format!("invalid base64: {e}")))?;
                    on_chunk(stream, &bytes);
                    match stream {
                        ExecStream::Stdout => stdout.extend_from_slice(&bytes),
                        ExecStream::Stderr => stderr.extend_from_slice(&bytes),
                    }
                }
                RpcResponse::ExecDone {
                    exec_id: eid,
                    exit_code,
                    timed_out,
                    cancelled,
                    duration_ms,
                } => {
                    return Ok(ExecOutcome {
                        exec_id: if exec_id.is_empty() { eid } else { exec_id },
                        exit_code,
                        timed_out,
                        cancelled,
                        duration_ms,
                        stdout,
                        stderr,
                    });
                }
                RpcResponse::Error { code, message } => {
                    return Err(map_rpc_error(code, message));
                }
                other => {
                    return Err(AgentBridgeError::Protocol(format!(
                        "unexpected exec response: {other:?}"
                    )));
                }
            }
        }
    }
}

pub type SharedCompanionClient = Arc<CompanionClient>;

fn map_rpc_error(code: RpcErrorCode, message: String) -> AgentBridgeError {
    match code {
        RpcErrorCode::Unauthorized => AgentBridgeError::Auth(message),
        RpcErrorCode::PermissionDenied => AgentBridgeError::PermissionDenied(message),
        RpcErrorCode::ReadOnly => AgentBridgeError::ReadOnly(message),
        RpcErrorCode::NotFound => AgentBridgeError::NotFound(message),
        RpcErrorCode::PathEscape => AgentBridgeError::PathEscape(message),
        _ => AgentBridgeError::Protocol(format!("{code:?}: {message}")),
    }
}
