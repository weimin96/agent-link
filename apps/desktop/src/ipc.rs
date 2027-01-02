//! 桌面端同用户 IPC 门控、持久化配置/审计与真实主被控网络会话用例（D01–D04）。
//! 严禁暴露任意命令执行 IPC；不同操作系统用户严禁复用同一本地会话。
//! 生产强制使用独立密钥加密的 SQLite 凭据库，绝不降级为明文私钥文件。

use agentlink_application::workspace_explore::ReadDecision;
mod audit;
mod changes;
mod device_profile;
mod diagnostics;
pub use device_profile::DesktopDeviceDirectory;
mod favorites;
mod remembered;
pub use favorites::{FavoriteInput, FavoriteRow};
mod resources;
pub use remembered::{ContactAction, HostCodeAction, HostCodeStatus};
mod host_invites;
mod session;
use host_invites::{LiveInvite, LongCode};
mod shared_connect;
mod snapshot;
mod tasks;
mod terminal;
pub use audit::{PersistentAuditSink, RedactedAuditDto};
mod transfers;
pub use tasks::{CachedTaskLogDelta, DesktopTaskDto, TaskRefreshDto};
pub use transfers::DesktopTransferDto;

use crate::state_delta::{PromptWait, Section, StateCell, StateChanges};
use agentlink_application::{
    ensure_network_allowed, load_local_host_resources, serve_host_session_with_services,
    ActionRegistry, ApprovalPrompt, ControllerRegistry, ControllerSession, FingerprintVerifier,
    HostSessionConfig, LocalHostResources, OverwritePreview, OwnerDecision, PairingPeerMetadata,
    PendingApproval, PendingPairing, PendingResumableRead, PendingResumableWrite,
    PendingTaskHistory, TaskApprover,
};
use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, RequestId, SessionId, SessionState, TaskId,
    TaskState,
};
use agentlink_identity::{
    AuditEvent, AuditSink, CredentialStore, DeviceIdentity, PeerRegistry, SqliteCredentialStore,
    SystemClock,
};
use agentlink_transport::{run_doctor, NetworkPolicy, TransportPreference};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

pub const DEFAULT_RELAY_URL: &str = "https://dev.wiblog.cn";
const CONFIG_FILE_NAME: &str = "desktop-config.json";

/// Initial owner-editable desktop preference. An explicit null remains a choice
/// to use the current relay's STUN service, rather than this default.
fn default_desktop_stun_endpoint() -> Option<agentlink_transport::relay_client::StunEndpoint> {
    agentlink_transport::relay_client::parse_stun_endpoint("stun.wiblog.cn:3478")
        .ok()
        .flatten()
}
const AUDIT_FILE_NAME: &str = "audit.jsonl";
const MAX_HYDRATED_AUDIT_EVENTS: usize = 200;

/// 同用户会话归属校验器：确保仅启动桌面端的同一操作系统用户可调用本地 IPC。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SameUserIpcGuard {
    owner_user: String,
}

impl SameUserIpcGuard {
    #[must_use]
    pub fn for_current_user() -> Self {
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "unknown-local-user".to_owned());
        Self { owner_user: user }
    }

    #[must_use]
    pub fn with_owner(owner_user: impl Into<String>) -> Self {
        Self {
            owner_user: owner_user.into(),
        }
    }

    #[must_use]
    pub fn owner_user(&self) -> &str {
        &self.owner_user
    }

    pub fn verify_caller(&self, caller_user: &str) -> Result<(), DomainError> {
        if caller_user.is_empty() || caller_user != self.owner_user {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "IPC caller user does not match local session owner",
            ));
        }
        Ok(())
    }
}

/// 桌面端持久化配置（仅非敏感设置，不含私钥、令牌或协助码）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DesktopConfig {
    pub relay_url: String,
    #[serde(default = "default_desktop_stun_endpoint")]
    pub stun_endpoint: Option<agentlink_transport::relay_client::StunEndpoint>,
    #[serde(default)]
    pub turn_endpoint: Option<agentlink_transport::relay_client::TurnEndpoint>,
    pub network_policy: NetworkPolicy,
    pub alias: String,
    pub profile: String,
    /// Non-secret opt-in scoped to this device, cleared when the relay changes.
    #[serde(default)]
    pub long_invite_device: Option<DeviceId>,
    #[serde(default)]
    pub resources: LocalHostResources,
}

