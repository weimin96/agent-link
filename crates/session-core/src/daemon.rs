//! 本地同用户会话持有守护进程（Unix Domain Socket / Windows 加密本地 IPC）。
//! 使 CLI 每次单次调用（connect / session / info / action / task / file / disconnect）共享同一持久加密会话。

#[cfg(any(unix, windows))]
mod dispatch_devices;
#[cfg(any(unix, windows))]
mod dispatch_files;
#[cfg(any(unix, windows))]
mod dispatch_tasks;
#[cfg(any(unix, windows))]
mod dispatch_workspaces;
mod environment_baseline;
#[cfg(any(unix, windows))]
mod network_start;
pub use environment_baseline::EnvironmentBaselineOperation;

#[cfg(any(unix, windows))]
use crate::connect_attempts::ConnectAttempts;
#[cfg(any(unix, windows))]
use crate::controller_history::{ActionReceiptDraft, HistoryPayload, HistoryStore};
#[cfg(any(unix, windows))]
use crate::daemon_task_index::{DaemonTaskReceipt, TaskIndex};
#[cfg(any(unix, windows))]
use crate::daemon_transfer_index::TransferIndex;
#[cfg(any(unix, windows))]
use crate::device_book::DeviceBook;
#[cfg(any(unix, windows))]
use crate::events::{ChangeKind, EventJournal};
#[cfg(any(unix, windows))]
use crate::ipc::{
    read_frame, write_frame, IpcReader, IpcWriter, REQUEST_TIMEOUT, RESPONSE_TIMEOUT,
};
#[cfg(unix)]
use crate::ipc_unix;
#[cfg(windows)]
use crate::ipc_windows;
#[cfg(any(unix, windows))]
use agentlink_application::{ControllerRegistry, ControllerSession, TaskSubmissionReceipt};
use agentlink_application::{FingerprintVerifier, PairingPeerMetadata};
use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, RequestId, SessionId, TaskId,
};
#[cfg(all(any(unix, windows), any(debug_assertions, feature = "test-fixtures")))]
use agentlink_identity::MemoryCredentialStore;
#[cfg(any(unix, windows))]
use agentlink_identity::{CredentialStore, DeviceIdentity, PeerRegistry, SqliteCredentialStore};
use agentlink_protocol::InfoResponseBody;
#[cfg(any(unix, windows))]
use agentlink_transport::TransportMode;
use agentlink_transport::{NetworkPolicy, TransportPreference};
#[cfg(any(unix, windows))]
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
#[cfg(any(unix, windows))]
use std::{sync::Arc, time::Duration};
#[cfg(any(unix, windows))]
use tokio::{
    sync::{Mutex, Notify},
    task::JoinSet,
};
#[cfg(any(unix, windows))]
const MAX_CLIENTS: usize = 32;
#[cfg(any(unix, windows))]
const MAX_SESSIONS: usize = 64;

#[must_use]
pub fn default_socket_path() -> PathBuf {
    // An infallible compatibility API returns no usable endpoint on a profile
    // conflict. Actual startup/IPC validation reports the checked error.
    agentlink_identity::local_paths::discover()
        .map(|p| p.socket_path)
        .unwrap_or_default()
}

pub fn pull_journal_path(socket_path: &Path) -> PathBuf {
    socket_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("controller-pulls.sqlite")
}

mod summary;
pub use summary::{inspection_tools_by_grant, SessionSummary};

