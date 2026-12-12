mod config;
mod exec;
mod server;
mod vfs;

use std::path::PathBuf;
use std::sync::Arc;

#[cfg(target_os = "macos")]
use agentbridge_core::bootstrap::launchd_agent_plist;
#[cfg(target_os = "linux")]
use agentbridge_core::bootstrap::systemd_user_unit;
use agentbridge_core::identity::{DeviceIdentity, FileSecretStore};
use agentbridge_core::PROTOCOL_VERSION;
use clap::{Parser, Subcommand};
use secrecy::ExposeSecret;

use crate::config::{resolve_bind_addr, CompanionStore};
use crate::server::CompanionServer;

const COMPANION_KEY_ACCOUNT: &str = "companion-ed25519-pkcs8";

#[derive(Parser, Debug)]
#[command(
    name = "agentbridge-companion",
    version,
    about = "Unprivileged remote companion daemon for AgentBridge"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Initialize companion identity and configuration directory
    Init,
    /// Start the mTLS companion daemon (binds to Tailscale IP or 127.0.0.1 by default)
    Serve {
        /// Explicit IP address to bind (never 0.0.0.0 unless --allow-insecure-bind is set)
        #[arg(long)]
        bind: Option<String>,
        /// Port to listen on
        #[arg(long)]
        port: Option<u16>,
        /// Explicitly allow binding to 0.0.0.0 / :: (for isolated containers/testing only)
        #[arg(long)]
        allow_insecure_bind: bool,
    },
    /// Generate a single-use pairing token (valid for 10 minutes by default)
    PairToken {
        /// Time-to-live in seconds
        #[arg(long, default_value_t = 600)]
        ttl_secs: i64,
        /// Print only the raw token (for scripted SSH bootstrap)
        #[arg(long)]
        raw: bool,
    },
    /// Manage explicitly permitted workspace roots
    Workspaces {
        #[command(subcommand)]
        action: WorkspaceCommands,
    },
    /// Revoke a paired controller by device ID (takes effect immediately)
    Revoke {
        /// Controller device ID (e.g. ab_1234abcd)
        device_id: String,
    },
    /// Install an unprivileged user service (systemd --user on Linux, launchd on macOS)
    InstallService,
    /// Show companion status, identity, workspaces, and paired controllers
    Status,
}

#[derive(Subcommand, Debug)]
enum WorkspaceCommands {
    /// Register a local directory as a permitted workspace
    Add {
        /// Short workspace name (e.g. my-app)
        name: String,
        /// Absolute path to workspace directory
        path: PathBuf,
        /// Enforce read-only access server-side
        #[arg(long)]
        read_only: bool,
    },
    /// Remove a workspace from the permitted list
    Remove {
        /// Workspace name
        name: String,
    },
    /// List permitted workspaces
    List,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let store = CompanionStore::new(CompanionStore::default_home());
    let secret_store = FileSecretStore::new(store.secrets_dir());

    match cli.command {
        Commands::Init => {
            store.ensure_dirs()?;
            let id = DeviceIdentity::load_or_create(&secret_store, COMPANION_KEY_ACCOUNT, None)?;
            let cfg = store.load_config()?;
            store.save_config(&cfg)?;
            println!("Initialized agentbridge-companion");
            println!("Device ID:   {}", id.device_id());
            println!("Fingerprint: {}", id.cert_fingerprint());
            println!("State dir:   {}", store.home().display());
        }
        Commands::Serve {
            bind,
            port,
            allow_insecure_bind,
        } => {
            store.ensure_dirs()?;
            let id = DeviceIdentity::load_or_create(&secret_store, COMPANION_KEY_ACCOUNT, None)?;
            let cfg = store.load_config()?;
            let bind_addr = resolve_bind_addr(bind.or(cfg.bind_addr), allow_insecure_bind).await?;
            let listen_port = port.unwrap_or(cfg.port);
            let server = Arc::new(CompanionServer::new(store, id));
            server.serve(&bind_addr, listen_port).await?;
        }
        Commands::PairToken { ttl_secs, raw } => {
            store.ensure_dirs()?;
            let _ = DeviceIdentity::load_or_create(&secret_store, COMPANION_KEY_ACCOUNT, None)?;
            let token = store.issue_pairing_token(ttl_secs)?;
            if raw {
                println!("{}", token.expose_secret());
            } else {
                println!("One-time pairing token (expires in {ttl_secs}s):");
                println!("{}", token.expose_secret());
            }
        }
        Commands::Workspaces { action } => match action {
            WorkspaceCommands::Add {
                name,
                path,
                read_only,
            } => {
                store.add_workspace(name.clone(), path.clone(), read_only)?;
                println!(
                    "Added workspace '{name}' -> {} (read_only={read_only})",
                    path.display()
                );
            }
            WorkspaceCommands::Remove { name } => {
                if store.remove_workspace(&name)? {
                    println!("Removed workspace '{name}'");
                } else {
                    println!("Workspace '{name}' not found");
                }
            }
            WorkspaceCommands::List => {
                let cfg = store.load_config()?;
                if cfg.workspaces.is_empty() {
                    println!("No permitted workspaces configured.");
                } else {
                    for w in &cfg.workspaces {
                        println!(
                            "{:<20} {:<8} {}",
                            w.name,
                            if w.read_only { "ro" } else { "rw" },
                            w.root_path.display()
                        );
                    }
                }
            }
        },
        Commands::Revoke { device_id } => {
            if store.revoke_controller(&device_id)? {
                println!("Revoked controller '{device_id}'. Active sessions will be rejected immediately.");
            } else {
                println!("Controller '{device_id}' was not in authorized_controllers.json");
            }
        }
        Commands::InstallService => {
            let exe = std::env::current_exe()?;
            let exe_str = exe.display().to_string();
            #[cfg(target_os = "linux")]
            {
                let dir = dirs::config_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("systemd/user");
                std::fs::create_dir_all(&dir)?;
                let unit_path = dir.join("agentbridge-companion.service");
                std::fs::write(&unit_path, systemd_user_unit(&exe_str))?;
                println!("Wrote systemd user service: {}", unit_path.display());
                println!("Enable with: systemctl --user daemon-reload && systemctl --user enable --now agentbridge-companion");
            }
            #[cfg(target_os = "macos")]
            {
                let dir = dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("Library/LaunchAgents");
                std::fs::create_dir_all(&dir)?;
                let plist_path = dir.join("dev.abuabdillatief.agentbridge.companion.plist");
                std::fs::write(&plist_path, launchd_agent_plist(&exe_str))?;
                println!("Wrote launchd LaunchAgent: {}", plist_path.display());
                println!("Load with: launchctl load -w {}", plist_path.display());
            }
        }
        Commands::Status => {
            let id = DeviceIdentity::load_or_create(&secret_store, COMPANION_KEY_ACCOUNT, None)?;
            let cfg = store.load_config()?;
            let auth = store.load_authorized()?;
            println!(
                "agentbridge-companion v{} (protocol v{})",
                env!("CARGO_PKG_VERSION"),
                PROTOCOL_VERSION
            );
            println!("Device ID:   {}", id.device_id());
            println!("Fingerprint: {}", id.cert_fingerprint());
            println!("State dir:   {}", store.home().display());
            println!("Port:        {}", cfg.port);
            println!("Workspaces:  {}", cfg.workspaces.len());
            println!("Controllers: {}", auth.len());
            for c in &auth {
                println!(
                    "  - {} ({}) paired {}",
                    c.device_id, c.hostname, c.paired_at
                );
            }
        }
    }

    Ok(())
}
