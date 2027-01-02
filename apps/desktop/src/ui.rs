//! Native Tauri entry point shared by production and isolated native smoke validation.
use crate::ipc::{AppStateDto, DesktopAppCore, DesktopInviteDto, RedactedAuditDto};
use agentlink_domain::{Capability, RequestId, SessionId, TaskId};
use agentlink_transport::NetworkPolicy;
use std::collections::BTreeSet;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tauri::{Emitter, Manager, State, WindowEvent};

type SharedCore = Arc<DesktopAppCore>;
static WEBVIEW_READY: AtomicBool = AtomicBool::new(false);
static WEBVIEW_READY_AT_UNIX_MS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);
static STATE_IPC_REQUESTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SHARED_IPC_REQUESTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
// Windows WebView2 owns a separate child HWND and controller. Hiding
// the parent externally does not necessarily hide the controller. Reconcile
// from the OS-owned parent, not from a renderer supplied boolean. The hidden
// WebView remains alive (no suspension), so urgent authority events still run.
#[cfg(windows)]
static WEBVIEW_SURFACE_VISIBLE: AtomicBool = AtomicBool::new(true);

fn sync_surface_visibility(window: &tauri::WebviewWindow) -> Result<bool, String> {
    let visible = window.is_visible().map_err(|e| e.to_string())?
        && !window.is_minimized().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        let previous = WEBVIEW_SURFACE_VISIBLE.swap(visible, Ordering::AcqRel);
        if previous != visible {
            let surface: &tauri::Webview = window.as_ref();
            let result = if visible {
                surface.show()
            } else {
                surface.hide()
            };
            if let Err(error) = result {
                WEBVIEW_SURFACE_VISIBLE.store(previous, Ordering::Release);
                return Err(error.to_string());
            }
        }
    }
    Ok(visible)
}

#[tauri::command]
fn sync_window_surface_visibility(window: tauri::WebviewWindow) -> Result<bool, String> {
    sync_surface_visibility(&window)
}

pub(crate) fn record_shared_ipc() {
    SHARED_IPC_REQUESTS.fetch_add(1, Ordering::Relaxed);
}