impl DesktopConfig {
    #[must_use]
    pub fn default_for_user(user: &str) -> Self {
        Self {
            relay_url: DEFAULT_RELAY_URL.to_owned(),
            stun_endpoint: default_desktop_stun_endpoint(),
            turn_endpoint: None,
            network_policy: NetworkPolicy::Auto,
            alias: format!("agentlink-desktop-{user}"),
            profile: "desktop-default".to_owned(),
            long_invite_device: None,
            resources: LocalHostResources::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DesktopInviteDto {
    pub target_device_id: DeviceId,
    pub invite_code: String,
    pub local_fingerprint: String,
    pub expires_at: DateTime<Utc>,
}

impl std::fmt::Debug for DesktopInviteDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopInviteDto")
            .field("invite_code", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopSessionDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<agentlink_domain::readiness::SessionReadiness>,
    #[serde(skip)]
    host_peer_key: Option<[u8; 32]>,
    #[serde(default)]
    pub known_peer: bool,
    pub session_id: SessionId,
    pub peer_device_id: DeviceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_public_address: Option<u32>,
    pub peer_alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_arch: Option<String>,
    pub state: SessionState,
    pub capabilities: BTreeSet<Capability>,
    pub connected_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub until_disconnect: bool,
    pub role: String,
    pub new_operations_paused: bool,
    #[serde(default)]
    pub command_preauthorized: bool,
    pub command_policy_expires_at: Option<DateTime<Utc>>,
    pub rpc_queue: Option<agentlink_application::RpcQueueSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApprovalDto {
    pub known_peer: bool,
    pub session_id: SessionId,
    pub peer_device_id: DeviceId,
    pub peer_alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_public_address: Option<u32>,
    pub peer_fingerprint: String,
    pub local_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_code: Option<String>,
    pub requested_capabilities: BTreeSet<Capability>,
    /// Target-local plugin readiness, never supplied by the connecting peer.
    #[serde(default)]
    pub plugin_blocks: BTreeMap<Capability, String>,
    pub requested_ttl_seconds: u64,
    pub supports_connected_lifetime: bool,
    pub data_destination: String,
    pub directory: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingFingerprintDto {
    pub id: Uuid,
    pub peer_device_id: DeviceId,
    pub peer_fingerprint: String,
    pub local_fingerprint: String,
    pub already_pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub remember_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_public_address: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPairingDto {
    pub route_id: agentlink_domain::RouteId,
    pub peer_device_id: DeviceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_public_address: Option<u32>,
    pub peer_fingerprint: String,
    pub local_fingerprint: String,
    pub verification_code: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStateDto {
    pub device_id: DeviceId,
    /// The configured name used for this desktop in assistance sessions, not a guessed hostname.
    #[serde(default)]
    pub local_device_name: String,
    pub local_fingerprint: String,
    pub network_policy: NetworkPolicy,
    pub relay_url: String,
    #[serde(default)]
    pub stun_endpoint: Option<agentlink_transport::relay_client::StunEndpoint>,
    #[serde(default)]
    pub turn_endpoint: Option<String>,
    pub relay_status: String,
    pub active_session: Option<DesktopSessionDto>,
    #[serde(default)]
    pub controller_end: Option<agentlink_application::SessionEnd>,
    pub preferred_shared_session: Option<SessionId>,
    pub shared_connect_pending: bool,
    pub pending_approval: Option<PendingApprovalDto>,
    pub pending_fingerprint: Option<PendingFingerprintDto>,
    #[serde(default)]
    pub pending_pairing: Option<PendingPairingDto>,
    pub tasks: Vec<DesktopTaskDto>,
    pub transfers: Vec<DesktopTransferDto>,
    pub resources: LocalHostResources,
    pub pending_operation: Option<OperationApprovalDto>,
    pub busy: bool,
    #[serde(default)]
    pub host_invite_editable: bool,
    #[serde(default)]
    pub host_short_available: Option<bool>,
    #[serde(default)]
    pub host_long_available: Option<bool>,
    #[serde(default)]
    pub host_invite_expires_at: Option<DateTime<Utc>>,
    pub connection_error: Option<String>,
    pub audit_events: Vec<RedactedAuditDto>,
}

struct PendingApprovalSlot {
    authenticated_peer_key: [u8; 32],
    dto: PendingApprovalDto,
    tx: oneshot::Sender<OwnerDecision>,
}

struct PendingFingerprintSlot {
    dto: PendingFingerprintDto,
    tx: oneshot::Sender<(bool, bool)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationApprovalDto {
    pub id: Uuid,
    pub kind: String,
    pub details: serde_json::Value,
}
struct OperationSlot {
    session_id: Option<SessionId>,
    dto: OperationApprovalDto,
    tx: oneshot::Sender<ReadDecision>,
}

struct DesktopApprovalPrompt {
    plugins: crate::plugins::PluginManager,
    config: Arc<StateCell<DesktopConfig>>,
    incoming_peers: Arc<agentlink_session_core::IncomingPeerBook>,
    connection_error: Arc<StateCell<Option<String>>>,
    admission: Arc<agentlink_application::HostOperationGate>,
    slot: Arc<StateCell<Option<PendingApprovalSlot>>>,
    pairing: Arc<StateCell<Option<PendingPairingDto>>>,
    operation: Arc<StateCell<Option<OperationSlot>>>,
    active: Arc<StateCell<Option<DesktopSessionDto>>>,
    revoke: watch::Receiver<bool>,
    directory: Option<PathBuf>,
    registry: Option<Arc<ActionRegistry>>,
}
impl DesktopApprovalPrompt {
    async fn confirm_operation(&self, kind: &str, details: serde_json::Value) -> bool {
        matches!(self.ask_operation(kind, details).await, ReadDecision::Once)
    }
    async fn ask_operation(&self, kind: &str, details: serde_json::Value) -> ReadDecision {
        let (tx, rx) = oneshot::channel();
        let id = Uuid::new_v4();
        let session_id = self
            .active
            .lock()
            .ok()
            .and_then(|active| active.as_ref().map(|s| s.session_id));
        if let Ok(mut slot) = self.operation.lock() {
            if slot.as_ref().is_some_and(|p| !p.tx.is_closed())
                || *self.revoke.borrow()
                || self.admission.is_paused()
            {
                return ReadDecision::Deny;
            }
            *slot = Some(OperationSlot {
                session_id,
                dto: OperationApprovalDto {
                    id,
                    kind: kind.to_owned(),
                    details,
                },
                tx,
            });
        } else {
            return ReadDecision::Deny;
        }
        PromptWait::new(rx, self.operation.changes())
            .wait()
            .await
            .unwrap_or(ReadDecision::Deny)
    }
}
#[async_trait]
impl TaskApprover for DesktopApprovalPrompt {
    async fn approve_task(&self, action_name: &str, args: &[String], _high: bool) -> bool {
        let Some(registry) = &self.registry else {
            return false;
        };
        let Ok((def, argv)) = registry.resolve(action_name, args) else {
            return false;
        };
        self.confirm_operation("task", serde_json::json!({
            "action": def.name, "program": def.program, "args": argv, "directory": def.working_dir, "timeout_seconds": def.timeout_seconds
        })).await
    }
}

#[async_trait]
impl ApprovalPrompt for DesktopApprovalPrompt {
    fn current_device_alias(&self) -> Option<String> {
        self.config.lock().ok().map(|cfg| cfg.alias.clone())
    }
    fn operation_gate(&self) -> Option<&agentlink_application::HostOperationGate> {
        Some(self.admission.as_ref())
    }
    fn invitation_consumed(&self) {
        self.active.changes().mark(Section::Connection);
    }
    fn pairing_started(&self, pending: &PendingPairing) -> Result<(), DomainError> {
        // Check existing target-owned full static pin before showing a pairing
        // prompt; no identity change may be approved as a fresh handshake.
        self.incoming_peers
            .check(pending.peer_device_id, pending.peer_public_key)?;
        let mut slot = self
            .pairing
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "pairing state unavailable"))?;
        if *self.revoke.borrow() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "pairing cancelled",
            ));
        }
        *slot = Some(PendingPairingDto {
            route_id: pending.route_id,
            peer_device_id: pending.peer_device_id,
            peer_name: pending.peer_metadata.alias.clone(),
            peer_public_address: pending.peer_metadata.public_address,
            peer_fingerprint: pending.peer_fingerprint.clone(),
            local_fingerprint: pending.local_fingerprint.clone(),
            verification_code: pending.verification_code.expose().clone(),
            expires_at: pending.expires_at,
        });
        Ok(())
    }
    fn pairing_finished(&self, route_id: agentlink_domain::RouteId) {
        if let Ok(mut slot) = self.pairing.lock() {
            if slot
                .as_ref()
                .is_some_and(|pending| pending.route_id == route_id)
            {
                *slot = None;
            }
        }
    }

    async fn prompt_owner(&self, pending: &PendingApproval) -> OwnerDecision {
        let (tx, rx) = oneshot::channel();
        let known_peer = match self
            .incoming_peers
            .check(pending.peer_device_id, pending.peer_public_key)
        {
            Ok(known) => known,
            Err(error) => {
                if let Ok(mut slot) = self.connection_error.lock() {
                    *slot = Some(error.to_string());
                }
                return OwnerDecision::Deny {
                    reason: "设备身份验证失败，请在目标端核实原有绑定".to_owned(),
                };
            }
        };
        // Plugin inventory reads local files; keep them off the asynchronous
        // transport executor. Failed observation is not proof of availability.
        let plugin_blocks = {
            let plugins = self.plugins.clone();
            let requested = pending.requested_capabilities.clone();
            tokio::task::spawn_blocking(move || plugins.approval_blocks(&requested))
                .await
                .unwrap_or_else(|_| {
                    pending
                        .requested_capabilities
                        .iter()
                        .copied()
                        .filter(|cap| matches!(cap, Capability::Browser | Capability::Computer))
                        .map(|cap| (cap, "unavailable".to_owned()))
                        .collect()
                })
        };
        let dto = PendingApprovalDto {
            known_peer,
            session_id: pending.session_id,
            peer_device_id: pending.peer_device_id,
            peer_alias: pending.peer_alias.clone(),
            peer_public_address: pending.peer_public_address,
            peer_fingerprint: pending.peer_fingerprint.clone(),
            local_fingerprint: pending.local_fingerprint.clone(),
            verification_code: Some(pending.verification_code.expose().clone()),
            requested_capabilities: pending.requested_capabilities.clone(),
            plugin_blocks,
            requested_ttl_seconds: pending.requested_ttl_seconds,
            supports_connected_lifetime: pending.supports_connected_lifetime,
            data_destination: pending.data_destination.clone(),
            directory: self.directory.clone(),
        };
        if let Ok(mut guard) = self.slot.lock() {
            *guard = Some(PendingApprovalSlot {
                authenticated_peer_key: pending.peer_public_key,
                dto,
                tx,
            });
        } else {
            return OwnerDecision::Deny {
                reason: "approval slot lock poisoned".to_owned(),
            };
        }
        match PromptWait::new(rx, self.slot.changes()).wait().await {
            Ok(decision) => decision,
            Err(_) => OwnerDecision::Deny {
                reason: "approval request cancelled".to_owned(),
            },
        }
    }
    fn session_started(
        &self,
        pending: &PendingApproval,
        caps: &BTreeSet<Capability>,
        expires_at: DateTime<Utc>,
        command_policy_expires_at: Option<DateTime<Utc>>,
        until_disconnect: bool,
    ) {
        if let Ok(mut active) = self.active.lock() {
            if !*self.revoke.borrow() {
                *active = Some(DesktopSessionDto {
                    readiness: None,
                    host_peer_key: Some(pending.peer_public_key),
                    known_peer: self
                        .incoming_peers
                        .check(pending.peer_device_id, pending.peer_public_key)
                        == Ok(true),
                    session_id: pending.session_id,
                    peer_device_id: pending.peer_device_id,
                    peer_public_address: pending.peer_public_address,
                    peer_alias: pending.peer_alias.clone(),
                    peer_os: None,
                    peer_arch: None,
                    state: SessionState::Active,
                    capabilities: caps.clone(),
                    connected_at: Utc::now(),
                    expires_at,
                    role: "host".to_owned(),
                    new_operations_paused: false,
                    command_preauthorized: command_policy_expires_at.is_some(),
                    command_policy_expires_at,
                    until_disconnect,
                    rpc_queue: None,
                });
            }
        }
    }
    fn session_commands_authorized(&self, id: SessionId) {
        if let Ok(mut active) = self.active.lock() {
            if let Some(s) = active
                .as_mut()
                .filter(|s| s.session_id == id && s.role == "host")
            {
                s.command_preauthorized = true;
            }
        }
    }
    fn connection_proved(&self, id: SessionId, live_until: DateTime<Utc>) {
        if let Ok(mut slot) = self.active.lock() {
            if let Some(s) = slot
                .as_mut()
                .filter(|s| s.session_id == id && s.until_disconnect && s.role == "host")
            {
                s.expires_at = live_until;
            }
        }
    }
    async fn approve_browser_scope(
        &self,
        p: &agentlink_application::browser::PendingBrowserNavigation,
    ) -> bool {
        let details = serde_json::json!({"peer":p.peer,"session":p.session,"request_id":p.request_id,"url":p.request.url,"operation":"批准本次协助的网页范围","phase":"scope","scope":"仅当前协助会话、所示网址的同源范围。允许在独立临时浏览器中读取、填写普通文本、点击和同源导航，可能产生真实业务副作用。不接管个人标签或凭据；暂停、关闭浏览器或断开后重新批准。"});
        self.confirm_operation("browser", details).await
    }
    async fn approve_browser_read(
        &self,
        p: &agentlink_application::browser::PendingBrowserNavigation,
        preview: Option<&str>,
    ) -> bool {
        let operation = if preview.is_some() {
            "分享这段网页摘录"
        } else {
            "只读访问这个网址"
        };
        let mut details = serde_json::json!({"peer":p.peer,"session":p.session,"request_id":p.request_id,"url":p.request.url,"operation":operation,"scope":"仅获取所示地址的静态正文（HTTPS 或本机回环 HTTP），不携带登录凭据，不执行脚本，不跟随跳转。"});
        // Render the exact approved search text locally, in addition to its encoded
        // wire URL. Never include the address, text, or excerpt in audit metadata.
        if let Some(search) = reqwest::Url::parse(&p.request.url)
            .ok()
            .and_then(|url| url.query_pairs().next().map(|(_, v)| v.into_owned()))
        {
            details["text"] = serde_json::Value::String(search);
        }
        if let Some(text) = preview {
            details["untrusted_document_text"] = serde_json::Value::String(text.to_owned());
        }
        self.confirm_operation("browser", details).await
    }
    async fn approve_live_browser(
        &self,
        p: &agentlink_application::browser::PendingLiveBrowser,
    ) -> bool {
        let phase = if p.preview.is_some() {
            "disclose"
        } else {
            "operate"
        };
        let details = serde_json::json!({"peer":p.peer,"session":p.session,"request_id":p.request_id,"operation":p.operation,"phase":phase,"url":p.url,"control_label":p.control_label,"untrusted_document_text":p.preview,"controls":p.controls,"scope":"独立临时浏览器、明确批准的同源范围。网页可运行自身 JavaScript，同源请求（含 POST 等）可能产生真实业务副作用；原生浏览器沙箱与代理不是操作系统级网络隔离。不接管个人标签或凭据，不允许任意脚本。批准仅限当前操作；后续网页变化需重新识别。" });
        self.confirm_operation("browser", details).await
    }
    async fn approve_network(
        &self,
        pending: &agentlink_application::network_tunnel::PendingNetworkApproval,
    ) -> bool {
        let eligible = || {
            !*self.revoke.borrow()
                && !self.admission.is_paused()
                && self.active.lock().is_ok_and(|v| {
                    v.as_ref().is_some_and(|s| {
                        s.role == "host"
                            && s.state == SessionState::Active
                            && !s.new_operations_paused
                            && s.session_id == pending.session_id
                            && s.peer_device_id == pending.peer_device_id
                            && (s.capabilities.contains(&Capability::NetworkForward)
                                || pending.scoped_review)
                    })
                })
        };
        if !eligible() {
            return false;
        }
        self.confirm_operation("network_forward",serde_json::json!({"peer":pending.peer_device_id,"session":pending.session_id,"mode":pending.mode,"targets":pending.targets})).await && eligible()
    }
    async fn approve_browser_check(
        &self,
        p: &agentlink_application::browser::PendingBrowserCheck,
    ) -> bool {
        self.confirm_operation("browser", serde_json::json!({"peer":p.peer,"session":p.session,"request_id":p.request_id,"operation":"浏览器工具自检","scope":"仅在本机临时测试页读取控件、填写随机测试值、点击并核对结果。不会打开外部网站或读取个人浏览器。"})).await
    }
    async fn approve_workflow(
        &self,
        pending: &agentlink_application::workflow::PendingWorkflowApproval,
    ) -> bool {
        self.confirm_operation("workflow", serde_json::json!(pending))
            .await
    }
    async fn approve_environment(
        &self,
        pending: &agentlink_application::diagnostics::PendingEnvironmentApproval,
    ) -> bool {
        self.confirm_operation("environment", serde_json::json!(pending))
            .await
    }
    async fn approve_task_history(&self, pending: &PendingTaskHistory) -> bool {
        self.confirm_operation("task_history",serde_json::json!({"task_id":pending.task_id,"original_session_id":pending.original_session_id,"action_name":pending.action_name,"state":pending.state,"peer":pending.peer_device_id,"fingerprint":pending.peer_fingerprint,"scope":"read_only_status_and_redacted_logs_current_session"})).await
    }

    async fn approve_computer_operation(
        &self,
        pending: &agentlink_application::computer::PendingComputerOperation,
    ) -> bool {
        if !self
            .active
            .lock()
            .is_ok_and(|s| s.as_ref().is_some_and(|s| s.session_id == pending.session))
        {
            return false;
        }
        self.confirm_operation("computer", serde_json::json!(pending))
            .await
    }

    async fn approve_terminal(
        &self,
        pending: &agentlink_application::terminal::PendingTerminalApproval,
    ) -> bool {
        self.confirm_operation("terminal_open", serde_json::json!(pending))
            .await
    }
    async fn workspace_decision(
        &self,
        pending: &agentlink_application::workspace_explore::PendingWorkspaceRead<'_>,
    ) -> ReadDecision {
        self.ask_operation("workspace_read", serde_json::json!(pending))
            .await
    }
    async fn approve_change_context(
        &self,
        pending: &agentlink_application::change_workspace::PendingChangeContext,
    ) -> bool {
        self.confirm_operation("change_context", serde_json::json!(pending))
            .await
    }
    async fn approve_reviewed_change(
        &self,
        pending: &agentlink_application::change_workspace::PendingChangeApproval,
    ) -> bool {
        self.confirm_operation("change_review", serde_json::json!(pending))
            .await
    }
    async fn approve_resumable_read(&self, pending: &PendingResumableRead) -> bool {
        self.confirm_operation("file_pull_resume", serde_json::json!({"peer":pending.peer,"session":pending.session,"root":pending.root_id,"entry_kind":if pending.root_id==agentlink_protocol::DIRECTORY_TRANSFER_ROOT{"directory"}else{"file"},"project_directory":self.directory,"path":pending.path,"checkpoint":pending.checkpoint,"resuming":pending.resuming,"scope":"read_only_exact_version; receiver may retain downloaded bytes"})).await
    }

    async fn approve_resumable_write(&self, pending: &PendingResumableWrite) -> bool {
        self.confirm_operation("file_resume",serde_json::json!({"peer":pending.peer,"session":pending.session,"root":pending.root_id,"entry_kind":if pending.root_id==agentlink_protocol::DIRECTORY_TRANSFER_ROOT{"directory"}else{"file"},"project_directory":self.directory,"transfer_id":pending.transfer_id,"preview":pending.preview,"confirmed_offset":pending.confirmed_offset,"prefix_sha256":pending.prefix_sha256,"resuming":pending.resuming,"retention":"retain_staging_on_network_interruption_or_pause; reapprove_before_resume"})).await
    }

    async fn approve_file_write(
        &self,
        peer: DeviceId,
        session: SessionId,
        root: &str,
        preview: &OverwritePreview,
    ) -> bool {
        self.confirm_operation("file_write", serde_json::json!({"peer": peer, "session": session, "root": root, "project_directory": self.directory, "preview": preview})).await
    }
}

struct DesktopFingerprintVerifier {
    // The user-entered label was independently resolved to this exact UUID
    // before the claim; retain for an older relay that omits mapping metadata.
    resolved_address: Option<(DeviceId, u32)>,
    slot: Arc<StateCell<Option<PendingFingerprintSlot>>>,
    remember: Option<Arc<AtomicBool>>,
    revoke: watch::Receiver<bool>,
}

#[derive(Default)]
struct FingerprintDisplay<'a> {
    code: Option<&'a str>,
    expires_at: Option<DateTime<Utc>>,
    alias: Option<String>,
    metadata: PairingPeerMetadata,
}

impl DesktopFingerprintVerifier {
    async fn verify(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
        display: FingerprintDisplay<'_>,
    ) -> bool {
        let FingerprintDisplay {
            code,
            expires_at,
            alias,
            mut metadata,
        } = display;
        if metadata.public_address.is_none() {
            metadata.public_address = self
                .resolved_address
                .filter(|(id, _)| *id == peer_device_id)
                .map(|(_, address)| address);
        }
        let (tx, rx) = oneshot::channel();
        let dto = PendingFingerprintDto {
            id: Uuid::new_v4(),
            peer_device_id,
            peer_fingerprint: peer_fingerprint.to_owned(),
            local_fingerprint: local_fingerprint.to_owned(),
            already_pinned,
            verification_code: code.map(str::to_owned),
            verification_expires_at: expires_at,
            remember_supported: self.remember.is_some(),
            peer_alias: alias,
            peer_name: metadata.alias,
            peer_public_address: metadata.public_address,
        };
        if expires_at.is_some_and(|deadline| deadline <= Utc::now()) {
            return false;
        }
        if let Ok(mut guard) = self.slot.lock() {
            if *self.revoke.borrow() {
                return false;
            }
            *guard = Some(PendingFingerprintSlot { dto, tx });
        } else {
            return false;
        }
        let (confirmed, remember) = PromptWait::new(rx, self.slot.changes())
            .wait()
            .await
            .unwrap_or((false, false));
        let confirmed = confirmed
            && !*self.revoke.borrow()
            && !expires_at.is_some_and(|deadline| deadline <= Utc::now());
        if let Some(choice) = &self.remember {
            choice.store(confirmed && remember, Ordering::Release);
        }
        confirmed
    }
}

#[async_trait]
impl FingerprintVerifier for DesktopFingerprintVerifier {
    async fn verify_authenticated_peer(
        &self,
        _device: DeviceId,
        _fingerprint: &str,
        _already_pinned: bool,
        _metadata: &PairingPeerMetadata,
    ) -> bool {
        // Called only after the application verifies OPAQUE and the exact Noise key.
        !*self.revoke.borrow()
    }
    async fn verify_peer(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
    ) -> bool {
        self.verify(
            peer_device_id,
            peer_fingerprint,
            local_fingerprint,
            already_pinned,
            FingerprintDisplay::default(),
        )
        .await
    }
    async fn verify_peer_with_code(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
        code: Option<&str>,
        expires_at_ms: Option<i64>,
    ) -> bool {
        self.verify_peer_with_metadata(
            peer_device_id,
            peer_fingerprint,
            local_fingerprint,
            already_pinned,
            code,
            expires_at_ms,
            &PairingPeerMetadata::default(),
        )
        .await
    }
    async fn verify_peer_with_metadata(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
        code: Option<&str>,
        expires_at_ms: Option<i64>,
        metadata: &PairingPeerMetadata,
    ) -> bool {
        self.verify(
            peer_device_id,
            peer_fingerprint,
            local_fingerprint,
            already_pinned,
            FingerprintDisplay {
                code,
                expires_at: expires_at_ms.and_then(DateTime::<Utc>::from_timestamp_millis),
                alias: None,
                metadata: metadata.clone(),
            },
        )
        .await
    }
}

fn task_state_label(state: TaskState) -> String {
    match state {
        TaskState::Pending | TaskState::Accepted | TaskState::AwaitingApproval => {
            "awaiting_approval"
        }
        TaskState::Running => "running",
        TaskState::Cancelling => "cancelling",
        TaskState::Succeeded => "succeeded",
        TaskState::Failed | TaskState::Denied | TaskState::Expired => "failed",
        TaskState::Cancelled => "cancelled",
        TaskState::Unknown => "unknown",
    }
    .to_owned()
}

fn load_config(
    data_dir: &Path,
    owner_user: &str,
    strict: bool,
) -> Result<(DesktopConfig, bool), DomainError> {
    let path = data_dir.join(CONFIG_FILE_NAME);
    if !strict {
        let value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<DesktopConfig>(&raw).ok());
        return Ok((
            value.unwrap_or_else(|| DesktopConfig::default_for_user(owner_user)),
            false,
        ));
    }
    let invalid = || {
        DomainError::new(
            ErrorCode::StateUnknown,
            "本机配置不可核实；未修改数据或创建设备身份",
        )
    };
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 1024 * 1024 {
                return Err(invalid());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.mode() & 0o022 != 0 || meta.nlink() != 1 {
                    return Err(invalid());
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(invalid());
                }
            }
            let raw = std::fs::read_to_string(&path).map_err(|_| invalid())?;
            let cfg = serde_json::from_str::<DesktopConfig>(&raw).map_err(|_| invalid())?;
            Ok((cfg, true))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if std::fs::read_dir(data_dir)
                .map_err(|_| invalid())?
                .next()
                .transpose()
                .map_err(|_| invalid())?
                .is_some()
            {
                return Err(invalid());
            }
            Ok((DesktopConfig::default_for_user(owner_user), false))
        }
        Err(_) => Err(invalid()),
    }
}

