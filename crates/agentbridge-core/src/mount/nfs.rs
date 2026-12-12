use std::collections::HashMap;
use std::sync::RwLock;

use async_trait::async_trait;
use chrono::Utc;
use nfsserve::nfs::{
    fattr3, fileid3, filename3, ftype3, nfspath3, nfsstat3, nfstime3, sattr3, set_mode3, set_size3,
    specdata3,
};
use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use nfsserve::vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};
use tokio::sync::oneshot;

use crate::client::SharedCompanionClient;
use crate::error::{AgentBridgeError, Result};
use crate::mount::{os_unmount, ActiveMountInfo, MountBackend, MountHandle, MountSpec};
use crate::protocol::{VfsFileType, VfsNodeAttr};

struct InodeTable {
    next_id: fileid3,
    id_to_path: HashMap<fileid3, String>,
    path_to_id: HashMap<String, fileid3>,
}

impl InodeTable {
    fn new() -> Self {
        let mut id_to_path = HashMap::new();
        let mut path_to_id = HashMap::new();
        id_to_path.insert(1, String::new());
        path_to_id.insert(String::new(), 1);
        Self {
            next_id: 2,
            id_to_path,
            path_to_id,
        }
    }

    fn get_or_insert(&mut self, rel_path: &str) -> fileid3 {
        let norm = rel_path.trim_matches('/').to_string();
        if let Some(&id) = self.path_to_id.get(&norm) {
            return id;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.id_to_path.insert(id, norm.clone());
        self.path_to_id.insert(norm, id);
        id
    }

    fn path_for(&self, id: fileid3) -> Option<String> {
        self.id_to_path.get(&id).cloned()
    }

    fn remove_path(&mut self, rel_path: &str) {
        let norm = rel_path.trim_matches('/');
        if let Some(id) = self.path_to_id.remove(norm) {
            self.id_to_path.remove(&id);
        }
    }

    fn rename_path(&mut self, from: &str, to: &str) {
        let from_norm = from.trim_matches('/').to_string();
        let to_norm = to.trim_matches('/').to_string();
        if let Some(id) = self.path_to_id.remove(&from_norm) {
            self.id_to_path.insert(id, to_norm.clone());
            self.path_to_id.insert(to_norm, id);
        }
    }
}

/// Embedded localhost NFSv3 filesystem backed by `agentbridge-companion` VFS RPC.
pub struct RemoteNfsFs {
    client: SharedCompanionClient,
    workspace: String,
    read_only: bool,
    inodes: RwLock<InodeTable>,
}

impl RemoteNfsFs {
    pub fn new(client: SharedCompanionClient, workspace: String, read_only: bool) -> Self {
        Self {
            client,
            workspace,
            read_only,
            inodes: RwLock::new(InodeTable::new()),
        }
    }

    fn child_path(
        &self,
        dirid: fileid3,
        name: &filename3,
    ) -> std::result::Result<String, nfsstat3> {
        let parent = self
            .inodes
            .read()
            .unwrap()
            .path_for(dirid)
            .ok_or(nfsstat3::NFS3ERR_STALE)?;
        let seg = std::str::from_utf8(name.as_ref()).map_err(|_| nfsstat3::NFS3ERR_INVAL)?;
        if seg == "." {
            return Ok(parent);
        }
        if seg == ".." {
            let p = std::path::Path::new(&parent)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Ok(p);
        }
        if parent.is_empty() {
            Ok(seg.to_string())
        } else {
            Ok(format!("{parent}/{seg}"))
        }
    }

    fn path_for(&self, id: fileid3) -> std::result::Result<String, nfsstat3> {
        self.inodes
            .read()
            .unwrap()
            .path_for(id)
            .ok_or(nfsstat3::NFS3ERR_STALE)
    }

    fn attr_to_fattr(&self, fileid: fileid3, attr: &VfsNodeAttr) -> fattr3 {
        let ftype = match attr.file_type {
            VfsFileType::Directory => ftype3::NF3DIR,
            VfsFileType::Symlink => ftype3::NF3LNK,
            VfsFileType::File => ftype3::NF3REG,
        };
        let mode = if self.read_only {
            attr.mode & !0o222
        } else {
            attr.mode
        };
        fattr3 {
            ftype,
            mode,
            nlink: attr.nlink.max(1),
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
            size: attr.size,
            used: attr.size,
            rdev: specdata3::default(),
            fsid: 1,
            fileid,
            atime: nfstime3 {
                seconds: attr.atime_secs.max(0) as u32,
                nseconds: 0,
            },
            mtime: nfstime3 {
                seconds: attr.mtime_secs.max(0) as u32,
                nseconds: 0,
            },
            ctime: nfstime3 {
                seconds: attr.ctime_secs.max(0) as u32,
                nseconds: 0,
            },
        }
    }
}

fn map_err_to_nfs(err: AgentBridgeError) -> nfsstat3 {
    match err {
        AgentBridgeError::NotFound(_) => nfsstat3::NFS3ERR_NOENT,
        AgentBridgeError::ReadOnly(_) => nfsstat3::NFS3ERR_ROFS,
        AgentBridgeError::PermissionDenied(_)
        | AgentBridgeError::PathEscape(_)
        | AgentBridgeError::Auth(_) => nfsstat3::NFS3ERR_ACCES,
        _ => nfsstat3::NFS3ERR_IO,
    }
}

#[async_trait]
impl NFSFileSystem for RemoteNfsFs {
    fn capabilities(&self) -> VFSCapabilities {
        if self.read_only {
            VFSCapabilities::ReadOnly
        } else {
            VFSCapabilities::ReadWrite
        }
    }

