# AgentBridge Wire Protocol (v1)

## Transport & Framing

- **Transport**: TCP with TLS 1.3 mutual authentication (`rustls`).
- **Default port**: `48721`.
- **Framing**: Each message is a 4-byte unsigned big-endian length prefix (`u32`) followed by a UTF-8 JSON payload. Maximum frame size is 32 MiB (`MAX_FRAME_BYTES`).

```
+-------------------+--------------------------------------+
| length (u32 BE)   | UTF-8 JSON Envelope (length bytes)   |
+-------------------+--------------------------------------+
```

## Envelopes

```json
{ "id": 1, "request": { "type": "ping" } }
{ "id": 1, "response": { "type": "pong", "timestamp_ms": 1765500000000 } }
```

## Request Types

| Request | Auth Required | Description |
| --- | --- | --- |
| `pair` | No (requires valid single-use token) | Exchanges `pairing_token` + `controller_identity`; returns `paired` with `companion_identity` and `machine_info`. |
| `ping` | Yes | Liveness check; returns `pong`. |
| `get_machine_info` | Yes | Returns OS, arch, companion version, disk space, and permitted workspaces. |
| `list_workspaces` | Yes | Returns permitted workspaces and read-only flags. |
| `vfs_stat` | Yes | Returns `VfsNodeAttr` for a workspace-relative path. |
| `vfs_read_dir` | Yes | Returns sorted `VfsDirEntry[]`, filtering out escaping symlinks. |
| `vfs_read` | Yes | Reads `len` bytes at `offset`; returns base64 chunk + `eof`. |
| `vfs_write` | Yes (writable workspace) | Writes base64 bytes at `offset` (optional `truncate`); returns bytes written + updated attrs. |
| `vfs_create` | Yes (writable workspace) | Creates a file with POSIX mode. |
| `vfs_mkdir` | Yes (writable workspace) | Creates a directory with POSIX mode. |
| `vfs_remove` | Yes (writable workspace) | Removes a file (refuses workspace root). |
| `vfs_rmdir` | Yes (writable workspace) | Removes an empty directory (refuses workspace root). |
| `vfs_rename` | Yes (writable workspace) | Atomically renames within the same workspace. |
| `vfs_set_attr` | Yes (writable workspace) | Updates file size (truncate) and/or POSIX mode. |
| `exec_run` | Yes | Spawns explicit `argv` inside workspace `cwd`; streams `exec_started`, zero or more `exec_chunk` (`stdout`/`stderr`), and a final `exec_done`. |
| `exec_cancel` | Yes | Signals cancellation (`SIGTERM` -> `SIGKILL`) to an active process group by `exec_id`. |

## Error Codes

Errors return `{ "type": "error", "code": "...", "message": "..." }` where `code` is one of:
`unauthorized`, `permission_denied`, `read_only`, `not_found`, `already_exists`, `not_empty`, `not_a_directory`, `is_a_directory`, `invalid_argument`, `path_escape`, `internal`.
