//! Shared workflow controller: one durable intent, actual per-step approvals and verified completion.
mod journal;
mod stop;
#[cfg(test)]
#[path = "workflow_runner/stop_tests.rs"]
mod stop_tests;
use async_trait::async_trait;
use devbridge_domain::{DeviceId, DomainError, ErrorCode, RequestId, SessionId, TaskId, TaskState};
use devbridge_protocol::{
    TaskAcceptedBody, TaskStatusBody, WorkflowPlan, WorkflowReviewReceipt, WorkflowStepContext,
};
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
    time::Duration,
};
pub enum WorkflowDispatch {
    Accepted(TaskAcceptedBody),
    Rejected(DomainError),
}
#[async_trait]
pub trait WorkflowExecutor: Send + Sync {
    fn session_id(&self) -> SessionId;
    fn target_identity(&self) -> (DeviceId, String);
    async fn review(&self, plan: WorkflowPlan) -> Result<WorkflowReviewReceipt, DomainError>;
    async fn submit(
        &self,
        id: RequestId,
        action: &str,
        ctx: WorkflowStepContext,
    ) -> Result<WorkflowDispatch, DomainError>;
    async fn status(&self, id: TaskId) -> Result<TaskStatusBody, DomainError>;
    async fn recover_read_only(
        &self,
        request_id: RequestId,
    ) -> Result<devbridge_protocol::TaskHistoryGrantBody, DomainError>;
}
#[async_trait]
impl WorkflowExecutor for crate::ControllerSession {
    fn session_id(&self) -> SessionId {
        self.session_id
    }
    fn target_identity(&self) -> (DeviceId, String) {
        (self.target_device_id, self.target_fingerprint.clone())
    }
    async fn review(&self, plan: WorkflowPlan) -> Result<WorkflowReviewReceipt, DomainError> {
        self.review_workflow(plan).await
    }
    async fn submit(
        &self,
        id: RequestId,
        action: &str,
        ctx: WorkflowStepContext,
    ) -> Result<WorkflowDispatch, DomainError> {
        match self.submit_workflow_step(id, action, ctx).await? {
            crate::controller_tasks::TaskSubmissionReceipt::Accepted(value) => {
                Ok(WorkflowDispatch::Accepted(value))
            }
            crate::controller_tasks::TaskSubmissionReceipt::Rejected(err) => {
                Ok(WorkflowDispatch::Rejected(err))
            }
        }
    }
    async fn status(&self, id: TaskId) -> Result<TaskStatusBody, DomainError> {
        self.task_status(id).await
    }
    async fn recover_read_only(
        &self,
        request_id: RequestId,
    ) -> Result<devbridge_protocol::TaskHistoryGrantBody, DomainError> {
        self.request_task_history_by_request(request_id).await
    }
}
fn io_error(msg: &str) -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, msg)
}
fn create_private(path: &Path) -> Result<File, DomainError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| {
        DomainError::new(
            ErrorCode::RequestConflict,
            "cannot create new workflow file; existing data is never overwritten",
        )
    })
}
fn append(file: &mut File, value: &Value) -> Result<(), DomainError> {
    serde_json::to_writer(&mut *file, value)
        .map_err(|_| io_error("workflow journal encoding failed"))?;
    file.write_all(b"\n")
        .and_then(|()| file.sync_data())
        .map_err(|_| io_error("workflow journal persistence not confirmed; no further step sent"))
}
fn read_bounded(path: &Path, limit: u64) -> Result<String, DomainError> {
    let file = File::open(path)
        .map_err(|_| DomainError::invalid_argument("workflow file inaccessible"))?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= limit)
    {
        return Err(DomainError::invalid_argument(
            "workflow file too large or not regular",
        ));
    }
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|_| DomainError::invalid_argument("invalid workflow UTF-8 file"))?;
    if text.len() as u64 > limit {
        return Err(DomainError::invalid_argument("workflow file too large"));
    }
    Ok(text)
}

