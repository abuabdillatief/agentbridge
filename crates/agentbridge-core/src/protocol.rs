use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{AgentBridgeError, Result};
use crate::identity::PublicIdentity;

/// Maximum length of a single RPC frame (32 MiB).
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub id: u64,
    pub request: RpcRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub id: u64,
    pub response: RpcResponse,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub name: String,
    pub remote_path: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MachineInfo {
    pub machine_id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub companion_version: String,
    pub protocol_version: u32,
    pub disk_free_bytes: u64,
    pub disk_total_bytes: u64,
    pub workspaces: Vec<WorkspaceInfo>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VfsFileType {
    File,
    Directory,
    Symlink,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VfsNodeAttr {
    pub file_type: VfsFileType,
    pub size: u64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub atime_secs: i64,
    pub mtime_secs: i64,
    pub ctime_secs: i64,
    pub inode: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VfsDirEntry {
    pub name: String,
    pub attr: VfsNodeAttr,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RpcErrorCode {
    Unauthorized,
    PermissionDenied,
    ReadOnly,
    NotFound,
    AlreadyExists,
    NotEmpty,
    NotADirectory,
    IsADirectory,
    InvalidArgument,
    PathEscape,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RpcRequest {
    Pair {
        pairing_token: String,
        controller_identity: PublicIdentity,
    },
    Ping,
    GetMachineInfo,
    ListWorkspaces,
    VfsStat {
        workspace: String,
        path: String,
    },
    VfsReadDir {
        workspace: String,
        path: String,
    },
    VfsRead {
        workspace: String,
        path: String,
        offset: u64,
        len: u32,
    },
    VfsWrite {
        workspace: String,
        path: String,
        offset: u64,
        data_b64: String,
        truncate: bool,
    },
    VfsCreate {
        workspace: String,
        path: String,
        mode: u32,
    },
    VfsMkdir {
        workspace: String,
        path: String,
        mode: u32,
    },
    VfsRemove {
        workspace: String,
        path: String,
    },
    VfsRmdir {
        workspace: String,
        path: String,
    },
    VfsRename {
        workspace: String,
        from: String,
        to: String,
    },
    VfsSetAttr {
        workspace: String,
        path: String,
        size: Option<u64>,
        mode: Option<u32>,
        mtime_secs: Option<i64>,
    },
    ExecRun {
        workspace: String,
        cwd: Option<String>,
        argv: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        timeout_secs: Option<u64>,
    },
    ExecCancel {
        exec_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RpcResponse {
    Paired {
        companion_identity: PublicIdentity,
        machine_info: MachineInfo,
    },
    Pong {
        timestamp_ms: i64,
    },
    MachineInfo(MachineInfo),
    Workspaces {
        workspaces: Vec<WorkspaceInfo>,
    },
    VfsAttr(VfsNodeAttr),
    VfsDirEntries {
        entries: Vec<VfsDirEntry>,
    },
    VfsData {
        data_b64: String,
        eof: bool,
    },
    VfsWritten {
        written: u32,
        attr: VfsNodeAttr,
    },
    Ok,
    ExecStarted {
        exec_id: String,
    },
    ExecChunk {
        exec_id: String,
        stream: ExecStream,
        data_b64: String,
    },
    ExecDone {
        exec_id: String,
        exit_code: i32,
        timed_out: bool,
        cancelled: bool,
        duration_ms: u64,
    },
    Error {
        code: RpcErrorCode,
        message: String,
    },
}

/// Write a length-prefixed JSON frame.
pub async fn write_frame<W, T>(writer: &mut W, value: &T) -> Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = serde_json::to_vec(value)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(AgentBridgeError::Protocol(format!(
            "frame too large: {} bytes",
            payload.len()
        )));
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a length-prefixed JSON frame. Returns `Ok(None)` on clean EOF.
pub async fn read_frame<R, T>(reader: &mut R) -> Result<Option<T>>
where
    R: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(AgentBridgeError::Io(e)),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(AgentBridgeError::Protocol(format!(
            "incoming frame exceeds max size: {len} bytes"
        )));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let decoded = serde_json::from_slice(&buf)?;
    Ok(Some(decoded))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frame_roundtrip_works() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let req = RequestEnvelope {
            id: 42,
            request: RpcRequest::Ping,
        };
        write_frame(&mut client, &req).await.unwrap();
        let got: RequestEnvelope = read_frame(&mut server).await.unwrap().unwrap();
        assert_eq!(got.id, 42);
        assert!(matches!(got.request, RpcRequest::Ping));
    }
}
