use std::collections::HashMap;
use std::sync::Arc;

use agentbridge_core::error::{AgentBridgeError, Result};
use agentbridge_core::identity::{
    extract_ed25519_pubkey_from_cert_der, sha256_hex, DeviceIdentity,
};
use agentbridge_core::protocol::{
    read_frame, write_frame, MachineInfo, RequestEnvelope, ResponseEnvelope, RpcErrorCode,
    RpcRequest, RpcResponse,
};
use agentbridge_core::tls::build_server_tls_config;
use agentbridge_core::PROTOCOL_VERSION;
use chrono::Utc;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex};
use tokio_rustls::TlsAcceptor;
use tracing::{info, warn};

use crate::config::CompanionStore;
use crate::exec::{run_remote_command, ActiveExecMap, ExecEvent};
use crate::vfs;

pub struct CompanionServer {
    store: CompanionStore,
    identity: Arc<DeviceIdentity>,
    active_execs: ActiveExecMap,
}

impl CompanionServer {
    pub fn new(store: CompanionStore, identity: DeviceIdentity) -> Self {
        Self {
            store,
            identity: Arc::new(identity),
            active_execs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn serve(self: Arc<Self>, bind_addr: &str, port: u16) -> Result<()> {
        let tls_cfg = build_server_tls_config(&self.identity)?;
        let acceptor = TlsAcceptor::from(tls_cfg);
        let listener = TcpListener::bind((bind_addr, port)).await?;
        let local_addr = listener.local_addr()?;

        info!(
            "agentbridge-companion listening on {local_addr} (device_id={})",
            self.identity.device_id()
        );

        loop {
            let (tcp, peer_addr) = listener.accept().await?;
            let _ = tcp.set_nodelay(true);
            let acceptor = acceptor.clone();
            let server = self.clone();

            tokio::spawn(async move {
                if let Err(e) = server.handle_connection(acceptor, tcp).await {
                    warn!("session from {peer_addr} ended: {e}");
                }
            });
        }
    }

    async fn handle_connection(&self, acceptor: TlsAcceptor, tcp: TcpStream) -> Result<()> {
        let mut tls = acceptor
            .accept(tcp)
            .await
            .map_err(|e| AgentBridgeError::Auth(format!("TLS handshake failed: {e}")))?;

        let peer_certs =
            tls.get_ref().1.peer_certificates().ok_or_else(|| {
                AgentBridgeError::Auth("client did not present a certificate".into())
            })?;
        let leaf = peer_certs
            .first()
            .ok_or_else(|| AgentBridgeError::Auth("empty client certificate chain".into()))?;
        let client_fp = sha256_hex(leaf.as_ref());
        let client_pubkey = extract_ed25519_pubkey_from_cert_der(leaf.as_ref())?;

        while let Some(env) = read_frame::<_, RequestEnvelope>(&mut tls).await? {
            let req_id = env.id;

            // Pairing is the ONLY operation allowed before authorization,
            // and requires a valid single-use pairing token.
            if let RpcRequest::Pair {
                pairing_token,
                controller_identity,
            } = env.request
            {
                let resp = self.handle_pair(
                    &pairing_token,
                    &controller_identity,
                    &client_pubkey,
                    &client_fp,
                );
                write_frame(
                    &mut tls,
                    &ResponseEnvelope {
                        id: req_id,
                        response: resp,
                    },
                )
                .await?;
                continue;
            }

            // Re-verify authorization on EVERY request so revocation takes effect immediately!
            let authorized = self.store.is_authorized(&client_pubkey, &client_fp)?;
            if !authorized {
                write_frame(
                    &mut tls,
                    &ResponseEnvelope {
                        id: req_id,
                        response: RpcResponse::Error {
                            code: RpcErrorCode::Unauthorized,
                            message: "controller is not paired or has been revoked".into(),
                        },
                    },
                )
                .await?;
                return Err(AgentBridgeError::Auth(
                    "closing unauthorized or revoked controller session".into(),
                ));
            }

            // Streaming remote execution
            if let RpcRequest::ExecRun {
                workspace,
                cwd,
                argv,
                env: cmd_env,
                timeout_secs,
            } = env.request
            {
                let ws = match self.store.find_workspace(&workspace) {
                    Ok(w) => w,
                    Err(e) => {
                        write_frame(
                            &mut tls,
                            &ResponseEnvelope {
                                id: req_id,
                                response: error_to_rpc(e),
                            },
                        )
                        .await?;
                        continue;
                    }
                };
                let (tx, mut rx) = mpsc::channel::<ExecEvent>(64);
                let store = self.store.clone();
                let active_execs = self.active_execs.clone();
                let controller_id = format!("fp:{}", &client_fp[..12]);

                let runner = tokio::spawn(async move {
                    if let Err(e) = run_remote_command(
                        &store,
                        &controller_id,
                        &ws,
                        cwd.as_deref(),
                        &argv,
                        &cmd_env,
                        timeout_secs,
                        active_execs,
                        tx.clone(),
                    )
                    .await
                    {
                        let _ = tx
                            .send(ExecEvent::Done {
                                exec_id: String::new(),
                                exit_code: -1,
                                timed_out: false,
                                cancelled: false,
                                duration_ms: 0,
                            })
                            .await;
                        return Err(e);
                    }
                    Ok(())
                });

                while let Some(ev) = rx.recv().await {
                    let response = match ev {
                        ExecEvent::Started { exec_id } => RpcResponse::ExecStarted { exec_id },
                        ExecEvent::Chunk {
                            exec_id,
                            stream,
                            data_b64,
                        } => RpcResponse::ExecChunk {
                            exec_id,
                            stream,
                            data_b64,
                        },
                        ExecEvent::Done {
                            exec_id,
                            exit_code,
                            timed_out,
                            cancelled,
                            duration_ms,
                        } => RpcResponse::ExecDone {
                            exec_id,
                            exit_code,
                            timed_out,
                            cancelled,
                            duration_ms,
                        },
                    };
                    write_frame(
                        &mut tls,
                        &ResponseEnvelope {
                            id: req_id,
                            response,
                        },
                    )
                    .await?;
                }
                let _ = runner.await;
                continue;
            }

            let response = self.dispatch_authorized(env.request).await;
            write_frame(
                &mut tls,
                &ResponseEnvelope {
                    id: req_id,
                    response,
                },
            )
            .await?;
        }

        Ok(())
    }

    fn handle_pair(
        &self,
        pairing_token: &str,
        controller_identity: &agentbridge_core::identity::PublicIdentity,
        client_pubkey: &str,
        client_fp: &str,
    ) -> RpcResponse {
        if controller_identity.public_key_b64 != client_pubkey
            || controller_identity.cert_fingerprint != client_fp
        {
            return RpcResponse::Error {
                code: RpcErrorCode::Unauthorized,
                message: "claimed controller identity does not match mTLS client certificate"
                    .into(),
            };
        }

        match self.store.consume_pairing_token(pairing_token) {
            Ok(true) => {}
            Ok(false) => {
                return RpcResponse::Error {
                    code: RpcErrorCode::Unauthorized,
                    message: "invalid or expired pairing token".into(),
                };
            }
            Err(e) => return error_to_rpc(e),
        }

        if let Err(e) = self.store.authorize_controller(controller_identity) {
            return error_to_rpc(e);
        }

        let machine_info = self.collect_machine_info();
        RpcResponse::Paired {
            companion_identity: self.identity.public().clone(),
            machine_info,
        }
    }

    async fn dispatch_authorized(&self, req: RpcRequest) -> RpcResponse {
        match req {
            RpcRequest::Ping => RpcResponse::Pong {
                timestamp_ms: Utc::now().timestamp_millis(),
            },
            RpcRequest::GetMachineInfo => RpcResponse::MachineInfo(self.collect_machine_info()),
            RpcRequest::ListWorkspaces => match self.store.load_config() {
                Ok(cfg) => RpcResponse::Workspaces {
                    workspaces: cfg.workspaces.iter().map(|w| w.to_info()).collect(),
                },
                Err(e) => error_to_rpc(e),
            },
            RpcRequest::VfsStat { workspace, path } => {
                match self.store.find_workspace(&workspace) {
                    Ok(ws) => match vfs::stat(&ws, &path) {
                        Ok(attr) => RpcResponse::VfsAttr(attr),
                        Err(e) => error_to_rpc(e),
                    },
                    Err(e) => error_to_rpc(e),
                }
            }
            RpcRequest::VfsReadDir { workspace, path } => {
                match self.store.find_workspace(&workspace) {
                    Ok(ws) => match vfs::readdir(&ws, &path) {
                        Ok(entries) => RpcResponse::VfsDirEntries { entries },
                        Err(e) => error_to_rpc(e),
                    },
                    Err(e) => error_to_rpc(e),
                }
            }
            RpcRequest::VfsRead {
                workspace,
                path,
                offset,
                len,
            } => match self.store.find_workspace(&workspace) {
                Ok(ws) => match vfs::read(&ws, &path, offset, len) {
                    Ok((data_b64, eof)) => RpcResponse::VfsData { data_b64, eof },
                    Err(e) => error_to_rpc(e),
                },
                Err(e) => error_to_rpc(e),
            },
            RpcRequest::VfsWrite {
                workspace,
                path,
                offset,
                data_b64,
                truncate,
            } => match self.store.find_workspace(&workspace) {
                Ok(ws) => match vfs::write(&ws, &path, offset, &data_b64, truncate) {
                    Ok((written, attr)) => RpcResponse::VfsWritten { written, attr },
                    Err(e) => error_to_rpc(e),
                },
                Err(e) => error_to_rpc(e),
            },
            RpcRequest::VfsCreate {
                workspace,
                path,
                mode,
            } => match self.store.find_workspace(&workspace) {
                Ok(ws) => match vfs::create(&ws, &path, mode) {
                    Ok(attr) => RpcResponse::VfsAttr(attr),
                    Err(e) => error_to_rpc(e),
                },
                Err(e) => error_to_rpc(e),
            },
            RpcRequest::VfsMkdir {
                workspace,
                path,
                mode,
            } => match self.store.find_workspace(&workspace) {
                Ok(ws) => match vfs::mkdir(&ws, &path, mode) {
                    Ok(attr) => RpcResponse::VfsAttr(attr),
                    Err(e) => error_to_rpc(e),
                },
                Err(e) => error_to_rpc(e),
            },
            RpcRequest::VfsRemove { workspace, path } => {
                match self.store.find_workspace(&workspace) {
                    Ok(ws) => match vfs::remove(&ws, &path) {
                        Ok(()) => RpcResponse::Ok,
                        Err(e) => error_to_rpc(e),
                    },
                    Err(e) => error_to_rpc(e),
                }
            }
            RpcRequest::VfsRmdir { workspace, path } => {
                match self.store.find_workspace(&workspace) {
                    Ok(ws) => match vfs::rmdir(&ws, &path) {
                        Ok(()) => RpcResponse::Ok,
                        Err(e) => error_to_rpc(e),
                    },
                    Err(e) => error_to_rpc(e),
                }
            }
            RpcRequest::VfsRename {
                workspace,
                from,
                to,
            } => match self.store.find_workspace(&workspace) {
                Ok(ws) => match vfs::rename(&ws, &from, &to) {
                    Ok(()) => RpcResponse::Ok,
                    Err(e) => error_to_rpc(e),
                },
                Err(e) => error_to_rpc(e),
            },
            RpcRequest::VfsSetAttr {
                workspace,
                path,
                size,
                mode,
                mtime_secs,
            } => match self.store.find_workspace(&workspace) {
                Ok(ws) => match vfs::setattr(&ws, &path, size, mode, mtime_secs) {
                    Ok(attr) => RpcResponse::VfsAttr(attr),
                    Err(e) => error_to_rpc(e),
                },
                Err(e) => error_to_rpc(e),
            },
            RpcRequest::ExecCancel { exec_id } => {
                if let Some(tx) = self.active_execs.lock().await.get(&exec_id) {
                    let _ = tx.send(true);
                    RpcResponse::Ok
                } else {
                    RpcResponse::Error {
                        code: RpcErrorCode::NotFound,
                        message: format!("no active execution '{exec_id}'"),
                    }
                }
            }
            RpcRequest::Pair { .. } | RpcRequest::ExecRun { .. } => RpcResponse::Error {
                code: RpcErrorCode::Internal,
                message: "handled in outer loop".into(),
            },
        }
    }

    fn collect_machine_info(&self) -> MachineInfo {
        let cfg = self.store.load_config().unwrap_or_default();
        let (disk_free_bytes, disk_total_bytes) = disk_space_for(self.store.home());
        MachineInfo {
            machine_id: self.identity.device_id().to_string(),
            hostname: self.identity.public().hostname.clone(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            companion_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION,
            disk_free_bytes,
            disk_total_bytes,
            workspaces: cfg.workspaces.iter().map(|w| w.to_info()).collect(),
        }
    }
}

fn disk_space_for(path: &std::path::Path) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let check_path = if path.exists() {
            path
        } else {
            std::path::Path::new("/")
        };
        if let Ok(c_path) = CString::new(check_path.as_os_str().as_bytes()) {
            let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } == 0 {
                let frsize = stat.f_frsize as u64;
                let total = (stat.f_blocks as u64).saturating_mul(frsize);
                let free = (stat.f_bavail as u64).saturating_mul(frsize);
                return (free, total);
            }
        }
    }
    (0, 0)
}