pub fn load_plan(path: &Path) -> Result<WorkflowPlan, DomainError> {
    let plan: WorkflowPlan = serde_json::from_str(&read_bounded(path, 64 * 1024)?)
        .map_err(|_| DomainError::invalid_argument("invalid workflow plan"))?;
    plan.digest()?;
    Ok(plan)
}
pub fn save_new_plan(path: &Path, plan: &WorkflowPlan) -> Result<Value, DomainError> {
    plan.digest()?;
    let mut file = create_private(path)?;
    let value = serde_json::to_value(plan).map_err(|_| io_error("plan encoding failed"))?;
    append(&mut file, &value)?;
    Ok(value)
}
pub fn inspect_journal(path: &Path) -> Result<Value, DomainError> {
    Ok(journal::Trace::read(path)?.report())
}
async fn blocking<T: Send + 'static>(
    op: impl FnOnce() -> Result<T, DomainError> + Send + 'static,
) -> Result<T, DomainError> {
    tokio::task::spawn_blocking(op)
        .await
        .map_err(|_| io_error("workflow storage operation did not complete"))?
}
pub async fn load_plan_async(path: &Path) -> Result<WorkflowPlan, DomainError> {
    let path = path.to_owned();
    blocking(move || load_plan(&path)).await
}
pub async fn save_new_plan_async(path: &Path, plan: &WorkflowPlan) -> Result<Value, DomainError> {
    let path = path.to_owned();
    let plan = plan.clone();
    blocking(move || save_new_plan(&path, &plan)).await
}
pub async fn inspect_journal_async(path: &Path) -> Result<Value, DomainError> {
    let owned = path.to_owned();
    blocking(move || inspect_journal(&owned)).await
}
/// Limits only future dispatch claims (including time spent awaiting human
/// review or observing earlier steps). They do not cancel running work or
/// replace target-side authorization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkflowBudget {
    pub max_actions: Option<u8>,
    pub max_elapsed_seconds: Option<u64>,
}
impl WorkflowBudget {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.max_actions.is_some_and(|n| !(1..=8).contains(&n))
            || self
                .max_elapsed_seconds
                .is_some_and(|n| !(1..=28_800).contains(&n))
        {
            return Err(DomainError::invalid_argument(
                "workflow limits require 1–8 actions and 1–28800 elapsed seconds",
            ));
        }
        Ok(())
    }
    fn exhausted(&self, finished: usize, elapsed_ms: u64) -> Option<&'static str> {
        if self.max_actions.is_some_and(|n| finished >= usize::from(n)) {
            Some("max_actions")
        } else if self
            .max_elapsed_seconds
            .is_some_and(|n| elapsed_ms >= n * 1000)
        {
            Some("max_elapsed_seconds")
        } else {
            None
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkflowActiveTask {
    pub task_id: TaskId,
    pub request_id: RequestId,
    pub action_name: String,
}
/// Resolve only the accepted current step in this exact, non-terminal local
/// workflow. The caller must still verify live session-bound task status and
/// evidence (matching task, request and action) before submitting cancellation.
/// This helper neither requests approval nor cancels anything.
pub async fn current_workflow_task(
    journal: &Path,
    session_id: SessionId,
    plan_id: RequestId,
    task_id: TaskId,
) -> Result<WorkflowActiveTask, DomainError> {
    let path = journal.to_owned();
    blocking(move || {
        let trace = journal::Trace::read(&path)?;
        let header = trace
            .header
            .as_ref()
            .ok_or_else(|| io_error("workflow identity unavailable"))?;
        if header.session_id != session_id
            || header.plan.plan_id != plan_id
            || !stop::matches_path(&path, header)?
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "workflow identity or journal path mismatch",
            ));
        }
        trace.active_task(task_id)
    })
    .await
}
pub async fn request_stop_after_current(
    journal: &Path,
    session_id: SessionId,
    plan_id: RequestId,
) -> Result<Value, DomainError> {
    let path = journal.to_owned();
    blocking(move || stop::request(&path, session_id, plan_id)).await
}
pub async fn run_workflow(
    executor: &dyn WorkflowExecutor,
    plan: WorkflowPlan,
    journal: &Path,
) -> Result<Value, DomainError> {
    run_workflow_with_budget(executor, plan, journal, WorkflowBudget::default()).await
}
pub async fn run_workflow_with_budget(
    executor: &dyn WorkflowExecutor,
    plan: WorkflowPlan,
    journal: &Path,
    budget: WorkflowBudget,
) -> Result<Value, DomainError> {
    budget.validate()?;
    let started = tokio::time::Instant::now();
    let digest = plan.digest()?;
    let session_id = executor.session_id();
    let (target_device_id, target_fingerprint) = executor.target_identity();
    let control = stop::StopIntent::open(journal, session_id, plan.plan_id).await?;
    let mut file =
        journal::Writer::new(journal, plan.plan_id, session_id, target_device_id).await?;
    file.record(json!({"state":"review_pending","session_id":session_id,"target_device_id":target_device_id,"target_fingerprint":target_fingerprint,"plan_sha256":digest,"plan":plan,"budget":budget,"control_key":control.key})).await?;
    if control.requested().await? {
        return stop_at_boundary(
            &mut file,
            &plan,
            session_id,
            &[],
            "stopped_after_current",
            "requested",
            0,
        )
        .await;
    }
    let review = executor.review(plan.clone()).await;
    let review: WorkflowReviewReceipt = match review {
        Ok(value) => value,
        Err(err) => {
            let state = if err.code() == ErrorCode::PermissionDenied {
                "review_denied"
            } else {
                "unknown"
            };
            file.record(json!({"state":state,"error_code":err.code()}))
                .await?;
            return Err(err);
        }
    };
    if !journal::review_matches(&review, &plan, &digest, session_id) {
        file.record(json!({"state":"unknown","reason":"review identity mismatch"}))
            .await?;
        return Err(io_error("review identity mismatch"));
    }
    file.record(json!({"state":"review_confirmed","review":review}))
        .await?;
    let mut completed = Vec::new();
    for (step, approved) in plan.steps.iter().zip(&review.steps) {
        let should_stop = control.requested().await?;
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if should_stop {
            return stop_at_boundary(
                &mut file,
                &plan,
                session_id,
                &completed,
                "stopped_after_current",
                "requested",
                elapsed_ms,
            )
            .await;
        }
        if let Some(reason) = budget.exhausted(completed.len(), elapsed_ms) {
            return stop_at_boundary(
                &mut file,
                &plan,
                session_id,
                &completed,
                "budget_exhausted",
                reason,
                elapsed_ms,
            )
            .await;
        }

        let context = WorkflowStepContext {
            plan_id: plan.plan_id,
            plan_sha256: digest.clone(),
            definition_sha256: approved.definition_sha256.clone(),
        };
        file.record(json!({"state":"dispatch_intent","request_id":step.request_id,"action":step.action_name,"elapsed_ms":elapsed_ms})).await?;
        let accepted = executor
            .submit(step.request_id, &step.action_name, context)
            .await;
        let accepted: TaskAcceptedBody = match accepted {
            Ok(WorkflowDispatch::Accepted(value)) => value,
            Ok(WorkflowDispatch::Rejected(err)) => {
                file.record(json!({"state":"step_rejected","request_id":step.request_id,"error_code":err.code(),"notice":"authenticated rejection; further steps stopped"})).await?;
                return Err(err);
            }
            Err(err) => {
                file.record(json!({"state":"unknown","request_id":step.request_id,"error_code":err.code(),"notice":"no automatic replay"})).await?;
                return Err(err);
            }
        };
        file.record(
            json!({"state":"accepted","request_id":step.request_id,"task_id":accepted.task_id}),
        )
        .await?;
        let observe = async {
            loop {
                let status = executor.status(accepted.task_id).await?;
                status.verify_evidence()?;
                if status.task_id != accepted.task_id
                    || status.evidence.as_ref().is_some_and(|e| {
                        e.request_id != step.request_id || e.action_name != step.action_name
                    })
                {
                    return Err(io_error("step receipt identity mismatch"));
                }
                if status.state.is_terminal() || status.state == TaskState::Unknown {
                    return Ok::<_, DomainError>(status);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        let observed = tokio::time::timeout(Duration::from_secs(step.wait_seconds), observe)
            .await
            .unwrap_or_else(|_| {
                Err(DomainError::new(
                    ErrorCode::Timeout,
                    "step observation timed out; original task may still execute",
                ))
            });
        let status = match observed {
            Ok(status) => status,
            Err(err) => {
                file.record(json!({"state":"unknown","request_id":step.request_id,"task_id":accepted.task_id,"error_code":err.code(),"notice":"no automatic replay or cancellation"})).await?;
                return Err(err);
            }
        };
        if journal::confirmed_success(&status) {
            file.record(
                json!({"state":"step_completed","request_id":step.request_id,"receipt":status}),
            )
            .await?;
            completed.push(status);
        } else {
            let failed = journal::confirmed_failure(&status);
            file.record(json!({"state":if failed{"failed"}else{"unknown"},"request_id":step.request_id,"receipt":status,"notice":"further steps stopped; recovery requires manual approval"})).await?;
            return Err(DomainError::new(
                if failed {
                    ErrorCode::RemoteExecutionFailed
                } else {
                    ErrorCode::StateUnknown
                },
                "workflow stopped; inspect original journal and task, no automatic replay",
            ));
        }
    }
    file.record(
        json!({"state":"completed","plan_id":plan.plan_id,"completed_steps":completed.len()}),
    )
    .await?;
    Ok(
        json!({"state":"completed","plan_id":plan.plan_id,"session_id":session_id,"completed_steps":completed}),
    )
}

// All previously claimed steps are known successful (or there were none).
// A stopped workflow never reports overall completion, nor cancels an active task.
async fn stop_at_boundary(
    file: &mut journal::Writer,
    plan: &WorkflowPlan,
    session: SessionId,
    completed: &[TaskStatusBody],
    state: &str,
    reason: &str,
    elapsed_ms: u64,
) -> Result<Value, DomainError> {
    file.record(json!({"state":state,"plan_id":plan.plan_id,"completed_steps":completed.len(),"stop_reason":reason,"elapsed_ms":elapsed_ms})).await?;
    Ok(
        json!({"state":state,"plan_id":plan.plan_id,"session_id":session,"completed_steps":completed,"stop_reason":reason,"expected_steps":plan.steps.len()}),
    )
}

/// Historical evidence from a verified local prefix. It is not current target
/// authorization or proof that a missing event means no execution occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepEvidence {
    DispatchIntent,
    Accepted,
    Succeeded,
    Failed,
    Rejected,
    ConfirmedUndispatched,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowVerificationState {
    Verified,
    Incomplete,
    Invalid,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowHandoffBoundary {
    StoppedAfterCurrent,
    BudgetExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkflowHandoffStep {
    pub step: devbridge_protocol::WorkflowStep,
    pub historical_phase: String,
    pub known_task_id: Option<TaskId>,
    /// Whether the valid prefix contains a dispatch intent; false is not proof of non-dispatch.
    pub dispatched: bool,
    pub evidence_state: WorkflowStepEvidence,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkflowHandoff {
    pub original_session_id: SessionId,
    pub current_session_id: SessionId,
    pub target_device_id: DeviceId,
    pub target_fingerprint: String,
    pub plan_id: RequestId,
    pub plan_title: String,
    pub verification_state: WorkflowVerificationState,
    pub handoff_boundary: Option<WorkflowHandoffBoundary>,
    pub can_prepare_remaining: bool,
    pub journal_path_matches: Option<bool>,
    pub steps: Vec<WorkflowHandoffStep>,
}
/// Every outcome points to observation or a fresh review, never replay of an old request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseStepGuidance {
    ReconcileOriginalReceipt,
    HistoricalReceiptOnly,
    ReviewFreshSuffix,
    DoNotRetry,
}
#[derive(Debug, serde::Serialize)]
pub struct CasePlanStep {
    pub request_id: RequestId,
    pub historical_evidence: WorkflowStepEvidence,
    pub observation_deadline_seconds: u64,
    pub next_review: CaseStepGuidance,
}
/// Local journal consistency only. Never a target approval or permission to retry.
#[derive(Debug, serde::Serialize)]
pub struct CaseWorkflowHistory {
    pub plan_id: RequestId,
    pub consistency: WorkflowVerificationState,
    pub boundary: Option<WorkflowHandoffBoundary>,
    pub steps: Vec<CasePlanStep>,
}
pub(crate) async fn case_workflow_history(
    parent: std::path::PathBuf,
    plan: RequestId,
    session: SessionId,
    device: DeviceId,
    fingerprint: String,
) -> Result<CaseWorkflowHistory, DomainError> {
    blocking(move || {
        let (path, raw) = crate::workflow_store::read_case_journal(&parent, plan)?;
        let trace = journal::Trace::parse(&path, &raw);
        let header = trace
            .header
            .as_ref()
            .ok_or_else(|| io_error("workflow identity unavailable"))?;
        if header.plan.plan_id != plan
            || header.session_id != session
            || header.target_device_id != device
            || header.target_fingerprint != fingerprint
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "workflow belongs to another case session or device",
            ));
        }
        let a = trace.assess();
        let steps = a
            .steps
            .into_iter()
            .map(|s| {
                use CaseStepGuidance::*;
                use WorkflowStepEvidence as W;
                let next_review = match (
                    s.evidence_state,
                    a.verification_state,
                    a.can_prepare_remaining,
                ) {
                    (_, WorkflowVerificationState::Invalid, _) => DoNotRetry,
                    (W::Unknown | W::Accepted | W::DispatchIntent, _, _) => {
                        ReconcileOriginalReceipt
                    }
                    (W::ConfirmedUndispatched, WorkflowVerificationState::Verified, true) => {
                        ReviewFreshSuffix
                    }
                    (W::Succeeded | W::Failed | W::Rejected, _, _) => HistoricalReceiptOnly,
                    _ => DoNotRetry,
                };
                CasePlanStep {
                    request_id: s.step.request_id,
                    historical_evidence: s.evidence_state,
                    observation_deadline_seconds: s.step.wait_seconds,
                    next_review,
                }
            })
            .collect();
        Ok(CaseWorkflowHistory {
            plan_id: plan,
            consistency: a.verification_state,
            boundary: a.handoff_boundary,
            steps,
        })
    })
    .await
}
/// Read-only handoff preview. Local history never restores old permissions.
pub fn preview_handoff(
    executor: &dyn WorkflowExecutor,
    journal: &Path,
) -> Result<WorkflowHandoff, DomainError> {
    handoff(journal::Trace::read(journal)?, executor)
}
pub async fn preview_handoff_async(
    executor: &dyn WorkflowExecutor,
    journal: &Path,
) -> Result<WorkflowHandoff, DomainError> {
    let path = journal.to_owned();
    let trace = blocking(move || journal::Trace::read(&path)).await?;
    handoff(trace, executor)
}
fn handoff(
    trace: journal::Trace,
    executor: &dyn WorkflowExecutor,
) -> Result<WorkflowHandoff, DomainError> {
    // Read-only inspection may use a valid header/prefix even if the later
    // record was truncated or corrupt. Only the separately verified boundary
    // can authorize constructing an *unapproved* remaining draft.
    let assessment = trace.assess();
    let header = trace
        .header
        .ok_or_else(|| io_error("missing workflow identity"))?;
    let (device, fingerprint) = executor.target_identity();
    if header.target_device_id != device
        || header.target_fingerprint != fingerprint
        || header.session_id == executor.session_id()
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "handoff requires same authenticated target and a new session",
        ));
    }
    Ok(WorkflowHandoff {
        original_session_id: header.session_id,
        current_session_id: executor.session_id(),
        target_device_id: device,
        target_fingerprint: fingerprint,
        plan_id: header.plan.plan_id,
        plan_title: header.plan.title,
        verification_state: assessment.verification_state,
        handoff_boundary: assessment.handoff_boundary,
        can_prepare_remaining: assessment.can_prepare_remaining,
        journal_path_matches: assessment.journal_path_matches,
        steps: assessment.steps,
    })
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HandoffTaskResult {
    pub original_session_id: SessionId,
    pub current_session_id: SessionId,
    pub request_id: RequestId,
    pub status: TaskStatusBody,
}
/// Ask the authenticated target about one original request in the recorded
/// plan. Missing local dispatch evidence never implies absence at the target.
pub async fn recover_handoff_step(
    executor: &dyn WorkflowExecutor,
    journal: &Path,
    request_id: RequestId,
) -> Result<HandoffTaskResult, DomainError> {
    let preview = preview_handoff_async(executor, journal).await?;
    recover_bound_step(executor, &preview, request_id).await
}
async fn recover_bound_step(
    executor: &dyn WorkflowExecutor,
    preview: &WorkflowHandoff,
    request_id: RequestId,
) -> Result<HandoffTaskResult, DomainError> {
    let step = preview
        .steps
        .iter()
        .find(|s| s.step.request_id == request_id)
        .ok_or_else(|| DomainError::invalid_argument("request not in original workflow plan"))?;
    // Unknown / denied / missing must remain unconfirmed, never a signal to
    // create a new request. The target's existing read-only approval remains
    // mandatory even when no local dispatch event was observed.
    let grant = executor.recover_read_only(request_id).await?;
    if grant.original_session_id != preview.original_session_id
        || grant.action_name != step.step.action_name
        || step
            .known_task_id
            .is_some_and(|known| known != grant.task_id)
    {
        return Err(DomainError::new(
            ErrorCode::ProtocolViolation,
            "reauthorized task identity differs from original step",
        ));
    }
    let status = executor.status(grant.task_id).await?;
    status.verify_evidence()?;
    if status.task_id != grant.task_id
        || status
            .evidence
            .as_ref()
            .is_none_or(|e| e.request_id != request_id || e.action_name != step.step.action_name)
    {
        return Err(DomainError::new(
            ErrorCode::StateUnknown,
            "original request evidence unavailable; no follow-up execution",
        ));
    }
    Ok(HandoffTaskResult {
        original_session_id: preview.original_session_id,
        current_session_id: preview.current_session_id,
        request_id,
        status,
    })
}
/// Explicitly create a fresh, unapproved plan for the untouched suffix only.
/// Every previously dispatched step must have a verified successful receipt
/// in the new session. Never re-run an old ID or grant.
pub async fn prepare_remaining_plan(
    executor: &dyn WorkflowExecutor,
    journal: &Path,
    out: &Path,
) -> Result<WorkflowPlan, DomainError> {
    let preview = preview_handoff_async(executor, journal).await?;
    if !preview.can_prepare_remaining {
        return Err(io_error("no verified stopped or budget dispatch boundary; original step execution may be unknown"));
    }
    let mut suffix = Vec::new();
    let mut untouched = false;
    for step in &preview.steps {
        match step.evidence_state {
            WorkflowStepEvidence::ConfirmedUndispatched => {
                untouched = true;
                suffix.push(&step.step);
            }
            WorkflowStepEvidence::Succeeded if !untouched => {
                let verified = recover_bound_step(executor, &preview, step.step.request_id).await?;
                if !journal::confirmed_success(&verified.status) {
                    return Err(io_error(
                        "previous step not confirmed successful; cannot prepare remaining plan",
                    ));
                }
            }
            _ => {
                return Err(io_error(
                    "workflow has an unconfirmed step; cannot prepare remaining plan",
                ))
            }
        }
    }
    if suffix.is_empty() {
        return Err(DomainError::invalid_argument(
            "no confirmed undispatched steps remain",
        ));
    }
    // Re-read the exact source after fresh read-only reauthorization. No
    // substitute draft or new request ID is generated for unknown history.
    if preview_handoff_async(executor, journal).await? != preview {
        return Err(io_error(
            "workflow journal changed during handoff; review again",
        ));
    }
    let suffix = suffix
        .into_iter()
        .map(|step| devbridge_protocol::WorkflowStep {
            request_id: RequestId::new(),
            action_name: step.action_name.clone(),
            wait_seconds: step.wait_seconds,
        })
        .collect();
    let title = format!("Continue {}", preview.plan_title);
    let title = if title.len() > 256 {
        title
            .chars()
            .take_while({
                let mut bytes = 0;
                move |ch| {
                    bytes += ch.len_utf8();
                    bytes <= 256
                }
            })
            .collect()
    } else {
        title
    };
    let plan = WorkflowPlan {
        plan_id: RequestId::new(),
        title,
        steps: suffix,
    };
    save_new_plan_async(out, &plan).await?;
    Ok(plan)
}

