use agentbridge_core::discovery::{discover_all, DiscoverySnapshot};
use agentbridge_core::identity::{AutoSecretStore, DeviceIdentity, PublicIdentity, SecretStore};
use agentbridge_core::store::{ControllerConfig, ManualHost};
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
            add_manual_host
        ])
        .run(tauri::generate_context!())
        .expect("error while running AgentBridge desktop application");
}
