// Native-adapter composition; included at crate root to retain the public API.
mod auto_transfer;
pub mod change_workspace;
mod controller_files;
mod owner_transfer_tasks;
mod transfer_control;
pub use auto_transfer::{auto_push_journal, PreparedAutoPush};
pub use owner_transfer_tasks::{OwnerTransferDirection, OwnerTransferTask};
pub use transfer_control::{
    OwnerTransferControls, OwnerTransferDescriptor, OwnerTransferLease, TransferControl,
    TransferControlReceipt, TransferStopIntent,
};
mod controller_registry;
mod file_io;
mod file_window;
mod file_window_memory;
mod rpc_queue;
pub mod transfer_memory_metrics;
pub mod workspace_explore;
pub use rpc_queue::RpcQueueSnapshot;
mod connection_watch;
mod controller_session;
pub use controller_registry::ControllerRegistry;
pub use controller_session::{ControllerStateSubscription, SessionEnd, SessionEndReason};
mod controller_tasks;
pub use controller_tasks::TaskSubmissionReceipt;
mod host_files;
mod host_rpc;
mod host_session;
mod session_confirmation;
pub use session_confirmation::CONNECTION_SETUP_TIMEOUT;
mod incoming_history;
mod pairing_auth;
pub use pairing_auth::{PairingCredentials, PairingKind};
mod pairing_metadata;
pub use pairing_metadata::PairingPeerMetadata;
mod host_tasks;
pub use host_session::{prepare_host_invite, serve_host_session, serve_host_session_with_services};
pub mod browser;
pub mod computer;
pub mod diagnostics;
mod direct_file_burst;
mod direct_file_lane;
mod local_resources;
mod local_transfers;
pub mod network_tunnel;
mod p2p_file_lane;
mod public_file_lane;
pub mod terminal;
pub use local_transfers::{discard_local_transfer, local_transfer_receipts, LocalTransferReceipt};
mod pull;
mod resumable_pull;
pub use agentlink_files::OverwritePreview;
pub use agentlink_runtime::ActionRegistry;
pub use local_resources::{
    load_local_host_resources, validate_local_host_resources, LocalHostResources,
};
pub use resumable_pull::{
    discard_local_pull, local_pull_receipts, PreparedAutoPull, ResumablePull,
};
pub mod task_service;
#[cfg(test)]
mod test_support;

pub mod workflow_runner;
pub mod workflow_store;

pub use task_service::TaskOrchestrator;

use agentlink_domain::{
    intersect_capabilities, Capability, DeviceId, DomainError, ErrorCode, MessageId, Redacted,
    RequestId, RouteId, SessionId,
};
use agentlink_files::{FileScope, TransferManager, TransferOffer};
use agentlink_identity::{
    AuditEvent, AuditSink, Clock, DeviceIdentity, LocalSessionAuthority, NoiseChannel,
    NoiseInitiator, NoiseResponder, PeerRegistry,
};
use agentlink_protocol::{
    ActionListRequestBody, ActionListResponseBody, ActionSummary, ApprovalDecision, Envelope,
    ErrorBody, FileEntryDto, FileListRequestBody, FileListResponseBody, FilePullOpenedBody,
    FilePullRequestBody, InfoRequestBody, InfoResponseBody, InnerMessage, MessageBody,
    SessionDecisionBody, SessionRequestBody, SessionRevokeBody, TaskAcceptedBody, TaskCancelBody,
    TaskHistoryByRequestBody, TaskHistoryGrantBody, TaskHistoryRequestBody, TaskLogsRequestBody,
    TaskLogsResponseBody, TaskStatusBody, TaskStatusRequestBody, TaskSubmitBody,
    TransferChunkAckBody, TransferChunkBody, TransferCommitAckBody, TransferCommitBody,
    TransferOfferAckBody, TransferOfferBody, TransferResumeAckBody, TransferSuspendAckBody,
    TransferSuspendBody, PROTOCOL_VERSION_V1,
};
use async_trait::async_trait;
use base64::Engine;
use chrono::{Duration, Utc};
use sha2::{Digest, Sha256};
use std::path::Path;