fn save_config_atomic(data_dir: &Path, cfg: &DesktopConfig) -> Result<(), DomainError> {
    std::fs::create_dir_all(data_dir).map_err(|_| {
        DomainError::new(
            ErrorCode::InternalError,
            "failed to create desktop config directory",
        )
    })?;
    let target = data_dir.join(CONFIG_FILE_NAME);
    let tmp = data_dir.join(format!("{CONFIG_FILE_NAME}.tmp"));
    let json = serde_json::to_vec_pretty(cfg).map_err(|_| {
        DomainError::new(
            ErrorCode::InternalError,
            "failed to serialize desktop config",
        )
    })?;
    std::fs::write(&tmp, json).map_err(|_| {
        DomainError::new(
            ErrorCode::InternalError,
            "failed to write temp desktop config",
        )
    })?;
    std::fs::rename(&tmp, &target).map_err(|_| {
        let _ = std::fs::remove_file(&tmp);
        DomainError::new(ErrorCode::InternalError, "failed to commit desktop config")
    })?;
    Ok(())
}

fn validate_relay_url(url: &str) -> Result<String, DomainError> {
    let trimmed = url.trim().trim_end_matches('/').to_owned();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(DomainError::invalid_argument(
            "relay URL must start with https:// or http://",
        ));
    }
    Ok(trimmed)
}