/// Exactly which local credential is allowed to establish this session.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConnectCredential {
    Cli,
    Desktop { device_id: DeviceId },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DaemonRequest {
    Network {
        session_id: SessionId,
        operation: crate::network::NetworkOperation,
    },
    EnvironmentBaseline {
        operation: EnvironmentBaselineOperation,
    },
    Ping,
    // A separate wire operation prevents an older daemon ignoring the target field.
    #[serde(rename = "connect_to_device")]
    Connect {
        target_device_id: DeviceId,
        #[serde(default)]
        connect_request_id: Option<RequestId>,
        relay_url: String,
        #[serde(default)]
        stun_endpoint: Option<agentlink_transport::relay_client::StunEndpoint>,
        #[serde(default)]
        turn_config: Option<agentlink_transport::relay_client::TurnConfig>,
        policy: NetworkPolicy,
        preference: TransportPreference,
        alias: String,
        profile: String,
        credential: ConnectCredential,
        ephemeral_test: bool,
        invite_code: String,
        requested_capabilities: BTreeSet<Capability>,
    },
    CancelConnect {
        request_id: RequestId,
    },
    SessionList,
    McpCheck {
        client: McpClient,
        tool_count: u16,
    },
    McpLastCheck,
    WatchChanges {
        cursor: Option<crate::events::EventCursor>,
        wait_ms: u64,
    },
    SessionShow {
        session_id: SessionId,
    },
    PeerConnectivity {
        session_id: SessionId,
    },
    Info {
        session_id: SessionId,
    },
    CompareEnvironment {
        session_id: SessionId,
        request: agentlink_protocol::EnvironmentRequest,
        local_project: Option<PathBuf>,
    },
    ActionList {
        session_id: SessionId,
    },
    ActionRun {
        session_id: SessionId,
        request_id: RequestId,
        action_name: String,
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workflow: Option<agentlink_protocol::WorkflowStepContext>,
    },
    ReviewWorkflow {
        session_id: SessionId,
        plan: agentlink_protocol::WorkflowPlan,
    },
    TaskHistoryByRequest {
        session_id: SessionId,
        original_request_id: RequestId,
    },
    TaskHistory {
        session_id: SessionId,
        task_id: TaskId,
    },
    TaskList {
        session_id: SessionId,
    },
    TaskStatus {
        session_id: SessionId,
        task_id: TaskId,
    },
    TaskLogs {
        session_id: SessionId,
        task_id: TaskId,
        offset: u64,
        limit: usize,
        after_seq: Option<i64>,
    },
    TaskLogSearch {
        session_id: SessionId,
        task_id: TaskId,
        request: agentlink_protocol::LogSearchRequest,
    },
    TaskCancel {
        session_id: SessionId,
        task_id: TaskId,
    },
    BrowserOperate {
        session_id: SessionId,
        request_id: RequestId,
        operation: agentlink_protocol::BrowserOperation,
    },
    BrowserRead {
        session_id: SessionId,
        request_id: RequestId,
        request: agentlink_protocol::BrowserReadRequest,
    },
    BrowserFormCheck {
        session_id: SessionId,
        request_id: RequestId,
    },
    BrowserNavigate {
        session_id: SessionId,
        request_id: RequestId,
        request: agentlink_protocol::BrowserNavigationRequest,
    },
    ComputerOperate {
        session_id: SessionId,
        request_id: RequestId,
        operation: agentlink_protocol::ComputerOperation,
    },
    Terminal {
        session_id: SessionId,
        operation: TerminalDaemonOperation,
    },
    Explore {
        session_id: SessionId,
        request: agentlink_protocol::WorkspaceRequest,
    },
    Change {
        session_id: SessionId,
        operation: ChangeDaemonOperation,
    },
    FileList {
        cursor: Option<String>,
        limit: Option<u16>,
        session_id: SessionId,
        root_id: String,
        path: String,
    },
    FilePushDirectoryAuto {
        session_id: SessionId,
        source_directory: PathBuf,
        to: String,
    },
    FilePushAuto {
        session_id: SessionId,
        local_file: PathBuf,
        root_id: String,
        to: String,
    },
    FilePushResumable {
        session_id: SessionId,
        local_file: PathBuf,
        root_id: String,
        to: String,
        transfer_id: RequestId,
        resume: bool,
        pause_after_bytes: Option<u64>,
    },
    FilePush {
        session_id: SessionId,
        local_file: PathBuf,
        root_id: String,
        to: String,
        dry_run: bool,
    },
    FilePullAuto {
        session_id: SessionId,
        root_id: String,
        from: String,
        to: PathBuf,
    },
    FilePullResumable {
        session_id: SessionId,
        root_id: String,
        from: String,
        to: PathBuf,
        transfer_id: RequestId,
        resume: bool,
        pause_after_bytes: Option<u64>,
    },
    FilePull {
        session_id: SessionId,
        root_id: String,
        from: String,
        to: PathBuf,
    },
    HistoryForget {
        session_id: SessionId,
    },
    HistoryList {
        device_id: Option<DeviceId>,
        session_id: Option<SessionId>,
    },
    DeviceList,
    BindDevice {
        session_id: SessionId,
        label: Option<String>,
    },
    UnbindDevice {
        device_id: DeviceId,
    },
    TransferList {
        session_id: SessionId,
    },
    TransferObservations {
        session_id: SessionId,
    },
    TransferControl {
        session_id: SessionId,
        operation: TransferDaemonOperation,
    },
    LocalPullReceipts,
    DiscardLocalPull {
        transfer_id: RequestId,
    },
    Disconnect {
        session_id: SessionId,
        reason: String,
    },
    Shutdown,
    ShutdownIdle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferDaemonOperation {
    Pause { transfer_id: RequestId },
    Continue { transfer_id: RequestId },
    Cancel { transfer_id: RequestId },
    Retry { transfer_id: RequestId },
    Delete { transfer_id: RequestId },
}
impl TransferDaemonOperation {
    pub fn transfer_id(self) -> RequestId {
        match self {
            Self::Pause { transfer_id }
            | Self::Continue { transfer_id }
            | Self::Cancel { transfer_id }
            | Self::Retry { transfer_id }
            | Self::Delete { transfer_id } => transfer_id,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", content = "body", rename_all = "snake_case")]
pub enum TerminalDaemonOperation {
    Open(agentlink_protocol::TerminalOpenBody),
    Input(agentlink_protocol::TerminalInputBody),
    EndInput(agentlink_protocol::TerminalRefBody),
    Read(agentlink_protocol::TerminalReadBody),
    Resize(agentlink_protocol::TerminalResizeBody),
    Close(agentlink_protocol::TerminalRefBody),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", content = "body", rename_all = "snake_case")]
pub enum ChangeDaemonOperation {
    Context(agentlink_protocol::ChangeContextRequest),
    Propose(agentlink_protocol::ChangePlan),
    Recover(agentlink_protocol::ChangePlanReference),
    Status(agentlink_protocol::ChangeReference),
    Apply(agentlink_protocol::ChangeReference),
    Restore(agentlink_protocol::ChangeReference),
    Discard(agentlink_protocol::ChangeReference),
    Validate {
        request_id: RequestId,
        request: agentlink_protocol::ChangeValidationRequest,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonMessage {
    VerifyAuthenticatedPeer {
        peer_device_id: DeviceId,
        peer_fingerprint: String,
        already_pinned: bool,
        peer_metadata: PairingPeerMetadata,
    },
    VerifyFingerprint {
        peer_device_id: DeviceId,
        peer_fingerprint: String,
        local_fingerprint: String,
        already_pinned: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verification_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verification_expires_at_ms: Option<i64>,
        #[serde(default)]
        peer_metadata: PairingPeerMetadata,
    },
    Ok {
        data: serde_json::Value,
    },
    Err {
        code: ErrorCode,
        retryable: bool,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyFingerprintReply {
    pub confirm: bool,
}

#[cfg(any(unix, windows))]
struct ActionDispatchGuard<'a> {
    active: &'a std::sync::Mutex<BTreeSet<RequestId>>,
    request: RequestId,
}
#[cfg(any(unix, windows))]
impl Drop for ActionDispatchGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.active.lock() {
            active.remove(&self.request);
        }
    }
}

/// Informational only. Client identity is self-reported, never an authorization source.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpClient {
    Codex,
    ClaudeCode,
    Other,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct McpReceipt {
    pub client: McpClient,
    pub tool_count: u16,
    pub at_ms: u64,
}
#[cfg(any(unix, windows))]
#[derive(Clone, Copy)]
enum LocalStop<'a> {
    Requested(&'a str),
    IntentUnavailable,
}

#[cfg(any(unix, windows))]
impl LocalStop<'_> {
    fn from_marker(read: Result<bool, DomainError>) -> Option<Self> {
        match read {
            Ok(false) => None,
            Ok(true) => Some(Self::Requested("persistent_local_stop_intent")),
            Err(_) => Some(Self::IntentUnavailable),
        }
    }
}

#[cfg(any(unix, windows))]
struct DaemonState {
    mcp_last: Mutex<Option<McpReceipt>>,
    sessions: ControllerRegistry,
    tasks: Mutex<TaskIndex>,
    events: EventJournal,
    event_wait_slots: tokio::sync::Semaphore,
    transfers: TransferIndex,
    owner_transfer_controls: agentlink_application::OwnerTransferControls,
    connect_attempts: Mutex<ConnectAttempts>,
    peer_registry: PeerRegistry,
    device_book: Arc<DeviceBook>,
    history: Option<Arc<HistoryStore>>,
    action_dispatches: std::sync::Mutex<BTreeSet<RequestId>>,
    device_admin_gate: Mutex<()>,
    #[cfg(any(debug_assertions, feature = "test-fixtures"))]
    ephemeral_identities: MemoryCredentialStore,
    shutdown: Notify,
    stop_scan_wake: Notify,
    session_end_wake: Notify,
    pull_journal: PathBuf,
    socket_path: PathBuf,
}

#[cfg(any(unix, windows))]
impl DaemonState {
    fn new(pull_journal: PathBuf, socket_path: &Path) -> Result<Self, DomainError> {
        let peer_registry = PeerRegistry::new();
        let device_book = Arc::new(DeviceBook::open(socket_path, &peer_registry)?);
        let history = HistoryStore::open(socket_path).ok().map(Arc::new);
        let events = EventJournal::default();
        Ok(Self {
            pull_journal,
            socket_path: socket_path.to_path_buf(),
            mcp_last: Mutex::new(None),
            sessions: ControllerRegistry::new(MAX_SESSIONS),
            tasks: Mutex::new(TaskIndex::default()),
            transfers: TransferIndex::with_events(events.clone()),
            owner_transfer_controls: agentlink_application::OwnerTransferControls::default(),
            events,
            event_wait_slots: tokio::sync::Semaphore::new(8),
            connect_attempts: Mutex::new(ConnectAttempts::default()),
            peer_registry,
            device_book,
            history,
            action_dispatches: std::sync::Mutex::new(BTreeSet::new()),
            device_admin_gate: Mutex::new(()),
            #[cfg(any(debug_assertions, feature = "test-fixtures"))]
            ephemeral_identities: MemoryCredentialStore::new(),
            shutdown: Notify::new(),
            stop_scan_wake: Notify::new(),
            session_end_wake: Notify::new(),
        })
    }

    fn action_dispatch(&self, request: RequestId) -> Result<ActionDispatchGuard<'_>, DomainError> {
        let mut active = self.action_dispatches.lock().map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "operation dispatch tracking unavailable",
            )
        })?;
        if !active.insert(request) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "exact request already in progress; inspect pending receipt",
            ));
        }
        Ok(ActionDispatchGuard {
            active: &self.action_dispatches,
            request,
        })
    }
    async fn record_action_rejection(
        &self,
        session: &ControllerSession,
        request: RequestId,
        code: ErrorCode,
    ) -> Result<(), DomainError> {
        let store = self.history.clone().ok_or_else(|| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local operation receipt unavailable",
            )
        })?;
        let sid = session.session_id;
        let device = session.target_device_id;
        let key = session.authenticated_target_key();
        tokio::task::spawn_blocking(move || {
            store.record_first_rejection(sid, device, key, request, code)
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "rejection receipt persistence unconfirmed",
            )
        })??;
        self.events.publish(ChangeKind::History, Some(sid));
        Ok(())
    }
    async fn prepare_action_receipt(
        &self,
        session: &ControllerSession,
        request: RequestId,
        action: &str,
        args: &[String],
        workflow: Option<&agentlink_protocol::WorkflowStepContext>,
    ) -> Result<bool, DomainError> {
        let store = self.history.clone().ok_or_else(|| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "operation receipt storage unavailable; nothing sent",
            )
        })?;
        let draft = ActionReceiptDraft {
            session: session.session_id,
            device: session.target_device_id,
            authenticated_key: session.authenticated_target_key(),
            request,
            action: action.to_owned(),
            digest: agentlink_application::workflow::submission_digest(action, args, workflow),
            retry_without_args: args.is_empty() && workflow.is_none(),
        };
        let result = tokio::task::spawn_blocking(move || store.prepare_action(&draft))
            .await
            .map_err(|_| {
                DomainError::new(
                    ErrorCode::StateUnknown,
                    "operation receipt persistence not confirmed; nothing sent",
                )
            })??;
        self.events
            .publish(ChangeKind::History, Some(session.session_id));
        Ok(result)
    }
    async fn confirm_action_receipt(
        &self,
        session: &ControllerSession,
        original_session: SessionId,
        request: RequestId,
        task: TaskId,
        recovering: bool,
    ) -> Result<(), DomainError> {
        let store = self.history.clone().ok_or_else(|| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "operation receipt storage unavailable",
            )
        })?;
        let device = session.target_device_id;
        let key = session.authenticated_target_key();
        tokio::task::spawn_blocking(move || {
            if recovering {
                store.reconcile_action(original_session, device, key, request, task)
            } else {
                store.confirm_action(original_session, device, key, request, task)
            }
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "task acceptance persistence not confirmed; retain request ID",
            )
        })?
    }
    async fn record_history(&self, session: SessionId, device: DeviceId, payload: HistoryPayload) {
        let Some(history) = self.history.clone() else {
            return;
        };
        match tokio::task::spawn_blocking(move || history.record(session, device, payload)).await {
            Ok(Ok(true)) => self.events.publish(ChangeKind::History, Some(session)),
            Ok(Ok(false)) => {}
            _ => eprintln!("controller history receipt not confirmed"),
        }
    }
    fn observed_end_label(session: &ControllerSession, fallback: &'static str) -> &'static str {
        match session.end_observation().map(|end| end.reason) {
            Some(agentlink_application::SessionEndReason::RemoteRevoked) => "remote_revoked",
            Some(agentlink_application::SessionEndReason::Expired) => "expired",
            Some(agentlink_application::SessionEndReason::ConnectionLost) => "connection_lost",
            None => fallback,
        }
    }
    async fn session_history(&self, session: &ControllerSession, state: &str) {
        self.events
            .publish(ChangeKind::Sessions, Some(session.session_id));
        self.events.publish(ChangeKind::Devices, None);
        let transport = SessionSummary::from_session(session).transport_mode;
        self.record_history(
            session.session_id,
            session.target_device_id,
            HistoryPayload::Session {
                state: state.into(),
                transport,
            },
        )
        .await;
    }
    async fn task_history(&self, device: DeviceId, receipt: DaemonTaskReceipt) {
        self.events
            .publish(ChangeKind::Tasks, Some(receipt.session_id));
        self.record_history(
            receipt.session_id,
            device,
            HistoryPayload::Task {
                task_id: receipt.task_id,
                request_id: receipt.request_id,
                original_session_id: receipt.original_session_id,
                action_name: receipt.action_name,
                state: receipt.state,
                exit_code: receipt.exit_code,
                history_read_only: receipt.history_read_only,
                evidence: receipt.evidence,
            },
        )
        .await;
    }
    async fn record_task(&self, device: DeviceId, receipt: DaemonTaskReceipt) {
        let mut tasks = self.tasks.lock().await;
        let mut result = receipt.clone();
        if self
            .sessions
            .lookup(receipt.session_id)
            .ok()
            .flatten()
            .is_some()
        {
            tasks.record(receipt.clone());
            if let Some(actual) = tasks.receipt(receipt.session_id, receipt.task_id) {
                result = actual;
            }
        }
        drop(tasks);
        self.task_history(device, result).await;
    }
    async fn observe_task(
        &self,
        device: DeviceId,
        session_id: SessionId,
        status: &agentlink_protocol::TaskStatusBody,
    ) {
        let mut tasks = self.tasks.lock().await;
        let previous = tasks.receipt(session_id, status.task_id);
        tasks.observe(session_id, status);
        let r = tasks.receipt(session_id, status.task_id);
        drop(tasks);
        if r.as_ref().zip(previous.as_ref()).is_some_and(|(a, b)| {
            a.state == b.state
                && a.exit_code == b.exit_code
                && if a.state.is_terminal() {
                    a.evidence == b.evidence
                } else {
                    a.evidence.as_ref().map(|e| {
                        (
                            e.approval_confirmed,
                            e.process_started_at,
                            e.state_matches_persisted,
                        )
                    }) == b.evidence.as_ref().map(|e| {
                        (
                            e.approval_confirmed,
                            e.process_started_at,
                            e.state_matches_persisted,
                        )
                    })
                }
        }) {
            return;
        }
        if let Some(receipt) = r {
            self.task_history(device, receipt).await;
        }
    }
    async fn transfer_history(
        &self,
        session: &ControllerSession,
        observation: &crate::daemon_transfer_index::Observation,
    ) {
        if let Some(r) = observation.receipt() {
            self.transfer_history_row(session, r).await;
        }
    }
    async fn transfer_history_row(
        &self,
        session: &ControllerSession,
        r: crate::daemon_transfer_index::TransferReceipt,
    ) {
        let relative_path = if r.target_path.starts_with('/')
            || r.target_path.starts_with('\\')
            || r.target_path.contains(':')
            || r.target_path.split(['/', '\\']).any(|p| p == "..")
        {
            "<invalid relative path>".into()
        } else {
            r.target_path
        };
        self.record_history(
            session.session_id,
            session.target_device_id,
            HistoryPayload::Transfer {
                id: r.id,
                transfer_id: r.transfer_request_id,
                direction: r.direction.into(),
                relative_path,
                state: r.state.into(),
                transferred_bytes: r.transferred_bytes,
                total_bytes: r.total_bytes,
                error: r.error,
            },
        )
        .await;
    }
    async fn start_transfer(
        &self,
        session: &ControllerSession,
        direction: &'static str,
        path: &str,
        id: Option<RequestId>,
    ) -> Result<crate::daemon_transfer_index::Observation, DomainError> {
        let observation = self
            .transfers
            .start(session.session_id, direction, path, id)?;
        self.transfer_history(session, &observation).await;
        Ok(observation)
    }
    fn is_stopping(&self) -> bool {
        self.sessions.is_stopping()
    }
    /// Atomically close the local RPC gate before exposing registry removal.
    fn claim_stop(
        &self,
        session_id: SessionId,
    ) -> Result<Option<(Arc<ControllerSession>, bool)>, DomainError> {
        self.sessions.revoke_and_remove(session_id)
    }

    async fn finish_stop(
        &self,
        session: Arc<ControllerSession>,
        claimed: bool,
        stop: LocalStop<'_>,
    ) {
        let id = session.session_id;
        self.tasks.lock().await.clear(id);
        self.transfers.clear(id);
        self.owner_transfer_controls.retire_session(id);
        self.session_history(
            &session,
            Self::observed_end_label(&session, "local_stopped"),
        )
        .await;
        let reason = match stop {
            LocalStop::Requested(reason) => {
                // Only remove valid intent after the exact local gate is closed.
                // A remote delivery receipt is not implied.
                let socket = self.socket_path.clone();
                let _ = tokio::task::spawn_blocking(move || crate::stop_intent::clear(&socket, id))
                    .await;
                reason
            }
            // Never clear indeterminate evidence or silently resume existing workers.
            LocalStop::IntentUnavailable => "local_stop_state_unavailable",
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            if claimed {
                session.notify_after_local_stop(reason).await
            } else {
                session.disconnect(reason).await
            }
        })
        .await;
    }

    async fn has_stop_intent(&self, session_id: SessionId) -> Result<bool, DomainError> {
        let path = self.socket_path.clone();
        tokio::task::spawn_blocking(move || crate::stop_intent::contains(&path, session_id))
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "stop intent check unavailable")
            })?
    }

    /// Routes a typed operation only after the shared live-session/stop-intent check.
    /// Callers handling side effects keep their own receipt and recovery semantics.
    async fn remote_reply<T: Serialize>(
        &self,
        session_id: SessionId,
        operation: impl AsyncFnOnce(Arc<ControllerSession>) -> Result<T, DomainError>,
    ) -> DaemonMessage {
        let result = async {
            let session = self.get_session(session_id).await?;
            let receipt = operation(session).await?;
            serde_json::to_value(receipt).map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "cannot encode operation receipt")
            })
        }
        .await;
        match result {
            Ok(data) => DaemonMessage::Ok { data },
            Err(error) => err_msg(error),
        }
    }
    async fn get_session(
        &self,
        session_id: SessionId,
    ) -> Result<Arc<ControllerSession>, DomainError> {
        let session = self.sessions.lookup(session_id)?.ok_or_else(|| {
            DomainError::new(ErrorCode::SessionExpired, "session not found or closed")
        })?;
        // A failed or unreadable intent check cannot grant new operations.
        if let Some(stop) = LocalStop::from_marker(self.has_stop_intent(session_id).await) {
            if let Some((removed, claimed)) = self.claim_stop(session_id)? {
                self.finish_stop(removed, claimed, stop).await;
            }
            return Err(match stop {
                LocalStop::Requested(_) => {
                    DomainError::new(ErrorCode::SessionRevoked, "local stop requested")
                }
                LocalStop::IntentUnavailable => DomainError::new(
                    ErrorCode::StateUnknown,
                    "local stop intent storage unavailable",
                ),
            });
        }
        if session.is_closed() {
            if let Some(removed) = self.sessions.remove(session_id)? {
                self.tasks.lock().await.clear(session_id);
                self.transfers.clear(session_id);
                self.owner_transfer_controls.retire_session(session_id);
                self.session_history(&removed, Self::observed_end_label(&removed, "local_closed"))
                    .await;
                close_session(removed, "session_expired_or_closed").await;
            }
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "session expired or closed",
            ));
        }
        Ok(session)
    }
}

