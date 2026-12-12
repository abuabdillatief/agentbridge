#[cfg(target_os = "linux")]
pub mod fuse_linux;
pub mod nfs;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, Mutex};

use crate::client::SharedCompanionClient;
use crate::error::{AgentBridgeError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountSpec {
    pub machine_name: String,
    pub workspace_name: String,
    pub mount_point: PathBuf,
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveMountInfo {
    pub id: String,
    pub machine_name: String,
    pub workspace_name: String,
    pub mount_point: PathBuf,
    pub backend: String,
    pub read_only: bool,
    pub mounted_at: DateTime<Utc>,
}

/// Live handle to a mounted remote workspace.
pub struct MountHandle {
    pub info: ActiveMountInfo,
    unmount_fn: Option<Box<dyn FnOnce() -> Result<()> + Send>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MountHandle {
    pub fn new(
        info: ActiveMountInfo,
        unmount_fn: Box<dyn FnOnce() -> Result<()> + Send>,
        shutdown_tx: oneshot::Sender<()>,
    ) -> Self {
        Self {
            info,
            unmount_fn: Some(unmount_fn),
            shutdown_tx: Some(shutdown_tx),
        }
    }

    pub fn unmount(mut self) -> Result<()> {
        let res = if let Some(f) = self.unmount_fn.take() {
            f()
        } else {
            Ok(())
        };
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        res
    }
}

impl Drop for MountHandle {
    fn drop(&mut self) {
        if let Some(f) = self.unmount_fn.take() {
            let _ = f();
        }
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Replaceable mount backend abstraction (macOS NFSv3, Linux FUSE3; future Windows WinFsp).
#[async_trait]
pub trait MountBackend: Send + Sync {
    fn name(&self) -> &'static str;
    async fn mount(&self, client: SharedCompanionClient, spec: MountSpec) -> Result<MountHandle>;
}

/// Select the primary kextless mount backend for the current OS.
pub fn default_mount_backend() -> Box<dyn MountBackend> {
    #[cfg(target_os = "linux")]
    {
        if Path::new("/dev/fuse").exists() {
            return Box::new(fuse_linux::FuseMountBackend);
        }
    }
    Box::new(nfs::NfsMountBackend)
}

/// Sanitize a machine or workspace name into a safe single directory component.
pub fn sanitize_mount_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', '-']);
    if trimmed.is_empty() {
        "workspace".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Compute the canonical local mount path: `<mount_root>/<machine>/<workspace>`.
pub fn mount_path_for(mount_root: &Path, machine: &str, workspace: &str) -> PathBuf {
    mount_root
        .join(sanitize_mount_segment(machine))
        .join(sanitize_mount_segment(workspace))
}

/// Unmount a filesystem path using OS-native unprivileged tools.
pub fn os_unmount(mount_point: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("/sbin/umount")
            .arg(mount_point)
            .status()?;
        if status.success() {
            return Ok(());
        }
        let fallback = std::process::Command::new("/usr/sbin/diskutil")
            .args(["unmount", "force"])
            .arg(mount_point)
            .status()?;
        if fallback.success() {
            return Ok(());
        }
        Err(AgentBridgeError::Mount(format!(
            "failed to unmount {}",
            mount_point.display()
        )))
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::process::Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(mount_point)
            .status();
        if let Ok(s) = status {
            if s.success() {
                return Ok(());
            }
        }
        let fallback = std::process::Command::new("umount")
            .arg(mount_point)
            .status()?;
        if fallback.success() {
            return Ok(());
        }
        Err(AgentBridgeError::Mount(format!(
            "failed to unmount {}",
            mount_point.display()
        )))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = mount_point;
        Err(AgentBridgeError::Mount("unsupported platform".into()))
    }
}

/// Best-effort cleanup of stale mounts under `mount_root` on startup.
pub fn cleanup_stale_mounts(mount_root: &Path) {
    if !mount_root.exists() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("/sbin/mount").output() {
            let text = String::from_utf8_lossy(&output.stdout);
            let root_str = mount_root.display().to_string();
            for line in text.lines() {
                if line.contains(&root_str) && line.contains("nfs") {
                    if let Some(after_on) = line.split(" on ").nth(1) {
                        if let Some(path_str) = after_on.split(" (").next() {
                            let _ = os_unmount(Path::new(path_str.trim()));
                        }
                    }
                }
            }
        }
    }
}

/// Thread-safe registry of active mounts for the desktop app and CLI.
#[derive(Default)]
pub struct MountManager {
    mounts: Mutex<HashMap<String, MountHandle>>,
}

impl MountManager {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub async fn mount(
        &self,
        client: SharedCompanionClient,
        spec: MountSpec,
    ) -> Result<ActiveMountInfo> {
        let id = format!("{}/{}", spec.machine_name, spec.workspace_name);
        {
            let guard = self.mounts.lock().await;
            if let Some(existing) = guard.get(&id) {
                return Ok(existing.info.clone());
            }
        }

        let backend = default_mount_backend();
        let handle = backend.mount(client, spec).await?;
        let info = handle.info.clone();
        self.mounts.lock().await.insert(id, handle);
        Ok(info)
    }

    pub async fn unmount(&self, id: &str) -> Result<bool> {
        let handle = self.mounts.lock().await.remove(id);
        match handle {
            Some(h) => {
                h.unmount()?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub async fn list(&self) -> Vec<ActiveMountInfo> {
        self.mounts
            .lock()
            .await
            .values()
            .map(|h| h.info.clone())
            .collect()
    }

    pub async fn unmount_all(&self) {
        let drained: Vec<MountHandle> = {
            let mut guard = self.mounts.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for h in drained {
            let _ = h.unmount();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_mount_segments_safely() {
        assert_eq!(sanitize_mount_segment("ubuntu-dev"), "ubuntu-dev");
        assert_eq!(sanitize_mount_segment("../evil/path"), "evil-path");
        assert_eq!(sanitize_mount_segment("Mac's Mini"), "Mac-s-Mini");
        assert_eq!(sanitize_mount_segment("..."), "workspace");
    }
}
