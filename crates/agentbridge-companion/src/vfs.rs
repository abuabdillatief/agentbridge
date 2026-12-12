use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use agentbridge_core::error::{AgentBridgeError, Result};
use agentbridge_core::protocol::{VfsDirEntry, VfsFileType, VfsNodeAttr};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;

use crate::config::WorkspaceEntry;

/// Resolve a workspace-relative path safely within `workspace.root_path`.
///
/// Enforces:
/// - No `..` traversal components.
/// - No NUL bytes.
/// - Existing paths are canonicalized and verified to stay within canonical `root_path`
///   (blocking symlink escapes).
/// - Non-existent leaf paths (for `create`/`mkdir`/`rename` target) have their parent
///   canonicalized and verified to stay within `root_path`.
pub fn resolve_workspace_path(
    workspace: &WorkspaceEntry,
    rel_path: &str,
    must_exist: bool,
) -> Result<PathBuf> {
    if rel_path.contains('\0') {
        return Err(AgentBridgeError::PathEscape("NUL byte in path".into()));
    }

    let root = fs::canonicalize(&workspace.root_path)?;
    let trimmed = rel_path.trim_start_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(root);
    }

    let mut clean_rel = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => clean_rel.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AgentBridgeError::PathEscape(format!(
                    "disallowed path component in '{rel_path}'"
                )));
            }
        }
    }

    let candidate = root.join(&clean_rel);

    if candidate.exists() {
        let canonical = fs::canonicalize(&candidate)?;
        if !canonical.starts_with(&root) {
            return Err(AgentBridgeError::PathEscape(format!(
                "symlink escape outside workspace '{}': '{}'",
                workspace.name, rel_path
            )));
        }
        Ok(canonical)
    } else if must_exist {
        // Also check symlink_metadata in case of a dangling symlink pointing outside
        if fs::symlink_metadata(&candidate).is_ok() {
            return Err(AgentBridgeError::PathEscape(format!(
                "dangling symlink rejected: '{rel_path}'"
            )));
        }
        Err(AgentBridgeError::NotFound(format!(
            "path not found: '{rel_path}'"
        )))
    } else {
        let parent = candidate.parent().ok_or_else(|| {
            AgentBridgeError::PathEscape(format!("invalid parent for '{rel_path}'"))
        })?;
        let canonical_parent = fs::canonicalize(parent).map_err(|_| {
            AgentBridgeError::NotFound(format!("parent directory not found for '{rel_path}'"))
        })?;
        if !canonical_parent.starts_with(&root) {
            return Err(AgentBridgeError::PathEscape(format!(
                "parent symlink escape outside workspace '{}': '{}'",
                workspace.name, rel_path
            )));
        }
        let file_name = candidate.file_name().ok_or_else(|| {
            AgentBridgeError::PathEscape(format!("missing filename: '{rel_path}'"))
        })?;
        Ok(canonical_parent.join(file_name))
    }
}

fn require_writable(workspace: &WorkspaceEntry) -> Result<()> {
    if workspace.read_only {
        return Err(AgentBridgeError::ReadOnly(format!(
            "workspace '{}' is read-only",
            workspace.name
        )));
    }
    Ok(())
}

pub fn metadata_to_attr(meta: &fs::Metadata) -> VfsNodeAttr {
    let ft = meta.file_type();
    let file_type = if ft.is_dir() {
        VfsFileType::Directory
    } else if ft.is_symlink() {
        VfsFileType::Symlink
    } else {
        VfsFileType::File
    };

    VfsNodeAttr {
        file_type,
        size: meta.len(),
        mode: meta.mode() & 0o7777,
        nlink: meta.nlink() as u32,
        uid: meta.uid(),
        gid: meta.gid(),
        atime_secs: meta.atime(),
        mtime_secs: meta.mtime(),
        ctime_secs: meta.ctime(),
        inode: meta.ino(),
    }
}

pub fn stat(workspace: &WorkspaceEntry, path: &str) -> Result<VfsNodeAttr> {
    let resolved = resolve_workspace_path(workspace, path, true)?;
    let meta = fs::metadata(&resolved)?;
    Ok(metadata_to_attr(&meta))
}

