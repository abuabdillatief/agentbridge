use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::RwLock;
use std::time::{Duration, UNIX_EPOCH};

use async_trait::async_trait;
use chrono::Utc;
use fuser::{
    FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory,
    ReplyEmpty, ReplyEntry, ReplyWrite, Request, TimeOrNow,
};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use crate::client::SharedCompanionClient;
use crate::error::{AgentBridgeError, Result};
use crate::mount::{ActiveMountInfo, MountBackend, MountHandle, MountSpec};
use crate::protocol::{VfsFileType, VfsNodeAttr};

const TTL: Duration = Duration::from_secs(1);

struct FuseInodeTable {
    next_ino: u64,
    ino_to_path: HashMap<u64, String>,
    path_to_ino: HashMap<String, u64>,
}

impl FuseInodeTable {
    fn new() -> Self {
        let mut ino_to_path = HashMap::new();
        let mut path_to_ino = HashMap::new();
        ino_to_path.insert(1, String::new());
        path_to_ino.insert(String::new(), 1);
        Self {
            next_ino: 2,
            ino_to_path,
            path_to_ino,
        }
    }

    fn get_or_insert(&mut self, rel_path: &str) -> u64 {
        let norm = rel_path.trim_matches('/').to_string();
        if let Some(&ino) = self.path_to_ino.get(&norm) {
            return ino;
        }
        let ino = self.next_ino;
        self.next_ino += 1;
        self.ino_to_path.insert(ino, norm.clone());
        self.path_to_ino.insert(norm, ino);
        ino
    }

    fn path_for(&self, ino: u64) -> Option<String> {
        self.ino_to_path.get(&ino).cloned()
    }

    fn remove_path(&mut self, rel_path: &str) {
        let norm = rel_path.trim_matches('/');
        if let Some(ino) = self.path_to_ino.remove(norm) {
            self.ino_to_path.remove(&ino);
        }
    }

    fn rename_path(&mut self, from: &str, to: &str) {
        let from_norm = from.trim_matches('/').to_string();
        let to_norm = to.trim_matches('/').to_string();
        if let Some(ino) = self.path_to_ino.remove(&from_norm) {
            self.ino_to_path.insert(ino, to_norm.clone());
            self.path_to_ino.insert(to_norm, ino);
        }
    }
}

struct RemoteFuseFs {
    rt: Handle,
    client: SharedCompanionClient,
    workspace: String,
    read_only: bool,
    inodes: RwLock<FuseInodeTable>,
}

impl RemoteFuseFs {
    fn child_path(&self, parent: u64, name: &OsStr) -> std::result::Result<String, libc::c_int> {
        let p = self
            .inodes
            .read()
            .unwrap()
            .path_for(parent)
            .ok_or(libc::ENOENT)?;
        let seg = name.to_str().ok_or(libc::EINVAL)?;
        if p.is_empty() {
            Ok(seg.to_string())
        } else {
            Ok(format!("{p}/{seg}"))
        }
    }