/// 单帧远程文件分块大小：32 KiB 原始字节（Base64 编码后约 43 KiB，安全落入 Noise XX 单帧 65503 字节上限）。
pub const REMOTE_FILE_CHUNK_BYTES: usize = 32 * 1024;
/// Push chunk frames carry an ID, offset and bytes, never a user path.
/// 44 KiB raw -> 60,076 Base64 bytes plus bounded fixed fields; existing
/// receivers support up to 256 KiB and Noise still enforces its frame ceiling.
const REMOTE_PUSH_CHUNK_BYTES: usize = 44 * 1024;
use agentlink_runtime::ExecutionConfig;
use agentlink_storage::{RegistrationOutcome, TaskBinding, TransferGrant, TransferGrantState};
use agentlink_transport::{
    connect_with_policy, NetworkPolicy, RelayHttpClient, Transport, TransportMode,
    TransportPreference,
};
use rand::Rng;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::watch;

/// Generate a six-digit password for an owner-local OPAQUE enrollment.
#[must_use]
pub fn generate_invite_code() -> Redacted<String> {
    Redacted::new(format!(
        "{:06}",
        rand::rngs::OsRng.gen_range(0..1_000_000u32)
    ))
}

/// A local-only observation of the completed Noise handshake, before the
/// controller sends its session request. This conveys no grant.
#[derive(Clone)]
pub struct PendingPairing {
    pub route_id: RouteId,
    pub peer_device_id: DeviceId,
    pub peer_metadata: PairingPeerMetadata,
    pub peer_public_key: [u8; 32],
    pub peer_fingerprint: String,
    pub local_fingerprint: String,
    pub verification_code: Redacted<String>,
    pub expires_at: chrono::DateTime<Utc>,
}

/// 目标端本地审批提示信息（展示给目标端用户确认）。
#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub session_id: SessionId,
    pub peer_device_id: DeviceId,
    pub peer_alias: String,
    pub peer_public_address: Option<u32>,
    /// Authenticated Noise identity, never supplied by the requester UI.
    pub peer_public_key: [u8; 32],
    pub peer_fingerprint: String,
    pub local_fingerprint: String,
    pub verification_code: Redacted<String>,
    /// Resolved from the target transfer manager, never from a remote request.
    pub local_write_root: Option<std::path::PathBuf>,
    pub requested_capabilities: BTreeSet<Capability>,
    pub requested_ttl_seconds: u64,
    pub supports_connected_lifetime: bool,
    pub data_destination: String,
}

/// A local owner's affirmative choices, never wire input. Omitted policies retain
/// individual consent; this value cannot authorize a capability by itself.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalApprovalOptions {
    pub command_preauthorized: bool,
    pub until_disconnect: bool,
    pub new_files_preauthorized: bool,
    /// Explicit target-owner consent to ordinary operations using only the selected
    /// capabilities in this approved session. Never supplied by the peer.
    pub session_operations_preauthorized: bool,
}

#[derive(Debug, Clone)]
pub enum OwnerDecision {
    ApproveWithOptions {
        granted_capabilities: BTreeSet<Capability>,
        options: LocalApprovalOptions,
    },
    Approve {
        granted_capabilities: BTreeSet<Capability>,
    },
    /// Target-local, explicit blanket approval of direct command execution for
    /// this grant only. Never derived from an invitation or controller message.
    ApproveCommands {
        granted_capabilities: BTreeSet<Capability>,
    },
    ApproveUntilDisconnect {
        granted_capabilities: BTreeSet<Capability>,
        command_preauthorized: bool,
    },
    Deny {
        reason: String,
    },
}