#[cfg(any(unix, windows))]
fn verification_clock_ms() -> Option<i64> {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

#[cfg(any(unix, windows))]
struct IpcFingerprintVerifier {
    io: Mutex<(IpcReader, IpcWriter)>,
    expires_at_ms: i64,
}

#[cfg(any(unix, windows))]
#[async_trait]
impl FingerprintVerifier for IpcFingerprintVerifier {
    async fn verify_authenticated_peer(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        already_pinned: bool,
        metadata: &PairingPeerMetadata,
    ) -> bool {
        let mut guard = self.io.lock().await;
        let Some(now) = verification_clock_ms() else {
            return false;
        };
        let deadline = self.expires_at_ms;
        let Ok(remaining) = u64::try_from(deadline.saturating_sub(now)) else {
            return false;
        };
        if remaining == 0 {
            return false;
        }
        let msg = DaemonMessage::VerifyAuthenticatedPeer {
            peer_device_id,
            peer_fingerprint: peer_fingerprint.to_owned(),
            already_pinned,
            peer_metadata: metadata.clone(),
        };
        if write_frame(&mut guard.1, &msg).await.is_err() {
            return false;
        }
        match read_frame(&mut guard.0, Duration::from_millis(remaining)).await {
            Ok(frame) => {
                verification_clock_ms().is_some_and(|current| current < deadline)
                    && serde_json::from_slice::<VerifyFingerprintReply>(&frame)
                        .is_ok_and(|r| r.confirm)
            }
            Err(_) => false,
        }
    }
    async fn verify_peer(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
    ) -> bool {
        self.verify_peer_with_code(
            peer_device_id,
            peer_fingerprint,
            local_fingerprint,
            already_pinned,
            None,
            None,
        )
        .await
    }

    async fn verify_peer_with_code(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
        verification_code: Option<&str>,
        expires_at_ms: Option<i64>,
    ) -> bool {
        self.verify_peer_with_metadata(
            peer_device_id,
            peer_fingerprint,
            local_fingerprint,
            already_pinned,
            verification_code,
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
        verification_code: Option<&str>,
        expires_at_ms: Option<i64>,
        metadata: &PairingPeerMetadata,
    ) -> bool {
        let mut guard = self.io.lock().await;
        let deadline =
            expires_at_ms.map_or(self.expires_at_ms, |value| value.min(self.expires_at_ms));
        let Some(now) = verification_clock_ms() else {
            return false;
        };
        let Ok(remaining) = u64::try_from(deadline.saturating_sub(now)) else {
            return false;
        };
        let msg = DaemonMessage::VerifyFingerprint {
            peer_device_id,
            peer_fingerprint: peer_fingerprint.to_owned(),
            local_fingerprint: local_fingerprint.to_owned(),
            already_pinned,
            verification_code: verification_code.map(str::to_owned),
            verification_expires_at_ms: Some(deadline),
            peer_metadata: metadata.clone(),
        };
        if write_frame(&mut guard.1, &msg).await.is_err() {
            return false;
        }
        match read_frame(&mut guard.0, Duration::from_millis(remaining)).await {
            Ok(frame) => {
                verification_clock_ms().is_some_and(|current| current < deadline)
                    && serde_json::from_slice::<VerifyFingerprintReply>(&frame)
                        .is_ok_and(|r| r.confirm)
            }
            Err(_) => false,
        }
    }
}

#[cfg(any(unix, windows))]
async fn close_session(session: Arc<ControllerSession>, reason: &str) {
    let _ = tokio::time::timeout(Duration::from_secs(5), session.disconnect(reason)).await;
}

#[cfg(any(unix, windows))]
pub(crate) struct LocalListener {
    #[cfg(unix)]
    owner: ipc_unix::SocketOwner,
    #[cfg(windows)]
    owner: ipc_windows::PipeOwner,
}
#[cfg(any(unix, windows))]
pub(crate) enum PendingConnection {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    Windows(ipc_windows::PendingPipe),
}
#[cfg(any(unix, windows))]
impl PendingConnection {
    pub(crate) async fn authenticate(self) -> Result<(IpcReader, IpcWriter), DomainError> {
        match self {
            #[cfg(unix)]
            Self::Unix(stream) => {
                ipc_unix::verify_peer(&stream)?;
                Ok(crate::ipc::unix_connection(stream))
            }
            #[cfg(windows)]
            Self::Windows(pending) => pending.authenticate().await,
        }
    }
}
#[cfg(any(unix, windows))]
impl LocalListener {
    pub(crate) async fn bind(path: &Path) -> Result<Self, DomainError> {
        #[cfg(unix)]
        let owner = ipc_unix::SocketOwner::bind(path).await?;
        #[cfg(windows)]
        let owner = ipc_windows::PipeOwner::bind(path)?;
        Ok(Self { owner })
    }
    pub(crate) async fn accept(&mut self) -> Result<PendingConnection, DomainError> {
        #[cfg(unix)]
        return self
            .owner
            .listener
            .accept()
            .await
            .map(|(stream, _)| PendingConnection::Unix(stream))
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "IPC accept failed"));
        #[cfg(windows)]
        return self.owner.accept().await.map(PendingConnection::Windows);
    }
}
#[cfg(any(unix, windows))]
pub(crate) async fn open_local_connection(
    path: &Path,
) -> Result<(IpcReader, IpcWriter), DomainError> {
    #[cfg(unix)]
    return ipc_unix::connect(path)
        .await
        .map(crate::ipc::unix_connection);
    #[cfg(windows)]
    return ipc_windows::connect(path).await;
}

