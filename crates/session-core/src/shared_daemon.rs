//! Typed client for the existing authenticated same-user daemon IPC.
//! No network fallback, no implicit daemon start, and no access to target
//! capabilities beyond the already granted session and per-action owner approvals.
use crate::{
    daemon::{
        default_socket_path, send_daemon_connect, send_daemon_request, ChangeDaemonOperation,
        ConnectCredential, DaemonRequest, EnvironmentBaselineOperation, SessionSummary,
        TerminalDaemonOperation, TransferDaemonOperation,
    },
    DaemonTaskList,
};
use agentlink_application::workflow_runner::{WorkflowActiveTask, WorkflowBudget};
use agentlink_application::FingerprintVerifier;
use agentlink_domain::{
    Capability, DomainError, ErrorCode, RequestId, SessionId, TaskId, TaskState,
};
use agentlink_protocol::{ActionSummary, TaskAcceptedBody, TaskLogsResponseBody, TaskStatusBody};
use agentlink_transport::{NetworkPolicy, TransportPreference};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

pub struct SharedConnectOptions {
    pub request_id: RequestId,
    pub relay_url: String,
    pub stun_endpoint: Option<agentlink_transport::relay_client::StunEndpoint>,
    pub turn_config: Option<agentlink_transport::relay_client::TurnConfig>,
    pub policy: NetworkPolicy,
    pub alias: String,
    pub profile: String,
    pub device_id: agentlink_domain::DeviceId,
    pub target_device_id: agentlink_domain::DeviceId,
    pub invite_code: String,
    pub capabilities: BTreeSet<Capability>,
    pub ephemeral_test: bool,
}
/// GUI workspace operations only. Lifecycle and raw daemon administration are
/// deliberately not representable by this interface. All operations bind the
/// selected session at the IPC boundary; the target remains the authority.
#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "operation", content = "body", rename_all = "snake_case")]
pub enum SharedWorkspaceOperation {
    Network(crate::network::NetworkOperation),
    Info,
    ComputerOperate {
        request_id: RequestId,
        operation: agentlink_protocol::ComputerOperation,
    },
    BrowserCheckTools {
        request_id: RequestId,
    },
    BrowserOperate {
        request_id: RequestId,
        operation: agentlink_protocol::BrowserOperation,
    },
    BrowserRead {
        request_id: RequestId,
        request: agentlink_protocol::BrowserReadRequest,
    },
    EnvironmentBaseline(EnvironmentBaselineOperation),
    PrecheckWorkflow {
        plan: agentlink_protocol::WorkflowPlan,
        #[serde(default)]
        budget: Option<WorkflowBudget>,
    },
    ExportEngineeringSupport {
        content_sha256: String,
        out: PathBuf,
    },
    WorkflowTemplate(WorkflowTemplateOperation),
    AllocateWorkflowJournal {
        plan_id: RequestId,
    },
    ListWorkflowJournals,
    WorkflowHandoff {
        journal: PathBuf,
        request_id: Option<RequestId>,
        remaining_plan: Option<PathBuf>,
    },
    RunWorkflow {
        plan: agentlink_protocol::WorkflowPlan,
        journal: PathBuf,
    },
    RunBudgetedWorkflow {
        plan: agentlink_protocol::WorkflowPlan,
        journal: PathBuf,
        budget: WorkflowBudget,
    },
    StopWorkflowAfterCurrent {
        journal: PathBuf,
        plan_id: RequestId,
    },
    CancelWorkflowCurrentTask {
        journal: PathBuf,
        plan_id: RequestId,
        task_id: TaskId,
    },
    InspectWorkflow {
        journal: PathBuf,
    },
    CompareEnvironment {
        request: agentlink_protocol::EnvironmentRequest,
        local_project: Option<PathBuf>,
    },
    Actions,
    Run {
        request_id: RequestId,
        action_name: String,
    },
    History {
        task_id: TaskId,
    },
    HistoryByRequest {
        request_id: RequestId,
    },
    ListFiles {
        cursor: Option<String>,
        limit: Option<u16>,
        path: String,
    },
    Push {
        local: PathBuf,
        remote: String,
        preview: bool,
    },
    PushDirectoryAuto {
        local: PathBuf,
        remote: String,
        local_relative: String,
    },
    PullDirectoryAuto {
        local: PathBuf,
        remote: String,
        local_relative: String,
    },
    PushAuto {
        local: PathBuf,
        remote: String,
    },
    PushResumable {
        local: PathBuf,
        remote: String,
        transfer_id: RequestId,
        resume: bool,
        pause_after_bytes: Option<u64>,
    },
    Pull {
        remote: String,
        local: PathBuf,
    },
    PullAuto {
        remote: String,
        local: PathBuf,
    },
    PullResumable {
        remote: String,
        local: PathBuf,
        transfer_id: RequestId,
        resume: bool,
        pause_after_bytes: Option<u64>,
    },
    Terminal(TerminalDaemonOperation),
    Change(ChangeDaemonOperation),
    Transfers,
    TransferObservations,
    TransferControl(TransferDaemonOperation),
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowTemplateOperation {
    Create {
        draft: agentlink_application::workflow_store::templates::WorkflowTemplateDraft,
    },
    Revise {
        template_id: RequestId,
        expected_revision: u32,
        expected_sha256: String,
        draft: agentlink_application::workflow_store::templates::WorkflowTemplateDraft,
    },
    List,
    Read {
        template_id: RequestId,
        revision: u32,
    },
    Instantiate {
        template_id: RequestId,
        revision: u32,
        expected_sha256: String,
        selections:
            Vec<agentlink_application::workflow_store::templates::WorkflowTemplateSelection>,
    },
}
impl WorkflowTemplateOperation {
    pub fn requires_registry(&self) -> bool {
        matches!(self, Self::Instantiate { .. })
    }
}
pub fn baseline_needs_session(op: &EnvironmentBaselineOperation) -> bool {
    !matches!(
        op,
        EnvironmentBaselineOperation::List
            | EnvironmentBaselineOperation::Read { .. }
            | EnvironmentBaselineOperation::Compare { .. }
            | EnvironmentBaselineOperation::SupportPreviewRead { .. }
    )
}
pub fn verify_baseline_session(
    op: &EnvironmentBaselineOperation,
    selected: SessionId,
) -> Result<(), DomainError> {
    let actual = match op {
        EnvironmentBaselineOperation::CompareDevices { selection } => {
            Some(selection.reference.session_id)
        }
        EnvironmentBaselineOperation::Capture { session_id, .. }
        | EnvironmentBaselineOperation::OfflineRecheck { session_id, .. }
        | EnvironmentBaselineOperation::Options { session_id }
        | EnvironmentBaselineOperation::Verify { session_id, .. }
        | EnvironmentBaselineOperation::AssistanceCase { session_id, .. }
        | EnvironmentBaselineOperation::RepairReport { session_id, .. }
        | EnvironmentBaselineOperation::EngineeringHealth { session_id, .. }
        | EnvironmentBaselineOperation::CompareCandidates { session_id, .. }
        | EnvironmentBaselineOperation::SupportPackage { session_id, .. } => Some(*session_id),
        EnvironmentBaselineOperation::List
        | EnvironmentBaselineOperation::Read { .. }
        | EnvironmentBaselineOperation::Compare { .. }
        | EnvironmentBaselineOperation::SupportPreviewRead { .. } => None,
    };
    if actual.is_some_and(|s| s != selected) {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "baseline operation belongs to another session",
        ));
    }
    Ok(())
}
fn absolute(local: PathBuf) -> Result<PathBuf, DomainError> {
    if !local.is_absolute() {
        return Err(DomainError::invalid_argument(
            "select an absolute local path",
        ));
    }
    Ok(local)
}
#[derive(Clone)]
pub struct SharedDaemonClient {
    endpoint: PathBuf,
}
#[cfg(any(unix, windows))]
#[derive(Debug, Deserialize, Serialize)]
pub struct SharedDeviceDirectory {
    pub devices: Vec<crate::DeviceDirectoryRow>,
    pub manager_running: bool,
}
#[derive(Debug, Deserialize, Serialize)]
pub struct SharedSessionList {
    pub sessions: Vec<SessionSummary>,
    #[serde(default)]
    pub ended: Vec<agentlink_application::SessionEnd>,
}
#[derive(Debug, Deserialize, Serialize)]
struct ActionList {
    actions: Vec<ActionSummary>,
}
#[derive(Debug, Deserialize, Serialize)]
pub struct ObservedTask {
    pub status: TaskStatusBody,
    pub logs: TaskLogsResponseBody,
    pub latest_confirmed: bool,
}
#[derive(Debug, Deserialize, Serialize)]
pub struct SharedStopConfirmation {
    pub local_stopped: bool,
    pub remote_acknowledged: bool,
}
impl Default for SharedDaemonClient {
    fn default() -> Self {
        Self {
            endpoint: default_socket_path(),
        }
    }
}
struct SharedWorkflowExecutor<'a> {
    client: &'a SharedDaemonClient,
    session_id: SessionId,
    target_device_id: agentlink_domain::DeviceId,
    target_fingerprint: String,
}
#[async_trait::async_trait]
impl agentlink_application::workflow_runner::WorkflowExecutor for SharedWorkflowExecutor<'_> {
    fn session_id(&self) -> SessionId {
        self.session_id
    }
    fn target_identity(&self) -> (agentlink_domain::DeviceId, String) {
        (self.target_device_id, self.target_fingerprint.clone())
    }
    async fn review(
        &self,
        plan: agentlink_protocol::WorkflowPlan,
    ) -> Result<agentlink_protocol::WorkflowReviewReceipt, DomainError> {
        self.client
            .request(DaemonRequest::ReviewWorkflow {
                session_id: self.session_id,
                plan,
            })
            .await
    }
    async fn submit(
        &self,
        id: RequestId,
        action: &str,
        ctx: agentlink_protocol::WorkflowStepContext,
    ) -> Result<agentlink_application::workflow_runner::WorkflowDispatch, DomainError> {
        use agentlink_application::workflow_runner::WorkflowDispatch as D;
        let result: Result<TaskAcceptedBody, DomainError> = self
            .client
            .request(DaemonRequest::ActionRun {
                session_id: self.session_id,
                request_id: id,
                action_name: action.to_owned(),
                args: Vec::new(),
                workflow: Some(ctx),
            })
            .await;
        match result {
            Ok(value) => Ok(D::Accepted(value)),
            Err(err) => {
                let verified_rejection = self
                    .client
                    .history(None, Some(self.session_id))
                    .await
                    .ok()
                    .is_some_and(|history| {
                        history.pending_actions.iter().any(|r| {
                            r.session_id == self.session_id
                                && r.request_id == id
                                && r.confirmed_task_id.is_none()
                                && r.rejected_code == Some(err.code())
                        })
                    });
                if verified_rejection {
                    Ok(D::Rejected(err))
                } else {
                    Err(err)
                }
            }
        }
    }
    async fn recover_read_only(
        &self,
        request_id: RequestId,
    ) -> Result<agentlink_protocol::TaskHistoryGrantBody, DomainError> {
        self.client
            .request(DaemonRequest::TaskHistoryByRequest {
                session_id: self.session_id,
                original_request_id: request_id,
            })
            .await
    }
    async fn status(&self, id: TaskId) -> Result<TaskStatusBody, DomainError> {
        self.client
            .request(DaemonRequest::TaskStatus {
                session_id: self.session_id,
                task_id: id,
            })
            .await
    }
}
/// Bind the locally recorded accepted step to real remote execution evidence.
/// No absent, unknown or different task is authorized by a local journal.
pub fn verify_workflow_cancel_receipt(
    active: &WorkflowActiveTask,
    status: &TaskStatusBody,
) -> Result<(), DomainError> {
    status.verify_evidence()?;
    if status.task_id != active.task_id
        || status.evidence.as_ref().is_none_or(|e| {
            e.request_id != active.request_id || e.action_name != active.action_name
        })
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "current workflow task evidence mismatch",
        ));
    }
    Ok(())
}
pub fn verify_workflow_cancel_target(
    active: &WorkflowActiveTask,
    status: &TaskStatusBody,
) -> Result<bool, DomainError> {
    verify_workflow_cancel_receipt(active, status)?;
    if status.state.is_terminal() {
        return Ok(false);
    }
    if !matches!(
        status.state,
        TaskState::Accepted | TaskState::Running | TaskState::Cancelling
    ) {
        return Err(DomainError::new(
            ErrorCode::StateUnknown,
            "current workflow task is not confirmed cancellable",
        ));
    }
    Ok(true)
}
impl SharedDaemonClient {
    pub async fn workflow_handoff(
        &self,
        session_id: SessionId,
        journal: &std::path::Path,
        request_id: Option<RequestId>,
        remaining_plan: Option<&std::path::Path>,
    ) -> Result<serde_json::Value, DomainError> {
        let actual = self.session(session_id).await?;
        let exec = SharedWorkflowExecutor {
            client: self,
            session_id,
            target_device_id: actual.target_device_id,
            target_fingerprint: actual.target_fingerprint,
        };
        if request_id.is_some() && remaining_plan.is_some() {
            return Err(DomainError::invalid_argument(
                "select one handoff operation",
            ));
        }
        let value = if let Some(id) = request_id {
            serde_json::to_value(
                agentlink_application::workflow_runner::recover_handoff_step(&exec, journal, id)
                    .await?,
            )
        } else if let Some(out) = remaining_plan {
            serde_json::to_value(
                agentlink_application::workflow_runner::prepare_remaining_plan(&exec, journal, out)
                    .await?,
            )
        } else {
            serde_json::to_value(
                agentlink_application::workflow_runner::preview_handoff_async(&exec, journal)
                    .await?,
            )
        };
        value.map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot encode handoff"))
    }
    pub async fn run_workflow(
        &self,
        session_id: SessionId,
        plan: agentlink_protocol::WorkflowPlan,
        journal: &std::path::Path,
    ) -> Result<serde_json::Value, DomainError> {
        self.run_workflow_with_budget(session_id, plan, journal, WorkflowBudget::default())
            .await
    }
    pub async fn run_workflow_with_budget(
        &self,
        session_id: SessionId,
        plan: agentlink_protocol::WorkflowPlan,
        journal: &std::path::Path,
        budget: WorkflowBudget,
    ) -> Result<serde_json::Value, DomainError> {
        let actual = self.session(session_id).await?;
        agentlink_application::workflow_runner::run_workflow_with_budget(
            &SharedWorkflowExecutor {
                client: self,
                session_id,
                target_device_id: actual.target_device_id,
                target_fingerprint: actual.target_fingerprint,
            },
            plan,
            journal,
            budget,
        )
        .await
    }
    pub async fn cancel_workflow_current_task(
        &self,
        session_id: SessionId,
        journal: &std::path::Path,
        plan_id: RequestId,
        task_id: TaskId,
    ) -> Result<serde_json::Value, DomainError> {
        let active = agentlink_application::workflow_runner::current_workflow_task(
            journal, session_id, plan_id, task_id,
        )
        .await?;
        let status: TaskStatusBody = self
            .request(DaemonRequest::TaskStatus {
                session_id,
                task_id,
            })
            .await?;
        let needed = verify_workflow_cancel_target(&active, &status)?;
        if !needed {
            return Ok(serde_json::json!({"cancel_requested":false,"status":status}));
        }
        // Same-session receipt check and target's control authorization are
        // still required. The journal is only an additional identity fence.
        let result = self.cancel(session_id, task_id).await?;
        verify_workflow_cancel_receipt(&active, &result)?;
        Ok(serde_json::json!({"cancel_requested":true,"status":result}))
    }
    pub async fn baseline_store(
        &self,
    ) -> Result<agentlink_application::diagnostics::history::BaselineStore, DomainError> {
        let endpoint = self.endpoint.clone();
        let root = tokio::task::spawn_blocking(move || {
            #[cfg(unix)]
            let root = agentlink_local_ipc::ipc_unix::prepare_metadata_parent(&endpoint)?;
            #[cfg(windows)]
            let root = agentlink_local_ipc::ipc_windows::prepare_metadata_parent(&endpoint)?;
            #[cfg(any(unix, windows))]
            {
                agentlink_storage::verify_private_directory(&root)?;
                Ok::<PathBuf, DomainError>(root)
            }
            #[cfg(not(any(unix, windows)))]
            Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "baseline local storage unsupported",
            ))
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "baseline local directory unavailable",
            )
        })??;
        Ok(agentlink_application::diagnostics::history::BaselineStore::new(root))
    }
    pub async fn environment_baseline(
        &self,
        selected: SessionId,
        op: EnvironmentBaselineOperation,
    ) -> Result<serde_json::Value, DomainError> {
        verify_baseline_session(&op, selected)?;
        if baseline_needs_session(&op) {
            return self
                .request(DaemonRequest::EnvironmentBaseline { operation: op })
                .await;
        }
        let store = self.baseline_store().await?;
        let value = match op {
            EnvironmentBaselineOperation::List => serde_json::to_value(store.list().await?),
            EnvironmentBaselineOperation::Read { id } => {
                serde_json::to_value(store.read(id).await?)
            }
            EnvironmentBaselineOperation::SupportPreviewRead { content_sha256 } => {
                serde_json::to_value(store.read_support_preview(content_sha256).await?)
            }
            EnvironmentBaselineOperation::Compare { before, after } => {
                serde_json::to_value(store.compare(before, after).await?)
            }
            _ => {
                return Err(DomainError::invalid_argument(
                    "expected local baseline query",
                ))
            }
        };
        value
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "cannot encode baseline result"))
    }
    #[must_use]
    pub fn at(endpoint: PathBuf) -> Self {
        Self { endpoint }
    }
    async fn request<T: DeserializeOwned>(&self, request: DaemonRequest) -> Result<T, DomainError> {
        let value = send_daemon_request(&self.endpoint, &request).await?;
        serde_json::from_value(value).map_err(|_| {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid shared daemon receipt",
            )
        })
    }
    pub fn endpoint_present(&self) -> Result<bool, DomainError> {
        #[cfg(windows)]
        return crate::ipc_windows::listener_present(&self.endpoint);
        #[cfg(unix)]
        return match std::fs::symlink_metadata(&self.endpoint) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "cannot inspect local IPC endpoint",
            )),
        };
        #[cfg(not(any(unix, windows)))]
        Err(DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "local IPC unsupported",
        ))
    }
    pub async fn require_connect_support(&self) -> Result<(), DomainError> {
        let response = send_daemon_request(&self.endpoint, &DaemonRequest::Ping).await?;
        if response["target_bound_connect"] != true
            || response["connect_attempt_cancellation"] != true
            || response["credential_binding"] != true
            || response["shared_workspace"] != true
            || response["durable_stop_intents"] != true
        {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "请升级本机 AgentLink 并重新打开，再使用设备 ID 和协助码连接。",
            ));
        }
        Ok(())
    }
    pub async fn require_custom_stun_support(&self, hostname: bool) -> Result<(), DomainError> {
        let response = send_daemon_request(&self.endpoint, &DaemonRequest::Ping).await?;
        if response["custom_stun_endpoint"] != true
            || (hostname && response["custom_stun_hostname"] != true)
        {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "请重新打开新版 AgentLink 后再使用自定义 STUN。",
            ));
        }
        Ok(())
    }
    pub async fn require_custom_turn_support(&self, hostname: bool) -> Result<(), DomainError> {
        let response = send_daemon_request(&self.endpoint, &DaemonRequest::Ping).await?;
        if response["custom_turn_config"] != true
            || (hostname && response["custom_turn_hostname"] != true)
        {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "请重新打开新版 AgentLink 后再使用 TURN。",
            ));
        }
        Ok(())
    }
    pub async fn connect(
        &self,
        options: SharedConnectOptions,
        verifier: &dyn FingerprintVerifier,
    ) -> Result<SessionSummary, DomainError> {
        self.require_connect_support().await?;
        if let Some(config) = &options.turn_config {
            self.require_custom_turn_support(config.endpoint().is_hostname())
                .await?;
        }
        if let Some(endpoint) = &options.stun_endpoint {
            self.require_custom_stun_support(endpoint.is_hostname())
                .await?;
        }
        send_daemon_connect(
            &self.endpoint,
            &DaemonRequest::Connect {
                target_device_id: options.target_device_id,
                connect_request_id: Some(options.request_id),
                relay_url: options.relay_url,
                stun_endpoint: options.stun_endpoint,
                turn_config: options.turn_config,
                policy: options.policy,
                preference: TransportPreference::Auto,
                alias: options.alias,
                profile: options.profile,
                credential: ConnectCredential::Desktop {
                    device_id: options.device_id,
                },
                ephemeral_test: options.ephemeral_test,
                invite_code: options.invite_code,
                requested_capabilities: options.capabilities,
            },
            verifier,
        )
        .await
    }
    pub async fn cancel_connect(
        &self,
        request_id: RequestId,
    ) -> Result<SharedStopConfirmation, DomainError> {
        let result: SharedStopConfirmation = self
            .request(DaemonRequest::CancelConnect { request_id })
            .await?;
        if !result.local_stopped {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "shared connect cancellation not confirmed",
            ));
        }
        Ok(result)
    }
    pub async fn changes(
        &self,
        cursor: Option<crate::events::EventCursor>,
        wait_ms: u64,
    ) -> Result<crate::events::ChangeBatch, DomainError> {
        self.request(DaemonRequest::WatchChanges { cursor, wait_ms })
            .await
    }
    /// Explicit local idle stop, also used before installing an update. Older
    /// daemons fail closed; never fall back to forcing a live session to stop.
    pub async fn shutdown_idle_for_update(&self) -> Result<(), DomainError> {
        if !self.endpoint_present()? {
            return Ok(());
        }
        let result: serde_json::Value = self.request(DaemonRequest::ShutdownIdle).await?;
        if result["shutting_down"] != true {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "idle core shutdown unconfirmed",
            ));
        }
        for _ in 0..50 {
            if !self.endpoint_present()? {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Err(DomainError::new(
            ErrorCode::Timeout,
            "idle core did not stop; retry after checking the local core",
        ))
    }
    pub async fn last_mcp_check(&self) -> Result<Option<crate::daemon::McpReceipt>, DomainError> {
        self.request(DaemonRequest::McpLastCheck).await
    }
    #[cfg(any(unix, windows))]
    pub async fn peer_connectivity(
        &self,
        session_id: SessionId,
    ) -> Result<crate::connectivity::PeerReceipt, DomainError> {
        self.request(DaemonRequest::PeerConnectivity { session_id })
            .await
    }
    pub async fn sessions(&self) -> Result<SharedSessionList, DomainError> {
        self.request(DaemonRequest::SessionList).await
    }
    pub async fn session(&self, session_id: SessionId) -> Result<SessionSummary, DomainError> {
        self.request(DaemonRequest::SessionShow { session_id })
            .await
    }
    #[cfg(any(unix, windows))]
    pub async fn devices(&self) -> Result<SharedDeviceDirectory, DomainError> {
        if self.endpoint_present()? {
            return Ok(SharedDeviceDirectory {
                devices: self.request(DaemonRequest::DeviceList).await?,
                manager_running: true,
            });
        }
        let endpoint = self.endpoint.clone();
        let devices =
            tokio::task::spawn_blocking(move || crate::device_book::DeviceBook::inspect(&endpoint))
                .await
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::StateUnknown,
                        "local device inspection unavailable",
                    )
                })??;
        Ok(SharedDeviceDirectory {
            devices,
            manager_running: false,
        })
    }
    pub async fn bind_device(
        &self,
        session_id: SessionId,
        label: Option<String>,
    ) -> Result<(), DomainError> {
        self.request(DaemonRequest::BindDevice { session_id, label })
            .await
    }
    pub async fn unbind_device(
        &self,
        device_id: agentlink_domain::DeviceId,
    ) -> Result<(), DomainError> {
        self.request(DaemonRequest::UnbindDevice { device_id })
            .await
    }
    #[cfg(any(unix, windows))]
    pub async fn history(
        &self,
        device_id: Option<agentlink_domain::DeviceId>,
        session_id: Option<SessionId>,
    ) -> Result<crate::HistoryView, DomainError> {
        if self.endpoint_present()? {
            return self
                .request(DaemonRequest::HistoryList {
                    device_id,
                    session_id,
                })
                .await;
        }
        let endpoint = self.endpoint.clone();
        tokio::task::spawn_blocking(move || {
            crate::controller_history::HistoryStore::inspect(&endpoint, device_id, session_id)
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local history inspection unavailable",
            )
        })?
    }
    pub async fn forget_history(&self, session_id: SessionId) -> Result<usize, DomainError> {
        self.request(DaemonRequest::HistoryForget { session_id })
            .await
    }
    pub async fn tasks(&self, session_id: SessionId) -> Result<DaemonTaskList, DomainError> {
        self.request(DaemonRequest::TaskList { session_id }).await
    }
    pub async fn actions(&self, session_id: SessionId) -> Result<Vec<ActionSummary>, DomainError> {
        Ok(self
            .request::<ActionList>(DaemonRequest::ActionList { session_id })
            .await?
            .actions)
    }
    pub async fn run(
        &self,
        session_id: SessionId,
        request_id: RequestId,
        action_name: String,
    ) -> Result<TaskAcceptedBody, DomainError> {
        // No extra arguments synthesized by the desktop observer; the exact
        // request ID is shared by CLI and GUI for idempotent retry.
        self.request(DaemonRequest::ActionRun {
            session_id,
            request_id,
            action_name,
            args: vec![],
            workflow: None,
        })
        .await
    }
    pub async fn observe_task(
        &self,
        session_id: SessionId,
        task_id: TaskId,
    ) -> Result<ObservedTask, DomainError> {
        self.observe_task_window(session_id, task_id, None, 4096)
            .await
    }
    pub async fn observe_task_page(
        &self,
        session_id: SessionId,
        task_id: TaskId,
        offset: u64,
        limit: usize,
    ) -> Result<ObservedTask, DomainError> {
        self.observe_task_window(session_id, task_id, Some(offset), limit)
            .await
    }
    pub async fn search_task_logs(
        &self,
        session_id: SessionId,
        task_id: TaskId,
        request: agentlink_protocol::LogSearchRequest,
    ) -> Result<agentlink_protocol::LogSearchPage, DomainError> {
        if !self
            .tasks(session_id)
            .await?
            .tasks
            .iter()
            .any(|row| row.task_id == task_id && row.session_id == session_id)
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "task receipt not in selected shared session",
            ));
        }
        self.request(DaemonRequest::TaskLogSearch {
            session_id,
            task_id,
            request,
        })
        .await
    }
    async fn observe_task_window(
        &self,
        session_id: SessionId,
        task_id: TaskId,
        offset: Option<u64>,
        limit: usize,
    ) -> Result<ObservedTask, DomainError> {
        let receipts = self.tasks(session_id).await?;
        if !receipts
            .tasks
            .iter()
            .any(|row| row.task_id == task_id && row.session_id == session_id)
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "task receipt not in selected shared session",
            ));
        }
        let status: TaskStatusBody = self
            .request(DaemonRequest::TaskStatus {
                session_id,
                task_id,
            })
            .await?;
        if status.task_id != task_id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "shared task status identity mismatch",
            ));
        }
        let limit = limit.clamp(1, 4096);
        let offset = match offset {
            Some(offset) => offset,
            None => {
                let probe: TaskLogsResponseBody = self
                    .request(DaemonRequest::TaskLogs {
                        session_id,
                        task_id,
                        offset: 0,
                        limit: 1,
                        after_seq: None,
                    })
                    .await?;
                if probe.task_id != task_id {
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "shared task log probe mismatch",
                    ));
                }
                probe
                    .total_output_bytes
                    .unwrap_or(0)
                    .saturating_sub(limit as u64)
            }
        };
        let logs: TaskLogsResponseBody = self
            .request(DaemonRequest::TaskLogs {
                session_id,
                task_id,
                offset,
                limit,
                after_seq: None,
            })
            .await?;
        if logs.task_id != task_id
            || logs.next_offset < logs.offset
            || logs.next_offset.saturating_sub(logs.offset) != logs.data.len() as u64
        {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "shared task log cursor or identity mismatch",
            ));
        }
        Ok(ObservedTask {
            status,
            latest_confirmed: logs.total_output_bytes == Some(logs.next_offset),
            logs,
        })
    }
    pub async fn cancel(
        &self,
        session_id: SessionId,
        task_id: TaskId,
    ) -> Result<TaskStatusBody, DomainError> {
        let receipts = self.tasks(session_id).await?;
        if !receipts.tasks.iter().any(|row| {
            row.task_id == task_id && row.session_id == session_id && !row.history_read_only
        }) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "task cannot be cancelled in this shared session",
            ));
        }
        self.request(DaemonRequest::TaskCancel {
            session_id,
            task_id,
        })
        .await
    }
    pub async fn workspace(
        &self,
        session_id: SessionId,
        operation: SharedWorkspaceOperation,
    ) -> Result<serde_json::Value, DomainError> {
        use SharedWorkspaceOperation::*;
        let request = match operation {
            Network(operation) => DaemonRequest::Network {
                session_id,
                operation,
            },
            Info => DaemonRequest::Info { session_id },
            ComputerOperate {
                request_id,
                operation,
            } => DaemonRequest::ComputerOperate {
                session_id,
                request_id,
                operation,
            },
            BrowserCheckTools { request_id } => DaemonRequest::BrowserFormCheck {
                session_id,
                request_id,
            },
            BrowserOperate {
                request_id,
                operation,
            } => DaemonRequest::BrowserOperate {
                session_id,
                request_id,
                operation,
            },
            BrowserRead {
                request_id,
                request,
            } => DaemonRequest::BrowserRead {
                session_id,
                request_id,
                request,
            },
            EnvironmentBaseline(op) => return self.environment_baseline(session_id, op).await,
            PrecheckWorkflow { plan, budget } => {
                let report = self
                    .precheck_workflow(session_id, &plan, budget.unwrap_or_default())
                    .await?;
                return serde_json::to_value(report).map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "cannot encode precheck report")
                });
            }
            ExportEngineeringSupport { .. } => {
                return Err(DomainError::invalid_argument(
                    "desktop-local confirmed support export",
                ))
            }
            WorkflowTemplate(_) => {
                return Err(DomainError::invalid_argument(
                    "desktop-local workflow template operation",
                ))
            }
            AllocateWorkflowJournal { .. } | ListWorkflowJournals => {
                return Err(DomainError::invalid_argument(
                    "desktop-local workflow journal operation",
                ));
            }
            WorkflowHandoff {
                journal,
                request_id,
                remaining_plan,
            } => {
                return self
                    .workflow_handoff(session_id, &journal, request_id, remaining_plan.as_deref())
                    .await
            }
            RunWorkflow { plan, journal } => {
                return Box::pin(self.run_workflow(session_id, plan, &journal)).await
            }
            RunBudgetedWorkflow {
                plan,
                journal,
                budget,
            } => {
                return Box::pin(self.run_workflow_with_budget(session_id, plan, &journal, budget))
                    .await;
            }
            StopWorkflowAfterCurrent { journal, plan_id } => {
                return agentlink_application::workflow_runner::request_stop_after_current(
                    &journal, session_id, plan_id,
                )
                .await;
            }
            CancelWorkflowCurrentTask {
                journal,
                plan_id,
                task_id,
            } => {
                return self
                    .cancel_workflow_current_task(session_id, &journal, plan_id, task_id)
                    .await;
            }
            InspectWorkflow { journal } => {
                return agentlink_application::workflow_runner::inspect_journal_async(&journal)
                    .await
            }
            CompareEnvironment {
                request,
                local_project,
            } => DaemonRequest::CompareEnvironment {
                session_id,
                request,
                local_project,
            },
            Actions => {
                return serde_json::to_value(self.actions(session_id).await?).map_err(|_| {
                    DomainError::new(ErrorCode::InternalError, "cannot encode actions")
                })
            }
            Run {
                request_id,
                action_name,
            } => {
                return serde_json::to_value(self.run(session_id, request_id, action_name).await?)
                    .map_err(|_| {
                        DomainError::new(ErrorCode::InternalError, "cannot encode task receipt")
                    })
            }
            History { task_id } => DaemonRequest::TaskHistory {
                session_id,
                task_id,
            },
            HistoryByRequest { request_id } => DaemonRequest::TaskHistoryByRequest {
                session_id,
                original_request_id: request_id,
            },
            ListFiles {
                path,
                cursor,
                limit,
            } => DaemonRequest::FileList {
                cursor,
                limit,
                session_id,
                root_id: "PROJECT".into(),
                path,
            },
            Push {
                local,
                remote,
                preview,
            } => DaemonRequest::FilePush {
                session_id,
                local_file: absolute(local)?,
                root_id: "PROJECT".into(),
                to: remote,
                dry_run: preview,
            },
            PushDirectoryAuto {
                local,
                remote,
                local_relative: _,
            } => DaemonRequest::FilePushDirectoryAuto {
                session_id,
                source_directory: absolute(local)?,
                to: remote,
            },
            PullDirectoryAuto {
                local,
                remote,
                local_relative: _,
            } => DaemonRequest::FilePullAuto {
                session_id,
                root_id: agentlink_protocol::DIRECTORY_TRANSFER_ROOT.into(),
                from: remote,
                to: absolute(local)?,
            },
            PushAuto { local, remote } => DaemonRequest::FilePushAuto {
                session_id,
                local_file: absolute(local)?,
                root_id: "PROJECT".into(),
                to: remote,
            },
            PushResumable {
                local,
                remote,
                transfer_id,
                resume,
                pause_after_bytes,
            } => DaemonRequest::FilePushResumable {
                session_id,
                local_file: absolute(local)?,
                root_id: "PROJECT".into(),
                to: remote,
                transfer_id,
                resume,
                pause_after_bytes,
            },
            Pull { remote, local } => DaemonRequest::FilePull {
                session_id,
                root_id: "PROJECT".into(),
                from: remote,
                to: absolute(local)?,
            },
            PullAuto { remote, local } => DaemonRequest::FilePullAuto {
                session_id,
                root_id: "PROJECT".into(),
                from: remote,
                to: absolute(local)?,
            },
            PullResumable {
                remote,
                local,
                transfer_id,
                resume,
                pause_after_bytes,
            } => DaemonRequest::FilePullResumable {
                session_id,
                root_id: "PROJECT".into(),
                from: remote,
                to: absolute(local)?,
                transfer_id,
                resume,
                pause_after_bytes,
            },
            Terminal(operation) => DaemonRequest::Terminal {
                session_id,
                operation,
            },
            Change(operation) => DaemonRequest::Change {
                session_id,
                operation,
            },
            Transfers => DaemonRequest::TransferList { session_id },
            TransferObservations => DaemonRequest::TransferObservations { session_id },
            TransferControl(operation) => DaemonRequest::TransferControl {
                session_id,
                operation,
            },
        };
        self.request(request).await
    }
    pub async fn local_pull_receipts(
        &self,
    ) -> Result<Vec<agentlink_storage::LocalPullReceipt>, DomainError> {
        self.request(DaemonRequest::LocalPullReceipts).await
    }
    pub async fn discard_local_pull(&self, transfer_id: RequestId) -> Result<(), DomainError> {
        self.request(DaemonRequest::DiscardLocalPull { transfer_id })
            .await
    }
    pub async fn stop(&self, session_id: SessionId) -> Result<SharedStopConfirmation, DomainError> {
        // Always re-read the actual registry even if the first receipt was
        // lost. A transport error never implies session revocation.
        let _ = send_daemon_request(
            &self.endpoint,
            &DaemonRequest::Disconnect {
                session_id,
                reason: "desktop_owner_stop".into(),
            },
        )
        .await;
        let sessions = self.sessions().await?;
        if sessions.sessions.iter().any(|s| s.session_id == session_id) {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "shared session stop not confirmed",
            ));
        }
        Ok(SharedStopConfirmation {
            local_stopped: true,
            remote_acknowledged: false,
        })
    }
}

