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
    /// Show local controller status
    Status,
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
    match cli.command {
        Commands::Status => {
            println!(
                "agentbridge v{} (protocol v{})",
                env!("CARGO_PKG_VERSION"),
                agentbridge_core::PROTOCOL_VERSION
            );
        }
    }
    Ok(())
}