#[cfg(any(unix, windows))]
async fn wait_for_stop_scan(
    wake: &Notify,
    deadline: Option<tokio::time::Instant>,
    finishes: &mut JoinSet<()>,
) {
    tokio::select! {
        _ = wake.notified() => {},
        _ = async { if let Some(deadline) = deadline { tokio::time::sleep_until(deadline).await } else { std::future::pending::<()>().await } } => {},
        _ = finishes.join_next(), if !finishes.is_empty() => {},
    }
}

#[cfg(all(test, any(unix, windows)))]
mod stop_scan_tests {
    use super::*;

    #[tokio::test]
    async fn empty_registry_waits_for_publication_or_shutdown_not_timer() {
        let wake = Notify::new();
        let mut finishes = JoinSet::new();
        assert!(tokio::time::timeout(
            Duration::from_millis(800),
            wait_for_stop_scan(&wake, None, &mut finishes)
        )
        .await
        .is_err());
        // Permit delivered before the idle waiter registers must still wake it.
        wake.notify_one();
        assert!(tokio::time::timeout(
            Duration::from_millis(100),
            wait_for_stop_scan(&wake, None, &mut finishes)
        )
        .await
        .is_ok());
        // Active scans retain the existing 250ms bounded reconciliation.
        assert!(tokio::time::timeout(
            Duration::from_millis(600),
            wait_for_stop_scan(
                &wake,
                Some(tokio::time::Instant::now() + Duration::from_millis(250)),
                &mut finishes
            )
        )
        .await
        .is_ok());
    }
}

