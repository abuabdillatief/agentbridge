# AgentBridge

Mount remote Tailscale and SSH workspaces as local directories on macOS and Linux with zero kernel extensions, and run commands remotely inside those workspaces. Built so local AI coding agents (Claude Code, Codex, Cursor, Aider) can read, edit, and build against remote servers as if the repository lived on your laptop.

![AgentBridge Desktop UI](docs/media/screenshot.png)

## Why AgentBridge

Local AI coding tools work best when a repository is a normal local directory. Remote servers, homelabs, and GPU boxes usually hold the actual code, runtimes, and build toolchains. Existing options either require macOS kernel extensions (macFUSE), lag on large trees, or leave remote execution as an afterthought.

AgentBridge splits the problem cleanly:

1. **Local kextless mount**: `~/AgentBridge/<machine>/<workspace>` backed by an embedded localhost NFSv3 server (`nfsserve` + `/sbin/mount_nfs`) on macOS, or userspace FUSE3 (`fuser` via `/dev/fuse`) on Linux.
2. **Controlled remote execution**: Run `git`, `cargo`, `npm`, `pytest`, or any build tool on the remote machine via `agentbridge exec` or the desktop Remote Execution panel, scoped to the permitted workspace.
3. **Mutual TLS from day one**: Tailscale provides private transport, never authentication. Every controller and companion holds an Ed25519 identity and authenticates over TLS 1.3 mTLS after a one-time pairing token exchange.

## Architecture

```
+------------------------------------+            TLS 1.3 mTLS             +------------------------------------+
| Local Machine (macOS / Linux)      |       (Tailscale or SSH tunnel)     | Remote Machine (Linux / macOS)     |
|                                    |                                     |                                    |
|  Desktop App (Tauri 2 + React)     |                                     |  agentbridge-companion             |
|  or CLI (agentbridge)              | <=================================> |  (unprivileged user daemon)        |
|                                    |   Length-prefixed JSON RPC frames   |                                    |
|  MountBackend:                     |                                     |  - Ed25519 + authorized_controllers|
|   - macOS: nfsserve + mount_nfs    |                                     |  - Workspace-scoped VFS server     |
|   - Linux: fuser (/dev/fuse)       |                                     |  - Path traversal & RO enforcement |
|                                    |                                     |  - Process-group Remote Exec       |
|  Mounted at:                       |                                     |  - Append-only audit.log           |
|   ~/AgentBridge/<machine>/<ws>     |                                     |                                    |
+------------------------------------+                                     +------------------------------------+
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/SECURITY.md](docs/SECURITY.md), and [docs/PROTOCOL.md](docs/PROTOCOL.md) for details.

## Quickstart

### 1. Start the companion on the remote machine

```bash
# Initialize Ed25519 identity & config directory (~/.config/agentbridge-companion)
agentbridge-companion init

# Explicitly permit a workspace directory (add --read-only for read-only mounts)
agentbridge-companion workspaces add my-app /home/dev/projects/my-app

# Optionally install an unprivileged user service (systemd --user on Linux, launchd on macOS)
agentbridge-companion install-service

# Start the daemon (binds to Tailscale 100.x.y.z if running, otherwise 127.0.0.1)
agentbridge-companion serve
```

Generate a single-use pairing token (valid for 10 minutes, stored only as a SHA-256 hash on disk):

```bash
agentbridge-companion pair-token
```

### 2. Discover, pair, mount, and execute from your local machine

```bash
# Discover machines from Tailscale and ~/.ssh/config
agentbridge discover

# Pair once over mTLS using the single-use token (or --ssh-bootstrap)
agentbridge pair 100.77.22.10 --name ubuntu-dev --token abp_...

# Inspect remote OS, disk space, and permitted workspaces
agentbridge info ubuntu-dev

# Mount the remote workspace locally at ~/AgentBridge/ubuntu-dev/my-app
agentbridge mount ubuntu-dev my-app

# Run builds or tests remotely inside that workspace
agentbridge exec ubuntu-dev -w my-app -- git status --short
agentbridge exec ubuntu-dev -w my-app -- cargo test

# Generate .agentbridge/INSTRUCTIONS.md for local AI coding agents
agentbridge instructions ubuntu-dev my-app --output ~/AgentBridge/ubuntu-dev/my-app/.agentbridge/INSTRUCTIONS.md
```

### 3. Desktop Application

```bash
cd apps/desktop
npm install
npm run tauri dev
```

The desktop app includes:
- Machine discovery across Tailscale, `~/.ssh/config`, and manual hosts
- One-time mTLS pairing and revocation
- Live workspace mount/unmount with read-only badges, Copy Local Path, and Open in File Manager
- A visually distinct Remote Execution panel (clearly marked as running remotely)
- System tray quick controls (Open, Unmount All Workspaces, Quit) and automatic stale-mount cleanup

## Workspace Layout

- `crates/agentbridge-core` — Shared protocol, Ed25519 + TLS 1.3 mTLS, OS keychain store, Tailscale/SSH discovery, `MountBackend` (`nfsserve` on macOS, `fuser` on Linux), and SSH bootstrapper.
- `crates/agentbridge-companion` — Lightweight, zero-system-dependency unprivileged remote daemon.
- `crates/agentbridge-cli` — Headless `agentbridge` CLI.
- `apps/desktop` — Tauri 2 + React 18 + TypeScript + Tailwind CSS desktop app.
- `tests/docker-e2e` — Isolated Ubuntu 24.04 Docker fixture proving live pairing, macOS NFSv3 mount CRUD, read-only enforcement, and remote execution.

## Development & Testing

```bash
# Rust unit + mTLS integration tests
cargo test --workspace -- --test-threads=1

# Strict lint & formatting
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# Frontend typecheck & production build
cd apps/desktop && npm ci && npm run build

# Live Docker Ubuntu 24.04 E2E test (mTLS pair + macOS kextless mount + remote exec)
./tests/docker-e2e/run-e2e.sh
```

## License

[MIT](LICENSE)
