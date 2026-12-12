# AgentBridge

Mount remote Tailscale and SSH workspaces as local directories on macOS and Linux (with zero kernel extensions) and execute commands remotely — built so local AI coding agents can work across remote machines seamlessly.

> Status: Initial workspace scaffold (Slice 0). Full documentation, architecture diagrams, and media will be added as slices complete.

## Architecture

- `crates/agentbridge-core` — Shared protocol, mTLS + Ed25519 identity/pairing, OS keychain integration, network discovery (`TailscaleProvider`, `SshFallbackProvider`), mount backends (`nfsserve` on macOS, `fuser` FUSE3 on Linux), and remote execution client.
- `crates/agentbridge-companion` — Lightweight unprivileged remote daemon managing permitted workspaces, capability-scoped VFS RPC, and controlled remote execution.
- `crates/agentbridge-cli` — Headless CLI (`agentbridge`).
- `apps/desktop` — Tauri 2 + React 18 + TypeScript + Tailwind CSS desktop application.

## License

[MIT](LICENSE)