#[cfg(any(unix, windows))]
pub async fn run_daemon(socket_path: &Path) -> Result<(), DomainError> {
    if socket_path.as_os_str().is_empty() {
        return Err(agentlink_identity::local_paths::discover()
            .err()
            .unwrap_or_else(|| DomainError::invalid_argument("default IPC endpoint unavailable")));
    }
    if agentlink_identity::local_paths::is_default_socket_candidate(socket_path) {
        let paths = agentlink_identity::local_paths::discover()?;
        // Explicitly naming the other brand's default must not create a second
        // daemon/identity fork. Canonical path aliases of the chosen one work.
        let same = socket_path
            .parent()
            .zip(paths.socket_path.parent())
            .is_some_and(|(a, b)| {
                a == b
                    || a.canonicalize()
                        .ok()
                        .zip(b.canonicalize().ok())
                        .is_some_and(|(a, b)| a == b)
            });
        if !same {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "本机已选择另一套兼容 IPC 路径；未启动第二个核心",
            ));
        }
        #[cfg(unix)]
        if let Some(home) = std::env::var_os("HOME") {
            ipc_unix::refuse_live_legacy(&PathBuf::from(home).join(".devbridge/core.sock")).await?;
        }
        paths.prepare()?;
    }
    let mut owner = LocalListener::bind(socket_path).await?;
    let state = Arc::new(DaemonState::new(
        pull_journal_path(socket_path),
        socket_path,
    )?);
    let mut workers = JoinSet::new();
    let mut reap = tokio::time::interval(Duration::from_secs(10));
    let stop_state = state.clone();
    let mut stop_pollers = JoinSet::new();
    stop_pollers.spawn(async move {
        let mut finishes = JoinSet::new();
        loop {
            let Ok(sessions) = stop_state.sessions.list_live() else {
                break;
            };
            let deadline = (!sessions.is_empty())
                .then(|| tokio::time::Instant::now() + Duration::from_millis(250));
            if !sessions.is_empty() && finishes.len() < MAX_SESSIONS {
                let path = stop_state.socket_path.clone();
                let ids = sessions.iter().map(|s| s.session_id).collect::<Vec<_>>();
                let marked = tokio::task::spawn_blocking(move || {
                    ids.into_iter()
                        .filter_map(|id| {
                            LocalStop::from_marker(crate::stop_intent::contains(&path, id))
                                .map(|stop| (id, stop))
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_else(|_| {
                    sessions
                        .iter()
                        .map(|s| (s.session_id, LocalStop::IntentUnavailable))
                        .collect()
                });
                for (id, stop) in marked
                    .into_iter()
                    .take(MAX_SESSIONS.saturating_sub(finishes.len()))
                {
                    if let Ok(Some((session, claimed))) = stop_state.claim_stop(id) {
                        let state = stop_state.clone();
                        finishes.spawn(async move {
                            state.finish_stop(session, claimed, stop).await;
                        });
                    }
                }
            }
            // A notification is emitted immediately after publication under either
            // connection path (even if the connection's history write is slow).
            // Notify retains a permit across the list_live / wait gap. The durable
            // stop marker stays authoritative and retains its active 250ms scan;
            // an empty daemon has no marker work at all until a session arrives.
            wait_for_stop_scan(&stop_state.stop_scan_wake, deadline, &mut finishes).await;
        }
        while finishes.join_next().await.is_some() {}
    });
    let outcome = loop {
        tokio::select! {
            biased;
            _=state.shutdown.notified()=>break Ok(()),
            _=tokio::signal::ctrl_c()=>break Ok(()),
            _=workers.join_next(), if !workers.is_empty()=>{},
            _=async {tokio::select!{_ = reap.tick()=>{}, _=state.session_end_wake.notified()=>{}}}=>{
                for session in match state.sessions.take_closed(){Ok(sessions)=>sessions,Err(error)=>break Err(error)} {
                    state.tasks.lock().await.clear(session.session_id);
                    state.transfers.clear(session.session_id);
                    state.owner_transfer_controls.retire_session(session.session_id);
                    let label=DaemonState::observed_end_label(&session,"local_closed");
                    state.session_history(&session,label).await;
                    workers.spawn(async move{close_session(session,"session_expired_or_closed").await;});
                }
            },
            accepted=owner.accept(),if !state.is_stopping()=>{
                let stream=match accepted {Ok(value)=>value,Err(error)=>break Err(error)};
                if workers.len()>=MAX_CLIENTS {continue;}
                let st=state.clone();
                workers.spawn(async move{let _=handle_client(stream,st).await;});
            },
        }
    };
    // Stop new lookups/publications before draining. Cancel workers first to
    // release ordered response gates, then best-effort notify each real session.
    state.sessions.begin_shutdown()?;
    state.stop_scan_wake.notify_one();
    workers.abort_all();
    while stop_pollers.join_next().await.is_some() {}
    while workers.join_next().await.is_some() {}
    let sessions = state.sessions.drain_shutdown()?;
    for session in sessions {
        state.session_history(&session, "daemon_shutdown").await;
        workers.spawn(async move {
            close_session(session, "daemon_shutdown").await;
        });
    }
    while workers.join_next().await.is_some() {}
    outcome
}

#[cfg(any(unix, windows))]
async fn handle_client(
    stream: PendingConnection,
    state: Arc<DaemonState>,
) -> Result<(), DomainError> {
    let (mut reader, mut write_half) = stream.authenticate().await?;
    let req = match read_frame(&mut reader, REQUEST_TIMEOUT)
        .await
        .and_then(|frame| {
            serde_json::from_slice::<DaemonRequest>(&frame)
                .map_err(|_| DomainError::invalid_argument("malformed daemon IPC request"))
        }) {
        Ok(req) => req,
        Err(error) => return write_msg(&mut write_half, &err_msg(error)).await,
    };
    if state.is_stopping() {
        return write_msg(
            &mut write_half,
            &err_msg(DomainError::new(
                ErrorCode::SessionRevoked,
                "daemon stopping",
            )),
        )
        .await;
    }
    match req {
        DaemonRequest::Connect {
            target_device_id,
            connect_request_id,
            relay_url,
            stun_endpoint,
            turn_config,
            policy,
            preference,
            alias,
            profile,
            credential,
            ephemeral_test,
            invite_code,
            requested_capabilities,
        } => {
            if let Err(error) = state.sessions.check_capacity() {
                return write_msg(&mut write_half, &err_msg(error)).await;
            }
            // Legacy callers without a request ID must still hold a tracked
            // handshake slot so idle upgrade shutdown can never race them.
            let connect_request_id = Some(connect_request_id.unwrap_or_else(RequestId::new));
            let mut cancel_rx = if let Some(id) = connect_request_id {
                match state
                    .connect_attempts
                    .lock()
                    .await
                    .begin(&state.sessions, id)
                {
                    Ok(receiver) => Some(receiver),
                    Err(error) => return write_msg(&mut write_half, &err_msg(error)).await,
                }
            } else {
                None
            };
            let identity = match load_identity(
                &profile,
                &credential,
                ephemeral_test,
                #[cfg(any(debug_assertions, feature = "test-fixtures"))]
                &state.ephemeral_identities,
            ) {
                Ok(identity) => identity,
                Err(error) => {
                    if let Some(id) = connect_request_id {
                        state.connect_attempts.lock().await.finish_failed(id);
                    }
                    return write_msg(&mut write_half, &err_msg(error)).await;
                }
            };
            let verifier = IpcFingerprintVerifier {
                io: Mutex::new((reader, write_half)),
                expires_at_ms: verification_clock_ms().unwrap_or(0).saturating_add(
                    agentlink_application::CONNECTION_SETUP_TIMEOUT.as_millis() as i64,
                ),
            };
            let approval = tokio::time::timeout(
                agentlink_application::CONNECTION_SETUP_TIMEOUT,
                ControllerSession::connect_with_invite_ice(
                    &relay_url,
                    policy,
                    preference,
                    &identity,
                    &alias,
                    target_device_id,
                    &invite_code,
                    requested_capabilities,
                    &state.peer_registry,
                    &verifier,
                    stun_endpoint,
                    turn_config,
                ),
            );
            let result = tokio::select! {
                biased;
                _=async{if let Some(receiver)=cancel_rx.as_mut(){if !*receiver.borrow(){let _=receiver.changed().await;}}else{std::future::pending::<()>().await;}}=>Err(DomainError::new(ErrorCode::SessionRevoked,"connection attempt cancelled")),
                result=approval=>result.unwrap_or_else(|_| {
                Err(DomainError::new(
                    ErrorCode::Timeout,
                    "connection or approval timed out",
                ))
            }),
            };

            let mut io = verifier.io.into_inner();
            let (response, published) = match result {
                Ok(session) => {
                    let session = Arc::new(session);
                    let summary = SessionSummary::from_session(&session);
                    let _device_guard = state.device_admin_gate.lock().await;
                    // Unbind and publication share the boundary; if a locally
                    // approved handshake completed while unbinding, re-check the
                    // authenticated exact key before admitting the new session.
                    let pin = state.peer_registry.pin_verified_peer(
                        session.target_device_id,
                        session.authenticated_target_key(),
                    );
                    let publication = if let Err(error) = pin {
                        Err(error)
                    } else if let Some(id) = connect_request_id {
                        state.connect_attempts.lock().await.publish(
                            &state.sessions,
                            id,
                            session.clone(),
                        )
                    } else {
                        state.sessions.publish(session.clone())
                    };
                    match publication {
                        Ok(()) => {
                            state.stop_scan_wake.notify_one();
                            let observed = session.clone();
                            let owner = Arc::downgrade(&state);
                            tokio::spawn(async move {
                                observed.wait_for_end().await;
                                if let Some(owner) = owner.upgrade() {
                                    owner.session_end_wake.notify_one();
                                }
                            });
                            (
                                DaemonMessage::Ok {
                                    data: serde_json::json!(summary),
                                },
                                Some(session),
                            )
                        }
                        Err(error) => {
                            if let Some(id) = connect_request_id {
                                state.connect_attempts.lock().await.finish_failed(id);
                            }
                            close_session(session, "connect_not_published").await;
                            (err_msg(error), None)
                        }
                    }
                }
                Err(error) => {
                    if let Some(id) = connect_request_id {
                        state.connect_attempts.lock().await.finish_failed(id);
                    }
                    (err_msg(error), None)
                }
            };
            if let Some(session) = published.as_ref() {
                state.session_history(session, "connected").await;
                let book = state.device_book.clone();
                let id = session.target_device_id;
                let key = session.authenticated_target_key();
                let alias = session.target_alias.clone();
                let connected_at_ms =
                    u64::try_from(session.connected_at.timestamp_millis()).unwrap_or_default();
                if matches!(
                    tokio::task::spawn_blocking(move || book.record_connected(
                        id,
                        key,
                        alias,
                        connected_at_ms
                    ))
                    .await,
                    Ok(Ok(()))
                ) {
                    state.events.publish(ChangeKind::Devices, None);
                } else {
                    eprintln!("local recent device record not confirmed");
                }
            }
            let result = write_msg(&mut io.1, &response).await;
            if result.is_err() {
                if let Some(session) = published {
                    let locally_stopped = session.request_local_stop();
                    let _ = state.sessions.remove(session.session_id);
                    state.tasks.lock().await.clear(session.session_id);
                    state.transfers.clear(session.session_id);
                    state
                        .owner_transfer_controls
                        .retire_session(session.session_id);
                    state
                        .session_history(&session, "receipt_lost_local_stopped")
                        .await;
                    if locally_stopped {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(5),
                            session.notify_after_local_stop("controller_ipc_receipt_failed"),
                        )
                        .await;
                    } else {
                        close_session(session, "controller_ipc_receipt_failed").await;
                    }
                }
            }
            result
        }
        DaemonRequest::Network {
            session_id,
            operation:
                crate::network::NetworkOperation::Start {
                    request,
                    show_credentials,
                },
        } => match state.get_session(session_id).await {
            Ok(session) => {
                network_start::serve(
                    &mut reader,
                    &mut write_half,
                    &session,
                    request,
                    show_credentials,
                )
                .await
            }
            Err(error) => write_msg(&mut write_half, &err_msg(error)).await,
        },
        other => {
            let shutdown = matches!(
                &other,
                DaemonRequest::Shutdown | DaemonRequest::ShutdownIdle
            );
            let update = match &other {
                DaemonRequest::BindDevice { .. } | DaemonRequest::UnbindDevice { .. } => {
                    Some((ChangeKind::Devices, None))
                }
                DaemonRequest::HistoryForget { session_id } => {
                    Some((ChangeKind::History, Some(*session_id)))
                }
                DaemonRequest::DiscardLocalPull { .. } => Some((ChangeKind::LocalPulls, None)),
                DaemonRequest::Info { .. } => Some((ChangeKind::Devices, None)),
                _ => None,
            };
            let resp = dispatch_simple(other, &state).await;
            if let Some((kind, sid)) = update {
                if matches!(&resp, DaemonMessage::Ok { .. }) {
                    state.events.publish(kind, sid);
                }
            }
            let shutdown = shutdown && matches!(&resp, DaemonMessage::Ok { .. });
            let result = write_msg(&mut write_half, &resp).await;
            if shutdown {
                state.shutdown.notify_one();
            }
            result
        }
    }
}

#[cfg(any(unix, windows))]
async fn dispatch_simple(req: DaemonRequest, state: &DaemonState) -> DaemonMessage {
    if state.is_stopping() {
        return err_msg(DomainError::new(
            ErrorCode::SessionRevoked,
            "daemon stopping",
        ));
    }
    match req {
        DaemonRequest::Ping => DaemonMessage::Ok {
            data: serde_json::json!({ "status": "ok", "target_bound_connect":true,"connect_attempt_cancellation":true, "credential_binding":true, "shared_task_receipts":true, "shared_workspace":true,"device_book":true,"controller_history":true,"durable_stop_intents":true,"change_notifications":true,"custom_stun_endpoint":true,"custom_stun_hostname":true,"custom_turn_config":true }),
        },
        DaemonRequest::CancelConnect { request_id } => {
            let cancelled = state
                .connect_attempts
                .lock()
                .await
                .cancel(&state.sessions, request_id);
            match cancelled {
                Ok(stopped) => {
                    if let Some(session) = stopped {
                        state.tasks.lock().await.clear(session.session_id);
                        state.transfers.clear(session.session_id);
                        state
                            .owner_transfer_controls
                            .retire_session(session.session_id);
                        state.session_history(&session, "local_stopped").await;
                        // Revoked locally above; notification must not delay the
                        // cancellation acknowledgment or allow new publication.
                        tokio::spawn(async move {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(5),
                                session.notify_after_local_stop("connection_attempt_cancelled"),
                            )
                            .await;
                        });
                    }
                    DaemonMessage::Ok {
                        data: serde_json::json!({"local_stopped":true,"remote_acknowledged":false}),
                    }
                }
                Err(error) => err_msg(error),
            }
        }
        DaemonRequest::WatchChanges { cursor, wait_ms } => {
            let Ok(_slot) = state.event_wait_slots.try_acquire() else {
                return err_msg(DomainError::new(
                    ErrorCode::RateLimited,
                    "too many local change subscribers",
                ));
            };
            match state.events.changes(cursor, wait_ms).await {
                Ok(batch) => DaemonMessage::Ok {
                    data: serde_json::json!(batch),
                },
                Err(error) => err_msg(error),
            }
        }
        DaemonRequest::McpCheck { client, tool_count } => {
            let Ok(elapsed) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            else {
                return err_msg(DomainError::new(
                    ErrorCode::StateUnknown,
                    "system clock unavailable",
                ));
            };
            let receipt = McpReceipt {
                client,
                tool_count,
                at_ms: elapsed.as_millis() as u64,
            };
            *state.mcp_last.lock().await = Some(receipt.clone());
            DaemonMessage::Ok {
                data: serde_json::json!(receipt),
            }
        }
        DaemonRequest::McpLastCheck => DaemonMessage::Ok {
            data: serde_json::json!(*state.mcp_last.lock().await),
        },
        DaemonRequest::SessionList => match state.sessions.snapshot() {
            Ok((sessions, ended)) => {
                let list = sessions
                    .iter()
                    .map(|s| SessionSummary::from_session(s))
                    .collect::<Vec<_>>();
                DaemonMessage::Ok {
                    data: serde_json::json!({"sessions":list,"ended":ended}),
                }
            }
            Err(error) => err_msg(error),
        },
        DaemonRequest::SessionShow { session_id } => match state.get_session(session_id).await {
            Ok(s) => DaemonMessage::Ok {
                data: serde_json::json!(SessionSummary::from_session(&s)),
            },
            Err(err) => err_msg(err),
        },
        DaemonRequest::EnvironmentBaseline { operation } => {
            match Box::pin(environment_baseline::dispatch(state, operation)).await {
                Ok(data) => DaemonMessage::Ok { data },
                Err(err) => err_msg(err),
            }
        }
        DaemonRequest::CompareEnvironment {
            session_id,
            request,
            local_project,
        } => match state.get_session(session_id).await {
            Ok(s) => match agentlink_application::diagnostics::compare_live_environment(
                &s,
                request,
                local_project.as_deref(),
            )
            .await
            {
                Ok(result) => DaemonMessage::Ok {
                    data: serde_json::json!(result),
                },
                Err(err) => err_msg(err),
            },
            Err(err) => err_msg(err),
        },
        DaemonRequest::PeerConnectivity { session_id } => {
            dispatch_devices::connectivity(state, session_id).await
        }
        DaemonRequest::Info { session_id } => dispatch_devices::info(state, session_id).await,
        DaemonRequest::ActionList { session_id } => {
            dispatch_tasks::action_list(state, session_id).await
        }
        DaemonRequest::ReviewWorkflow { session_id, plan } => {
            dispatch_tasks::review_workflow(state, session_id, plan).await
        }
        DaemonRequest::ActionRun {
            session_id,
            request_id,
            action_name,
            args,
            workflow,
        } => {
            dispatch_tasks::action_run(state, session_id, request_id, action_name, args, workflow)
                .await
        }
        DaemonRequest::TaskHistoryByRequest {
            session_id,
            original_request_id,
        } => dispatch_tasks::task_history_by_request(state, session_id, original_request_id).await,
        DaemonRequest::TaskHistory {
            session_id,
            task_id,
        } => dispatch_tasks::task_history(state, session_id, task_id).await,
        DaemonRequest::TaskList { session_id } => {
            dispatch_tasks::task_list(state, session_id).await
        }
        DaemonRequest::TaskStatus {
            session_id,
            task_id,
        } => dispatch_tasks::task_status(state, session_id, task_id).await,
        DaemonRequest::TaskLogs {
            session_id,
            task_id,
            offset,
            limit,
            after_seq,
        } => dispatch_tasks::task_logs(state, session_id, task_id, offset, limit, after_seq).await,
        DaemonRequest::TaskLogSearch {
            session_id,
            task_id,
            request,
        } => dispatch_tasks::task_log_search(state, session_id, task_id, request).await,
        DaemonRequest::TaskCancel {
            session_id,
            task_id,
        } => dispatch_tasks::task_cancel(state, session_id, task_id).await,
        DaemonRequest::BrowserOperate {
            session_id,
            request_id,
            operation,
        } => dispatch_workspaces::browser_operate(state, session_id, request_id, operation).await,
        DaemonRequest::BrowserRead {
            session_id,
            request_id,
            request,
        } => dispatch_workspaces::browser_read(state, session_id, request_id, request).await,
        DaemonRequest::Network {
            session_id,
            operation,
        } => match state.get_session(session_id).await {
            Ok(s) => match crate::network::dispatch(&s, operation).await {
                Ok(data) => DaemonMessage::Ok { data },
                Err(e) => err_msg(e),
            },
            Err(e) => err_msg(e),
        },
        DaemonRequest::BrowserFormCheck {
            session_id,
            request_id,
        } => dispatch_workspaces::browser_form_check(state, session_id, request_id).await,
        DaemonRequest::BrowserNavigate {
            session_id,
            request_id,
            request,
        } => dispatch_workspaces::browser_navigate(state, session_id, request_id, request).await,
        DaemonRequest::ComputerOperate {
            session_id,
            request_id,
            operation,
        } => dispatch_workspaces::computer_operate(state, session_id, request_id, operation).await,
        DaemonRequest::Terminal {
            session_id,
            operation,
        } => dispatch_workspaces::terminal(state, session_id, operation).await,
        DaemonRequest::Explore {
            session_id,
            request,
        } => dispatch_workspaces::explore(state, session_id, request).await,
        DaemonRequest::Change {
            session_id,
            operation,
        } => dispatch_workspaces::change(state, session_id, operation).await,
        DaemonRequest::FileList {
            cursor,
            limit,
            session_id,
            root_id,
            path,
        } => dispatch_files::file_list(state, cursor, limit, session_id, root_id, path).await,
        DaemonRequest::HistoryForget { session_id } => {
            dispatch_devices::history_forget(state, session_id).await
        }
        DaemonRequest::HistoryList {
            device_id,
            session_id,
        } => dispatch_devices::history_list(state, device_id, session_id).await,
        DaemonRequest::DeviceList => dispatch_devices::device_list(state).await,
        DaemonRequest::BindDevice { session_id, label } => {
            dispatch_devices::bind_device(state, session_id, label).await
        }
        DaemonRequest::UnbindDevice { device_id } => {
            dispatch_devices::unbind_device(state, device_id).await
        }
        DaemonRequest::TransferList { session_id } => {
            dispatch_files::transfer_list(state, session_id, true).await
        }
        DaemonRequest::TransferObservations { session_id } => {
            dispatch_files::transfer_list(state, session_id, false).await
        }
        DaemonRequest::TransferControl {
            session_id,
            operation,
        } => {
            Box::pin(dispatch_files::transfer_control(
                state, session_id, operation,
            ))
            .await
        }
        DaemonRequest::LocalPullReceipts => dispatch_files::local_pull_receipts(state).await,
        DaemonRequest::DiscardLocalPull { transfer_id } => {
            dispatch_files::discard_local_pull(state, transfer_id).await
        }
        DaemonRequest::FilePushDirectoryAuto {
            session_id,
            source_directory,
            to,
        } => {
            Box::pin(dispatch_files::file_push_directory_auto(
                state,
                session_id,
                source_directory,
                to,
            ))
            .await
        }
        DaemonRequest::FilePushAuto {
            session_id,
            local_file,
            root_id,
            to,
        } => {
            Box::pin(dispatch_files::file_push_auto(
                state, session_id, local_file, root_id, to,
            ))
            .await
        }
        DaemonRequest::FilePushResumable {
            session_id,
            local_file,
            root_id,
            to,
            transfer_id,
            resume,
            pause_after_bytes,
        } => {
            dispatch_files::file_push_resumable(
                state,
                session_id,
                local_file,
                root_id,
                to,
                agentlink_application::ResumablePush {
                    transfer_id,
                    resume,
                    pause_after_bytes,
                },
            )
            .await
        }
        DaemonRequest::FilePush {
            session_id,
            local_file,
            root_id,
            to,
            dry_run,
        } => dispatch_files::file_push(state, session_id, local_file, root_id, to, dry_run).await,
        DaemonRequest::FilePullAuto {
            session_id,
            root_id,
            from,
            to,
        } => {
            Box::pin(dispatch_files::file_pull_auto(
                state, session_id, root_id, from, to,
            ))
            .await
        }
        DaemonRequest::FilePullResumable {
            session_id,
            root_id,
            from,
            to,
            transfer_id,
            resume,
            pause_after_bytes,
        } => {
            dispatch_files::file_pull_resumable(
                state,
                session_id,
                root_id,
                from,
                to,
                agentlink_application::ResumablePull {
                    transfer_id,
                    resume,
                    pause_after_bytes,
                },
            )
            .await
        }
        DaemonRequest::FilePull {
            session_id,
            root_id,
            from,
            to,
        } => dispatch_files::file_pull(state, session_id, root_id, from, to).await,
        DaemonRequest::Disconnect { session_id, reason } => {
            match state.claim_stop(session_id) {
                Ok(Some((session, claimed))) => {
                    state
                        .finish_stop(session, claimed, LocalStop::Requested(&reason))
                        .await
                }
                Ok(None) => {
                    // Idempotent: the persistent-intent poller or another
                    // same-user client may already have revoked it.
                    let path = state.socket_path.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        crate::stop_intent::clear(&path, session_id)
                    })
                    .await;
                }
                Err(error) => return err_msg(error),
            }
            DaemonMessage::Ok {
                data: serde_json::json!({"session_id":session_id,"disconnected":true,"local_stopped":true,"remote_acknowledged":false}),
            }
        }
        DaemonRequest::ShutdownIdle => {
            if let Err(error) = state
                .connect_attempts
                .lock()
                .await
                .shutdown_if_idle(&state.sessions)
            {
                return err_msg(error);
            }
            DaemonMessage::Ok {
                data: serde_json::json!({"shutting_down":true}),
            }
        }
        DaemonRequest::Shutdown => {
            if let Err(error) = state.sessions.begin_shutdown() {
                return err_msg(error);
            }
            DaemonMessage::Ok {
                data: serde_json::json!({ "shutting_down": true }),
            }
        }
        DaemonRequest::Connect { .. } => {
            err_msg(DomainError::invalid_argument("unexpected connect"))
        }
    }
}

