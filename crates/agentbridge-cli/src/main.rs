use agentbridge_core::discovery::discover_all;
use agentbridge_core::identity::{AutoSecretStore, DeviceIdentity, SecretStore};
use agentbridge_core::store::{ControllerConfig, ManualHost};
use agentbridge_core::{DEFAULT_COMPANION_PORT, PROTOCOL_VERSION};
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "agentbridge",
    version,
    about = "Mount remote Tailscale/SSH workspaces locally and run remote commands"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Show local controller identity, keyring backend, and Tailscale status
    Status {
        /// Output JSON
        #[arg(long)]
        json: bool,
    },
    /// Discover remote machines via Tailscale, ~/.ssh/config, and manual hosts
    Discover {
        /// Output JSON
        #[arg(long)]
        json: bool,
    },
    /// Manage manual SSH/direct host entries
    Host {
        #[command(subcommand)]
        action: HostCommands,
    },
}

#[derive(Subcommand, Debug)]
enum HostCommands {
    /// Add or update a manual host entry
    Add {
        /// Friendly alias for the machine
        alias: String,
        /// Hostname or IP address
        host: String,
        /// SSH username
        #[arg(long)]
        user: Option<String>,
        /// SSH port
        #[arg(long, default_value_t = 22)]
        ssh_port: u16,
        /// Companion daemon port
        #[arg(long, default_value_t = DEFAULT_COMPANION_PORT)]
        companion_port: u16,
    },
    /// List configured manual hosts
    List,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let config = ControllerConfig::load_default()?;
    let secret_store = AutoSecretStore::new(ControllerConfig::default_secrets_dir());

    match cli.command {
        Commands::Status { json } => {
            let identity = DeviceIdentity::load_or_create_controller(&secret_store)?;
            let snapshot = discover_all(&config).await;
            if json {
                let payload = serde_json::json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "protocol_version": PROTOCOL_VERSION,
                    "secret_backend": secret_store.backend_name(),
                    "identity": identity.public(),
                    "mount_root": config.effective_mount_root(),
                    "tailscale": snapshot.tailscale,
                    "ssh_fallback": snapshot.ssh_fallback,
                    "paired_count": config.paired_machines.len(),
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!(
                    "AgentBridge v{} (protocol v{})",
                    env!("CARGO_PKG_VERSION"),
                    PROTOCOL_VERSION
                );
                println!("Device ID:      {}", identity.device_id());
                println!("Hostname:       {}", identity.public().hostname);
                println!("Secret store:   {}", secret_store.backend_name());
                println!(
                    "Mount root:     {}",
                    config.effective_mount_root().display()
                );
                println!(
                    "Tailscale:      {} ({})",
                    if snapshot.tailscale.running {
                        "Running"
                    } else if snapshot.tailscale.available {
                        "Stopped"
                    } else {
                        "Not installed"
                    },
                    snapshot.tailscale.self_ip.as_deref().unwrap_or("-")
                );
                println!("Paired hosts:   {}", config.paired_machines.len());
            }
        }
        Commands::Discover { json } => {
            let snapshot = discover_all(&config).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                println!(
                    "Tailscale: {} | SSH fallback: {}",
                    snapshot.tailscale.detail, snapshot.ssh_fallback.detail
                );
                if snapshot.machines.is_empty() {
                    println!("No remote machines discovered.");
                } else {
                    println!(
                        "{:<24} {:<18} {:<10} {:<10} {:<10} SOURCE",
                        "NAME", "ADDRESS", "OS", "STATE", "PAIRED"
                    );
                    for m in &snapshot.machines {
                        let state = if m.is_self {
                            "self"
                        } else if m.online {
                            "online"
                        } else {
                            "offline"
                        };
                        let paired = if m.paired { "yes" } else { "no" };
                        println!(
                            "{:<24} {:<18} {:<10} {:<10} {:<10} {:?}",
                            m.name,
                            m.primary_address,
                            m.os.as_deref().unwrap_or("-"),
                            state,
                            paired,
                            m.source
                        );
                    }
                }
            }
        }
        Commands::Host { action } => match action {
            HostCommands::Add {
                alias,
                host,
                user,
                ssh_port,
                companion_port,
            } => {
                let mut cfg = config;
                cfg.upsert_manual_host(ManualHost {
                    alias: alias.clone(),
                    host: host.clone(),
                    ssh_port,
                    ssh_user: user,
                    companion_port,
                });
                cfg.save_default()?;
                println!("Saved manual host '{alias}' ({host}:{companion_port})");
            }
            HostCommands::List => {
                if config.manual_hosts.is_empty() {
                    println!("No manual hosts configured.");
                } else {
                    for h in &config.manual_hosts {
                        println!(
                            "{} -> {}:{} (ssh {}@{}:{})",
                            h.alias,
                            h.host,
                            h.companion_port,
                            h.ssh_user.as_deref().unwrap_or("-"),
                            h.host,
                            h.ssh_port
                        );
                    }
                }
            }
        },
    }

    Ok(())
}
