use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentbridge_core::error::{AgentBridgeError, Result};
use agentbridge_core::protocol::ExecStream;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, watch, Mutex};
use uuid::Uuid;

use crate::config::{CompanionStore, WorkspaceEntry};
use crate::vfs::resolve_workspace_path;

pub type ActiveExecMap = Arc<Mutex<HashMap<String, watch::Sender<bool>>>>;

#[derive(Debug, Clone)]
pub enum ExecEvent {
    Started {
        exec_id: String,
    },
    Chunk {
        exec_id: String,
        stream: ExecStream,
        data_b64: String,
    },
    Done {
        exec_id: String,
        exit_code: i32,
        timed_out: bool,
        cancelled: bool,
        duration_ms: u64,
    },
}

/// Execute an explicit `argv` command inside `workspace`, streaming output events over `tx`.
#[allow(clippy::too_many_arguments)]
pub async fn run_remote_command(
    store: &CompanionStore,
    controller_id: &str,
    workspace: &WorkspaceEntry,
    cwd_rel: Option<&str>,
    argv: &[String],
    env: &BTreeMap<String, String>,
    timeout_secs: Option<u64>,
    active_execs: ActiveExecMap,
    tx: mpsc::Sender<ExecEvent>,
) -> Result<()> {
    if argv.is_empty() || argv[0].trim().is_empty() {
        return Err(AgentBridgeError::RemoteExec(
            "command argv must not be empty".into(),
        ));
    }

    let cwd_dir = match cwd_rel {
        Some(rel) if !rel.is_empty() => resolve_workspace_path(workspace, rel, true)?,
        _ => resolve_workspace_path(workspace, "", true)?,
    };
    if !cwd_dir.is_dir() {
        return Err(AgentBridgeError::RemoteExec(format!(
            "cwd '{}' is not a directory",
            cwd_dir.display()
        )));
    }

    let exec_id = format!("exec_{}", Uuid::new_v4().simple());
    let started_at = Instant::now();

    store.audit(
        "remote_exec_started",
        serde_json::json!({
            "exec_id": exec_id,
            "controller_id": controller_id,
            "workspace": workspace.name,
            "cwd": cwd_dir.display().to_string(),
            "argv": argv,
            "timeout_secs": timeout_secs,
        }),
    );

    let mut cmd = Command::new(&argv[0]);
    if argv.len() > 1 {
        cmd.args(&argv[1..]);
    }
    cmd.current_dir(&cwd_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    for (k, v) in env {
        cmd.env(k, v);
    }

    // Place the child in its own process group so timeout/cancellation kills all descendants.
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| AgentBridgeError::RemoteExec(format!("failed to spawn '{}': {e}", argv[0])))?;
    let child_pid = child.id();

    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    active_execs.lock().await.insert(exec_id.clone(), cancel_tx);

    let _ = tx
        .send(ExecEvent::Started {
            exec_id: exec_id.clone(),
        })
        .await;

    let stdout_handle = child.stdout.take().map(|mut out| {
        let tx = tx.clone();
        let eid = exec_id.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 8192];
            loop {
                match out.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let _ = tx
                            .send(ExecEvent::Chunk {
                                exec_id: eid.clone(),
                                stream: ExecStream::Stdout,
                                data_b64: BASE64.encode(&buf[..n]),
                            })
                            .await;
                    }
                }
            }
        })
    });

    let stderr_handle = child.stderr.take().map(|mut err| {
        let tx = tx.clone();
        let eid = exec_id.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 8192];
            loop {
                match err.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let _ = tx
                            .send(ExecEvent::Chunk {
                                exec_id: eid.clone(),
                                stream: ExecStream::Stderr,
                                data_b64: BASE64.encode(&buf[..n]),
                            })
                            .await;
                    }
                }
            }
        })
    });

    let timeout_dur = Duration::from_secs(timeout_secs.unwrap_or(300));
    let mut timed_out = false;
    let mut cancelled = false;

    let exit_code = tokio::select! {
        status = child.wait() => {
            match status {
                Ok(s) => s.code().unwrap_or(-1),
                Err(_) => -1,
            }
        }
        _ = tokio::time::sleep(timeout_dur) => {
            timed_out = true;
            kill_process_group(child_pid).await;
            let _ = child.wait().await;
            124
        }
        _ = cancel_rx.changed() => {
            cancelled = true;
            kill_process_group(child_pid).await;
            let _ = child.wait().await;
            130
        }
    };

    if let Some(h) = stdout_handle {
        let _ = h.await;
    }
    if let Some(h) = stderr_handle {
        let _ = h.await;
    }

    active_execs.lock().await.remove(&exec_id);

    let duration_ms = started_at.elapsed().as_millis() as u64;
    store.audit(
        "remote_exec_finished",
        serde_json::json!({
            "exec_id": exec_id,
            "exit_code": exit_code,
            "timed_out": timed_out,
            "cancelled": cancelled,
            "duration_ms": duration_ms,
        }),
    );

    let _ = tx
        .send(ExecEvent::Done {
            exec_id,
            exit_code,
            timed_out,
            cancelled,
            duration_ms,
        })
        .await;

    Ok(())
}

async fn kill_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(p) = pid {
        let pgid = -(p as libc::pid_t);
        unsafe {
            libc::kill(pgid, libc::SIGTERM);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    }
}