#[cfg(any(unix, windows))]
fn local_receipt_result<T: Serialize>(
    result: Result<Result<T, DomainError>, tokio::task::JoinError>,
) -> DaemonMessage {
    match result {
        Ok(Ok(value)) => DaemonMessage::Ok {
            data: serde_json::json!(value),
        },
        Ok(Err(e)) => err_msg(e),
        Err(_) => err_msg(DomainError::new(
            ErrorCode::StateUnknown,
            "local receipt operation unavailable",
        )),
    }
}
#[cfg(any(unix, windows))]
fn err_msg(err: DomainError) -> DaemonMessage {
    DaemonMessage::Err {
        code: err.code(),
        retryable: err.retryable(),
        message: err.message().to_owned(),
    }
}

#[cfg(any(unix, windows))]
async fn write_msg(writer: &mut IpcWriter, msg: &DaemonMessage) -> Result<(), DomainError> {
    match write_frame(writer, msg).await {
        Err(e) if e.code() == ErrorCode::MessageTooLarge => write_frame(writer, &err_msg(e)).await,
        result => result,
    }
}

#[cfg(any(unix, windows))]
fn load_identity(
    profile: &str,
    credential: &ConnectCredential,
    ephemeral_test: bool,
    #[cfg(any(debug_assertions, feature = "test-fixtures"))] fixture: &MemoryCredentialStore,
) -> Result<DeviceIdentity, DomainError> {
    if ephemeral_test {
        #[cfg(any(debug_assertions, feature = "test-fixtures"))]
        return fixture.load_or_create(profile);
        #[cfg(not(any(debug_assertions, feature = "test-fixtures")))]
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "test identity unavailable in production build",
        ));
    }
    match credential {
        ConnectCredential::Cli => {
            SqliteCredentialStore::new(agentlink_identity::CLI_VAULT_SERVICE_ID)
                .load_or_create(profile)
        }
        ConnectCredential::Desktop { device_id } => load_desktop_identity(
            &SqliteCredentialStore::new(agentlink_identity::DESKTOP_VAULT_SERVICE_ID),
            profile,
            *device_id,
        ),
    }
}

