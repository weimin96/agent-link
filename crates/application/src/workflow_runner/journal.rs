//! The journal is a bounded record of local observations, not a credential or a
//! tamper-proof attestation. Only a structurally complete trace may assert a result.
use super::*;
use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Deserialize};
use std::{collections::HashSet, path::PathBuf};
use tokio::io::AsyncWriteExt;

pub(super) struct Writer {
    file: tokio::fs::File,
    plan: RequestId,
    session: SessionId,
    device: DeviceId,
    seq: usize,
}

impl Writer {
    pub(super) async fn new(
        path: &Path,
        plan: RequestId,
        session: SessionId,
        device: DeviceId,
    ) -> Result<Self, DomainError> {
        let mut opts = tokio::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let file = opts.open(path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                DomainError::new(
                    ErrorCode::RequestConflict,
                    "workflow journal already exists; new run not started",
                )
            } else {
                io_error("cannot create workflow journal; new run not started")
            }
        })?;
        Ok(Self {
            file,
            plan,
            session,
            device,
            seq: 0,
        })
    }
    pub(super) async fn record(&mut self, mut row: Value) -> Result<(), DomainError> {
        row["journal_version"] = json!(2);
        row["seq"] = json!(self.seq);
        row["recorded_at"] = json!(Utc::now());
        row["plan_id"] = json!(self.plan);
        row["session_id"] = json!(self.session);
        row["target_device_id"] = json!(self.device);
        let mut data =
            serde_json::to_vec(&row).map_err(|_| io_error("cannot encode workflow event"))?;
        data.push(b'\n');
        // tokio::fs offloads OS operations; flush outstanding writes before
        // syncing the file. The next external side effect waits for both.
        self.file.write_all(&data).await.map_err(persist_error)?;
        self.file.flush().await.map_err(persist_error)?;
        self.file.sync_data().await.map_err(persist_error)?;
        self.seq += 1;
        Ok(())
    }
}
fn persist_error(_: std::io::Error) -> DomainError {
    io_error("workflow journal persistence unconfirmed; no further steps sent")
}