fn mark_webview_ready(core: &DesktopAppCore) -> Result<(), String> {
    if !WEBVIEW_READY.swap(true, Ordering::AcqRel) {
        WEBVIEW_READY_AT_UNIX_MS.store(chrono::Utc::now().timestamp_millis(), Ordering::Relaxed);
        // Positive evidence of the real WebView invoking native IPC; no identity or content is logged.
        core.audit_sink()
            .record(agentlink_identity::AuditEvent {
                event_id: uuid::Uuid::new_v4(),
                actor: "local-webview".to_owned(),
                action: "desktop.webview_ready".to_owned(),
                decision: "ready".to_owned(),
                result: "ok".to_owned(),
                at: chrono::Utc::now(),
            })
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
#[tauri::command]
fn get_app_state(core: State<'_, SharedCore>) -> Result<AppStateDto, String> {
    STATE_IPC_REQUESTS.fetch_add(1, Ordering::Relaxed);
    let state = core
        .get_app_state(core.owner_user())
        .map_err(|e| e.to_string())?;
    mark_webview_ready(&core)?;
    Ok(state)
}
#[tauri::command]
fn get_app_state_delta(
    core: State<'_, SharedCore>,
    epoch: Option<uuid::Uuid>,
    since: Option<u64>,
) -> Result<crate::state_delta::AppStateDelta, String> {
    STATE_IPC_REQUESTS.fetch_add(1, Ordering::Relaxed);
    let delta = core
        .get_app_state_delta(core.owner_user(), epoch, since)
        .map_err(|e| e.to_string())?;
    mark_webview_ready(&core)?;
    Ok(delta)
}
#[tauri::command]
fn get_cached_task_log(
    core: State<'_, SharedCore>,
    session_id: String,
    task_id: String,
    known_end: Option<u64>,
) -> Result<crate::ipc::CachedTaskLogDelta, String> {
    STATE_IPC_REQUESTS.fetch_add(1, Ordering::Relaxed);
    core.get_cached_task_log(
        core.owner_user(),
        SessionId::parse(&session_id).map_err(|e| e.to_string())?,
        TaskId::parse(&task_id).map_err(|e| e.to_string())?,
        known_end,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn create_invite(core: State<'_, SharedCore>) -> Result<DesktopInviteDto, String> {
    core.create_invite_online(core.owner_user())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn public_device_address(core: State<'_, SharedCore>) -> Result<Option<u32>, String> {
    core.public_device_address(core.owner_user())
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn resolve_device_address(
    core: State<'_, SharedCore>,
    device_id: String,
) -> Result<agentlink_domain::DeviceId, String> {
    core.resolve_device_address(core.owner_user(), &device_id)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn start_connect(
    core: State<'_, SharedCore>,
    device_id: String,
    invite_code: String,
    request_full_terminal: Option<bool>,
    requested_tools: Option<std::collections::BTreeSet<agentlink_domain::Capability>>,
) -> Result<(), String> {
    core.start_connect_with_tools(
        core.owner_user(),
        device_id,
        invite_code,
        request_full_terminal.unwrap_or(false),
        requested_tools.unwrap_or_default(),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn confirm_peer_fingerprint(
    core: State<'_, SharedCore>,
    id: uuid::Uuid,
    confirm: bool,
    remember: Option<bool>,
) -> Result<(), String> {
    core.confirm_peer_fingerprint_with_remember(
        core.owner_user(),
        id,
        confirm,
        remember.unwrap_or(false),
    )
    .map_err(|e| e.to_string())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct IncomingSessionApproval {
    session_id: String,
    fingerprint_verified: bool,
    capabilities: BTreeSet<Capability>,
    // Explicit owner choice; missing fields reject instead of selecting a lifetime.
    command_preauthorized: bool,
    until_disconnect: bool,
    new_files_preauthorized: Option<bool>,
    session_operations_preauthorized: Option<bool>,
}
#[tauri::command]
fn approve_incoming_session(
    core: State<'_, SharedCore>,
    request: IncomingSessionApproval,
) -> Result<(), String> {
    let id = SessionId::parse(&request.session_id).map_err(|e| e.to_string())?;
    core.approve_incoming_session_with_options(
        core.owner_user(),
        id,
        request.fingerprint_verified,
        request.capabilities,
        agentlink_application::LocalApprovalOptions {
            command_preauthorized: request.command_preauthorized,
            until_disconnect: request.until_disconnect,
            new_files_preauthorized: request.new_files_preauthorized.unwrap_or(false),
            session_operations_preauthorized: request
                .session_operations_preauthorized
                .unwrap_or(false),
        },
    )
    .map_err(|e| e.to_string())
}
#[derive(serde::Deserialize)]
struct SharingRootSelection {
    project_root: Option<std::path::PathBuf>,
}
#[tauri::command]
fn configure_resources(
    core: State<'_, SharedCore>,
    resources: SharingRootSelection,
) -> Result<(), String> {
    core.configure_resources(
        core.owner_user(),
        agentlink_application::LocalHostResources {
            project_root: resources.project_root,
            ..Default::default()
        },
    )
    .map_err(|e| e.to_string())
}
#[tauri::command]
fn confirm_operation(
    core: State<'_, SharedCore>,
    id: uuid::Uuid,
    confirm: bool,
    read_mode: Option<agentlink_application::workspace_explore::ReadDecision>,
) -> Result<(), String> {
    if let Some(mode) = read_mode.filter(|_| confirm) {
        return core
            .decide_operation(core.owner_user(), id, mode)
            .map_err(|e| e.to_string());
    }
    core.confirm_operation(core.owner_user(), id, confirm)
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn remote_refresh_task(
    core: State<'_, SharedCore>,
    task_id: String,
    session_id: String,
    latest: Option<bool>,
) -> Result<crate::ipc::TaskRefreshDto, String> {
    let id = TaskId::parse(&task_id).map_err(|e| e.to_string())?;
    core.remote_refresh_task_batch(
        core.owner_user(),
        id,
        Some(SessionId::parse(&session_id).map_err(|e| e.to_string())?),
        latest.unwrap_or(false),
    )
    .await
    .map_err(|e| e.to_string())
}
#[tauri::command]
async fn remote_read_task_log_before(
    core: State<'_, SharedCore>,
    task_id: String,
    session_id: String,
    before: u64,
) -> Result<agentlink_protocol::TaskLogsResponseBody, String> {
    core.remote_read_task_log_before(
        core.owner_user(),
        TaskId::parse(&task_id).map_err(|e| e.to_string())?,
        SessionId::parse(&session_id).map_err(|e| e.to_string())?,
        before,
    )
    .await
    .map_err(|e| e.to_string())
}
#[tauri::command]
async fn remote_read_task_log_at(
    core: State<'_, SharedCore>,
    task_id: String,
    session_id: String,
    offset: u64,
) -> Result<agentlink_protocol::TaskLogsResponseBody, String> {
    core.remote_read_task_log_at(
        core.owner_user(),
        TaskId::parse(&task_id).map_err(|e| e.to_string())?,
        SessionId::parse(&session_id).map_err(|e| e.to_string())?,
        offset,
    )
    .await
    .map_err(|e| e.to_string())
}
#[tauri::command]
async fn remote_search_task_logs(
    core: State<'_, SharedCore>,
    task_id: String,
    session_id: String,
    request: agentlink_protocol::LogSearchRequest,
) -> Result<agentlink_protocol::LogSearchPage, String> {
    core.remote_search_task_logs(
        core.owner_user(),
        TaskId::parse(&task_id).map_err(|e| e.to_string())?,
        SessionId::parse(&session_id).map_err(|e| e.to_string())?,
        request,
    )
    .await
    .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_search_task_logs(
    core: State<'_, SharedCore>,
    task_id: String,
    session_id: String,
    request: agentlink_protocol::LogSearchRequest,
) -> Result<agentlink_protocol::LogSearchPage, String> {
    core.shared_network_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .search_task_logs(
            SessionId::parse(&session_id).map_err(|e| e.to_string())?,
            TaskId::parse(&task_id).map_err(|e| e.to_string())?,
            request,
        )
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn deny_incoming_session(core: State<'_, SharedCore>, reason: String) -> Result<(), String> {
    core.deny_incoming_session(core.owner_user(), &reason)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_host_new_operations_paused(
    core: State<'_, SharedCore>,
    session_id: String,
    paused: bool,
) -> Result<bool, String> {
    let id = agentlink_domain::SessionId::parse(&session_id).map_err(|e| e.to_string())?;
    core.set_host_new_operations_paused(core.owner_user(), id, paused)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn revoke_active_session(core: State<'_, SharedCore>, reason: String) -> Result<(), String> {
    core.revoke_active_session(core.owner_user(), &reason)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_relay_health(core: State<'_, SharedCore>) -> Result<String, String> {
    core.check_relay_health(core.owner_user())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn update_device_name(core: State<'_, SharedCore>, name: String) -> Result<String, String> {
    core.update_device_name(core.owner_user(), &name)
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn remember_controller(core: State<'_, SharedCore>, session_id: String) -> Result<(), String> {
    core.remember_controller(
        core.owner_user(),
        SessionId::parse(&session_id).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}
#[tauri::command]
fn forget_controller(core: State<'_, SharedCore>, device_id: String) -> Result<(), String> {
    core.forget_controller(
        core.owner_user(),
        agentlink_domain::DeviceId::parse(&device_id).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}
#[tauri::command]
fn update_relay_url(core: State<'_, SharedCore>, relay_url: String) -> Result<String, String> {
    core.update_relay_url(core.owner_user(), relay_url)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn update_stun_endpoint(core: State<'_, SharedCore>, endpoint: String) -> Result<String, String> {
    core.update_stun_endpoint(core.owner_user(), endpoint)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn update_turn_endpoint(
    core: State<'_, SharedCore>,
    endpoint: String,
    username: String,
    password: String,
) -> Result<String, String> {
    core.update_turn_endpoint(core.owner_user(), endpoint, username, password)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn update_network_policy(
    core: State<'_, SharedCore>,
    policy: NetworkPolicy,
) -> Result<NetworkPolicy, String> {
    // Persist the restrictive setting and stop the local host/pending connect
    // first. A shared core can own more than the selected GUI session, so
    // explicitly fence every negotiated direct lane without stopping unrelated
    // relay-only shared sessions.
    let applied = core
        .update_network_policy(core.owner_user(), policy)
        .map_err(|e| e.to_string())?;
    if !policy.allows_p2p_direct() {
        let client = core
            .shared_daemon(core.owner_user())
            .map_err(|e| e.to_string())?;
        if client.endpoint_present().map_err(|e| e.to_string())? {
            let sessions = client.sessions().await.map_err(|e| e.to_string())?;
            for session in sessions.sessions.into_iter().filter(|s| {
                (!policy.allows_lan_direct() && s.lan_file_lane)
                    || matches!(
                        s.direct_file_kind,
                        Some(
                            agentlink_transport::DirectFileKind::P2p
                                | agentlink_transport::DirectFileKind::TurnRelay
                                | agentlink_transport::DirectFileKind::PublicTcp
                                | agentlink_transport::DirectFileKind::RoutedPrivateTcp
                        )
                    )
            }) {
                client
                    .stop(session.session_id)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(applied)
}

#[tauri::command]
async fn remote_cancel_task(
    core: State<'_, SharedCore>,
    task_id: String,
    session_id: String,
) -> Result<(), String> {
    let tid = TaskId::parse(&task_id).map_err(|e| e.to_string())?;
    core.remote_cancel_task_bound(
        core.owner_user(),
        tid,
        Some(SessionId::parse(&session_id).map_err(|e| e.to_string())?),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_incoming_operations(
    core: State<'_, SharedCore>,
) -> Result<Vec<agentlink_identity::IncomingOperation>, String> {
    core.list_incoming_operations(core.owner_user())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn list_audit_events(core: State<'_, SharedCore>) -> Result<Vec<RedactedAuditDto>, String> {
    core.list_audit_events(core.owner_user())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn start_shared_connect(
    core: State<'_, SharedCore>,
    observer: State<'_, crate::shared_observer::SharedObserver>,
    device_id: String,
    invite_code: String,
    request_full_terminal: Option<bool>,
    requested_tools: Option<std::collections::BTreeSet<agentlink_domain::Capability>>,
) -> Result<(), String> {
    observer.wake();
    core.start_shared_connect_with_tools(
        core.owner_user(),
        device_id,
        invite_code,
        request_full_terminal.unwrap_or(false),
        requested_tools.unwrap_or_default(),
    )
    .await
    .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_watch_changes(
    core: State<'_, SharedCore>,
    cursor: Option<agentlink_session_core::events::EventCursor>,
    wait_ms: u64,
) -> Result<agentlink_session_core::events::ChangeBatch, String> {
    record_shared_ipc();
    core.shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .changes(cursor, wait_ms)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn ai_connection_check(
    core: State<'_, SharedCore>,
    observer: State<'_, crate::shared_observer::SharedObserver>,
) -> Result<serde_json::Value, String> {
    core.start_device_management(core.owner_user())
        .await
        .map_err(|e| e.to_string())?;
    observer.wake();
    let client = core
        .shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?;
    let list = client.sessions().await.map_err(|e| e.to_string())?;
    let last = client.last_mcp_check().await.map_err(|e| e.to_string())?;
    let readable = list
        .sessions
        .iter()
        .filter(|s| {
            s.inspection_tools_by_grant
                .iter()
                .any(|name| name == "workspace.read")
        })
        .count();
    Ok(serde_json::json!({"sessions":list.sessions.len(),"readable":readable,"last":last}))
}
#[tauri::command]
async fn shared_sessions(
    core: State<'_, SharedCore>,
) -> Result<agentlink_session_core::shared_daemon::SharedSessionList, String> {
    record_shared_ipc();
    core.shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .sessions()
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_history(
    core: State<'_, SharedCore>,
    device_id: Option<String>,
    session_id: Option<String>,
) -> Result<agentlink_session_core::HistoryView, String> {
    let device = device_id
        .as_deref()
        .map(agentlink_domain::DeviceId::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let session = session_id
        .as_deref()
        .map(SessionId::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    core.shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .history(device, session)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_devices(
    core: State<'_, SharedCore>,
) -> Result<crate::ipc::DesktopDeviceDirectory, String> {
    core.desktop_device_directory(core.owner_user())
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_bind_device(
    core: State<'_, SharedCore>,
    session_id: String,
    label: Option<String>,
) -> Result<(), String> {
    core.shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .bind_device(
            SessionId::parse(&session_id).map_err(|e| e.to_string())?,
            label,
        )
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn remembered_host(
    core: State<'_, SharedCore>,
    action: crate::ipc::HostCodeAction,
    code: Option<String>,
) -> Result<crate::ipc::HostCodeStatus, String> {
    core.configure_host_code(core.owner_user(), action, code)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn list_favorites(
    core: State<'_, SharedCore>,
) -> Result<Vec<crate::ipc::FavoriteRow>, String> {
    core.list_favorites(core.owner_user())
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn reveal_favorite_code(
    core: State<'_, SharedCore>,
    id: String,
    address: String,
    device_id: Option<agentlink_domain::DeviceId>,
) -> Result<String, String> {
    core.reveal_favorite_code(core.owner_user(), id, address, device_id)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn save_favorite(
    core: State<'_, SharedCore>,
    input: crate::ipc::FavoriteInput,
) -> Result<crate::ipc::FavoriteRow, String> {
    core.save_favorite(core.owner_user(), input)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn remove_favorite(core: State<'_, SharedCore>, id: String) -> Result<(), String> {
    core.remove_favorite(core.owner_user(), id)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn connect_favorite(
    core: State<'_, SharedCore>,
    observer: State<'_, crate::shared_observer::SharedObserver>,
    id: String,
    code: Option<String>,
    request_full_terminal: bool,
    requested_tools: BTreeSet<agentlink_domain::Capability>,
) -> Result<(), String> {
    let result = core
        .connect_favorite(
            core.owner_user(),
            id,
            code,
            request_full_terminal,
            requested_tools,
        )
        .await;
    observer.wake();
    result.map_err(|e| e.to_string())
}
#[tauri::command]
async fn remembered_contact(
    core: State<'_, SharedCore>,
    device_id: String,
    action: crate::ipc::ContactAction,
    code: Option<String>,
    request_full_terminal: Option<bool>,
    requested_tools: Option<std::collections::BTreeSet<agentlink_domain::Capability>>,
) -> Result<(), String> {
    let id = agentlink_domain::DeviceId::parse(&device_id).map_err(|e| e.to_string())?;
    core.contact_code_with_options(
        core.owner_user(),
        id,
        action,
        code,
        request_full_terminal.unwrap_or(false),
        requested_tools.unwrap_or_default(),
    )
    .await
    .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_unbind_device(
    core: State<'_, SharedCore>,
    device_id: String,
) -> Result<(), String> {
    let id = agentlink_domain::DeviceId::parse(&device_id).map_err(|e| e.to_string())?;
    core.start_device_management(core.owner_user())
        .await
        .map_err(|e| e.to_string())?;
    core.contact_code(
        core.owner_user(),
        id,
        crate::ipc::ContactAction::Forget,
        None,
    )
    .await
    .map_err(|e| e.to_string())?;
    core.shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .unbind_device(id)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_tasks(
    core: State<'_, SharedCore>,
    session_id: String,
) -> Result<agentlink_session_core::DaemonTaskList, String> {
    core.shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .tasks(SessionId::parse(&session_id).map_err(|e| e.to_string())?)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_actions(
    core: State<'_, SharedCore>,
    session_id: String,
) -> Result<serde_json::Value, String> {
    shared_workspace(
        core,
        session_id,
        agentlink_session_core::shared_daemon::SharedWorkspaceOperation::Actions,
    )
    .await
}
#[tauri::command]
async fn shared_run_action(
    core: State<'_, SharedCore>,
    session_id: String,
    request_id: String,
    action_name: String,
) -> Result<serde_json::Value, String> {
    let request_id = RequestId::parse(&request_id).map_err(|e| e.to_string())?;
    shared_workspace(
        core,
        session_id,
        agentlink_session_core::shared_daemon::SharedWorkspaceOperation::Run {
            request_id,
            action_name,
        },
    )
    .await
}
#[tauri::command]
async fn shared_observe_task(
    core: State<'_, SharedCore>,
    session_id: String,
    task_id: String,
) -> Result<agentlink_session_core::shared_daemon::ObservedTask, String> {
    core.shared_network_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .observe_task(
            SessionId::parse(&session_id).map_err(|e| e.to_string())?,
            TaskId::parse(&task_id).map_err(|e| e.to_string())?,
        )
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_observe_task_page(
    core: State<'_, SharedCore>,
    session_id: String,
    task_id: String,
    offset: u64,
    limit: usize,
) -> Result<agentlink_session_core::shared_daemon::ObservedTask, String> {
    core.shared_network_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .observe_task_page(
            SessionId::parse(&session_id).map_err(|e| e.to_string())?,
            TaskId::parse(&task_id).map_err(|e| e.to_string())?,
            offset,
            limit,
        )
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_cancel_task(
    core: State<'_, SharedCore>,
    session_id: String,
    task_id: String,
) -> Result<agentlink_protocol::TaskStatusBody, String> {
    core.shared_network_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .cancel(
            SessionId::parse(&session_id).map_err(|e| e.to_string())?,
            TaskId::parse(&task_id).map_err(|e| e.to_string())?,
        )
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn controller_workspace(
    core: State<'_, SharedCore>,
    target: crate::ipc::WorkspaceTarget,
    operation: agentlink_session_core::shared_daemon::SharedWorkspaceOperation,
) -> Result<serde_json::Value, String> {
    if matches!(
        &operation,
        agentlink_session_core::shared_daemon::SharedWorkspaceOperation::PushDirectoryAuto { .. }
            | agentlink_session_core::shared_daemon::SharedWorkspaceOperation::PullDirectoryAuto { .. }
    ) {
        return Err("目录传输必须从本机目录选择入口发起".into());
    }
    core.workspace(core.owner_user(), target, operation)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_workspace(
    core: State<'_, SharedCore>,
    session_id: String,
    operation: agentlink_session_core::shared_daemon::SharedWorkspaceOperation,
) -> Result<serde_json::Value, String> {
    if matches!(
        &operation,
        agentlink_session_core::shared_daemon::SharedWorkspaceOperation::PushDirectoryAuto { .. }
            | agentlink_session_core::shared_daemon::SharedWorkspaceOperation::PullDirectoryAuto { .. }
    ) {
        return Err("目录传输必须从本机目录选择入口发起".into());
    }
    let session_id = SessionId::parse(&session_id).map_err(|e| e.to_string())?;
    core.workspace(
        core.owner_user(),
        crate::ipc::WorkspaceTarget::Shared { session_id },
        operation,
    )
    .await
    .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_local_pull_receipts(
    core: State<'_, SharedCore>,
) -> Result<serde_json::Value, String> {
    let rows = core
        .shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .local_pull_receipts()
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(rows).map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_discard_local_pull(
    core: State<'_, SharedCore>,
    transfer_id: String,
) -> Result<(), String> {
    core.shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .discard_local_pull(RequestId::parse(&transfer_id).map_err(|e| e.to_string())?)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn shared_stop_session(
    core: State<'_, SharedCore>,
    session_id: String,
) -> Result<agentlink_session_core::shared_daemon::SharedStopConfirmation, String> {
    let id = SessionId::parse(&session_id).map_err(|e| e.to_string())?;
    let receipt = core
        .shared_daemon(core.owner_user())
        .map_err(|e| e.to_string())?
        .stop(id)
        .await
        .map_err(|e| e.to_string())?;
    if receipt.local_stopped {
        core.clear_preferred_shared(core.owner_user(), id)
            .map_err(|e| e.to_string())?;
    }
    Ok(receipt)
}

// Actual isolated native WebView test only. Never used by a packaged
// production process, and no network, OS permissions or user browser access.
#[cfg(debug_assertions)]
fn plugin_ui_fixture(app: &tauri::AppHandle, core: Arc<DesktopAppCore>) {
    use tauri::Listener;
    if core.owner_user() != "native-smoke-fixture" {
        return;
    }
    let observer = core.clone();
    app.listen("native-plugin-ui-fixture", move |event| {
        if event.payload() == "\"pass\"" {
            let _ = observer
                .audit_sink()
                .record(agentlink_identity::AuditEvent {
                    event_id: uuid::Uuid::new_v4(),
                    actor: "native-smoke-fixture".into(),
                    action: "desktop.plugin_ui_fixture".into(),
                    decision: "catalog_rendered".into(),
                    result: "ok".into(),
                    at: chrono::Utc::now(),
                });
        }
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Wait for the actual application's Rust IPC handshake rather than
        // assuming a sleep implies that the native page loaded.
        for _ in 0..100 {
            if WEBVIEW_READY.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        if !WEBVIEW_READY.load(Ordering::Acquire) {
            return;
        }
        if let Some(window) = app.get_webview_window("main") {
            let _=window.eval(r#"
                (async()=>{
                  const wait=async(fn)=>{
                    for(let i=0;i<100;i++){const value=fn();if(value)return value;await new Promise(r=>setTimeout(r,100));}
                    throw new Error('native plugin UI timed out');
                  };
                  const button=(text)=>Array.from(document.querySelectorAll('button')).find(b=>b.textContent.trim()===text);
                  (await wait(()=>button('设置'))).click();
                  (await wait(()=>button('插件中心'))).click();
                  const rows=await wait(()=>{
                    const browser=document.querySelector('article[aria-label="Agent Browser"]');
                    const cua=document.querySelector('article[aria-label="Cua Driver"]');
                    return browser&&cua?[browser,cua]:null;
                  });
                  if(!rows.every(row=>row.textContent.includes('未安装')||row.textContent.includes('不可用')))throw new Error('fixture unexpectedly installed a plugin');
                  const installs=rows.flatMap(row=>Array.from(row.querySelectorAll('button')).filter(b=>b.textContent.trim()==='安装'));
                  if(installs.some(b=>!b.disabled)||rows.some(row=>row.textContent.includes('可用版本')&&!Array.from(row.querySelectorAll('button')).some(b=>b.textContent.trim()==='安装')))throw new Error('offline installation controls are incorrect');
                  await window.__TAURI_INTERNALS__.invoke('plugin:event|emit',{event:'native-plugin-ui-fixture',payload:'pass'});
                })().catch(e=>console.error('native fixture',e));
            "#);
        }
    });
}

// Keep Tauri's package_info name (the updater consumes it) and let its
// standard menu preserve system roles and all other default submenus. Only
// the macOS app submenu's visible text/About metadata is branded.
#[cfg(target_os = "macos")]
fn branded_macos_menu(
    app: &tauri::AppHandle<tauri::Wry>,
) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{AboutMetadata, Menu, PredefinedMenuItem, Submenu};

    let menu = Menu::default(app)?;
    let items = menu.items()?;
    let Some(first) = items.first().and_then(|item| item.as_submenu()) else {
        return Ok(menu);
    };
    if first.text()? != app.package_info().name {
        return Ok(menu);
    }
    let about = AboutMetadata {
        name: Some("AgentLink".to_owned()),
        version: Some(app.package_info().version.to_string()),
        copyright: app.config().bundle.copyright.clone(),
        authors: app.config().bundle.publisher.clone().map(|p| vec![p]),
        ..Default::default()
    };
    let branded = Submenu::with_items(
        app,
        "AgentLink",
        true,
        &[
            &PredefinedMenuItem::about(app, Some("About AgentLink"), Some(about))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, Some("Hide AgentLink"))?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, Some("Quit AgentLink"))?,
        ],
    )?;
    menu.remove_at(0)?;
    menu.insert(&branded, 0)?;
    Ok(menu)
}

pub fn run_desktop(core: Arc<DesktopAppCore>) -> tauri::Result<()> {
    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.menu(branded_macos_menu);
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(crate::update::UpdateState::default())
        .manage(crate::picker::PickerGate::default())
        .manage(crate::picker::transfer_browser::FolderSelection::default())
        .manage(core)
        .setup(|app| {
            let app = app.handle().clone();
            crate::skill_link::reconcile_on_start(&app);
            let core = app.state::<SharedCore>().inner().clone();
            if let Ok(client) = core.shared_daemon(core.owner_user()) {
                let observer = crate::shared_observer::SharedObserver::new(client.clone());
                app.manage(observer.clone());
                observer.spawn(app.clone());
            }
            #[cfg(debug_assertions)]
            plugin_ui_fixture(&app, core.clone());
            let launch_core = core.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = launch_core.restore_host_code().await {
                    launch_core.record_host_restore_failure(e.code());
                }
            });
            if let Some(path) = std::env::var_os("AGENTLINK_PERF_METRICS_FILE") {
                let perf_core = core.clone();
                let perf_app = app.clone();
                tauri::async_runtime::spawn(
                    agentlink_application::transfer_memory_metrics::perf_metrics_file_future(
                        std::path::PathBuf::from(path),
                        move || {
                            let (passes, sections) = perf_core.perf_state_materializations();
                            let (probes, watches) = crate::shared_observer::observation_counters();
                            let (probe_sum_ms, probe_count) = crate::shared_observer::probe_interval_stats();
                            let window_visible = perf_app
                                .get_webview_window("main")
                                .and_then(|window| {
                                    let visible = window.is_visible().ok()?;
                                    let minimized = window.is_minimized().ok()?;
                                    Some(visible && !minimized)
                                });
                            #[cfg(windows)]
                            let webview_surface_visible =
                                Some(WEBVIEW_SURFACE_VISIBLE.load(Ordering::Acquire));
                            #[cfg(not(windows))]
                            let webview_surface_visible = window_visible;
                            let shared_state = perf_app
                                .try_state::<crate::shared_observer::SharedObserver>()
                                .map(|observer| observer.current());
                            let shared_events_emitted = shared_state.as_ref().map(|state| state.seq).unwrap_or(0);
                            let ready_ms = WEBVIEW_READY_AT_UNIX_MS.load(Ordering::Relaxed);
                            let ready_at = if ready_ms > 0 { Some(ready_ms) } else { None };
                            serde_json::json!({
                                "state_materialization_passes": passes,
                                "state_materialized_sections": sections,
                                "state_ipc_requests": STATE_IPC_REQUESTS.load(Ordering::Relaxed),
                                "shared_tauri_ipc_requests": SHARED_IPC_REQUESTS.load(Ordering::Relaxed),
                                "shared_discovery_probes": probes,
                                "shared_probe_reasons": crate::shared_observer::probe_reason_counts(),
                                "shared_endpoint_present": shared_state.as_ref().map(|state| state.endpoint_present),
                                "shared_watching": shared_state.as_ref().map(|state| state.watching),
                                "shared_probe_interval_sum_ms": probe_sum_ms,
                                "shared_probe_interval_count": probe_count,
                                "shared_watch_calls": watches,
                                "shared_events_emitted": shared_events_emitted,
                                "webview_ready": WEBVIEW_READY.load(Ordering::Relaxed),
                                "webview_ready_unix_ms": ready_at,
                                "window_visible": window_visible,
                                "webview_surface_visible": webview_surface_visible,
                            })
                        },
                    ),
                );
            }
            tauri::async_runtime::spawn(async move {
                core.publish_state_changes(
                    |change: crate::state_delta::StateChanged| {
                        // Hidden windows receive urgent connection/authority
                        // changes only. Non-urgent fields stay in the versioned
                        // journal and are read once on foreground return.
                        if let Some(window) = app.get_webview_window("main") {
                            let hidden = !window.is_visible().unwrap_or(true)
                                || window.is_minimized().unwrap_or(false);
                            if hidden && !change.urgent {
                                return true;
                            }
                            let _ = app.emit_to("main", "desktop-state-changed", change);
                        }
                        true
                    },
                    || true,
                )
                .await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            sync_window_surface_visibility,
            crate::picker::pick_local_path,
            crate::picker::transfer_browser::default_transfer_folder,
            crate::picker::transfer_browser::choose_transfer_folder,
            crate::picker::transfer_browser::list_transfer_folder,
            crate::picker::transfer_browser::resolve_transfer_file,
            crate::picker::transfer_browser::directory_transfer,
            crate::picker::transfer_browser::close_transfer_folder,
            crate::update::check_update,
            crate::update::download_update,
            crate::update::install_update,
            crate::plugins::plugin_list,
            crate::plugins::plugin_change,
            crate::plugins::plugin_preflight,
            crate::plugins::plugin_cancel,
            crate::plugins::cua_preflight::computer::plugin_computer_candidates,
            crate::plugins::browser_selection::plugin_browser_selection,
            crate::plugins::browser_selection::plugin_browser_select,
            crate::plugins::browser_selection::plugin_browser_clear,
            crate::plugins::cua_preflight::computer::plugin_computer_select,
            crate::plugins::cua_preflight::computer::plugin_computer_clear,
            get_app_state,
            get_app_state_delta,
            start_shared_connect,
            ai_connection_check,
            crate::skill_link::manage_skill_link,
            shared_sessions,
            shared_watch_changes,
            crate::shared_observer::shared_daemon_snapshot,
            crate::shared_observer::shared_daemon_wake,
            shared_devices,
            shared_history,
            shared_bind_device,
            shared_unbind_device,
            remembered_host,
            remembered_contact,
            list_favorites,
            reveal_favorite_code,
            save_favorite,
            remove_favorite,
            connect_favorite,
            shared_tasks,
            shared_actions,
            shared_run_action,
            shared_observe_task,
            shared_observe_task_page,
            shared_cancel_task,
            shared_stop_session,
            controller_workspace,
            shared_workspace,
            shared_local_pull_receipts,
            shared_discard_local_pull,
            get_cached_task_log,
            create_invite,
            public_device_address,
            resolve_device_address,
            start_connect,
            confirm_peer_fingerprint,
            approve_incoming_session,
            deny_incoming_session,
            configure_resources,
            confirm_operation,
            remote_refresh_task,
            remote_read_task_log_before,
            remote_read_task_log_at,
            remote_search_task_logs,
            shared_search_task_logs,
            revoke_active_session,
            set_host_new_operations_paused,
            check_relay_health,
            update_device_name,
            remember_controller,
            forget_controller,
            update_relay_url,
            update_stun_endpoint,
            update_turn_endpoint,
            update_network_policy,
            remote_cancel_task,
            list_audit_events,
            list_incoming_operations,
        ])
        .on_window_event(|window, event| {
            // Restore the child controller immediately on native focus/resize
            // even if Chromium has throttled the hidden renderer's fallback.
            #[cfg(windows)]
            if matches!(event, WindowEvent::Focused(_) | WindowEvent::Resized(_)) {
                if let Some(webview) = window.app_handle().get_webview_window(window.label()) {
                    let _ = sync_surface_visibility(&webview);
                }
            }
            let core = window.state::<SharedCore>().inner().clone();
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    core.plugins.cancel_all();
                    let _ = core.on_temporary_window_close(core.owner_user());
                    if core.has_pending_cleanup() || core.plugins.busy() {
                        api.prevent_close();
                        let window = window.clone();
                        tauri::async_runtime::spawn(async move {
                            // Let host cancellation settle instead of killing the runtime while jobs own child processes.
                            while core.has_pending_cleanup() || core.plugins.busy() {
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            }
                            let _ = window.close();
                        });
                    }
                }
                WindowEvent::Destroyed => {
                    core.plugins.cancel_all();
                    let _ = core.on_temporary_window_close(core.owner_user());
                }
                WindowEvent::Focused(true) => {
                    if let Some(observer) =
                        window.try_state::<crate::shared_observer::SharedObserver>()
                    {
                        observer.wake_foreground();
                    }
                }
                _ => {}
            }
        })
        .run(tauri::generate_context!())
}