/// A desktop session must use the exact identity already loaded in the GUI.
/// Never generate a second identity or fall back to the CLI credential.
#[cfg(any(unix, windows))]
fn load_desktop_identity(
    store: &dyn CredentialStore,
    profile: &str,
    expected: DeviceId,
) -> Result<DeviceIdentity, DomainError> {
    let identity = store.load_identity(profile)?.ok_or_else(|| {
        DomainError::new(ErrorCode::Unauthenticated, "桌面身份不存在，请确认本机配置")
    })?;
    if identity.device_id != expected {
        return Err(DomainError::new(
            ErrorCode::Unauthenticated,
            "桌面身份已变化，请重新打开应用",
        ));
    }
    Ok(identity)
}

#[cfg(all(test, any(unix, windows)))]
mod connect_credential_tests {
    use super::*;
    #[test]
    fn desktop_uses_only_the_expected_existing_profile() -> Result<(), Box<dyn std::error::Error>> {
        let store = MemoryCredentialStore::new();
        let desktop = store.load_or_create("desktop-profile")?;
        let cli = store.load_or_create("default")?;
        assert_eq!(
            load_desktop_identity(&store, "desktop-profile", desktop.device_id)?.device_id,
            desktop.device_id
        );
        assert_eq!(
            load_desktop_identity(&store, "default", desktop.device_id)
                .err()
                .map(|e| e.code()),
            Some(ErrorCode::Unauthenticated)
        );
        assert_eq!(
            load_desktop_identity(&store, "desktop-profile", cli.device_id)
                .err()
                .map(|e| e.code()),
            Some(ErrorCode::Unauthenticated)
        );
        assert_eq!(
            load_desktop_identity(&store, "missing", desktop.device_id)
                .err()
                .map(|e| e.code()),
            Some(ErrorCode::Unauthenticated)
        );
        assert!(store.load_identity("missing")?.is_none());
        assert_eq!(
            load_desktop_identity(
                &MemoryCredentialStore::unavailable(),
                "desktop-profile",
                desktop.device_id
            )
            .err()
            .map(|e| e.code()),
            Some(ErrorCode::Unauthenticated)
        );
        Ok(())
    }
}