#[cfg(test)]
mod engineering_scope_tests {
    use super::*;
    use agentlink_application::diagnostics::history::engineering::{
        support::SupportSelection, CandidateSelection, HealthProfile, HealthSelection,
    };
    #[test]
    fn engineering_remote_selections_are_bound_before_dispatch() {
        let session = SessionId::new();
        let other = SessionId::new();
        let id = RequestId::new();
        let ops = [
            EnvironmentBaselineOperation::EngineeringHealth {
                session_id: other,
                selection: HealthSelection {
                    current: id,
                    reference: None,
                    profile: HealthProfile::default(),
                    checks: vec![],
                },
            },
            EnvironmentBaselineOperation::CompareCandidates {
                session_id: other,
                selection: CandidateSelection {
                    baseline_id: id,
                    candidates: vec![],
                },
            },
            EnvironmentBaselineOperation::SupportPackage {
                session_id: other,
                selection: Box::new(SupportSelection {
                    current: id,
                    health: None,
                    candidates: None,
                    repair: None,
                    include_redacted_log_excerpts: false,
                    confirm_scope: true,
                }),
            },
        ];
        for op in ops {
            assert!(baseline_needs_session(&op));
            assert!(verify_baseline_session(&op, session).is_err());
        }
        let local = EnvironmentBaselineOperation::SupportPreviewRead {
            content_sha256: "00".repeat(32),
        };
        assert!(!baseline_needs_session(&local));
        assert!(verify_baseline_session(&local, session).is_ok());
    }
}