impl OwnerDecision {
    fn local_options(&self) -> LocalApprovalOptions {
        match self {
            Self::ApproveWithOptions { options, .. } => *options,
            Self::ApproveCommands { .. } => LocalApprovalOptions {
                command_preauthorized: true,
                ..Default::default()
            },
            Self::ApproveUntilDisconnect {
                command_preauthorized,
                ..
            } => LocalApprovalOptions {
                command_preauthorized: *command_preauthorized,
                until_disconnect: true,
                ..Default::default()
            },
            Self::Approve { .. } | Self::Deny { .. } => LocalApprovalOptions::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingTaskHistory {
    pub task_id: agentlink_domain::TaskId,
    pub original_session_id: SessionId,
    pub action_name: String,
    pub state: agentlink_domain::TaskState,
    pub peer_device_id: DeviceId,
    pub peer_fingerprint: String,
}

#[derive(Debug, Clone)]
pub struct PendingResumableWrite {
    pub peer: DeviceId,
    pub session: SessionId,
    pub root_id: String,
    pub transfer_id: RequestId,
    pub preview: OverwritePreview,
    pub confirmed_offset: u64,
    pub prefix_sha256: String,
    pub resuming: bool,
}

#[derive(Debug, Clone)]
pub struct PendingResumableRead {
    pub peer: DeviceId,
    pub session: SessionId,
    pub root_id: String,
    pub path: String,
    pub checkpoint: agentlink_protocol::FilePullCheckpointBody,
    pub resuming: bool,
}

/// 目标端本地审批端口：必须由目标端本机用户做出决策，禁止主控参数替代。
#[async_trait]
pub trait ApprovalPrompt: Send + Sync {
    async fn prompt_owner(&self, pending: &PendingApproval) -> OwnerDecision;

    /// Synchronous non-grant display lifecycle. Implementations must not wait
    /// for owner input here: the initiator still has to send SessionRequest.
    fn pairing_started(&self, _pending: &PendingPairing) -> Result<(), DomainError> {
        Ok(())
    }
    fn pairing_finished(&self, _route_id: RouteId) {}
    /// The registered route is spent before decoding the first handshake.
    fn invitation_consumed(&self) {}

    /// Host UI may supply a real local gate. CLI hosts default to unpaused.
    fn operation_gate(&self) -> Option<&HostOperationGate> {
        None
    }

    /// Optional current local display name for a newly approved connection.
    /// A desktop listener can outlive name edits; fetch the name at grant time,
    /// independently of the fixed invitation, key and authorization scope.
    /// CLI hosts retain their original configured name by default.
    fn current_device_alias(&self) -> Option<String> {
        None
    }

    /// Only emitted after the encrypted grant and an authenticated peer confirmation.
    fn session_started(
        &self,
        _pending: &PendingApproval,
        _capabilities: &BTreeSet<Capability>,
        _expires_at: chrono::DateTime<Utc>,
        _command_policy_expires_at: Option<chrono::DateTime<Utc>>,
        _until_disconnect: bool,
    ) {
    }

    /// A connected command policy follows the live grant, not a static TTL.
    fn session_commands_authorized(&self, _session: SessionId) {}

    fn connection_proved(&self, _session: SessionId, _live_until: chrono::DateTime<Utc>) {}

    async fn approve_workflow(&self, _pending: &workflow::PendingWorkflowApproval) -> bool {
        false
    }

    async fn approve_environment(
        &self,
        _pending: &diagnostics::PendingEnvironmentApproval,
    ) -> bool {
        false
    }

    async fn approve_task_history(&self, _pending: &PendingTaskHistory) -> bool {
        false
    }

    /// Legacy/static browser navigation requires local approval. An authorized
    /// owner factory may operate within its current exact-origin selection.
    /// New owner-reviewed website origin, never inferred from plugin enable.
    async fn approve_browser_scope(&self, _pending: &browser::PendingBrowserNavigation) -> bool { false }

    async fn approve_browser_navigation(
        &self,
        _pending: &browser::PendingBrowserNavigation,
    ) -> bool {
        false
    }

    async fn approve_browser_read(
        &self,
        _pending: &browser::PendingBrowserNavigation,
        _exact_preview: Option<&str>,
    ) -> bool {
        false
    }

    async fn approve_browser_check(&self, _pending: &browser::PendingBrowserCheck) -> bool {
        false
    }

    async fn approve_live_browser(&self, _pending: &browser::PendingLiveBrowser) -> bool {
        false
    }

    /// Legacy native window actions require a separate owner decision. An owner
    /// factory with a current exact-window lease may use the selected session grant.
    async fn approve_computer_operation(
        &self,
        _pending: &computer::PendingComputerOperation,
    ) -> bool {
        false
    }

    async fn approve_network(&self, _pending: &network_tunnel::PendingNetworkApproval) -> bool {
        false
    }

    async fn approve_terminal(&self, _pending: &terminal::PendingTerminalApproval) -> bool {
        false
    }

    async fn workspace_decision(
        &self,
        pending: &workspace_explore::PendingWorkspaceRead<'_>,
    ) -> workspace_explore::ReadDecision {
        use workspace_explore::ReadDecision;
        if self.approve_workspace_read(pending).await {
            ReadDecision::Once
        } else {
            ReadDecision::Deny
        }
    }

    async fn approve_workspace_read(
        &self,
        _pending: &workspace_explore::PendingWorkspaceRead<'_>,
    ) -> bool {
        false
    }

    async fn approve_change_context(
        &self,
        _pending: &change_workspace::PendingChangeContext,
    ) -> bool {
        false
    }

    async fn approve_reviewed_change(
        &self,
        _pending: &change_workspace::PendingChangeApproval,
    ) -> bool {
        false
    }
    async fn approve_resumable_read(&self, _pending: &PendingResumableRead) -> bool {
        false
    }

    async fn approve_resumable_write(&self, _pending: &PendingResumableWrite) -> bool {
        false
    }

    /// Distinct, exact local approval of an individual file content and destination.
    async fn approve_file_write(
        &self,
        _peer: DeviceId,
        _session: SessionId,
        _root: &str,
        _preview: &OverwritePreview,
    ) -> bool {
        false
    }
}

/// 主控端首次配对指纹核验端口（P0-07）：在 Noise XX 握手完成后、发送 SessionRequest 或固定公钥前调用。
#[async_trait]
pub trait FingerprintVerifier: Send + Sync {
    /// Check any locally configured peer policy after the code authenticated this exact Noise channel.
    /// This is not a user prompt. Adapters without support fail closed.
    async fn verify_authenticated_peer(
        &self,
        _device: DeviceId,
        _fingerprint: &str,
        _already_pinned: bool,
        _metadata: &PairingPeerMetadata,
    ) -> bool {
        false
    }

    async fn verify_peer(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
    ) -> bool;

    /// Backward-compatible local adapter hook. Older CLI/UI clients still
    /// perform bilateral independent fingerprint verification.
    async fn verify_peer_with_code(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
        _verification_code: Option<&str>,
        _expires_at_ms: Option<i64>,
    ) -> bool {
        self.verify_peer(
            peer_device_id,
            peer_fingerprint,
            local_fingerprint,
            already_pinned,
        )
        .await
    }

    /// New local adapter hook; old clients retain the exact verification rule.
    #[allow(clippy::too_many_arguments)]
    async fn verify_peer_with_metadata(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
        verification_code: Option<&str>,
        expires_at_ms: Option<i64>,
        _metadata: &PairingPeerMetadata,
    ) -> bool {
        self.verify_peer_with_code(
            peer_device_id,
            peer_fingerprint,
            local_fingerprint,
            already_pinned,
            verification_code,
            expires_at_ms,
        )
        .await
    }
}

/// 目标端单任务本地审批端口：预定义动作每次执行前由目标端确认。
#[async_trait]
pub trait TaskApprover: Send + Sync {
    async fn approve_task(
        &self,
        action_name: &str,
        args: &[String],
        is_high_privilege: bool,
    ) -> bool;
}

/// 目标端宿主可挂载的业务服务集合（任务编排器、审批器、受限文件作用域与流式传输管理器）。
#[derive(Default, Clone)]
pub struct HostServices {
    pub pairing_auth: Option<Arc<PairingCredentials>>,
    /// Ephemeral relay-issued role credential, carried from this exact invitation.
    pub network_lane_credential: Option<agentlink_transport::network_lane::NetworkLaneCredential>,
    /// Relay route reserved during the handshake. Local code credentials have not been consumed.
    pub invitation_claimed: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Authenticated requester validated before target consent; temporary code is spent.
    pub invitation_used: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub task_orchestrator: Option<Arc<TaskOrchestrator>>,
    pub task_approver: Option<Arc<dyn TaskApprover>>,
    pub file_scope: Option<Arc<FileScope>>,
    pub transfer_manager: Option<Arc<TransferManager>>,
    pub transfer_journal: Option<Arc<agentlink_storage::TargetStore>>,
    pub change_workspaces: Option<Arc<change_workspace::ChangeWorkspaceManager>>,
    /// Only a target-local exact-window provider may be mounted.
    pub computer: Option<Arc<dyn computer::ScopedComputerProvider>>,
    /// Dynamically validates the local owner selection; never acquired before session authorization.
    pub computer_owner_factory: Option<Arc<dyn computer::OwnerComputerDriverFactory>>,
    pub terminal_config: Option<agentlink_runtime::TerminalConfig>,
    pub terminal_audit: Option<Arc<agentlink_storage::TargetStore>>,
    /// Local adapter with verified, pre-network exact-origin containment only.
    pub browser: Option<Arc<dyn browser::ScopedBrowserNavigator>>,
    /// Current enabled, owner-selected managed browser driver; None keeps legacy explicit reviews.
    pub browser_owner_factory: Option<Arc<dyn browser::OwnerBrowserDriverFactory>>,
    /// Target-local transient selection for this host; never profile/history discovery.
    pub browser_selection:
        Option<tokio::sync::watch::Sender<Option<agentlink_protocol::BrowserNavigationRequest>>>,
}

/// 检查并拦截离线策略（P0-05）：必须在任何中继 HTTP 请求或连接建立之前调用。
pub fn ensure_network_allowed(policy: NetworkPolicy) -> Result<(), DomainError> {
    if policy == NetworkPolicy::Offline {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "network policy is offline; outbound network access is blocked",
        ));
    }
    Ok(())
}

/// Transfer observation describes protocol receipts only. Bytes alone never imply a committed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferPhase {
    Preparing,
    AwaitingApproval,
    Streaming,
    Verifying,
    Verified,
    Suspended,
    Paused,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDataPath {
    Relay,
    LanDirect,
    P2pDirect,
    TurnRelay,
    PublicTcpDirect,
    RoutedPrivateTcpDirect,
    Mixed,
}
impl TransferDataPath {
    fn record(current: &mut Option<Self>, direct: Option<agentlink_transport::DirectFileKind>) {
        let path = match direct {
            None => Self::Relay,
            Some(agentlink_transport::DirectFileKind::Lan) => Self::LanDirect,
            Some(agentlink_transport::DirectFileKind::P2p) => Self::P2pDirect,
            Some(agentlink_transport::DirectFileKind::TurnRelay) => Self::TurnRelay,
            Some(agentlink_transport::DirectFileKind::PublicTcp) => Self::PublicTcpDirect,
            Some(agentlink_transport::DirectFileKind::RoutedPrivateTcp) => {
                Self::RoutedPrivateTcpDirect
            }
        };
        *current = Some(match *current {
            None => path,
            Some(previous) if previous == path => path,
            _ => Self::Mixed,
        });
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TransferProgress {
    pub phase: TransferPhase,
    pub transferred_bytes: u64,
    /// Bytes admitted by the local transport send path (may still be queued).
    /// NOT proof of remote receipt or persistence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_path: Option<TransferDataPath>,
    pub total_bytes: Option<u64>,
}
impl TransferProgress {
    #[must_use]
    pub fn new(phase: TransferPhase, transferred_bytes: u64, total_bytes: Option<u64>) -> Self {
        Self {
            phase,
            transferred_bytes,
            sent_bytes: None,
            data_path: None,
            total_bytes,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ResumablePush {
    pub transfer_id: RequestId,
    pub resume: bool,
    /// Absolute confirmed byte offset at which to request durable suspension.
    pub pause_after_bytes: Option<u64>,
}

/// 主控端已建立的加密会话句柄。
pub struct ControllerSession {
    inner: Arc<ControllerConnection>,
}
impl std::ops::Deref for ControllerSession {
    type Target = ControllerConnection;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
#[doc(hidden)]
pub struct ControllerConnection {
    paged_file_list: bool,
    directory_transfers_v1: bool,
    pub session_id: SessionId,
    pub route_id: RouteId,
    pub target_device_id: DeviceId,
    pub target_fingerprint: String,
    pub target_alias: Option<String>,
    /// Relay-resolved public device address, display only; UUID remains the identity.
    pub target_public_address: Option<u32>,
    pub target_os: Option<String>,
    pub target_arch: Option<String>,
    pub connected_at: chrono::DateTime<Utc>,
    pub transport_mode: TransportMode,
    pub fallback_reason: Option<String>,
    pub direct_file_negotiation: Option<DirectNegotiationSummary>,
    pub granted_capabilities: BTreeSet<Capability>,
    pub until_disconnect: bool,
    live_until: watch::Sender<chrono::DateTime<Utc>>,
    peer_admission: host_admission::PeerAdmission,
    transport_loss: Option<watch::Receiver<bool>>,
    transport: Arc<dyn Transport>,
    noise: Arc<NoiseChannel>,
    inbox: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<InnerMessage>>,
    end_reason: std::sync::OnceLock<controller_session::CloseCause>,
    seq: AtomicU64,
    rpc_gate: tokio::sync::Mutex<()>,
    normal_operation_gate: tokio::sync::Mutex<()>,
    rpc_stats: rpc_queue::RpcQueueStats,
    closing: watch::Sender<bool>,
    network_registry: network_tunnel::NetworkRegistry,
    network_context: Option<network_tunnel::NetworkContext>,
}

/// Initial file-lane negotiation evidence, not proof that a later file still
/// uses a direct lane. Live transfer receipts report the actual current path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DirectNegotiationSummary {
    pub stages: Vec<agentlink_transport::DirectFileKind>,
    pub initial_path: Option<agentlink_transport::DirectFileKind>,
    pub budget_exhausted: bool,
    pub elapsed_ms: u64,
}

/// Dropping a side-effecting or approval RPC before its correlated receipt
/// leaves the Noise stream untrustworthy: do not let another caller consume a
/// late receipt. The target's independently approved outcome is not guessed.
struct PendingReceipt<'a> {
    closing: &'a watch::Sender<bool>,
    complete: bool,
}
impl<'a> PendingReceipt<'a> {
    fn new(closing: &'a watch::Sender<bool>) -> Self {
        Self {
            closing,
            complete: false,
        }
    }
    fn confirm(&mut self) {
        self.complete = true;
    }
}
impl Drop for PendingReceipt<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.closing.send_replace(true);
        }
    }
}

fn root_digest(scope: &FileScope) -> String {
    hex::encode(Sha256::digest(
        scope.canonical_root().as_os_str().as_encoded_bytes(),
    ))
}

/// 目标端等待邀请与服务会话的核心逻辑。
#[derive(Clone)]
pub struct HostSessionConfig {
    pub relay_url: String,
    pub stun_endpoint: Option<agentlink_transport::relay_client::StunEndpoint>,
    pub turn_config: Option<agentlink_transport::relay_client::TurnConfig>,
    pub policy: NetworkPolicy,
    pub preference: TransportPreference,
    pub device_alias: String,
    pub allowed_capabilities: BTreeSet<Capability>,
    pub invite_ttl_seconds: Option<i64>,
}

/// 目标端已发布的邀请上下文。
pub struct PreparedHostInvite {
    pub pairing_auth: Arc<PairingCredentials>,
    pub mailbox: agentlink_transport::MailboxCredential,
    pub network_lane_credential: Option<agentlink_transport::network_lane::NetworkLaneCredential>,
    pub target_device_id: DeviceId,
    pub route_id: RouteId,
    pub invite_code: Redacted<String>,
    pub local_fingerprint: String,
}

#[allow(clippy::too_many_arguments)]
async fn send_error(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route_id: RouteId,
    session_id: SessionId,
    request_id: RequestId,
    seq: u64,
    err: &DomainError,
) {
    send_error_with_admission(
        transport, noise, route_id, session_id, request_id, seq, err, None,
    )
    .await;
}
#[allow(clippy::too_many_arguments)]
async fn send_error_with_admission(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route_id: RouteId,
    session_id: SessionId,
    request_id: RequestId,
    seq: u64,
    err: &DomainError,
    target_paused: Option<bool>,
) {
    let err_msg = InnerMessage {
        session_id,
        request_id,
        seq,
        deadline: Utc::now() + Duration::seconds(30),
        body: MessageBody::Error(ErrorBody {
            target_paused,
            code: err.code(),
            retryable: err.retryable(),
            request_id,
            message: err.message().to_owned(),
        }),
    };
    let _ = send_encrypted(transport, noise, route_id, &err_msg).await;
}

fn wrap_envelope(route_id: RouteId, bytes: &[u8]) -> Envelope {
    Envelope {
        v: PROTOCOL_VERSION_V1,
        route_id,
        message_id: MessageId::new(),
        expires_at: Utc::now() + Duration::seconds(60),
        payload: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}

fn decode_payload(env: &Envelope) -> Result<Vec<u8>, DomainError> {
    env.validate(Utc::now())?;
    base64::engine::general_purpose::STANDARD
        .decode(&env.payload)
        .map_err(|_| DomainError::new(ErrorCode::ProtocolViolation, "invalid base64 payload"))
}

async fn wait_for_revoke(rx: &mut tokio::sync::watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn recv_next_cancellable(
    transport: &dyn Transport,
    revoke_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<Option<Envelope>, DomainError> {
    if *revoke_rx.borrow() {
        return Ok(None);
    }
    tokio::select! {
        res = recv_next(transport) => Ok(Some(res?)),
        _ = wait_for_revoke(revoke_rx) => Ok(None),
    }
}

async fn recv_encrypted_cancellable(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    revoke_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<Option<InnerMessage>, DomainError> {
    if *revoke_rx.borrow() {
        return Ok(None);
    }
    tokio::select! {
        res = recv_encrypted(transport, noise) => Ok(Some(res?)),
        _ = wait_for_revoke(revoke_rx) => Ok(None),
    }
}

async fn recv_next(transport: &dyn Transport) -> Result<Envelope, DomainError> {
    let env = transport
        .recv()
        .await?
        .ok_or_else(|| DomainError::new(ErrorCode::NetworkFailure, "peer closed connection"))?;
    let _ = transport.ack(env.message_id).await;
    Ok(env)
}

async fn send_encrypted(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route_id: RouteId,
    msg: &InnerMessage,
) -> Result<(), DomainError> {
    let plaintext = msg.encode()?;
    incoming_history::reply(msg);
    let ciphertext = noise.encrypt(&plaintext)?;
    transport.send(wrap_envelope(route_id, &ciphertext)).await
}

/// Substitute an operation-scoped receipt only for an *unsent* response.
/// Never send a second frame after a transport/nonce failure.
async fn send_rpc_reply(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route_id: RouteId,
    msg: &InnerMessage,
) -> Result<(), DomainError> {
    let encoded = match msg.encode() {
        // MessageTooLarge is an explicit pre-nonce guard in Noise::encrypt.
        Ok(plain) => match noise.encrypt(&plain) {
            Err(err) if err.code() != ErrorCode::MessageTooLarge => return Err(err),
            result => result,
        },
        Err(err) => Err(err),
    };
    let cipher = match encoded {
        Ok(cipher) => {
            incoming_history::reply(msg);
            cipher
        }
        Err(err) => {
            let too_large = err.code() == ErrorCode::MessageTooLarge;
            let error = InnerMessage {
                session_id: msg.session_id,
                request_id: msg.request_id,
                seq: msg.seq,
                deadline: Utc::now() + Duration::seconds(30),
                body: MessageBody::Error(ErrorBody {
                    target_paused: None,
                    code: if too_large {
                        ErrorCode::MessageTooLarge
                    } else {
                        ErrorCode::InternalError
                    },
                    retryable: false,
                    request_id: msg.request_id,
                    message: if too_large {
                        "response exceeds frame budget; inspect operation state before retrying"
                    } else {
                        "response could not be encoded; inspect operation state before retrying"
                    }
                    .into(),
                }),
            };
            noise.encrypt(&error.encode()?)?
        }
    };
    transport.send(wrap_envelope(route_id, &cipher)).await
}

fn file_part(msg: &InnerMessage) -> Option<agentlink_transport::FileBurstPart> {
    let (remaining, upload) = match &msg.body {
        MessageBody::TransferChunk(chunk) => {
            let window = chunk.window.as_ref()?;
            (
                window.count.checked_sub(window.index)?.checked_sub(1)?,
                Some(chunk.transfer_id),
            )
        }
        MessageBody::FilePullResponse(chunk) => (chunk.window_remaining?, None),
        _ => return None,
    };
    Some(agentlink_transport::FileBurstPart {
        session: msg.session_id,
        request: msg.request_id,
        seq: msg.seq,
        remaining,
        upload,
    })
}

/// Sends an explicitly negotiated file frame. Reports encrypted payload
/// bytes (including outer base64), not TCP/TLS or relay metadata overhead.
async fn send_encrypted_file(
    transport: &dyn Transport,
    noise: &NoiseChannel,
    route_id: RouteId,
    msg: InnerMessage,
    compact: bool,
) -> Result<agentlink_transport::FileSendReport, DomainError> {
    let part = file_part(&msg);
    incoming_history::reply(&msg);
    let plaintext = if compact {
        msg.into_compact_file()?
    } else {
        msg.encode()?
    };
    let ciphertext = noise.encrypt(&plaintext)?;
    let envelope = wrap_envelope(route_id, &ciphertext);
    transport.send_file_part(envelope, part).await
}

async fn recv_encrypted(
    transport: &dyn Transport,
    noise: &NoiseChannel,
) -> Result<InnerMessage, DomainError> {
    let env = recv_next(transport).await?;
    let ciphertext = decode_payload(&env)?;
    let plaintext = noise.decrypt(&ciphertext)?;
    let message = InnerMessage::decode_and_validate(&plaintext, Utc::now())?;
    let is_file = matches!(
        &message.body,
        MessageBody::TransferChunk(_) | MessageBody::FilePullResponse(_)
    );
    if transport.is_direct_file_frame(env.message_id) {
        if !is_file {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "non-file message on direct file lane",
            ));
        }
        transport.validate_file_part(env.message_id, file_part(&message))?;
    } else if is_file {
        transport.note_relay_file_frame(file_part(&message).map_or(0, |part| part.remaining))?;
    }
    Ok(message)
}