/// Persist the exact owner stop before attempting IPC. The daemon observes
/// this independently, even when the calling process exits before sending.
#[cfg(any(unix, windows))]
pub async fn persist_stop_intent(
    socket_path: &Path,
    session_id: SessionId,
) -> Result<(), DomainError> {
    let path = socket_path.to_path_buf();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || crate::stop_intent::record(&path, session_id)),
    )
    .await;
    match result {
        Ok(Ok(value)) => value,
        _ => Err(DomainError::new(
            ErrorCode::StateUnknown,
            "local stop intent not confirmed",
        )),
    }
}

#[cfg(any(unix, windows))]
pub async fn send_daemon_request(
    socket_path: &Path,
    req: &DaemonRequest,
) -> Result<serde_json::Value, DomainError> {
    let stop = if let DaemonRequest::Disconnect { session_id, .. } = req {
        // Storage failure must never prevent the actual stop attempt.
        Some(persist_stop_intent(socket_path, *session_id).await)
    } else {
        None
    };
    let result = send_daemon_request_inner(socket_path, req).await;
    if let Some(persisted) = stop {
        if result.is_err() {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                if persisted.is_ok() {
                    "local stop requested; actual revocation not yet confirmed"
                } else {
                    "local stop intent and revocation not confirmed"
                },
            ));
        }
    }
    result
}

#[cfg(any(unix, windows))]
async fn send_daemon_request_inner(
    socket_path: &Path,
    req: &DaemonRequest,
) -> Result<serde_json::Value, DomainError> {
    let (mut reader, mut write_half) = open_local_connection(socket_path).await?;
    write_frame(&mut write_half, req).await?;
    // These control operations must not wait on the long file/task IPC
    // deadline. The owner can retry a stop whose receipt is unknown.
    let response_timeout = if matches!(
        req,
        DaemonRequest::Disconnect { .. }
            | DaemonRequest::SessionList
            | DaemonRequest::WatchChanges { .. }
    ) {
        REQUEST_TIMEOUT
    } else {
        RESPONSE_TIMEOUT
    };
    let resp_line = read_frame(&mut reader, response_timeout).await?;
    match serde_json::from_slice::<DaemonMessage>(&resp_line)
        .map_err(|_| DomainError::new(ErrorCode::ProtocolViolation, "invalid daemon response"))?
    {
        DaemonMessage::Ok { data } => Ok(data),
        DaemonMessage::Err {
            code,
            retryable,
            message,
        } => Err(DomainError::new(code, message).with_retryable(retryable)),
        DaemonMessage::VerifyFingerprint { .. } | DaemonMessage::VerifyAuthenticatedPeer { .. } => {
            Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected fingerprint verification prompt",
            ))
        }
    }
}

#[cfg(any(unix, windows))]
pub async fn send_daemon_connect(
    socket_path: &Path,
    req: &DaemonRequest,
    verifier: &dyn FingerprintVerifier,
) -> Result<SessionSummary, DomainError> {
    let (mut reader, mut write_half) = open_local_connection(socket_path).await?;
    write_frame(&mut write_half, req).await?;
    // The daemon's total setup deadline covers both independent 120s human
    // stages plus transport negotiation. Keep this side bounded by the same
    // overall budget (with a small IPC-delivery margin), not one 130s stage.
    let deadline = tokio::time::Instant::now()
        + agentlink_application::CONNECTION_SETUP_TIMEOUT
        + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let resp_line = read_frame(&mut reader, remaining).await?;
        match serde_json::from_slice::<DaemonMessage>(&resp_line)
            .map_err(|_| DomainError::new(ErrorCode::ProtocolViolation, "invalid daemon message"))?
        {
            DaemonMessage::VerifyFingerprint { .. } => {
                // Old daemon cannot provide the authenticated receipt. Do not
                // show a manual prompt or downgrade this connection.
                write_frame(&mut write_half, &VerifyFingerprintReply { confirm: false }).await?;
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "共享核心尚不支持端到端协助码认证，请重启到最新版本",
                ));
            }
            DaemonMessage::VerifyAuthenticatedPeer {
                peer_device_id,
                peer_fingerprint,
                already_pinned,
                peer_metadata,
            } => {
                let confirm = tokio::time::timeout_at(
                    deadline,
                    verifier.verify_authenticated_peer(
                        peer_device_id,
                        &peer_fingerprint,
                        already_pinned,
                        &peer_metadata,
                    ),
                )
                .await
                .map_err(|_| DomainError::new(ErrorCode::Timeout, "connection setup timed out"))?;
                write_frame(&mut write_half, &VerifyFingerprintReply { confirm }).await?;
            }
            DaemonMessage::Ok { data } => {
                let summary: SessionSummary = serde_json::from_value(data).map_err(|_| {
                    DomainError::new(ErrorCode::ProtocolViolation, "invalid session summary")
                })?;
                return Ok(summary);
            }
            DaemonMessage::Err {
                code,
                retryable,
                message,
            } => return Err(DomainError::new(code, message).with_retryable(retryable)),
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "same-user persistent IPC is not implemented for this platform",
    )
}
#[cfg(not(any(unix, windows)))]
pub async fn run_daemon(_socket_path: &Path) -> Result<(), DomainError> {
    Err(unavailable())
}
#[cfg(not(any(unix, windows)))]
pub async fn send_daemon_request(
    _socket_path: &Path,
    _req: &DaemonRequest,
) -> Result<serde_json::Value, DomainError> {
    Err(unavailable())
}
#[cfg(not(any(unix, windows)))]
pub async fn send_daemon_connect(
    _socket_path: &Path,
    _req: &DaemonRequest,
    _verifier: &dyn FingerprintVerifier,
) -> Result<SessionSummary, DomainError> {
    Err(unavailable())
}

pub fn decode_info(val: serde_json::Value) -> Result<InfoResponseBody, DomainError> {
    serde_json::from_value(val)
        .map_err(|_| DomainError::new(ErrorCode::ProtocolViolation, "invalid info response"))
}

#[cfg(all(test, unix))]
mod online_upgrade_ipc_tests {
    use super::*;
    #[tokio::test]
    async fn actual_idle_daemon_shutdown_via_owner_ipc() -> Result<(), Box<dyn std::error::Error>> {
        use crate::shared_daemon::SharedDaemonClient;
        let dir = tempfile::Builder::new()
            .prefix("db-upd-")
            .tempdir_in("/tmp")?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
        let endpoint = dir.path().join("core.sock");
        let daemon_endpoint = endpoint.clone();
        let mut daemon = tokio::spawn(async move { run_daemon(&daemon_endpoint).await });
        let client = SharedDaemonClient::at(endpoint);
        let readiness = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if client.endpoint_present()? {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Ok::<(), DomainError>(())
        });
        tokio::select! {
            result=&mut daemon => return Err(format!("daemon exited before readiness: {:?}",result?).into()),
            result=readiness => result??,
        }
        assert!(client.sessions().await?.sessions.is_empty());
        client.shutdown_idle_for_update().await?;
        tokio::time::timeout(Duration::from_secs(5), &mut daemon).await???;
        assert!(!client.endpoint_present()?);
        Ok(())
    }
}