pub fn readdir(workspace: &WorkspaceEntry, path: &str) -> Result<Vec<VfsDirEntry>> {
    let resolved = resolve_workspace_path(workspace, path, true)?;
    let root = fs::canonicalize(&workspace.root_path)?;
    let mut entries = Vec::new();

    for item in fs::read_dir(&resolved)? {
        let entry = item?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let entry_path = entry.path();
        // Skip entries whose canonical target escapes the workspace root
        let Ok(canonical) = fs::canonicalize(&entry_path) else {
            continue;
        };
        if !canonical.starts_with(&root) {
            continue;
        }
        let Ok(meta) = fs::metadata(&canonical) else {
            continue;
        };
        entries.push(VfsDirEntry {
            name,
            attr: metadata_to_attr(&meta),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

pub fn read(
    workspace: &WorkspaceEntry,
    path: &str,
    offset: u64,
    len: u32,
) -> Result<(String, bool)> {
    let resolved = resolve_workspace_path(workspace, path, true)?;
    let mut file = fs::File::open(&resolved)?;
    let total_len = file.metadata()?.len();
    if offset >= total_len {
        return Ok((String::new(), true));
    }
    file.seek(SeekFrom::Start(offset))?;
    let to_read = (len as usize).min(16 * 1024 * 1024);
    let mut buf = vec![0u8; to_read];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    let eof = offset + (n as u64) >= total_len || n == 0;
    Ok((BASE64.encode(&buf), eof))
}

pub fn write(
    workspace: &WorkspaceEntry,
    path: &str,
    offset: u64,
    data_b64: &str,
    truncate: bool,
) -> Result<(u32, VfsNodeAttr)> {
    require_writable(workspace)?;
    let resolved = resolve_workspace_path(workspace, path, false)?;
    let data = BASE64
        .decode(data_b64)
        .map_err(|e| AgentBridgeError::Protocol(format!("invalid base64 write payload: {e}")))?;

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(truncate)
        .open(&resolved)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(&data)?;
    file.flush()?;
    let meta = file.metadata()?;
    Ok((data.len() as u32, metadata_to_attr(&meta)))
}

pub fn create(workspace: &WorkspaceEntry, path: &str, mode: u32) -> Result<VfsNodeAttr> {
    require_writable(workspace)?;
    let resolved = resolve_workspace_path(workspace, path, false)?;
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&resolved)?;
    if mode != 0 {
        let _ = fs::set_permissions(&resolved, fs::Permissions::from_mode(mode & 0o777));
    }
    let meta = file.metadata()?;
    Ok(metadata_to_attr(&meta))
}

pub fn mkdir(workspace: &WorkspaceEntry, path: &str, mode: u32) -> Result<VfsNodeAttr> {
    require_writable(workspace)?;
    let resolved = resolve_workspace_path(workspace, path, false)?;
    fs::create_dir(&resolved)?;
    if mode != 0 {
        let _ = fs::set_permissions(&resolved, fs::Permissions::from_mode(mode & 0o777));
    }
    let meta = fs::metadata(&resolved)?;
    Ok(metadata_to_attr(&meta))
}

pub fn remove(workspace: &WorkspaceEntry, path: &str) -> Result<()> {
    require_writable(workspace)?;
    let resolved = resolve_workspace_path(workspace, path, true)?;
    let root = fs::canonicalize(&workspace.root_path)?;
    if resolved == root {
        return Err(AgentBridgeError::PermissionDenied(
            "cannot remove workspace root".into(),
        ));
    }
    fs::remove_file(&resolved)?;
    Ok(())
}

pub fn rmdir(workspace: &WorkspaceEntry, path: &str) -> Result<()> {
    require_writable(workspace)?;
    let resolved = resolve_workspace_path(workspace, path, true)?;
    let root = fs::canonicalize(&workspace.root_path)?;
    if resolved == root {
        return Err(AgentBridgeError::PermissionDenied(
            "cannot remove workspace root".into(),
        ));
    }
    fs::remove_dir(&resolved)?;
    Ok(())
}

pub fn rename(workspace: &WorkspaceEntry, from: &str, to: &str) -> Result<()> {
    require_writable(workspace)?;
    let src = resolve_workspace_path(workspace, from, true)?;
    let dst = resolve_workspace_path(workspace, to, false)?;
    let root = fs::canonicalize(&workspace.root_path)?;
    if src == root || dst == root {
        return Err(AgentBridgeError::PermissionDenied(
            "cannot rename workspace root".into(),
        ));
    }
    fs::rename(&src, &dst)?;
    Ok(())
}

pub fn setattr(
    workspace: &WorkspaceEntry,
    path: &str,
    size: Option<u64>,
    mode: Option<u32>,
    _mtime_secs: Option<i64>,
) -> Result<VfsNodeAttr> {
    require_writable(workspace)?;
    let resolved = resolve_workspace_path(workspace, path, true)?;
    if let Some(new_size) = size {
        let file = OpenOptions::new().write(true).open(&resolved)?;
        file.set_len(new_size)?;
    }
    if let Some(new_mode) = mode {
        fs::set_permissions(&resolved, fs::Permissions::from_mode(new_mode & 0o777))?;
    }
    let meta = fs::metadata(&resolved)?;
    Ok(metadata_to_attr(&meta))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn enforces_path_traversal_and_symlink_escape_rejection() {
        let outer = TempDir::new().unwrap();
        let secret = outer.path().join("secret.txt");
        fs::write(&secret, "top-secret").unwrap();

        let ws_dir = outer.path().join("workspace");
        fs::create_dir_all(&ws_dir).unwrap();
        fs::write(ws_dir.join("hello.txt"), "hello").unwrap();
        symlink(&secret, ws_dir.join("escape_link")).unwrap();

        let ws = WorkspaceEntry {
            name: "demo".into(),
            root_path: ws_dir.clone(),
            read_only: false,
        };

        // Normal read works
        let (b64, eof) = read(&ws, "hello.txt", 0, 1024).unwrap();
        assert!(eof);
        assert_eq!(BASE64.decode(b64).unwrap(), b"hello");

        // Traversal rejected
        let err = stat(&ws, "../secret.txt").unwrap_err();
        assert!(matches!(err, AgentBridgeError::PathEscape(_)));

        // Symlink escape rejected
        let err = stat(&ws, "escape_link").unwrap_err();
        assert!(matches!(err, AgentBridgeError::PathEscape(_)));

        // readdir hides escaping symlinks
        let entries = readdir(&ws, "").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "hello.txt");
    }

    #[test]
    fn enforces_read_only_server_side() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.txt"), "abc").unwrap();
        let ws = WorkspaceEntry {
            name: "ro".into(),
            root_path: tmp.path().to_path_buf(),
            read_only: true,
        };

        assert!(stat(&ws, "a.txt").is_ok());
        assert!(matches!(
            write(&ws, "a.txt", 0, &BASE64.encode(b"xyz"), true).unwrap_err(),
            AgentBridgeError::ReadOnly(_)
        ));
        assert!(matches!(
            create(&ws, "b.txt", 0o644).unwrap_err(),
            AgentBridgeError::ReadOnly(_)
        ));
        assert!(matches!(
            remove(&ws, "a.txt").unwrap_err(),
            AgentBridgeError::ReadOnly(_)
        ));
    }
}