/// 桌面端单一权威状态容器（与真实 Tauri 2 IPC 命令直接绑定）。
pub struct DesktopAppCore {
    guard: SameUserIpcGuard,
    data_dir: PathBuf,
    sharing_paths: resources::SharingPaths,
    #[cfg(debug_assertions)]
    fixture_actions: AtomicBool,
    pub(crate) plugins: crate::plugins::PluginManager,
    identity: DeviceIdentity,
    config: Arc<StateCell<DesktopConfig>>,
    incoming_peers: Arc<agentlink_session_core::IncomingPeerBook>,
    favorite_cache: Mutex<device_profile::FavoriteCache>,
    favorite_session_code: Arc<Mutex<Option<favorites::FavoriteSessionCode>>>,
    relay_status: Arc<StateCell<String>>,
    audit: Arc<PersistentAuditSink>,
    peer_registry: Arc<PeerRegistry>,
    active_session: Arc<StateCell<Option<DesktopSessionDto>>>,
    active_controller: Arc<ControllerRegistry>,
    shared_daemon: agentlink_session_core::shared_daemon::SharedDaemonClient,
    shared_connect_attempt: Arc<StateCell<Option<RequestId>>>,
    host_invite_epoch: std::sync::atomic::AtomicU64,
    remembered_change: tokio::sync::Mutex<()>,
    remembered_listening: Arc<AtomicBool>,
    live_invite: Arc<host_invites::InviteSlot>,
    remembered_vault: Arc<dyn remembered::SavedStore>,
    preferred_shared_session: Arc<StateCell<Option<SessionId>>>,
    shared_stop_target: Arc<StateCell<Option<SessionId>>>,
    shared_daemon_spawn_allowed: bool,
    #[cfg(debug_assertions)]
    shared_fixture_identity: bool,
    host_revoke_tx: Arc<StateCell<Option<watch::Sender<bool>>>>,
    updating: AtomicBool,
    host_admission: Arc<agentlink_application::HostOperationGate>,
    pending_approval: Arc<StateCell<Option<PendingApprovalSlot>>>,
    pending_fingerprint: Arc<StateCell<Option<PendingFingerprintSlot>>>,
    pending_pairing: Arc<StateCell<Option<PendingPairingDto>>>,
    tasks: Arc<StateCell<Vec<DesktopTaskDto>>>,
    state_journal: Mutex<crate::state_delta::StateJournal>,
    state_changes: StateChanges,
    transfers: Arc<StateCell<Vec<DesktopTransferDto>>>,
    owner_transfer_controls: agentlink_application::OwnerTransferControls,
    pending_operation: Arc<StateCell<Option<OperationSlot>>>,
    connection_error: Arc<StateCell<Option<String>>>,
}

