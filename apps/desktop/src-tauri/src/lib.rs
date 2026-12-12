use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agentbridge_core::client::CompanionClient;
use agentbridge_core::discovery::{discover_all, DiscoverySnapshot};
use agentbridge_core::identity::{AutoSecretStore, DeviceIdentity, PublicIdentity, SecretStore};
use agentbridge_core::mount::{
    cleanup_stale_mounts, mount_path_for, ActiveMountInfo, MountManager, MountSpec,
};
use agentbridge_core::protocol::MachineInfo;
use agentbridge_core::store::{ControllerConfig, ManualHost, TransportKind};
use serde::{Deserialize, Serialize};
use tauri::{Manager, RunEvent, State};

pub struct AppState {
    pub mounts: Arc<MountManager>,
}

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
    pub active_mounts: Vec<ActiveMountInfo>,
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
pub struct MountWorkspaceInput {
    pub machine: String,
    pub workspace: String,
    pub read_only: bool,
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
async fn get_dashboard_state(state: State<'_, AppState>) -> Result<DashboardState, String> {
    let config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    let store = AutoSecretStore::new(ControllerConfig::default_secrets_dir());
    let identity = DeviceIdentity::load_or_create_controller(&store).map_err(|e| e.to_string())?;
    let discovery = discover_all(&config).await;
    let active_mounts = state.mounts.list().await;

    Ok(DashboardState {
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: agentbridge_core::PROTOCOL_VERSION,
        secret_backend: store.backend_name().to_string(),
        mount_root: config.effective_mount_root().display().to_string(),
        identity: identity.public().clone(),
        discovery,
        active_mounts,
    })
}

#[tauri::command]
async fn add_manual_host(
    state: State<'_, AppState>,
    input: AddManualHostInput,
) -> Result<DashboardState, String> {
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
    get_dashboard_state(state).await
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
async fn unpair_machine(
    state: State<'_, AppState>,
    machine: String,
) -> Result<DashboardState, String> {
    let mut config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    config.remove_paired_machine(&machine);
    config.save_default().map_err(|e| e.to_string())?;
    get_dashboard_state(state).await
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
async fn mount_workspace(
    state: State<'_, AppState>,
    input: MountWorkspaceInput,
) -> Result<ActiveMountInfo, String> {
    let config = ControllerConfig::load_default().map_err(|e| e.to_string())?;
    let paired = config
        .find_paired(&input.machine)
        .ok_or_else(|| format!("machine '{}' is not paired", input.machine))?
        .clone();
    let store = AutoSecretStore::new(ControllerConfig::default_secrets_dir());
    let identity = DeviceIdentity::load_or_create_controller(&store).map_err(|e| e.to_string())?;
    let client = Arc::new(
        CompanionClient::connect_paired(&identity, &paired)
            .await
            .map_err(|e| e.to_string())?,
    );

    let mount_point = mount_path_for(
        &config.effective_mount_root(),
        &paired.name,
        &input.workspace,
    );

    state
        .mounts
        .mount(
            client,
            MountSpec {
                machine_name: paired.name,
                workspace_name: input.workspace,
                mount_point,
                read_only: input.read_only,
            },
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn unmount_workspace(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.mounts.unmount(&id).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn open_in_file_manager(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&p)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&p)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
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

    if let Ok(cfg) = ControllerConfig::load_default() {
        cleanup_stale_mounts(&cfg.effective_mount_root());
    }

    let mounts = MountManager::new();
    let mounts_for_exit = mounts.clone();

    let app = tauri::Builder::default()
        .manage(AppState { mounts })
        .setup(|app| {
            #[cfg(desktop)]
            {
                use tauri::menu::{Menu, MenuItem};
                use tauri::tray::TrayIconBuilder;
                let open_item =
                    MenuItem::with_id(app, "open", "Open AgentBridge", true, None::<&str>)?;
                let unmount_item = MenuItem::with_id(
                    app,
                    "unmount_all",
                    "Unmount All Workspaces",
                    true,
                    None::<&str>,
                )?;
                let quit_item =
                    MenuItem::with_id(app, "quit", "Quit AgentBridge", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open_item, &unmount_item, &quit_item])?;

                let _tray = TrayIconBuilder::new()
                    .menu(&menu)
                    .tooltip("AgentBridge")
                    .on_menu_event(|app, event| match event.id.as_ref() {
                        "open" => {
                            if let Some(w) = app.get_webview_window("main") {
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                        "unmount_all" => {
                            let state = app.state::<AppState>();
                            let m = state.mounts.clone();
                            tauri::async_runtime::spawn(async move {
                                m.unmount_all().await;
                            });
                        }
                        "quit" => {
                            app.exit(0);
                        }
                        _ => {}
                    })
                    .build(app)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            get_dashboard_state,
            add_manual_host,
            pair_machine,
            unpair_machine,
            get_machine_info,
            mount_workspace,
            unmount_workspace,
            open_in_file_manager,
            run_remote_exec
        ])
        .build(tauri::generate_context!())
        .expect("error while building AgentBridge desktop application");

    app.run(move |_app_handle, event| {
        if matches!(event, RunEvent::ExitRequested { .. } | RunEvent::Exit) {
            let m = mounts_for_exit.clone();
            tauri::async_runtime::block_on(async move {
                m.unmount_all().await;
            });
        }
    });
}