#[cfg(test)]
mod handoff_tests {
    use super::*;
    use devbridge_protocol::{TaskExecutionEvidence, TaskHistoryGrantBody, WorkflowStep};

    use std::sync::atomic::{AtomicUsize, Ordering};
    // Synthetic executor for strict local planning; it cannot dispatch anything.
    struct Fixture {
        session: SessionId,
        original: SessionId,
        device: DeviceId,
        request: RequestId,
        task: TaskId,
        success: bool,
        dispatch_calls: AtomicUsize,
        lookup_calls: AtomicUsize,
    }
    #[async_trait]
    impl WorkflowExecutor for Fixture {
        fn session_id(&self) -> SessionId {
            self.session
        }
        fn target_identity(&self) -> (DeviceId, String) {
            (self.device, "fixture-fingerprint".into())
        }
        async fn review(&self, _: WorkflowPlan) -> Result<WorkflowReviewReceipt, DomainError> {
            self.dispatch_calls.fetch_add(1, Ordering::Relaxed);
            Err(io_error("unexpected review"))
        }
        async fn submit(
            &self,
            _: RequestId,
            _: &str,
            _: WorkflowStepContext,
        ) -> Result<WorkflowDispatch, DomainError> {
            self.dispatch_calls.fetch_add(1, Ordering::Relaxed);
            Err(io_error("unexpected dispatch"))
        }
        async fn status(&self, id: TaskId) -> Result<TaskStatusBody, DomainError> {
            assert_eq!(id, self.task);
            Ok(TaskStatusBody {
                task_id: id,
                state: if self.success {
                    TaskState::Succeeded
                } else {
                    TaskState::Failed
                },
                exit_code: Some(if self.success { 0 } else { 1 }),
                evidence: Some(TaskExecutionEvidence {
                    ordinary_fixed_action: None,
                    request_id: self.request,
                    action_name: "build".into(),
                    approval_confirmed: Some(true),
                    process_started_at: Some(chrono::Utc::now()),
                    state_matches_persisted: true,
                    terminal_recorded_at: Some(chrono::Utc::now()),
                    successful_exit: Some(self.success),
                    saved_output_bytes: Some(0),
                    output_truncated: Some(false),
                }),
            })
        }
        async fn recover_read_only(
            &self,
            request_id: RequestId,
        ) -> Result<TaskHistoryGrantBody, DomainError> {
            self.lookup_calls.fetch_add(1, Ordering::Relaxed);
            if request_id != self.request {
                return Err(io_error(
                    "fixture has no confirmed historical task for requested ID",
                ));
            }
            Ok(TaskHistoryGrantBody {
                task_id: self.task,
                original_session_id: self.original,
                action_name: "build".into(),
                state: if self.success {
                    TaskState::Succeeded
                } else {
                    TaskState::Failed
                },
                exit_code: Some(if self.success { 0 } else { 1 }),
            })
        }
    }