fn error_to_rpc(err: AgentBridgeError) -> RpcResponse {
    let code = match &err {
        AgentBridgeError::Auth(_) => RpcErrorCode::Unauthorized,
        AgentBridgeError::PermissionDenied(_) => RpcErrorCode::PermissionDenied,
        AgentBridgeError::ReadOnly(_) => RpcErrorCode::ReadOnly,
        AgentBridgeError::NotFound(_) => RpcErrorCode::NotFound,
        AgentBridgeError::PathEscape(_) => RpcErrorCode::PathEscape,
        AgentBridgeError::Io(io_err) => match io_err.kind() {
            std::io::ErrorKind::NotFound => RpcErrorCode::NotFound,
            std::io::ErrorKind::PermissionDenied => RpcErrorCode::PermissionDenied,
            std::io::ErrorKind::AlreadyExists => RpcErrorCode::AlreadyExists,
            _ => RpcErrorCode::Internal,
        },
        _ => RpcErrorCode::Internal,
    };
    RpcResponse::Error {
        code,
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentbridge_core::client::CompanionClient;
    use agentbridge_core::store::TransportKind;
    use secrecy::ExposeSecret;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    #[tokio::test]
    async fn end_to_end_mtls_pairing_vfs_exec_and_revocation() {
        let tmp = TempDir::new().unwrap();
        let store = CompanionStore::new(tmp.path().join("companion"));
        store.ensure_dirs().unwrap();

        let ws_rw = tmp.path().join("ws_rw");
        let ws_ro = tmp.path().join("ws_ro");
        std::fs::create_dir_all(&ws_rw).unwrap();
        std::fs::create_dir_all(&ws_ro).unwrap();
        std::fs::write(ws_rw.join("readme.md"), "hello from companion").unwrap();
        std::fs::write(ws_ro.join("locked.txt"), "read only").unwrap();

        store
            .add_workspace("project".into(), ws_rw.clone(), false)
            .unwrap();
        store
            .add_workspace("readonly".into(), ws_ro.clone(), true)
            .unwrap();

        let companion_id = DeviceIdentity::generate(Some("test-companion".into())).unwrap();
        let controller_id = DeviceIdentity::generate(Some("test-controller".into())).unwrap();

        let server = Arc::new(CompanionServer::new(store.clone(), companion_id));
        let tls_cfg = build_server_tls_config(&server.identity).unwrap();
        let acceptor = TlsAcceptor::from(tls_cfg);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server_task = {
            let server = server.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((tcp, _)) = listener.accept().await else {
                        break;
                    };
                    let acceptor = acceptor.clone();
                    let s = server.clone();
                    tokio::spawn(async move {
                        let _ = s.handle_connection(acceptor, tcp).await;
                    });
                }
            })
        };

        // 1. Invalid token must fail
        let bad = CompanionClient::pair(
            &controller_id,
            "127.0.0.1",
            port,
            "abp_invalid_token",
            Some("test-box".into()),
            TransportKind::Direct,
            None,
            None,
        )
        .await;
        assert!(bad.is_err());

        // 2. Valid one-time token succeeds
        let token = store.issue_pairing_token(600).unwrap();
        let (paired, info) = CompanionClient::pair(
            &controller_id,
            "127.0.0.1",
            port,
            token.expose_secret(),
            Some("test-box".into()),
            TransportKind::Direct,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(info.workspaces.len(), 2);

        // 3. Reusing the same token must fail
        let replay = CompanionClient::pair(
            &controller_id,
            "127.0.0.1",
            port,
            token.expose_secret(),
            None,
            TransportKind::Direct,
            None,
            None,
        )
        .await;
        assert!(replay.is_err());

        // 4. Authenticated paired session works for ping, VFS CRUD, security checks, and remote exec
        let client = CompanionClient::connect_paired(&controller_id, &paired)
            .await
            .unwrap();
        assert!(client.ping().await.unwrap() > 0);

        let (bytes, eof) = client
            .vfs_read("project", "readme.md", 0, 1024)
            .await
            .unwrap();
        assert!(eof);
        assert_eq!(bytes, b"hello from companion");

        client
            .vfs_write("project", "created.txt", 0, b"written over mTLS", true)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(ws_rw.join("created.txt")).unwrap(),
            "written over mTLS"
        );

        // Path traversal rejected
        assert!(matches!(
            client.vfs_stat("project", "../ws_ro/locked.txt").await,
            Err(AgentBridgeError::PathEscape(_))
        ));

        // Read-only workspace write rejected server-side
        assert!(matches!(
            client
                .vfs_write("readonly", "locked.txt", 0, b"nope", true)
                .await,
            Err(AgentBridgeError::ReadOnly(_))
        ));

        // Remote exec: echo + non-zero exit + timeout
        let out = client
            .exec_run(
                "project",
                None,
                vec!["/bin/sh".into(), "-c".into(), "echo ok-from-exec".into()],
                BTreeMap::new(),
                Some(10),
                |_, _| {},
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, 0);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok-from-exec");

        let nz = client
            .exec_run(
                "project",
                None,
                vec!["/bin/sh".into(), "-c".into(), "exit 7".into()],
                BTreeMap::new(),
                Some(10),
                |_, _| {},
            )
            .await
            .unwrap();
        assert_eq!(nz.exit_code, 7);

        let to = client
            .exec_run(
                "project",
                None,
                vec!["/bin/sh".into(), "-c".into(), "sleep 5".into()],
                BTreeMap::new(),
                Some(1),
                |_, _| {},
            )
            .await
            .unwrap();
        assert!(to.timed_out);

        // 5. Revoking the controller immediately rejects subsequent calls on the SAME connection
        assert!(store.revoke_controller(controller_id.device_id()).unwrap());
        let after_revoke = client.ping().await;
        assert!(after_revoke.is_err());

        server_task.abort();
    }
}