    fn to_fuse_attr(&self, ino: u64, attr: &VfsNodeAttr) -> FileAttr {
        let kind = match attr.file_type {
            VfsFileType::Directory => FileType::Directory,
            VfsFileType::Symlink => FileType::Symlink,
            VfsFileType::File => FileType::RegularFile,
        };
        let perm = if self.read_only {
            (attr.mode & 0o7777 & !0o222) as u16
        } else {
            (attr.mode & 0o7777) as u16
        };
        FileAttr {
            ino,
            size: attr.size,
            blocks: attr.size.div_ceil(512),
            atime: UNIX_EPOCH + Duration::from_secs(attr.atime_secs.max(0) as u64),
            mtime: UNIX_EPOCH + Duration::from_secs(attr.mtime_secs.max(0) as u64),
            ctime: UNIX_EPOCH + Duration::from_secs(attr.ctime_secs.max(0) as u64),
            crtime: UNIX_EPOCH + Duration::from_secs(attr.ctime_secs.max(0) as u64),
            kind,
            perm,
            nlink: attr.nlink.max(1),
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }
}

fn map_err(err: AgentBridgeError) -> libc::c_int {
    match err {
        AgentBridgeError::NotFound(_) => libc::ENOENT,
        AgentBridgeError::ReadOnly(_) => libc::EROFS,
        AgentBridgeError::PermissionDenied(_)
        | AgentBridgeError::PathEscape(_)
        | AgentBridgeError::Auth(_) => libc::EACCES,
        _ => libc::EIO,
    }
}

impl Filesystem for RemoteFuseFs {
    fn lookup(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let Ok(path) = self.child_path(parent, name) else {
            reply.error(libc::EINVAL);
            return;
        };
        match self
            .rt
            .block_on(self.client.vfs_stat(&self.workspace, &path))
        {
            Ok(attr) => {
                let ino = self.inodes.write().unwrap().get_or_insert(&path);
                reply.entry(&TTL, &self.to_fuse_attr(ino, &attr), 0);
            }
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn getattr(&mut self, _req: &Request<'_>, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        let Some(path) = self.inodes.read().unwrap().path_for(ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        match self
            .rt
            .block_on(self.client.vfs_stat(&self.workspace, &path))
        {
            Ok(attr) => reply.attr(&TTL, &self.to_fuse_attr(ino, &attr)),
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn setattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        _mtime: Option<TimeOrNow>,
        _ctime: Option<std::time::SystemTime>,
        _fh: Option<u64>,
        _crtime: Option<std::time::SystemTime>,
        _chgtime: Option<std::time::SystemTime>,
        _bkuptime: Option<std::time::SystemTime>,
        _flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Some(path) = self.inodes.read().unwrap().path_for(ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        match self.rt.block_on(
            self.client
                .vfs_setattr(&self.workspace, &path, size, mode, None),
        ) {
            Ok(attr) => reply.attr(&TTL, &self.to_fuse_attr(ino, &attr)),
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn read(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        let Some(path) = self.inodes.read().unwrap().path_for(ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        match self.rt.block_on(self.client.vfs_read(
            &self.workspace,
            &path,
            offset.max(0) as u64,
            size,
        )) {
            Ok((bytes, _eof)) => reply.data(&bytes),
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn write(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Some(path) = self.inodes.read().unwrap().path_for(ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        match self.rt.block_on(self.client.vfs_write(
            &self.workspace,
            &path,
            offset.max(0) as u64,
            data,
            false,
        )) {
            Ok((written, _)) => reply.written(written),
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn create(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        _umask: u32,
        _flags: i32,
        reply: ReplyCreate,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Ok(path) = self.child_path(parent, name) else {
            reply.error(libc::EINVAL);
            return;
        };
        match self
            .rt
            .block_on(self.client.vfs_create(&self.workspace, &path, mode))
        {
            Ok(attr) => {
                let ino = self.inodes.write().unwrap().get_or_insert(&path);
                reply.created(&TTL, &self.to_fuse_attr(ino, &attr), 0, 0, 0);
            }
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn mkdir(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Ok(path) = self.child_path(parent, name) else {
            reply.error(libc::EINVAL);
            return;
        };
        match self
            .rt
            .block_on(self.client.vfs_mkdir(&self.workspace, &path, mode))
        {
            Ok(attr) => {
                let ino = self.inodes.write().unwrap().get_or_insert(&path);
                reply.entry(&TTL, &self.to_fuse_attr(ino, &attr), 0);
            }
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn unlink(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Ok(path) = self.child_path(parent, name) else {
            reply.error(libc::EINVAL);
            return;
        };
        match self
            .rt
            .block_on(self.client.vfs_remove(&self.workspace, &path))
        {
            Ok(()) => {
                self.inodes.write().unwrap().remove_path(&path);
                reply.ok();
            }
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn rmdir(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Ok(path) = self.child_path(parent, name) else {
            reply.error(libc::EINVAL);
            return;
        };
        match self
            .rt
            .block_on(self.client.vfs_rmdir(&self.workspace, &path))
        {
            Ok(()) => {
                self.inodes.write().unwrap().remove_path(&path);
                reply.ok();
            }
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn rename(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        _flags: u32,
        reply: ReplyEmpty,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let (Ok(from), Ok(to)) = (
            self.child_path(parent, name),
            self.child_path(newparent, newname),
        ) else {
            reply.error(libc::EINVAL);
            return;
        };
        match self
            .rt
            .block_on(self.client.vfs_rename(&self.workspace, &from, &to))
        {
            Ok(()) => {
                self.inodes.write().unwrap().rename_path(&from, &to);
                reply.ok();
            }
            Err(e) => reply.error(map_err(e)),
        }
    }

    fn readdir(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        let Some(dir_path) = self.inodes.read().unwrap().path_for(ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        match self
            .rt
            .block_on(self.client.vfs_readdir(&self.workspace, &dir_path))
        {
            Ok(entries) => {
                let mut rows: Vec<(u64, FileType, String)> = vec![
                    (ino, FileType::Directory, ".".into()),
                    (1, FileType::Directory, "..".into()),
                ];
                let mut table = self.inodes.write().unwrap();
                for entry in entries {
                    let child = if dir_path.is_empty() {
                        entry.name.clone()
                    } else {
                        format!("{dir_path}/{}", entry.name)
                    };
                    let child_ino = table.get_or_insert(&child);
                    let ft = match entry.attr.file_type {
                        VfsFileType::Directory => FileType::Directory,
                        VfsFileType::Symlink => FileType::Symlink,
                        VfsFileType::File => FileType::RegularFile,
                    };
                    rows.push((child_ino, ft, entry.name));
                }
                for (i, (entry_ino, ft, name)) in rows.into_iter().enumerate().skip(offset as usize)
                {
                    if reply.add(entry_ino, (i + 1) as i64, ft, name) {
                        break;
                    }
                }
                reply.ok();
            }
            Err(e) => reply.error(map_err(e)),
        }
    }
}

/// Userspace FUSE3 mount backend for Linux (`/dev/fuse`, no root required).
pub struct FuseMountBackend;

#[async_trait]
impl MountBackend for FuseMountBackend {
    fn name(&self) -> &'static str {
        "fuse3"
    }

    async fn mount(&self, client: SharedCompanionClient, spec: MountSpec) -> Result<MountHandle> {
        std::fs::create_dir_all(&spec.mount_point)?;
        let fs = RemoteFuseFs {
            rt: Handle::current(),
            client,
            workspace: spec.workspace_name.clone(),
            read_only: spec.read_only,
            inodes: RwLock::new(FuseInodeTable::new()),
        };

        let mut options = vec![
            MountOption::FSName(format!(
                "agentbridge:{}:{}",
                spec.machine_name, spec.workspace_name
            )),
            MountOption::NoDev,
            MountOption::NoSuid,
            MountOption::AutoUnmount,
        ];
        if spec.read_only {
            options.push(MountOption::RO);
        }

        let session = fuser::spawn_mount2(fs, &spec.mount_point, &options)
            .map_err(|e| AgentBridgeError::Mount(format!("fuser mount failed: {e}")))?;

        let (shutdown_tx, _rx) = oneshot::channel::<()>();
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
            Box::new(move || {
                drop(session);
                Ok(())
            }),
            shutdown_tx,
        ))
    }
}