    fn root_dir(&self) -> fileid3 {
        1
    }

    async fn lookup(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> std::result::Result<fileid3, nfsstat3> {
        let path = self.child_path(dirid, filename)?;
        let _attr = self
            .client
            .vfs_stat(&self.workspace, &path)
            .await
            .map_err(map_err_to_nfs)?;
        let id = self.inodes.write().unwrap().get_or_insert(&path);
        Ok(id)
    }

    async fn getattr(&self, id: fileid3) -> std::result::Result<fattr3, nfsstat3> {
        let path = self.path_for(id)?;
        let attr = self
            .client
            .vfs_stat(&self.workspace, &path)
            .await
            .map_err(map_err_to_nfs)?;
        Ok(self.attr_to_fattr(id, &attr))
    }

    async fn setattr(&self, id: fileid3, setattr: sattr3) -> std::result::Result<fattr3, nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let path = self.path_for(id)?;
        let size = match setattr.size {
            set_size3::size(s) => Some(s),
            set_size3::Void => None,
        };
        let mode = match setattr.mode {
            set_mode3::mode(m) => Some(m),
            set_mode3::Void => None,
        };
        let attr = self
            .client
            .vfs_setattr(&self.workspace, &path, size, mode, None)
            .await
            .map_err(map_err_to_nfs)?;
        Ok(self.attr_to_fattr(id, &attr))
    }

    async fn read(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> std::result::Result<(Vec<u8>, bool), nfsstat3> {
        let path = self.path_for(id)?;
        self.client
            .vfs_read(&self.workspace, &path, offset, count)
            .await
            .map_err(map_err_to_nfs)
    }

    async fn write(
        &self,
        id: fileid3,
        offset: u64,
        data: &[u8],
    ) -> std::result::Result<fattr3, nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let path = self.path_for(id)?;
        let (_written, attr) = self
            .client
            .vfs_write(&self.workspace, &path, offset, data, false)
            .await
            .map_err(map_err_to_nfs)?;
        Ok(self.attr_to_fattr(id, &attr))
    }

    async fn create(
        &self,
        dirid: fileid3,
        filename: &filename3,
        attr: sattr3,
    ) -> std::result::Result<(fileid3, fattr3), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let path = self.child_path(dirid, filename)?;
        let mode = match attr.mode {
            set_mode3::mode(m) => m,
            set_mode3::Void => 0o644,
        };
        let node = self
            .client
            .vfs_create(&self.workspace, &path, mode)
            .await
            .map_err(map_err_to_nfs)?;
        let id = self.inodes.write().unwrap().get_or_insert(&path);
        Ok((id, self.attr_to_fattr(id, &node)))
    }

    async fn create_exclusive(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> std::result::Result<fileid3, nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let path = self.child_path(dirid, filename)?;
        let _ = self
            .client
            .vfs_create(&self.workspace, &path, 0o644)
            .await
            .map_err(map_err_to_nfs)?;
        let id = self.inodes.write().unwrap().get_or_insert(&path);
        Ok(id)
    }

