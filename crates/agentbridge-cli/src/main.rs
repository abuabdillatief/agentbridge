use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use agentbridge_core::bootstrap::{bootstrap_and_pair_via_ssh, SshBootstrapOptions};
use agentbridge_core::client::CompanionClient;
use agentbridge_core::discovery::discover_all;
use agentbridge_core::identity::{AutoSecretStore, DeviceIdentity, SecretStore};
use agentbridge_core::mount::{default_mount_backend, mount_path_for, os_unmount, MountSpec};
use agentbridge_core::protocol::ExecStream;
use agentbridge_core::store::{ControllerConfig, ManualHost, TransportKind};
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
    /// Pair with a remote agentbridge-companion using a one-time token or guided SSH bootstrap
    Pair {
        /// Remote address or Tailscale IP
        address: String,
        /// Companion port
        #[arg(long, default_value_t = DEFAULT_COMPANION_PORT)]
        port: u16,
        /// Friendly name for the machine
        #[arg(long)]
        name: Option<String>,
        /// One-time pairing token from `agentbridge-companion pair-token`
        #[arg(long)]
        token: Option<String>,
        /// Bootstrap and fetch a one-time token automatically over SSH
        #[arg(long)]
        ssh_bootstrap: bool,
        /// SSH user (for --ssh-bootstrap)
        #[arg(long)]
        ssh_user: Option<String>,
        /// SSH port (for --ssh-bootstrap)
        #[arg(long, default_value_t = 22)]
        ssh_port: u16,
    },
    /// Remove a paired machine from local controller config
    Unpair {
        /// Machine name or ID
        machine: String,
    },
    /// Query live OS, disk space, and permitted workspaces from a paired machine
    Info {
        /// Paired machine name, ID, or IP
        machine: String,
        /// Output JSON
        #[arg(long)]
        json: bool,
    },
    /// Run a command remotely inside a permitted workspace on a paired machine
    Exec {
        /// Paired machine name, ID, or IP
        machine: String,
        /// Permitted workspace name
        #[arg(long, short = 'w')]
        workspace: String,
        /// Relative working directory inside the workspace
        #[arg(long)]
        cwd: Option<String>,
        /// Timeout in seconds
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// Command and arguments (after --)
        #[arg(required = true, last = true)]
        argv: Vec<String>,
    },
    /// Mount a remote workspace locally (blocks until Ctrl+C / SIGTERM, then unmounts cleanly)
    Mount {
        /// Paired machine name, ID, or IP
        machine: String,
        /// Permitted workspace name on the remote companion
        workspace: String,
        /// Optional custom local mount point (defaults to ~/AgentBridge/<machine>/<workspace>)
        #[arg(long)]
        mount_point: Option<PathBuf>,
        /// Mount read-only
        #[arg(long)]
        read_only: bool,
    },
    /// Unmount a locally mounted workspace path
    Unmount {
        /// Local mount path to unmount
        path: PathBuf,
    },
    /// Generate .agentbridge/INSTRUCTIONS.md for local AI coding agents
    Instructions {
        /// Paired machine name
        machine: String,
        /// Workspace name
        workspace: String,
        /// Output path (defaults to stdout)
        #[arg(long)]
        output: Option<PathBuf>,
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
    let mut config = ControllerConfig::load_default()?;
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
        Commands::Pair {
            address,
            port,
            name,
            token,
            ssh_bootstrap,
            ssh_user,
            ssh_port,
        } => {
            let identity = DeviceIdentity::load_or_create_controller(&secret_store)?;
            let transport = if address.starts_with("100.") {
                TransportKind::Tailscale
            } else {
                TransportKind::Direct
            };

            let (paired, info) = if ssh_bootstrap {
                bootstrap_and_pair_via_ssh(
                    &identity,
                    &SshBootstrapOptions {
                        host: address.clone(),
                        ssh_user,
                        ssh_port,
                        companion_address: address.clone(),
                        companion_port: port,
                        friendly_name: name,
                        transport,
                    },
                )
                .await?
            } else {
                let tok = token.ok_or_else(|| {
                    anyhow::anyhow!("provide --token <abp_...> or --ssh-bootstrap")
                })?;
                CompanionClient::pair(
                    &identity,
                    &address,
                    port,
                    &tok,
                    name,
                    transport,
                    ssh_user,
                    Some(ssh_port),
                )
                .await?
            };

            config.upsert_paired_machine(paired.clone());
            config.save_default()?;
            println!(
                "Paired with '{}' ({} @ {}:{})",
                paired.name, paired.machine_id, paired.address, paired.companion_port
            );
            println!("OS/Arch:     {}/{}", info.os, info.arch);
            println!("Workspaces:  {}", info.workspaces.len());
            for ws in &info.workspaces {
                println!(
                    "  - {} ({}) [{}]",
                    ws.name,
                    ws.remote_path,
                    if ws.read_only { "ro" } else { "rw" }
                );
            }
        }
        Commands::Unpair { machine } => {
            if config.remove_paired_machine(&machine) {
                config.save_default()?;
                println!("Removed '{machine}' from local paired machines.");
            } else {
                println!("No paired machine matching '{machine}'.");
            }
        }
        Commands::Info { machine, json } => {
            let paired = config
                .find_paired(&machine)
                .ok_or_else(|| anyhow::anyhow!("machine '{machine}' is not paired"))?
                .clone();
            let identity = DeviceIdentity::load_or_create_controller(&secret_store)?;
            let client = CompanionClient::connect_paired(&identity, &paired).await?;
            let info = client.machine_info().await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!("Machine:     {} ({})", paired.name, info.machine_id);
                println!("Hostname:    {}", info.hostname);
                println!("OS / Arch:   {}/{}", info.os, info.arch);
                println!("Companion:   v{}", info.companion_version);
                println!(
                    "Disk Free:   {:.1} GiB / {:.1} GiB",
                    info.disk_free_bytes as f64 / 1073741824.0,
                    info.disk_total_bytes as f64 / 1073741824.0
                );
                println!("Workspaces:  {}", info.workspaces.len());
                for ws in &info.workspaces {
                    println!(
                        "  - {:<18} {:<4} {}",
                        ws.name,
                        if ws.read_only { "ro" } else { "rw" },
                        ws.remote_path
                    );
                }
            }
        }
        Commands::Exec {
            machine,
            workspace,
            cwd,
            timeout,
            argv,
        } => {
            let paired = config
                .find_paired(&machine)
                .ok_or_else(|| anyhow::anyhow!("machine '{machine}' is not paired"))?
                .clone();
            let identity = DeviceIdentity::load_or_create_controller(&secret_store)?;
            let client = CompanionClient::connect_paired(&identity, &paired).await?;
            let outcome = client
                .exec_run(
                    &workspace,
                    cwd,
                    argv,
                    BTreeMap::new(),
                    Some(timeout),
                    |stream, bytes| match stream {
                        ExecStream::Stdout => {
                            let _ = std::io::stdout().write_all(bytes);
                            let _ = std::io::stdout().flush();
                        }
                        ExecStream::Stderr => {
                            let _ = std::io::stderr().write_all(bytes);
                            let _ = std::io::stderr().flush();
                        }
                    },
                )
                .await?;
            if outcome.timed_out {
                eprintln!("[agentbridge] remote command timed out after {timeout}s");
            }
            if outcome.exit_code != 0 {
                std::process::exit(outcome.exit_code);
            }
        }
        Commands::Mount {
            machine,
            workspace,
            mount_point,
            read_only,
        } => {
            let paired = config
                .find_paired(&machine)
                .ok_or_else(|| anyhow::anyhow!("machine '{machine}' is not paired"))?
                .clone();
            let identity = DeviceIdentity::load_or_create_controller(&secret_store)?;
            let client = Arc::new(CompanionClient::connect_paired(&identity, &paired).await?);

            // Check remote workspace read_only flag so UI/mount flags match server policy
            let workspaces = client.list_workspaces().await?;
            let remote_ws = workspaces
                .iter()
                .find(|w| w.name == workspace)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "workspace '{workspace}' is not permitted on '{}'",
                        paired.name
                    )
                })?;

            let target = mount_point.unwrap_or_else(|| {
                mount_path_for(&config.effective_mount_root(), &paired.name, &workspace)
            });
            let effective_ro = read_only || remote_ws.read_only;

            let backend = default_mount_backend();
            let handle = backend
                .mount(
                    client,
                    MountSpec {
                        machine_name: paired.name.clone(),
                        workspace_name: workspace.clone(),
                        mount_point: target.clone(),
                        read_only: effective_ro,
                    },
                )
                .await?;

            println!(
                "Mounted {}:{} at {} (backend={}, read_only={})",
                paired.name,
                workspace,
                handle.info.mount_point.display(),
                handle.info.backend,
                effective_ro
            );
            println!("Press Ctrl+C to unmount cleanly.");

            #[cfg(unix)]
            {
                let mut sigterm =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }

            println!("Unmounting {}...", target.display());
            handle.unmount()?;
            println!("Unmounted cleanly.");
        }
        Commands::Unmount { path } => {
            os_unmount(&path)?;
            println!("Unmounted {}", path.display());
        }
        Commands::Instructions {
            machine,
            workspace,
            output,
        } => {
            let mount_path = mount_path_for(&config.effective_mount_root(), &machine, &workspace);
            let doc = format!(
                "# AgentBridge Workspace Instructions\n\n\
This workspace is mounted locally from remote machine **`{machine}`** (workspace **`{workspace}`**).\n\n\
- **Local mounted path**: `{}`\n\
- **Edit files directly** in the mounted directory as normal local files.\n\
- **Run builds, tests, git, and package managers remotely** on `{machine}` using:\n\n\
```bash\n\
agentbridge exec {machine} -w {workspace} -- <command> [args...]\n\
```\n\n\
Examples:\n\
```bash\n\
agentbridge exec {machine} -w {workspace} -- git status\n\
agentbridge exec {machine} -w {workspace} -- cargo test\n\
```\n\n\
Remote commands execute inside the permitted workspace root on `{machine}` as the remote unprivileged user.\n",
                mount_path.display()
            );
            if let Some(out_path) = output {
                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&out_path, doc)?;
                println!("Wrote {}", out_path.display());
            } else {
                print!("{doc}");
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
                config.upsert_manual_host(ManualHost {
                    alias: alias.clone(),
                    host: host.clone(),
                    ssh_port,
                    ssh_user: user,
                    companion_port,
                });
                config.save_default()?;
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
