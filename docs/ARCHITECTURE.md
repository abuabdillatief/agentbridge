# AgentBridge Architecture

## Components

### 1. `agentbridge-core`
Shared Rust library consumed by the CLI, desktop app, and companion (the companion builds with `default-features = false` so it requires no FUSE, NFS, or D-Bus system libraries on remote servers).

- **`identity`**: Generates and persists Ed25519 keypairs (`ed25519-dalek`) and self-signed X.509 certificates (`rcgen`). Stores private keys in the OS keychain (`keyring`: macOS Keychain / Linux Secret Service) with an explicit `0600` file fallback for headless servers and CI.
- **`tls`**: Configures TLS 1.3 mutual authentication (`rustls` + `tokio-rustls`). The companion requires a valid Ed25519 client certificate during the handshake; the controller pins the companion's SHA-256 certificate fingerprint after pairing.
- **`discovery`**: Implements `NetworkProvider` for:
  - `TailscaleProvider` (`tailscale status --json`, probing `/Applications/Tailscale.app/Contents/MacOS/Tailscale` on macOS and `tailscale` on `PATH` on Linux).
  - `SshFallbackProvider` (parses `~/.ssh/config` and manual host entries so Tailscale is optional).
- **`mount`**: Replaceable `MountBackend` trait:
  - **macOS (`NfsMountBackend`)**: Runs an embedded `nfsserve` NFSv3 server on `127.0.0.1:<ephemeral>` backed by `CompanionClient` VFS RPCs and mounts it with `/sbin/mount_nfs -o nolocks,vers=3,tcp,soft,intr,nodev,nosuid,port=...,mountport=...`. Zero kernel extensions, zero third-party drivers.
  - **Linux (`FuseMountBackend`)**: Mounts via userspace FUSE3 (`fuser` + `/dev/fuse`) with `nodev,nosuid,auto_unmount`, falling back to `NfsMountBackend` if `/dev/fuse` is absent.
  - Cleanly separated behind `MountBackend` so a future Windows backend (WinFsp) can be added without changing core protocol or UI code.
- **`bootstrap`**: One-time SSH bootstrap helper that probes remote companion availability, generates unprivileged `systemd --user` or `launchd` service definitions, and requests a single-use pairing token.

### 2. `agentbridge-companion`
Unprivileged daemon running on the remote host:
- Binds to the local Tailscale interface (`100.x.y.z`) if available, otherwise `127.0.0.1` for SSH tunneling. Refuses wildcard binds (`0.0.0.0` / `::`) unless `--allow-insecure-bind` is passed explicitly.
- Serves only explicitly registered workspace roots (`workspaces add <name> <path> [--read-only]`).
- Enforces path canonicalization, traversal rejection, symlink-escape rejection, and server-side read-only mode on every VFS RPC.
- Executes remote commands inside a workspace-bound working directory in an isolated POSIX process group (`setpgid(0, 0)`) so timeouts and cancellations terminate child trees cleanly.

### 3. `agentbridge-cli` and `apps/desktop`
Both talk to the companion through `CompanionClient` and share the same local config (`~/.config/agentbridge/controller.json`) and mount root (`~/AgentBridge/<machine>/<workspace>`). The Tauri 2 desktop app adds a system tray menu, startup stale-mount cleanup, and automatic unmount-all on exit.