pub use agentlink_session_core::daemon::{
    ChangeDaemonOperation as DesktopChangeOperation,
    TerminalDaemonOperation as DesktopTerminalOperation,
};
mod workspace;
pub use workspace::WorkspaceTarget;

pub(crate) struct UpdatePermit<'a> {
    core: &'a DesktopAppCore,
    restart_pending: bool,
}
impl UpdatePermit<'_> {
    pub(crate) fn recheck(&self) -> Result<(), DomainError> {
        self.core.update_network_allowed()?;
        if self.core.shared_daemon.endpoint_present()? {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "本机共享核心正在运行，请退出后再升级",
            ));
        }
        Ok(())
    }
    pub(crate) async fn prepare_idle_core(&self) -> Result<(), DomainError> {
        self.core.shared_daemon.shutdown_idle_for_update().await?;
        self.recheck()
    }
    pub(crate) fn restart_pending(mut self) {
        self.restart_pending = true;
    }
}
impl Drop for UpdatePermit<'_> {
    fn drop(&mut self) {
        if !self.restart_pending {
            self.core.updating.store(false, Ordering::Release);
        }
    }
}

impl DesktopAppCore {
    pub(crate) fn update_network_allowed(&self) -> Result<(), DomainError> {
        let policy = self.current_config()?.network_policy;
        ensure_network_allowed(policy)?;
        if policy == NetworkPolicy::RelayOnly {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "仅中继策略下禁止访问独立升级服务",
            ));
        }
        Ok(())
    }

    pub(crate) fn begin_update(&self) -> Result<UpdatePermit<'_>, DomainError> {
        self.update_network_allowed()?;
        // The same lock used by every desktop host/direct/shared connect
        // prevents a new connection from racing past installation admission.
        let busy = self.host_revoke_tx.lock().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "connection lock unavailable")
        })?;
        if busy.is_some()
            || self
                .active_session
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "session lock unavailable"))?
                .is_some()
            || self.active_controller.current_single()?.is_some()
            || self.updating.swap(true, Ordering::AcqRel)
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "请结束所有协助并退出本机共享核心后再升级；不会强制中断会话",
            ));
        }
        Ok(UpdatePermit {
            core: self,
            restart_pending: false,
        })
    }

    /// 生产入口：普通配置仍在桌面目录，私密凭据统一加密 SQLite 自动解锁。
    pub fn new(guard: SameUserIpcGuard) -> Result<Self, DomainError> {
        let paths = agentlink_identity::local_paths::discover()?.prepare()?;
        let data_dir = paths.desktop_dir.clone();
        let data_root = data_dir
            .parent()
            .ok_or_else(|| DomainError::invalid_argument("invalid desktop data root"))?;
        // Private new root/child. Never chmod an unverified directory in place.
        if !data_root.exists() {
            agentlink_storage::ensure_private_directory(data_root)?;
        }
        agentlink_storage::ensure_private_directory(&data_dir)?;
        let store = SqliteCredentialStore::new(agentlink_identity::DESKTOP_VAULT_SERVICE_ID);
        let sharing = resources::SharingPaths::production(&data_dir, &paths);
        Self::with_store_and_sharing(guard, data_dir, &store, sharing, true)
            .map(|core| Self::production_resources(core, paths))
    }

    fn production_resources(
        mut core: Self,
        paths: agentlink_identity::local_paths::LocalPaths,
    ) -> Self {
        core.shared_daemon_spawn_allowed = true;
        core.shared_daemon =
            agentlink_session_core::shared_daemon::SharedDaemonClient::at(paths.socket_path);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            core.plugins = crate::plugins::PluginManager::new(Some(paths.plugin_dir));
        }
        core
    }

    /// 可注入存储与数据目录的构造器（供隔离测试与开发配置档使用）。
    pub fn with_store_and_dir(
        guard: SameUserIpcGuard,
        data_dir: PathBuf,
        credential_store: &dyn CredentialStore,
    ) -> Result<Self, DomainError> {
        std::fs::create_dir_all(&data_dir).map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "failed to create desktop data directory",
            )
        })?;
        let sharing = resources::SharingPaths::isolated(&data_dir);
        Self::with_store_and_sharing(guard, data_dir, credential_store, sharing, false)
    }

    fn with_store_and_sharing(
        guard: SameUserIpcGuard,
        data_dir: PathBuf,
        credential_store: &dyn CredentialStore,
        sharing: resources::SharingPaths,
        strict: bool,
    ) -> Result<Self, DomainError> {
        std::fs::create_dir_all(&data_dir).map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "failed to create desktop data directory",
            )
        })?;
        let (config, existing) = load_config(&data_dir, guard.owner_user(), strict)?;
        let identity = if existing {
            credential_store
                .load_identity(&config.profile)?
                .ok_or_else(|| {
                    DomainError::new(
                        ErrorCode::Unauthenticated,
                        "原设备身份未找到；不会自动生成替代身份",
                    )
                })?
        } else {
            credential_store.load_or_create(&config.profile)?
        };
        let core = Self::with_config_and_identity(guard, data_dir, config, identity, sharing)?;
        core.initialize_sharing()?;
        Ok(core)
    }

    fn with_config_and_identity(
        guard: SameUserIpcGuard,
        data_dir: PathBuf,
        config: DesktopConfig,
        identity: DeviceIdentity,
        sharing_paths: resources::SharingPaths,
    ) -> Result<Self, DomainError> {
        let fixture_daemon = agentlink_session_core::shared_daemon::SharedDaemonClient::at(
            data_dir.join("isolated-ipc/core.sock"),
        );
        let incoming_peers = Arc::new(agentlink_session_core::IncomingPeerBook::open(
            &data_dir,
            identity.device_id,
        )?);
        let state_changes = StateChanges::default();
        let audit = Arc::new(
            PersistentAuditSink::open(&data_dir).with_state_changes(state_changes.clone()),
        );
        let _ = audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "desktop.start".to_owned(),
            decision: "ready".to_owned(),
            result: "ok".to_owned(),
            at: Utc::now(),
        });
        let initial_status = if config.network_policy == NetworkPolicy::Offline {
            "offline".to_owned()
        } else {
            "disconnected".to_owned()
        };
        Ok(Self {
            guard,
            plugins: crate::plugins::PluginManager::new(
                data_dir.is_absolute().then(|| data_dir.join("plugins")),
            ),
            data_dir,
            sharing_paths,
            #[cfg(debug_assertions)]
            fixture_actions: AtomicBool::new(false),
            identity,
            config: Arc::new(StateCell::new(
                config,
                state_changes.clone(),
                Section::Settings,
            )),
            incoming_peers,
            favorite_cache: Mutex::default(),
            favorite_session_code: Arc::new(Mutex::new(None)),
            relay_status: Arc::new(StateCell::new(
                initial_status,
                state_changes.clone(),
                Section::Connection,
            )),
            audit,
            peer_registry: Arc::new(PeerRegistry::new()),
            active_session: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            active_controller: Arc::new(ControllerRegistry::new(1)),
            shared_daemon: fixture_daemon,
            shared_connect_attempt: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            host_invite_epoch: Default::default(),
            remembered_change: tokio::sync::Mutex::new(()),
            remembered_listening: Arc::new(AtomicBool::new(false)),
            live_invite: Arc::new(host_invites::InviteSlot::new(state_changes.clone())),
            remembered_vault: Arc::new(SqliteCredentialStore::new(
                "devbridge-remembered-assistance-v1",
            )),
            preferred_shared_session: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            shared_stop_target: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            shared_daemon_spawn_allowed: false,
            #[cfg(debug_assertions)]
            shared_fixture_identity: false,
            host_revoke_tx: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            updating: AtomicBool::new(false),
            host_admission: Arc::new(agentlink_application::HostOperationGate::default()),
            pending_approval: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            pending_fingerprint: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            pending_pairing: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            tasks: Arc::new(StateCell::new(
                Vec::new(),
                state_changes.clone(),
                Section::Tasks,
            )),
            state_journal: Mutex::new(crate::state_delta::StateJournal::default()),
            state_changes: state_changes.clone(),
            transfers: Arc::new(StateCell::new(
                Vec::new(),
                state_changes.clone(),
                Section::Transfers,
            )),
            owner_transfer_controls: agentlink_application::OwnerTransferControls::default(),
            pending_operation: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
            connection_error: Arc::new(StateCell::new(
                None,
                state_changes.clone(),
                Section::Connection,
            )),
        })
    }

    #[cfg(debug_assertions)]
    pub fn with_shared_daemon_fixture(
        mut self,
        client: agentlink_session_core::shared_daemon::SharedDaemonClient,
    ) -> Self {
        self.shared_daemon = client;
        self.shared_fixture_identity = true;
        self
    }
    pub fn shared_daemon(
        &self,
        caller_user: &str,
    ) -> Result<&agentlink_session_core::shared_daemon::SharedDaemonClient, DomainError> {
        self.guard.verify_caller(caller_user)?;
        Ok(&self.shared_daemon)
    }

    pub fn shared_network_daemon(
        &self,
        caller: &str,
    ) -> Result<&agentlink_session_core::shared_daemon::SharedDaemonClient, DomainError> {
        self.guard.verify_caller(caller)?;
        ensure_network_allowed(self.current_config()?.network_policy)?;
        Ok(&self.shared_daemon)
    }

    #[must_use]
    pub fn owner_user(&self) -> &str {
        self.guard.owner_user()
    }

    pub(crate) fn current_config(&self) -> Result<DesktopConfig, DomainError> {
        self.config
            .lock()
            .map(|g| g.clone())
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "config lock poisoned"))
    }

    /// Public short ID is obtained from the configured relay, never derived
    /// by truncating or replacing the immutable device UUID.
    pub async fn public_device_address(&self, caller: &str) -> Result<Option<u32>, DomainError> {
        self.guard.verify_caller(caller)?;
        let cfg = self.current_config()?;
        ensure_network_allowed(cfg.network_policy)?;
        let result = agentlink_transport::RelayHttpClient::new(&cfg.relay_url)?
            .public_device_address(self.identity.device_id)
            .await?;
        let latest = self.current_config()?;
        if latest.relay_url != cfg.relay_url || latest.network_policy != cfg.network_policy {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "中继地址已变化，请重新获取设备 ID",
            ));
        }
        Ok(result)
    }
    pub async fn resolve_device_address(
        &self,
        caller: &str,
        address: &str,
    ) -> Result<DeviceId, DomainError> {
        self.guard.verify_caller(caller)?;
        let cfg = self.current_config()?;
        ensure_network_allowed(cfg.network_policy)?;
        let result = agentlink_transport::RelayHttpClient::new(&cfg.relay_url)?
            .resolve_device_address(address)
            .await?;
        let latest = self.current_config()?;
        if latest.relay_url != cfg.relay_url || latest.network_policy != cfg.network_policy {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "中继地址已变化，请重新连接",
            ));
        }
        Ok(result)
    }

    pub async fn check_relay_health(&self, caller_user: &str) -> Result<String, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let cfg = self.current_config()?;
        let report = run_doctor(Some(&cfg.relay_url), cfg.network_policy).await;
        let next_status = if self.current_config()?.network_policy == NetworkPolicy::Offline {
            "offline"
        } else if report.ready() {
            "connected"
        } else if report.protocol_status == "legacy_unverified" {
            "unverified"
        } else {
            "disconnected"
        }
        .to_owned();
        if let Ok(mut status) = self.relay_status.lock() {
            *status = next_status.clone();
        }
        let _ = self.audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "relay.health_check".to_owned(),
            decision: next_status.clone(),
            result: report.recommended_mode,
            at: Utc::now(),
        });
        Ok(next_status)
    }

    /// Local owner explicitly chooses a public STUN endpoint, or clears the override.
    /// Only future P2P connections and owner diagnostics consult this setting.
    fn turn_account(&self, endpoint: &agentlink_transport::relay_client::TurnEndpoint) -> String {
        format!("turn-v1:{}:{endpoint}", self.identity.device_id)
    }
    pub(crate) async fn load_turn_config(
        &self,
        cfg: &DesktopConfig,
    ) -> Result<Option<agentlink_transport::relay_client::TurnConfig>, DomainError> {
        let Some(endpoint) = cfg
            .turn_endpoint
            .as_ref()
            .filter(|_| cfg.network_policy.allows_p2p_direct())
        else {
            return Ok(None);
        };
        let account = self.turn_account(endpoint);
        let raw = self
            .vault(move |store| store.load_secret(&account))
            .await?
            .ok_or_else(|| DomainError::new(ErrorCode::Unauthenticated, "请重新设置 TURN 凭据"))?;
        let config: agentlink_transport::relay_client::TurnConfig =
            serde_json::from_str(raw.expose())
                .map_err(|_| DomainError::new(ErrorCode::Unauthenticated, "TURN 凭据无效"))?;
        config.validate()?;
        if config.endpoint() != endpoint {
            return Err(DomainError::new(
                ErrorCode::Unauthenticated,
                "TURN 凭据与地址不匹配",
            ));
        }
        Ok(Some(config))
    }

    /// Save only the public address in preferences. Secrets stay in the native vault.
    pub async fn update_turn_endpoint(
        &self,
        caller: &str,
        endpoint: String,
        username: String,
        password: String,
    ) -> Result<String, DomainError> {
        self.guard.verify_caller(caller)?;
        let _change = self.remembered_change.lock().await;
        let prior = self.current_config()?.turn_endpoint;
        let next = if endpoint.trim().is_empty() {
            None
        } else {
            let value =
                agentlink_transport::relay_client::TurnConfig::new(&endpoint, username, password)?;
            let address = value.endpoint().clone();
            let account = self.turn_account(&address);
            let raw = serde_json::to_string(&value)
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "无法保存 TURN 凭据"))?;
            self.vault(move |store| store.save_secret(&account, &raw))
                .await?;
            Some(address)
        };
        {
            let mut guard = self
                .config
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "config lock poisoned"))?;
            let mut cfg = guard.clone();
            cfg.turn_endpoint = next.clone();
            save_config_atomic(&self.data_dir, &cfg)?;
            *guard = cfg;
        }
        if let Some(old) = prior.filter(|v| Some(v) != next.as_ref()) {
            let account = self.turn_account(&old);
            self.vault(move |store| store.forget_secret(&account))
                .await?;
        }
        Ok(next.map(|a| a.uri()).unwrap_or_default())
    }

    pub fn update_stun_endpoint(
        &self,
        caller_user: &str,
        value: String,
    ) -> Result<String, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let endpoint = agentlink_transport::relay_client::parse_stun_endpoint(&value)?;
        let mut guard = self
            .config
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "config lock poisoned"))?;
        let mut next = guard.clone();
        next.stun_endpoint = endpoint.clone();
        save_config_atomic(&self.data_dir, &next)?;
        *guard = next;
        Ok(endpoint.map(|addr| addr.to_string()).unwrap_or_default())
    }

    pub fn update_relay_url(
        &self,
        caller_user: &str,
        relay_url: String,
    ) -> Result<String, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let validated = validate_relay_url(&relay_url)?;
        let snapshot = {
            let mut guard = self
                .config
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "config lock poisoned"))?;
            let mut next = guard.clone();
            if next.relay_url != validated {
                next.long_invite_device = None;
            }
            next.relay_url = validated.clone();
            save_config_atomic(&self.data_dir, &next)?;
            *guard = next;
            guard.clone()
        };
        if let Ok(mut status) = self.relay_status.lock() {
            *status = if snapshot.network_policy == NetworkPolicy::Offline {
                "offline".to_owned()
            } else {
                "disconnected".to_owned()
            };
        }
        let _ = self.audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "relay.update_url".to_owned(),
            decision: "applied".to_owned(),
            result: "ok".to_owned(),
            at: Utc::now(),
        });
        Ok(validated)
    }

    fn controller(&self, caller: &str) -> Result<Arc<ControllerSession>, DomainError> {
        self.guard.verify_caller(caller)?;
        self.active_controller.current_single()?.ok_or_else(|| {
            DomainError::new(ErrorCode::SessionRevoked, "no active controller session")
        })
    }

    /// Select once before any asynchronous work. A stale direct view can
    /// never silently route to a newly connected device.
    fn controller_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
    ) -> Result<Arc<ControllerSession>, DomainError> {
        let controller = self.controller(caller)?;
        if expected.is_some_and(|id| id != controller.session_id) {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "selected controller session changed",
            ));
        }
        ensure_network_allowed(self.current_config()?.network_policy)?;
        Ok(controller)
    }

    pub async fn remote_info(&self, caller: &str) -> Result<serde_json::Value, DomainError> {
        let info = self.controller(caller)?.query_info().await?;
        serde_json::to_value(info)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot encode info"))
    }
    pub async fn remote_actions(&self, caller: &str) -> Result<serde_json::Value, DomainError> {
        let data = self.controller(caller)?.list_actions().await?;
        serde_json::to_value(data)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot encode actions"))
    }
}

