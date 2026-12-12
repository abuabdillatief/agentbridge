use std::collections::BTreeMap;

use agentbridge_core::client::CompanionClient;
use agentbridge_core::discovery::{discover_all, DiscoverySnapshot};
use agentbridge_core::identity::{AutoSecretStore, DeviceIdentity, PublicIdentity, SecretStore};
use agentbridge_core::protocol::MachineInfo;
use agentbridge_core::store::{ControllerConfig, ManualHost, TransportKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
pub struct AppInfo {
    pub version: String,
    pub protocol_version: u32,
}

#[derive(Debug, Serialize)]
pub struct DashboardState {
    pub version: String,
    pub protocol_version: u32,
    pub secret_backend: String,
    pub mount_root: String,
    pub identity: PublicIdentity,
    pub discovery: DiscoverySnapshot,
}

#[derive(Debug, Deserialize)]
pub struct AddManualHostInput {
    pub alias: String,
    pub host: String,
    pub ssh_user: Option<String>,
    pub ssh_port: Option<u16>,
    pub companion_port: Option<u16>,
}

#[derive(Debug, Deserialize)]
pub struct PairMachineInput {
    pub address: String,
    pub port: u16,
    pub pairing_token: String,
    pub name: Option<String>,
    pub ssh_user: Option<String>,
    pub ssh_port: Option<u16>,
}

#[derive(Debug, Deserialize)]
pub struct RemoteExecInput {
    pub machine: String,
    pub workspace: String,
    pub cwd: Option<String>,
    pub argv: Vec<String>,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct RemoteExecOutput {
    pub exec_id: String,
    pub exit_code: i32,
    pub timed_out: bool,
    pub cancelled: bool,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
}

#[tauri::command]
fn get_app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: agentbridge_core::PROTOCOL_VERSION,
    }
}

#[tauri::command]
async fn get_dashboard_state() -> Result<DashboardState, String> {
    let config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    let store = AutoSecretStore::new(ControllerConfig::default_secrets_dir());
    let identity = DeviceIdentity::load_or_create_controller(&store).map_err(|e| e.to_string())?;
    let discovery = discover_all(&config).await;

    Ok(DashboardState {
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: agentbridge_core::PROTOCOL_VERSION,
        secret_backend: store.backend_name().to_string(),
        mount_root: config.effective_mount_root().display().to_string(),
        identity: identity.public().clone(),
        discovery,
    })
}

#[tauri::command]
async fn add_manual_host(input: AddManualHostInput) -> Result<DashboardState, String> {
    let mut config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    config.upsert_manual_host(ManualHost {
        alias: input.alias.trim().to_string(),
        host: input.host.trim().to_string(),
        ssh_port: input.ssh_port.unwrap_or(22),
        ssh_user: input
            .ssh_user
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty()),
        companion_port: input
            .companion_port
            .unwrap_or(agentbridge_core::DEFAULT_COMPANION_PORT),
    });
    config.save_default().map_err(|e| e.to_string())?;
    get_dashboard_state().await
}

#[tauri::command]
async fn pair_machine(input: PairMachineInput) -> Result<MachineInfo, String> {
    let mut config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    let store = AutoSecretStore::new(ControllerConfig::default_secrets_dir());
    let identity = DeviceIdentity::load_or_create_controller(&store).map_err(|e| e.to_string())?;

    let transport = if input.address.starts_with("100.") {
        TransportKind::Tailscale
    } else {
        TransportKind::Direct
    };

    let (paired, info) = CompanionClient::pair(
        &identity,
        input.address.trim(),
        input.port,
        input.pairing_token.trim(),
        input.name,
        transport,
        input.ssh_user,
        input.ssh_port,
    )
    .await
    .map_err(|e| e.to_string())?;

    config.upsert_paired_machine(paired);
    config.save_default().map_err(|e| e.to_string())?;
    Ok(info)
}

#[tauri::command]
async fn unpair_machine(machine: String) -> Result<DashboardState, String> {
    let mut config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    config.remove_paired_machine(&machine);
    config.save_default().map_err(|e| e.to_string())?;
    get_dashboard_state().await
}

#[tauri::command]
async fn get_machine_info(machine: String) -> Result<MachineInfo, String> {
    let config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    let paired = config
        .find_paired(&machine)
        .ok_or_else(|| format!("machine '{machine}' is not paired"))?
        .clone();
    let store = AutoSecretStore::new(ControllerConfig::default_secrets_dir());
    let identity = DeviceIdentity::load_or_create_controller(&store).map_err(|e| e.to_string())?;
    let client = CompanionClient::connect_paired(&identity, &paired)
        .await
        .map_err(|e| e.to_string())?;
    client.machine_info().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn run_remote_exec(input: RemoteExecInput) -> Result<RemoteExecOutput, String> {
    let config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    let paired = config
        .find_paired(&input.machine)
        .ok_or_else(|| format!("machine '{}' is not paired", input.machine))?
        .clone();
    let store = AutoSecretStore::new(ControllerConfig::default_secrets_dir());
    let identity = DeviceIdentity::load_or_create_controller(&store).map_err(|e| e.to_string())?;
    let client = CompanionClient::connect_paired(&identity, &paired)
        .await
        .map_err(|e| e.to_string())?;

    let outcome = client
        .exec_run(
            &input.workspace,
            input.cwd,
            input.argv,
            BTreeMap::new(),
            input.timeout_secs,
            |_, _| {},
        )
        .await
        .map_err(|e| e.to_string())?;

    Ok(RemoteExecOutput {
        exec_id: outcome.exec_id,
        exit_code: outcome.exit_code,
        timed_out: outcome.timed_out,
        cancelled: outcome.cancelled,
        duration_ms: outcome.duration_ms,
        stdout: String::from_utf8_lossy(&outcome.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&outcome.stderr).into_owned(),
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            get_dashboard_state,
            add_manual_host,
            pair_machine,
            unpair_machine,
            get_machine_info,
            run_remote_exec
        ])
        .run(tauri::generate_context!())
        .expect("error while running AgentBridge desktop application");
}