    async fn mkdir(
        &self,
        dirid: fileid3,
        dirname: &filename3,
    ) -> std::result::Result<(fileid3, fattr3), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let path = self.child_path(dirid, dirname)?;
        let node = self
            .client
            .vfs_mkdir(&self.workspace, &path, 0o755)
            .await
            .map_err(map_err_to_nfs)?;
        let id = self.inodes.write().unwrap().get_or_insert(&path);
        Ok((id, self.attr_to_fattr(id, &node)))
    }

    async fn remove(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> std::result::Result<(), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let path = self.child_path(dirid, filename)?;
        let attr = self
            .client
            .vfs_stat(&self.workspace, &path)
            .await
            .map_err(map_err_to_nfs)?;
        let res = match attr.file_type {
            VfsFileType::Directory => self.client.vfs_rmdir(&self.workspace, &path).await,
            _ => self.client.vfs_remove(&self.workspace, &path).await,
        };
        res.map_err(map_err_to_nfs)?;
        self.inodes.write().unwrap().remove_path(&path);
        Ok(())
    }

    async fn rename(
        &self,
        from_dirid: fileid3,
        from_filename: &filename3,
        to_dirid: fileid3,
        to_filename: &filename3,
    ) -> std::result::Result<(), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        let from = self.child_path(from_dirid, from_filename)?;
        let to = self.child_path(to_dirid, to_filename)?;
        self.client
            .vfs_rename(&self.workspace, &from, &to)
            .await
            .map_err(map_err_to_nfs)?;
        self.inodes.write().unwrap().rename_path(&from, &to);
        Ok(())
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> std::result::Result<ReadDirResult, nfsstat3> {
        let dir_path = self.path_for(dirid)?;
        let raw_entries = self
            .client
            .vfs_readdir(&self.workspace, &dir_path)
            .await
            .map_err(map_err_to_nfs)?;

        let mut all_entries = Vec::with_capacity(raw_entries.len());
        {
            let mut table = self.inodes.write().unwrap();
            for entry in raw_entries {
                let child = if dir_path.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{dir_path}/{}", entry.name)
                };
                let id = table.get_or_insert(&child);
                all_entries.push(DirEntry {
                    fileid: id,
                    name: entry.name.as_bytes().into(),
                    attr: self.attr_to_fattr(id, &entry.attr),
                });
            }
        }

        let start_idx = if start_after == 0 {
            0
        } else {
            all_entries
                .iter()
                .position(|e| e.fileid == start_after)
                .map(|idx| idx + 1)
                .unwrap_or(all_entries.len())
        };

        let slice = &all_entries[start_idx..];
        let take_n = slice.len().min(max_entries);
        let end = start_idx + take_n >= all_entries.len();

        let entries = slice[..take_n]
            .iter()
            .map(|e| DirEntry {
                fileid: e.fileid,
                name: e.name.clone(),
                attr: e.attr,
            })
            .collect();

        Ok(ReadDirResult { entries, end })
    }

    async fn symlink(
        &self,
        _dirid: fileid3,
        _linkname: &filename3,
        _symlink: &nfspath3,
        _attr: &sattr3,
    ) -> std::result::Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_NOTSUPP)
    }

    async fn readlink(&self, _id: fileid3) -> std::result::Result<nfspath3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_NOTSUPP)
    }
}

/// Kextless localhost NFSv3 mount backend (primary on macOS, optional fallback on Linux).
pub struct NfsMountBackend;

#[async_trait]
impl MountBackend for NfsMountBackend {
    fn name(&self) -> &'static str {
        "nfsserve-v3"
    }

    async fn mount(&self, client: SharedCompanionClient, spec: MountSpec) -> Result<MountHandle> {
        std::fs::create_dir_all(&spec.mount_point)?;

        let fs = RemoteNfsFs::new(client, spec.workspace_name.clone(), spec.read_only);
        let listener = NFSTcpListener::bind("127.0.0.1:0", fs)
            .await
            .map_err(|e| AgentBridgeError::Mount(format!("failed to bind localhost NFSv3: {e}")))?;
        let port = listener.get_listen_port();

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            tokio::select! {
                _ = listener.handle_forever() => {}
                _ = &mut shutdown_rx => {}
            }
        });

        let mut opts =
            format!("nolocks,vers=3,tcp,soft,intr,nodev,nosuid,port={port},mountport={port}");
        if spec.read_only {
            opts.push_str(",rdonly");
        }

        #[cfg(target_os = "macos")]
        let status = tokio::process::Command::new("/sbin/mount_nfs")
            .args(["-o", &opts, "127.0.0.1:/"])
            .arg(&spec.mount_point)
            .output()
            .await?;

        #[cfg(not(target_os = "macos"))]
        let status = tokio::process::Command::new("mount")
            .args(["-t", "nfs", "-o", &opts, "127.0.0.1:/"])
            .arg(&spec.mount_point)
            .output()
            .await?;

        if !status.status.success() {
            let _ = shutdown_tx.send(());
            let stderr = String::from_utf8_lossy(&status.stderr);
            return Err(AgentBridgeError::Mount(format!(
                "mount_nfs failed on {}: {}",
                spec.mount_point.display(),
                stderr.trim()
            )));
        }

        let mp_for_unmount = spec.mount_point.clone();
        let info = ActiveMountInfo {
            id: format!("{}/{}", spec.machine_name, spec.workspace_name),
            machine_name: spec.machine_name,
            workspace_name: spec.workspace_name,
            mount_point: spec.mount_point,
            backend: self.name().to_string(),
            read_only: spec.read_only,
            mounted_at: Utc::now(),
        };

        Ok(MountHandle::new(
            info,
            Box::new(move || os_unmount(&mp_for_unmount)),
            shutdown_tx,
        ))
    }
}