#[cfg(test)]
mod online_update_gate_tests {
    use super::*;

    #[tokio::test]
    async fn unavailable_plugins_cannot_be_granted_even_by_forged_approval(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::TempDir::new()?;
        let core = DesktopAppCore::with_store_and_dir(
            SameUserIpcGuard::with_owner("fixture"),
            dir.path().join("desktop"),
            &agentlink_identity::MemoryCredentialStore::new(),
        )?;
        let session_id = SessionId::new();
        let requested = BTreeSet::from([
            Capability::FileRead,
            Capability::Browser,
            Capability::Computer,
        ]);
        let (tx, rx) = oneshot::channel();
        *core.pending_approval.lock().map_err(|_| "fixture lock")? = Some(PendingApprovalSlot {
            authenticated_peer_key: [7; 32],
            dto: PendingApprovalDto {
                known_peer: false,
                session_id,
                peer_device_id: DeviceId::new(),
                peer_alias: "fixture".into(),
                peer_public_address: None,
                peer_fingerprint: "fixture".into(),
                local_fingerprint: "fixture".into(),
                verification_code: None,
                requested_capabilities: requested.clone(),
                plugin_blocks: BTreeMap::new(),
                requested_ttl_seconds: 600,
                supports_connected_lifetime: false,
                data_destination: "fixture".into(),
                directory: None,
            },
            tx,
        });
        // Even a fabricated stale snapshot showing both ready must fail.
        for cap in [Capability::Browser, Capability::Computer] {
            let error = core
                .approve_incoming_session(
                    "fixture",
                    session_id,
                    true,
                    BTreeSet::from([Capability::FileRead, cap]),
                )
                .err()
                .ok_or("plugin grant unexpectedly succeeded")?;
            assert_eq!(error.code(), ErrorCode::CapabilityUnavailable);
        }
        let pending = core
            .get_app_state("fixture")?
            .pending_approval
            .ok_or("lost approval")?;
        assert_eq!(pending.plugin_blocks.len(), 2);
        assert!(pending.plugin_blocks.contains_key(&Capability::Browser));
        assert!(pending.plugin_blocks.contains_key(&Capability::Computer));
        core.approve_incoming_session(
            "fixture",
            session_id,
            true,
            BTreeSet::from([Capability::FileRead]),
        )?;
        match rx.await? {
            OwnerDecision::ApproveWithOptions {
                granted_capabilities,
                ..
            } => assert_eq!(granted_capabilities, BTreeSet::from([Capability::FileRead])),
            _ => return Err("unexpected approval decision".into()),
        }
        Ok(())
    }