    #[tokio::test]
    async fn remaining_plan_requires_exact_new_readonly_evidence_and_complete_journal(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut f = Fixture {
            session: SessionId::new(),
            original: SessionId::new(),
            device: DeviceId::new(),
            request: RequestId::new(),
            task: TaskId::new(),
            success: true,
            dispatch_calls: AtomicUsize::new(0),
            lookup_calls: AtomicUsize::new(0),
        };
        let old_suffix = RequestId::new();
        let old = WorkflowPlan {
            plan_id: RequestId::new(),
            title: "fixture".into(),
            steps: vec![
                WorkflowStep {
                    request_id: f.request,
                    action_name: "build".into(),
                    wait_seconds: 10,
                },
                WorkflowStep {
                    request_id: old_suffix,
                    action_name: "test".into(),
                    wait_seconds: 10,
                },
            ],
        };
        let journal = dir.path().join("journal.jsonl");
        let control = stop::StopIntent::open(&journal, f.original, old.plan_id).await?;
        let mut file = journal::Writer::new(&journal, old.plan_id, f.original, f.device).await?;
        file.record(json!({"state":"review_pending","session_id":f.original,"target_device_id":f.device,"target_fingerprint":"fixture-fingerprint","plan_sha256":old.digest()?,"plan":old,"budget":WorkflowBudget::default(),"control_key":control.key})).await?;
        let review = devbridge_protocol::WorkflowReviewReceipt {
            session_id: f.original,
            plan_id: old.plan_id,
            plan_sha256: old.digest()?,
            steps: old
                .steps
                .iter()
                .map(|s| devbridge_protocol::ReviewedWorkflowStep {
                    request_id: s.request_id,
                    action_name: s.action_name.clone(),
                    definition_sha256: "c".repeat(64),
                    runtime_timeout_seconds: 10,
                    required_capability: devbridge_domain::Capability::PredefinedAction,
                })
                .collect(),
        };
        file.record(json!({"state":"review_confirmed","review":review}))
            .await?;
        let device = f.device;
        f.device = DeviceId::new();
        assert!(preview_handoff(&f, &journal).is_err());
        f.device = device;
        let out = dir.path().join("remaining.json");
        // Missing intentional dispatch event may hide a real task. Read-only
        // lookup remains possible, but no draft or new request is allocated.
        let unknown = preview_handoff(&f, &journal)?;
        assert_eq!(
            unknown.steps[0].evidence_state,
            WorkflowStepEvidence::Unknown
        );
        assert!(!unknown.can_prepare_remaining);
        assert!(prepare_remaining_plan(&f, &journal, &out).await.is_err());
        assert_eq!(f.lookup_calls.load(Ordering::Relaxed), 0);
        assert!(!out.exists());
        assert_eq!(
            recover_handoff_step(&f, &journal, f.request)
                .await?
                .status
                .task_id,
            f.task
        );
        assert!(recover_handoff_step(&f, &journal, old_suffix)
            .await
            .is_err());
        file.record(json!({"state":"dispatch_intent","request_id":f.request,"action":"build","elapsed_ms":10})).await?;
        file.record(json!({"state":"accepted","request_id":f.request,"task_id":f.task}))
            .await?;
        assert!(prepare_remaining_plan(&f, &journal, &out).await.is_err());
        assert!(!out.exists());
        file.record(json!({"state":"step_completed","request_id":f.request,"receipt":f.status(f.task).await?})).await?;
        assert!(prepare_remaining_plan(&f, &journal, &out).await.is_err());
        request_stop_after_current(&journal, f.original, old.plan_id).await?;
        file.record(json!({"state":"stopped_after_current","stop_reason":"requested","elapsed_ms":20,"completed_steps":1})).await?;
        let verified = preview_handoff(&f, &journal)?;
        assert_eq!(
            verified.handoff_boundary,
            Some(WorkflowHandoffBoundary::StoppedAfterCurrent)
        );
        assert!(verified.can_prepare_remaining);
        assert_eq!(
            verified.steps[0].evidence_state,
            WorkflowStepEvidence::Succeeded
        );
        assert_eq!(
            verified.steps[1].evidence_state,
            WorkflowStepEvidence::ConfirmedUndispatched
        );
        let intact = std::fs::read_to_string(&journal)?;
        // A copied, even complete local journal retains history, not the
        // identity of its original stop-control path.
        let copy = dir.path().join("copied.jsonl");
        std::fs::write(&copy, &intact)?;
        let copied = preview_handoff(&f, &copy)?;
        assert_eq!(
            copied.steps[1].evidence_state,
            WorkflowStepEvidence::Unknown
        );
        assert!(!copied.can_prepare_remaining);
        assert!(prepare_remaining_plan(&f, &copy, &out).await.is_err());
        let original = f.original;
        f.original = SessionId::new();
        assert!(recover_handoff_step(&f, &journal, f.request).await.is_err());
        assert!(prepare_remaining_plan(&f, &journal, &out).await.is_err());
        f.original = original;
        let known = f.task;
        f.task = TaskId::new();
        assert!(recover_handoff_step(&f, &journal, f.request).await.is_err());
        f.task = known;
        f.success = false;
        assert!(prepare_remaining_plan(&f, &journal, &out).await.is_err());
        assert!(!out.exists());
        f.success = true;
        let next = prepare_remaining_plan(&f, &journal, &out).await?;
        assert_ne!(next.plan_id, old.plan_id);
        assert_eq!(next.steps.len(), 1);
        assert_ne!(next.steps[0].request_id, old_suffix);
        assert_eq!(next.steps[0].action_name, "test");
        assert!(prepare_remaining_plan(&f, &journal, &out).await.is_err());
        for n in 1..intact.lines().count() {
            let prefix = intact.lines().take(n).collect::<Vec<_>>().join("\n") + "\n";
            std::fs::write(&copy, prefix)?;
            let unconfirmed = preview_handoff(&f, &copy)?;
            assert!(!unconfirmed.can_prepare_remaining);
            assert_eq!(
                unconfirmed.steps[1].evidence_state,
                WorkflowStepEvidence::Unknown
            );
            assert!(
                prepare_remaining_plan(&f, &copy, &dir.path().join("unsafe.json"))
                    .await
                    .is_err()
            );
        }
        // A partial malformed tail does not discard the valid header (which
        // still supports fresh read-only approval), but destroys the boundary.
        let partial = dir.path().join("partial.jsonl");
        std::fs::write(&partial, format!("{intact}{{"))?;
        let invalid = preview_handoff(&f, &partial)?;
        assert!(!invalid.can_prepare_remaining);
        assert_eq!(
            invalid.steps[1].evidence_state,
            WorkflowStepEvidence::Unknown
        );
        assert_eq!(
            recover_handoff_step(&f, &partial, f.request)
                .await?
                .status
                .task_id,
            f.task
        );
        assert!(
            prepare_remaining_plan(&f, &partial, &dir.path().join("unsafe.json"))
                .await
                .is_err()
        );
        assert!(!dir.path().join("unsafe.json").exists());
        assert_eq!(f.dispatch_calls.load(Ordering::Relaxed), 0);
        Ok(())
    }
}