fn field<T: DeserializeOwned>(row: &Value, key: &str) -> Result<T, DomainError> {
    serde_json::from_value(row[key].clone())
        .map_err(|_| io_error("missing or invalid workflow event field"))
}
pub(super) fn review_matches(
    review: &WorkflowReviewReceipt,
    plan: &WorkflowPlan,
    digest: &str,
    session: SessionId,
) -> bool {
    review.plan_sha256 == digest
        && review.plan_id == plan.plan_id
        && review.session_id == session
        && review.steps.len() == plan.steps.len()
        && plan.steps.iter().zip(&review.steps).all(|(s, a)| {
            s.request_id == a.request_id
                && s.action_name == a.action_name
                && a.definition_sha256.len() == 64
                && a.definition_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        })
}
pub(super) fn confirmed_success(status: &TaskStatusBody) -> bool {
    status.state == TaskState::Succeeded
        && status.exit_code == Some(0)
        && status.evidence.as_ref().is_some_and(|e| {
            e.approval_confirmed == Some(true)
                && e.process_started_at.is_some()
                && e.state_matches_persisted
                && e.terminal_recorded_at.is_some()
                && e.successful_exit == Some(true)
        })
}
pub(super) fn confirmed_failure(status: &TaskStatusBody) -> bool {
    status.state.is_terminal()
        && status.state != TaskState::Succeeded
        && status
            .evidence
            .as_ref()
            .is_some_and(|e| e.state_matches_persisted && e.terminal_recorded_at.is_some())
}
#[derive(Deserialize)]
pub(super) struct Header {
    pub(super) session_id: SessionId,
    pub(super) target_device_id: DeviceId,
    pub(super) target_fingerprint: String,
    pub(super) plan_sha256: String,
    pub(super) plan: WorkflowPlan,
    #[serde(default)]
    pub(super) budget: WorkflowBudget,
    pub(super) control_key: Option<String>,
}
#[derive(Default)]
pub(super) struct Trace {
    path: PathBuf,
    pub(super) header: Option<Header>,
    pub(super) steps: Vec<WorkflowHandoffStep>,
    confirmed: usize,
    task_ids: HashSet<TaskId>,
    reviewed: bool,
    stop: Option<String>,
    bound_v2: bool,
    error: Option<&'static str>,
    clean_lines: bool,
    recorded: Option<String>,
    last_confirmed_at: Option<DateTime<Utc>>,
    last_elapsed_ms: Option<u64>,
    events: Vec<Value>,
}
pub(super) struct Assessment {
    pub(super) verification_state: WorkflowVerificationState,
    pub(super) handoff_boundary: Option<WorkflowHandoffBoundary>,
    pub(super) journal_path_matches: Option<bool>,
    pub(super) can_prepare_remaining: bool,
    pub(super) steps: Vec<WorkflowHandoffStep>,
    stop_requested: Option<bool>,
}
impl Trace {
    pub(super) fn read(path: &Path) -> Result<Self, DomainError> {
        // A live writer might currently be appending a row. Never trust a
        // valid-looking final JSON value unless its commit delimiter exists.
        let raw = read_bounded(path, 1024 * 1024)?;
        Ok(Self::parse(path, &raw))
    }
    pub(super) fn parse(path: &Path, raw: &str) -> Self {
        let mut t = Self {
            path: path.to_owned(),
            clean_lines: true,
            ..Default::default()
        };
        for line in raw.split_inclusive('\n') {
            let Ok(row) = serde_json::from_str::<Value>(line) else {
                if line.ends_with('\n') {
                    t.error = Some("malformed_event")
                } else {
                    t.clean_lines = false
                }
                break;
            };
            t.recorded = row["state"].as_str().map(str::to_owned);
            if !line.ends_with('\n') {
                t.clean_lines = false;
                break;
            }
            if t.error.is_some() {
                continue;
            }
            if t.consume(&row).is_err() {
                t.error = Some("invalid_event_chain");
                continue;
            }
            if let Some(ts) = row["recorded_at"].as_str() {
                t.last_confirmed_at = ts.parse().ok()
            }
            t.events.push(row);
        }
        t
    }
    fn consume(&mut self, row: &Value) -> Result<(), DomainError> {
        let bad = || io_error("inconsistent workflow journal");
        let state = row["state"].as_str().ok_or_else(bad)?;
        // An event may only carry facts from its own phase. In particular a
        // UI should never see a stray task receipt attached to an approval.
        if (row.get("plan").is_some() && state != "review_pending")
            || (row.get("review").is_some() && state != "review_confirmed")
            || ((row.get("budget").is_some() || row.get("control_key").is_some())
                && state != "review_pending")
            || (row.get("stop_reason").is_some()
                && !matches!(state, "stopped_after_current" | "budget_exhausted"))
            || (row.get("elapsed_ms").is_some()
                && !matches!(
                    state,
                    "dispatch_intent" | "stopped_after_current" | "budget_exhausted"
                ))
            || (row.get("receipt").is_some()
                && !matches!(state, "step_completed" | "failed" | "unknown"))
            || (row.get("task_id").is_some() && !matches!(state, "accepted" | "unknown"))
            || (row.get("action").is_some() && state != "dispatch_intent")
            || (row.get("completed_steps").is_some()
                && !matches!(
                    state,
                    "completed" | "stopped_after_current" | "budget_exhausted"
                ))
            || (row.get("request_id").is_some()
                && !matches!(
                    state,
                    "dispatch_intent"
                        | "accepted"
                        | "step_rejected"
                        | "step_completed"
                        | "failed"
                        | "unknown"
                ))
        {
            return Err(bad());
        }
        let first = self.header.is_none();
        if first {
            if state != "review_pending" {
                return Err(bad());
            }
            let h: Header = serde_json::from_value(row.clone()).map_err(|_| bad())?;
            if h.plan.digest()? != h.plan_sha256 || h.target_fingerprint.trim().is_empty() {
                return Err(bad());
            }
            h.budget.validate()?;
            if h.budget != WorkflowBudget::default() && h.control_key.is_none() {
                return Err(bad());
            }

            if h.control_key
                .as_ref()
                .is_some_and(|key| key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(bad());
            }
            self.bound_v2 = row.get("journal_version").is_some();
            self.validate_binding(row, &h)?;
            self.steps = h
                .plan
                .steps
                .iter()
                .cloned()
                .map(|step| WorkflowHandoffStep {
                    step,
                    historical_phase: "not_dispatched".into(),
                    known_task_id: None,
                    dispatched: false,
                    evidence_state: WorkflowStepEvidence::Unknown,
                })
                .collect();
            self.header = Some(h);
            return Ok(());
        }
        let h = self.header.as_ref().ok_or_else(bad)?;
        self.validate_binding(row, h)?;
        if self.stop.is_some() {
            return Err(bad());
        }
        let elapsed = if matches!(
            state,
            "dispatch_intent" | "stopped_after_current" | "budget_exhausted"
        ) && h.control_key.is_some()
        {
            let value = field::<u64>(row, "elapsed_ms")?;
            if self.last_elapsed_ms.is_some_and(|old| value < old) {
                return Err(bad());
            }
            Some(value)
        } else {
            None
        };
        let matches_request = |step: &WorkflowHandoffStep| -> bool {
            field::<RequestId>(row, "request_id").ok() == Some(step.step.request_id)
        };
        match state {
            "review_confirmed" if !self.reviewed => {
                let review = field(row, "review")?;
                if !review_matches(&review, &h.plan, &h.plan_sha256, h.session_id) {
                    return Err(bad());
                }
                self.reviewed = true;
            }
            "review_denied"
                if !self.reviewed
                    && field::<ErrorCode>(row, "error_code")? == ErrorCode::PermissionDenied =>
            {
                self.stop = Some(state.into())
            }
            "completed"
                if self.reviewed
                    && self.confirmed == self.steps.len()
                    && field::<RequestId>(row, "plan_id")? == h.plan.plan_id
                    && field::<usize>(row, "completed_steps")? == self.confirmed =>
            {
                self.stop = Some(state.into())
            }
            "stopped_after_current" | "budget_exhausted"
                if self.confirmed < self.steps.len()
                    && self.steps[self.confirmed].historical_phase == "not_dispatched"
                    && field::<RequestId>(row, "plan_id")? == h.plan.plan_id
                    && field::<usize>(row, "completed_steps")? == self.confirmed =>
            {
                let elapsed = field::<u64>(row, "elapsed_ms")?;
                let reason = row["stop_reason"].as_str();
                if state == "stopped_after_current"
                    && h.control_key.is_some()
                    && reason == Some("requested")
                    || state == "budget_exhausted"
                        && self.reviewed
                        && reason.is_some()
                        && reason == h.budget.exhausted(self.confirmed, elapsed)
                {
                    self.stop = Some(state.into());
                } else {
                    return Err(bad());
                }
            }
            "unknown"
                if row.get("request_id").is_none()
                    && self.steps.iter().all(|s| !s.dispatched)
                    && (field::<ErrorCode>(row, "error_code").is_ok()
                        || row["reason"].as_str().is_some_and(|s| !s.is_empty())) =>
            {
                self.stop = Some(state.into())
            }
            _ if self.reviewed => {
                let step = self.steps.get_mut(self.confirmed).ok_or_else(bad)?;
                if !matches_request(step) {
                    return Err(bad());
                }
                match (step.historical_phase.as_str(), state) {
                    ("not_dispatched", "dispatch_intent")
                        if row["action"].as_str() == Some(&step.step.action_name) =>
                    {
                        let elapsed = if h.control_key.is_some() {
                            field::<u64>(row, "elapsed_ms")?
                        } else {
                            row["elapsed_ms"].as_u64().unwrap_or(0)
                        };
                        if h.budget.exhausted(self.confirmed, elapsed).is_some() {
                            return Err(bad());
                        }
                        step.dispatched = true;
                    }
                    ("dispatch_intent", "accepted") => {
                        let id = field(row, "task_id")?;
                        if !self.task_ids.insert(id) {
                            return Err(bad());
                        }
                        step.known_task_id = Some(id);
                    }
                    ("dispatch_intent", "step_rejected") => {
                        field::<ErrorCode>(row, "error_code")?;
                        self.stop = Some(state.into());
                    }
                    ("accepted", "step_completed" | "failed" | "unknown")
                        if row.get("receipt").is_some() =>
                    {
                        let status: TaskStatusBody = field(row, "receipt")?;
                        status.verify_evidence()?;
                        if Some(status.task_id) != step.known_task_id
                            || status.evidence.as_ref().is_some_and(|e| {
                                e.request_id != step.step.request_id
                                    || e.action_name != step.step.action_name
                            })
                        {
                            return Err(bad());
                        }
                        match state {
                            "step_completed" if confirmed_success(&status) => self.confirmed += 1,
                            "failed" if confirmed_failure(&status) => {
                                self.stop = Some(state.into())
                            }
                            "unknown" => self.stop = Some(state.into()),
                            _ => return Err(bad()),
                        }
                    }
                    ("accepted" | "dispatch_intent", "unknown") => {
                        field::<ErrorCode>(row, "error_code")?;
                        if row
                            .get("task_id")
                            .map(|_| field(row, "task_id"))
                            .transpose()?
                            != step.known_task_id
                        {
                            return Err(bad());
                        }
                        self.stop = Some(state.into());
                    }
                    _ => return Err(bad()),
                }
                step.historical_phase = state.into();
            }
            _ => return Err(bad()),
        }
        if elapsed.is_some() {
            self.last_elapsed_ms = elapsed;
        }
        Ok(())
    }
    fn validate_binding(&self, row: &Value, h: &Header) -> Result<(), DomainError> {
        let required = self.bound_v2;
        if row.get("journal_version").is_some() != required {
            return Err(io_error("mixed journal versions"));
        }
        if (required || row.get("journal_version").is_some()) && row["journal_version"] != 2
            || (required || row.get("seq").is_some())
                && row["seq"].as_u64() != Some(self.events.len() as u64)
            || (required || row.get("plan_id").is_some())
                && field::<RequestId>(row, "plan_id")? != h.plan.plan_id
            || (required || row.get("session_id").is_some())
                && field::<SessionId>(row, "session_id")? != h.session_id
            || (required || row.get("target_device_id").is_some())
                && field::<DeviceId>(row, "target_device_id")? != h.target_device_id
            || row
                .get("target_fingerprint")
                .is_some_and(|v| v != &h.target_fingerprint)
            || row.get("plan_sha256").is_some_and(|v| v != &h.plan_sha256)
            || (required || row.get("recorded_at").is_some())
                && field::<DateTime<Utc>>(row, "recorded_at").is_err()
        {
            return Err(io_error("journal binding mismatch"));
        }
        Ok(())
    }
    pub(super) fn active_task(&self, task_id: TaskId) -> Result<WorkflowActiveTask, DomainError> {
        if !self.valid_complete_trace() || self.stop.is_some() || !self.reviewed {
            return Err(io_error("workflow active step not established"));
        }
        let step = self
            .steps
            .get(self.confirmed)
            .filter(|step| {
                step.historical_phase == "accepted" && step.known_task_id == Some(task_id)
            })
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::RequestConflict,
                    "task is not the accepted current workflow step",
                )
            })?;
        Ok(WorkflowActiveTask {
            task_id,
            request_id: step.step.request_id,
            action_name: step.step.action_name.clone(),
        })
    }
    pub(super) fn valid_complete_trace(&self) -> bool {
        self.header.is_some() && self.error.is_none() && self.clean_lines
    }
    pub(super) fn assess(&self) -> Assessment {
        let h = self.header.as_ref();
        let verified =
            self.valid_complete_trace() && self.stop.as_deref().is_some_and(|s| s != "unknown");
        let verification_state = if verified {
            WorkflowVerificationState::Verified
        } else if self.error.is_some() && h.is_some() {
            WorkflowVerificationState::Invalid
        } else {
            WorkflowVerificationState::Incomplete
        };
        // Only the exact control-bound source journal may prove a stop boundary.
        // Imported/copy snapshots are still useful for explicitly authorized
        // historical lookup, but not evidence that a live suffix was never sent.
        let journal_path_matches = h.and_then(|h| {
            h.control_key.as_ref().map(|_| {
                std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.is_file())
                    && stop::matches_path(&self.path, h).unwrap_or(false)
            })
        });
        let stop_requested = if journal_path_matches == Some(true) {
            h.and_then(|h| stop::marker_status(&self.path, h).ok().flatten())
        } else {
            None
        };
        let handoff_boundary = if verified && journal_path_matches == Some(true) {
            match self.stop.as_deref() {
                Some("stopped_after_current") if stop_requested == Some(true) => {
                    Some(WorkflowHandoffBoundary::StoppedAfterCurrent)
                }
                Some("budget_exhausted") => Some(WorkflowHandoffBoundary::BudgetExhausted),
                _ => None,
            }
        } else {
            None
        };
        let steps = self
            .steps
            .iter()
            .cloned()
            .map(|mut s| {
                s.evidence_state =
                    match (s.dispatched, s.historical_phase.as_str(), s.known_task_id) {
                        (true, "step_completed", _) => WorkflowStepEvidence::Succeeded,
                        (true, "failed", _) => WorkflowStepEvidence::Failed,
                        (true, "step_rejected", _) => WorkflowStepEvidence::Rejected,
                        (true, _, Some(_)) => WorkflowStepEvidence::Accepted,
                        (true, _, None) => WorkflowStepEvidence::DispatchIntent,
                        (false, _, _) if handoff_boundary.is_some() => {
                            WorkflowStepEvidence::ConfirmedUndispatched
                        }
                        _ => WorkflowStepEvidence::Unknown,
                    };
                // Never serialize the parser's internal unobserved phase as an
                // assertion of non-dispatch, even for pre-existing consumers.
                if !s.dispatched {
                    s.historical_phase =
                        if s.evidence_state == WorkflowStepEvidence::ConfirmedUndispatched {
                            "confirmed_undispatched"
                        } else {
                            "unknown"
                        }
                        .into();
                }
                s
            })
            .collect::<Vec<_>>();
        let can_prepare_remaining = handoff_boundary.is_some()
            && steps
                .iter()
                .any(|s| s.evidence_state == WorkflowStepEvidence::ConfirmedUndispatched);
        Assessment {
            verification_state,
            handoff_boundary,
            journal_path_matches,
            can_prepare_remaining,
            steps,
            stop_requested,
        }
    }
    pub(super) fn report(self) -> Value {
        let a = self.assess();
        let h = self.header.as_ref();
        let verified = a.verification_state == WorkflowVerificationState::Verified;
        let state = if verified {
            self.stop.as_deref().unwrap_or("unknown")
        } else {
            "unknown"
        };
        json!({"state":state,"recorded_state":self.recorded,"verification_state":a.verification_state,
            "plan_id":h.map(|h|h.plan.plan_id),"session_id":h.map(|h|h.session_id),"target_device_id":h.map(|h|h.target_device_id),
            "target_fingerprint":h.map(|h|&h.target_fingerprint),"expected_steps":h.map(|h|h.plan.steps.len()),"confirmed_steps":self.confirmed,
            "handoff_boundary":a.handoff_boundary,"can_prepare_remaining":a.can_prepare_remaining,"journal_path_matches":a.journal_path_matches,"stop_requested":a.stop_requested,"steps":a.steps,
            "stop_reason":if verified {self.events.last().and_then(|row|row["stop_reason"].as_str())} else {None},"budget":h.map(|h|h.budget),"last_confirmed_at":self.last_confirmed_at,"events":self.events,"verification_issue":self.error.or(if !self.clean_lines{Some("incomplete_tail")}else{None}),
            "notice":"Local historical event consistency only; not independent proof of origin, live task status, or authorization."})
    }
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