    #[tokio::test]
    async fn expired_pairing_confirmation_cannot_approve_or_remember(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::TempDir::new()?;
        let core = DesktopAppCore::with_store_and_dir(
            SameUserIpcGuard::with_owner("fixture"),
            dir.path().join("desktop"),
            &agentlink_identity::MemoryCredentialStore::new(),
        )?;
        let id = Uuid::new_v4();
        let (tx, rx) = oneshot::channel();
        *core
            .pending_fingerprint
            .lock()
            .map_err(|_| "fixture lock")? = Some(PendingFingerprintSlot {
            dto: PendingFingerprintDto {
                id,
                peer_device_id: DeviceId::new(),
                peer_fingerprint: "peer-fixture".into(),
                local_fingerprint: "local-fixture".into(),
                already_pinned: false,
                verification_code: Some("1ABC-DEFG-HJKMN".into()),
                verification_expires_at: Some(Utc::now() - chrono::Duration::milliseconds(1)),
                remember_supported: true,
                peer_alias: None,
                peer_name: None,
                peer_public_address: None,
            },
            tx,
        });
        assert!(core
            .confirm_peer_fingerprint_with_remember("fixture", id, true, true)
            .is_err());
        assert_eq!(rx.await?, (false, false));
        assert!(core.get_app_state("fixture")?.pending_fingerprint.is_none());
        assert!(core
            .confirm_peer_fingerprint_with_remember("fixture", id, true, true)
            .is_err());
        Ok(())
    }

    #[test]
    fn upgrade_blocks_new_connections_and_never_interrupts_an_active_one(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::TempDir::new()?;
        let mut core = DesktopAppCore::with_store_and_dir(
            SameUserIpcGuard::with_owner("fixture"),
            dir.path().join("desktop"),
            &agentlink_identity::MemoryCredentialStore::new(),
        )?;
        core.shared_daemon = agentlink_session_core::shared_daemon::SharedDaemonClient::at(
            dir.path().join("private.sock"),
        );
        core.update_network_policy("fixture", NetworkPolicy::Offline)?;
        assert!(core.begin_update().is_err());
        core.update_network_policy("fixture", NetworkPolicy::Auto)?;
        let (tx, _) = watch::channel(false);
        core.reserve_connection(tx)?;
        assert!(core.begin_update().is_err());
        core.finish_connection();
        let permit = core.begin_update()?;
        let (tx, _) = watch::channel(false);
        assert!(core.reserve_connection(tx).is_err());
        assert!(core.begin_update().is_err());
        drop(permit);
        let (tx, _) = watch::channel(false);
        core.reserve_connection(tx)?;
        core.finish_connection();
        Ok(())
    }
}
