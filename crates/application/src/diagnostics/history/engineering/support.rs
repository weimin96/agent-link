//! Explicit, bounded, owner-local diagnostic package preview and export.
//! A package is a redacted historical report, neither remote authority nor
//! independent attestation. Preview IDs, paths, raw keys and task IDs are NOT
//! part of the export format.
use super::super::{
    blocking,
    repair::{ApplicationTimeline, CriterionEvidence, CurrentChangeObservation, RepairSelection},
    verification::ValidationConclusion,
};
use super::*;
use crate::diagnostics::DiagnosticBundle;
use agentlink_domain::{TaskId, TaskState};
use agentlink_protocol::{ChangeRecoveryPreflight, ChangeStatusState};
use agentlink_storage::baselines;
use chrono::{DateTime, Duration, Utc};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportSelection {
    pub current: RequestId,
    pub health: Option<HealthSelection>,
    pub candidates: Option<CandidateSelection>,
    pub repair: Option<RepairSelection>,
    /// Explicitly selected target-sanitized snippets only. Arbitrary
    /// unlabelled secrets may still exist: review before sharing.
    #[serde(default)]
    pub include_redacted_log_excerpts: bool,
    pub confirm_scope: bool,
}
impl SupportSelection {
    fn validate(&self) -> Result<(), DomainError> {
        if !self.confirm_scope {
            return Err(DomainError::new(
                ErrorCode::ApprovalRequired,
                "select and confirm export scope before preparing support preview",
            ));
        }
        if self
            .health
            .as_ref()
            .is_some_and(|h| h.current != self.current)
            || self
                .candidates
                .as_ref()
                .is_some_and(|c| c.baseline_id != self.current)
            || self
                .repair
                .as_ref()
                .is_some_and(|r| r.validation.after != self.current)
        {
            return Err(mismatch());
        }
        if self.include_redacted_log_excerpts
            && self.health.as_ref().is_none_or(|h| h.checks.is_empty())
            && self.repair.is_none()
        {
            return Err(invalid(
                "select explicit health or repair task evidence for log excerpts",
            ));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotRole {
    Current,
    HealthReference,
    RepairReference,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportSnapshot {
    pub role: SnapshotRole,
    pub snapshot: DiagnosticBundle,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportTask {
    pub state: TaskState,
    pub exit_code: Option<i32>,
    pub approval_confirmed: Option<bool>,
    pub state_matches_persisted: bool,
    pub ordinary_fixed_action: Option<bool>,
    pub started_at: Option<DateTime<Utc>>,
    pub terminal_recorded_at: Option<DateTime<Utc>>,
    pub successful_exit: Option<bool>,
    pub saved_output_bytes: Option<u64>,
    pub output_truncated: Option<bool>,
}
impl From<&TaskStatusBody> for SupportTask {
    fn from(t: &TaskStatusBody) -> Self {
        let e = t.evidence.as_ref();
        Self {
            state: t.state,
            exit_code: t.exit_code,
            approval_confirmed: e.and_then(|e| e.approval_confirmed),
            state_matches_persisted: e.is_some_and(|e| e.state_matches_persisted),
            ordinary_fixed_action: e.and_then(|e| e.ordinary_fixed_action),
            started_at: e.and_then(|e| e.process_started_at),
            terminal_recorded_at: e.and_then(|e| e.terminal_recorded_at),
            successful_exit: e.and_then(|e| e.successful_exit),
            saved_output_bytes: e.and_then(|e| e.saved_output_bytes),
            output_truncated: e.and_then(|e| e.output_truncated),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportHealth {
    pub rows: Vec<HealthRow>,
    pub checked_actions: Vec<SupportTask>,
    pub observed_differences: Vec<DiagnosticDifference>,
    pub hypotheses: Vec<Hypothesis>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportCandidateCheck {
    pub state: CandidateCheckState,
    pub task: Option<SupportTask>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportCandidate {
    pub state: ChangeStatusState,
    pub file_count: usize,
    pub original_matches_review: Option<bool>,
    pub recovery_preflight: Option<ChangeRecoveryPreflight>,
    pub current_definition_verified: usize,
    pub historical_definition_verified: usize,
    pub planned_checks: usize,
    pub checks: Vec<SupportCandidateCheck>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportCandidates {
    pub same_action_names: bool,
    pub candidates: Vec<SupportCandidate>,
    pub dependency_changes_known: bool,
    pub configuration_changes_known: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportRepair {
    pub criterion: CriterionEvidence,
    pub current_change_state: ChangeStatusState,
    pub current_change_observation: CurrentChangeObservation,
    pub recovery_preflight: Option<ChangeRecoveryPreflight>,
    pub application_timeline: ApplicationTimeline,
    pub application_recorded_at: Option<DateTime<Utc>>,
    pub staged_check: SupportTask,
    pub independent_check: SupportTask,
    pub independent_conclusion: ValidationConclusion,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogRole {
    HealthCheck,
    RepairStagedCheck,
    RepairIndependentCheck,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedactedLogExcerpt {
    pub role: LogRole,
    pub ordinal: usize,
    pub saved_output_bytes: Option<u64>,
    pub output_truncated: Option<bool>,
    pub excerpt: Option<String>,
    pub excerpt_is_partial: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvedEvidence {
    CauseUnproven,
    DatabaseProtocolNotProbed,
    ApplicationProtocolNotProbed,
    UnverifiedHealthRows,
    CandidateChecksUnverified,
    CandidateDependencyAndConfigChangesUnverified,
    CurrentRepairOutcomeUncertain,
    LogEvidenceAbsentOrPartial,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportContent {
    pub created_at: DateTime<Utc>,
    pub snapshots: Vec<SupportSnapshot>,
    pub health: Option<SupportHealth>,
    pub candidates: Option<SupportCandidates>,
    pub repair: Option<SupportRepair>,
    pub redacted_log_excerpts_requested: bool,
    pub redacted_log_excerpts: Vec<RedactedLogExcerpt>,
    pub unresolved: Vec<UnresolvedEvidence>,
    pub cause_established: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportPackage {
    pub schema_version: u8,
    pub content: SupportContent,
    pub content_sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportPreview {
    pub package: SupportPackage,
    pub expires_at: DateTime<Utc>,
}
fn content_digest(content: &SupportContent) -> Result<String, DomainError> {
    let bytes = serde_json::to_vec(content).map_err(|_| unknown())?;
    if bytes.len() > baselines::MAX_SUPPORT_BYTES - 1024 {
        return Err(DomainError::new(
            ErrorCode::MessageTooLarge,
            "support package exceeds bounded preview capacity",
        ));
    }
    Ok(hex::encode(Sha256::digest(bytes)))
}
impl SupportPackage {
    pub fn verify(&self) -> Result<(), DomainError> {
        if self.schema_version != 1
            || self.content.cause_established
            || self.content.snapshots.is_empty()
            || self.content.snapshots.len() > 3
            || self.content.redacted_log_excerpts.len() > 6
            || (!self.content.redacted_log_excerpts_requested
                && !self.content.redacted_log_excerpts.is_empty())
            || self
                .content
                .redacted_log_excerpts
                .iter()
                .any(|l| l.excerpt.as_ref().is_some_and(|s| s.len() > 2048))
            || self.content_sha256 != content_digest(&self.content)?
        {
            return Err(unknown());
        }
        for s in &self.content.snapshots {
            s.snapshot.validate()?
        }
        Ok(())
    }
}
impl SupportPreview {
    fn verify(&self, sha: &str) -> Result<(), DomainError> {
        self.package.verify()?;
        if self.expires_at <= Utc::now()
            || self.expires_at > self.package.content.created_at + Duration::minutes(30)
            || sha != self.package.content_sha256
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "preview digest differs or preview expired",
            ));
        }
        Ok(())
    }
}
async fn excerpt(
    session: &ControllerSession,
    id: TaskId,
    role: LogRole,
    ordinal: usize,
    task: &SupportTask,
) -> Result<RedactedLogExcerpt, DomainError> {
    let mut out = RedactedLogExcerpt {
        role,
        ordinal,
        saved_output_bytes: task.saved_output_bytes,
        output_truncated: task.output_truncated,
        excerpt: None,
        excerpt_is_partial: true,
    };
    // Older or unconfirmed output policies are not eligible. The actual
    // log request enforces target-side authorization and the persisted
    // line-safe redaction policy again.
    let Some(bytes) = task.saved_output_bytes else {
        return Ok(out);
    };
    if task.output_truncated.is_none() {
        return Ok(out);
    }
    let page = session.task_logs(id, 0, 2048, None).await?;
    if page.task_id != id
        || page.offset != 0
        || page.total_output_bytes != Some(bytes)
        || page.next_offset != page.data.len() as u64
        || page.data.len() > 2048
        || page.next_offset > bytes
        || !page.events_json.is_empty()
        || page.search.is_some()
    {
        return Err(unknown());
    }
    out.excerpt_is_partial =
        page.next_offset < bytes || page.truncated || task.output_truncated == Some(true);
    out.excerpt = Some(page.data);
    Ok(out)
}
impl BaselineStore {
    /// Generate only explicitly selected evidence from the current same-user
    /// authenticated connection and target-approved local observations.
    /// No remote operations besides existing read-only evidence calls.
    pub async fn support_package(
        &self,
        session: &ControllerSession,
        selection: SupportSelection,
    ) -> Result<SupportPreview, DomainError> {
        selection.validate()?;
        let current = self.read(selection.current).await?;
        authorized(&current, session)?;
        let mut content = SupportContent {
            created_at: Utc::now(),
            snapshots: vec![SupportSnapshot {
                role: SnapshotRole::Current,
                snapshot: current.target.clone(),
            }],
            health: None,
            candidates: None,
            repair: None,
            redacted_log_excerpts_requested: selection.include_redacted_log_excerpts,
            redacted_log_excerpts: vec![],
            unresolved: vec![
                UnresolvedEvidence::CauseUnproven,
                UnresolvedEvidence::DatabaseProtocolNotProbed,
                UnresolvedEvidence::ApplicationProtocolNotProbed,
            ],
            cause_established: false,
        };
        if let Some(health) = selection.health {
            // Validate scope/receipts before collecting snapshots or logs.
            let reference = health.reference;
            let report = self.engineering_health(session, health).await?;
            if let Some(id) = reference {
                let reference = self.read(id).await?;
                compare(reference.clone(), current.clone())?;
                content.snapshots.push(SupportSnapshot {
                    role: SnapshotRole::HealthReference,
                    snapshot: reference.target,
                });
            }
            if report.rows.iter().any(|r| {
                matches!(
                    r.assessment,
                    Assessment::Unknown
                        | Assessment::DiffersFromReference
                        | Assessment::NotSatisfied
                )
            }) {
                content
                    .unresolved
                    .push(UnresolvedEvidence::UnverifiedHealthRows);
            }
            let mut checked_actions = Vec::new();
            for (i, o) in report.actual_checks.into_iter().enumerate() {
                let task = SupportTask::from(&o.validation_task);
                if selection.include_redacted_log_excerpts {
                    content.redacted_log_excerpts.push(
                        excerpt(
                            session,
                            o.validation_task.task_id,
                            LogRole::HealthCheck,
                            i,
                            &task,
                        )
                        .await?,
                    )
                }
                checked_actions.push(task);
            }
            content.health = Some(SupportHealth {
                rows: report.rows,
                checked_actions,
                observed_differences: report.observed_differences,
                hypotheses: report.hypotheses,
            });
        }
        if let Some(candidates) = selection.candidates {
            let report = self.compare_candidates(session, candidates).await?;
            let mut rows = Vec::new();
            for c in report.observations {
                if c.current_definition_verified != c.planned_checks
                    && !content
                        .unresolved
                        .iter()
                        .any(|x| matches!(x, UnresolvedEvidence::CandidateChecksUnverified))
                {
                    content
                        .unresolved
                        .push(UnresolvedEvidence::CandidateChecksUnverified);
                }
                rows.push(SupportCandidate {
                    state: c.current_change.state,
                    file_count: c.current_change.file_count,
                    original_matches_review: c.current_change.original_matches_review,
                    recovery_preflight: c.current_change.recovery_preflight,
                    current_definition_verified: c.current_definition_verified,
                    historical_definition_verified: c.historical_definition_verified,
                    planned_checks: c.planned_checks,
                    checks: c
                        .checks
                        .iter()
                        .map(|x| SupportCandidateCheck {
                            state: x.state,
                            task: x.task.as_ref().map(SupportTask::from),
                        })
                        .collect(),
                });
            }
            content
                .unresolved
                .push(UnresolvedEvidence::CandidateDependencyAndConfigChangesUnverified);
            content.candidates = Some(SupportCandidates {
                same_action_names: report.same_action_names,
                candidates: rows,
                dependency_changes_known: false,
                configuration_changes_known: false,
            });
        }
        if let Some(repair) = selection.repair {
            let before = repair.validation.before;
            let report = self.repair_report(session, repair).await?;
            let reference = self.read(before).await?;
            compare(reference.clone(), current.clone())?;
            content.snapshots.push(SupportSnapshot {
                role: SnapshotRole::RepairReference,
                snapshot: reference.target,
            });
            let staged = SupportTask::from(&report.staged_validation_task);
            let independent = SupportTask::from(&report.independent_check.validation_task);
            if selection.include_redacted_log_excerpts {
                content.redacted_log_excerpts.push(
                    excerpt(
                        session,
                        report.staged_validation_task.task_id,
                        LogRole::RepairStagedCheck,
                        0,
                        &staged,
                    )
                    .await?,
                );
                content.redacted_log_excerpts.push(
                    excerpt(
                        session,
                        report.independent_check.validation_task.task_id,
                        LogRole::RepairIndependentCheck,
                        0,
                        &independent,
                    )
                    .await?,
                );
            }
            if !matches!(
                &report.current_change_observation,
                CurrentChangeObservation::AppliedAndReviewedFilesMatch
            ) || !matches!(
                &report.application_timeline,
                ApplicationTimeline::RecordedBeforeIndependentCheck
            ) || !matches!(
                &report.criterion.transition,
                super::super::repair::ObservedTransition::ConfirmedTransition
            ) || independent.successful_exit != Some(true)
            {
                content
                    .unresolved
                    .push(UnresolvedEvidence::CurrentRepairOutcomeUncertain);
            }
            content.repair = Some(SupportRepair {
                criterion: report.criterion,
                current_change_state: report.current_change.state,
                current_change_observation: report.current_change_observation,
                recovery_preflight: report.current_change.recovery_preflight,
                application_timeline: report.application_timeline,
                application_recorded_at: report.current_change.application_recorded_at,
                staged_check: staged,
                independent_check: independent,
                independent_conclusion: report.independent_check.conclusion,
            });
        }
        if !selection.include_redacted_log_excerpts
            || content
                .redacted_log_excerpts
                .iter()
                .any(|l| l.excerpt_is_partial || l.excerpt.is_none())
        {
            content
                .unresolved
                .push(UnresolvedEvidence::LogEvidenceAbsentOrPartial)
        }
        if session.is_closed() {
            return Err(mismatch());
        }
        content.created_at = Utc::now();
        let digest = content_digest(&content)?;
        let preview = SupportPreview {
            expires_at: content.created_at + Duration::minutes(30),
            package: SupportPackage {
                schema_version: 1,
                content,
                content_sha256: digest.clone(),
            },
        };
        let bytes = serde_json::to_vec(&preview).map_err(|_| unknown())?;
        let root = self.root.clone();
        let expires = preview.expires_at.timestamp();
        blocking(move || baselines::cache_support_preview(&root, &digest, expires, &bytes)).await?;
        Ok(preview)
    }
    /// Read only the exact previously created private preview; no remote session.
    pub async fn read_support_preview(&self, sha: String) -> Result<SupportPreview, DomainError> {
        let root = self.root.clone();
        blocking(move || {
            let body = baselines::read_support_preview(&root, &sha)?;
            let preview: SupportPreview = serde_json::from_slice(&body).map_err(|_| unknown())?;
            preview.verify(&sha)?;
            Ok(preview)
        })
        .await
    }
}
/// Export is caller-local (not a remote/daemon path). Caller obtains the
/// exact cached preview matching the human-confirmed digest.
pub async fn export_support_package(
    out: PathBuf,
    preview: SupportPreview,
    expected_sha256: String,
) -> Result<(), DomainError> {
    blocking(move || {
        preview.verify(&expected_sha256)?;
        let parent = out
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        #[cfg(windows)]
        agentlink_storage::verify_private_directory(parent)?;
        let bytes = serde_json::to_vec(&preview.package).map_err(|_| unknown())?;
        if bytes.len() > baselines::MAX_SUPPORT_BYTES {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "support package exceeds export limit",
            ));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| unknown())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|_| unknown())?;
        }
        tmp.write_all(&bytes)
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|_| unknown())?;
        tmp.persist_noclobber(&out).map_err(|_| {
            DomainError::new(
                ErrorCode::RequestConflict,
                "cannot save new support package; existing files never overwritten",
            )
        })?;
        Ok(())
    })
    .await
}
/// Portable local document inspection, never authorizes or verifies an action.
pub async fn inspect_support_package(path: PathBuf) -> Result<SupportPackage, DomainError> {
    blocking(move || {
        let file = std::fs::File::open(path).map_err(|_| unknown())?;
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= baselines::MAX_SUPPORT_BYTES as u64)
        {
            return Err(unknown());
        }
        let mut bytes = Vec::new();
        file.take(baselines::MAX_SUPPORT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unknown())?;
        if bytes.len() > baselines::MAX_SUPPORT_BYTES {
            return Err(unknown());
        }
        let p: SupportPackage = serde_json::from_slice(&bytes).map_err(|_| unknown())?;
        p.verify()?;
        Ok(p)
    })
    .await
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OfflineInspectionStep {
    RecaptureApprovedEnvironment,
    CompareSelectedFacts,
    InspectOriginalCheckReceipts,
    ReviewOriginalChange,
    RepeatIndependentCriterionWithApproval,
    RecheckRecoveryConditions,
}
#[derive(Serialize)]
pub struct OfflineCasePlan {
    pub format_version: u8,
    pub source_content_sha256: String,
    pub captured_at: DateTime<Utc>,
    pub snapshot_count: usize,
    /// Counts only separately selected health checks (repair receipts can overlap).
    pub historical_health_checks: usize,
    pub steps: Vec<OfflineInspectionStep>,
    /// Hash is an integrity check, not an attestation or a live grant.
    pub live_authorization: bool,
}
impl SupportPackage {
    pub fn offline_case_plan(&self) -> Result<OfflineCasePlan, DomainError> {
        self.verify()?;
        let current: Vec<_> = self
            .content
            .snapshots
            .iter()
            .filter(|s| matches!(s.role, SnapshotRole::Current))
            .collect();
        if current.len() != 1 {
            return Err(unknown());
        }
        use OfflineInspectionStep::*;
        let mut steps = vec![RecaptureApprovedEnvironment, CompareSelectedFacts];
        let checks = self
            .content
            .health
            .as_ref()
            .map_or(0, |h| h.checked_actions.len());
        if checks > 0 || self.content.repair.is_some() {
            steps.push(InspectOriginalCheckReceipts)
        }
        if self.content.candidates.is_some() || self.content.repair.is_some() {
            steps.push(ReviewOriginalChange)
        }
        if self.content.repair.is_some() {
            steps.push(RepeatIndependentCriterionWithApproval);
            steps.push(RecheckRecoveryConditions)
        }
        Ok(OfflineCasePlan {
            format_version: 1,
            source_content_sha256: self.content_sha256.clone(),
            captured_at: current[0].snapshot.content.collected_at,
            snapshot_count: self.content.snapshots.len(),
            historical_health_checks: checks,
            steps,
            live_authorization: false,
        })
    }
}

/// Only this small locator crosses the daemon boundary. No logs, file paths,
/// package bytes, proposed commands or restored permissions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfflineRecheckSelection {
    pub original: RequestId,
    pub fresh: RequestId,
    pub source_snapshot_sha256: String,
    pub reviewed_at: DateTime<Utc>,
}
impl SupportPackage {
    pub fn select_recheck(
        &self,
        digest: &str,
        original: RequestId,
        fresh: RequestId,
    ) -> Result<OfflineRecheckSelection, DomainError> {
        self.offline_case_plan()?;
        if digest != self.content_sha256 {
            return Err(DomainError::invalid_argument(
                "reviewed package digest differs",
            ));
        }
        let snapshot = self
            .content
            .snapshots
            .iter()
            .find(|s| matches!(s.role, SnapshotRole::Current))
            .ok_or_else(unknown)?;
        Ok(OfflineRecheckSelection {
            original,
            fresh,
            source_snapshot_sha256: snapshot.snapshot.content_sha256.clone(),
            reviewed_at: self.content.created_at,
        })
    }
}
#[derive(Debug, Serialize)]
pub struct OfflineRecheck {
    pub original: RequestId,
    pub fresh: RequestId,
    pub fresh_saved_at: DateTime<Utc>,
    pub differing_observed_facts: Vec<String>,
    pub inconclusive_facts: Vec<String>,
    /// Comparable observations do not establish application health or authorize a repair.
    pub mutation_authorized: bool,
}
impl BaselineStore {
    pub async fn recheck_offline(
        &self,
        session: &ControllerSession,
        s: OfflineRecheckSelection,
    ) -> Result<OfflineRecheck, DomainError> {
        use super::super::{
            compare,
            device_comparison::{comparable, unknowns},
        };
        let a = self.read(s.original).await?;
        let b = self.read(s.fresh).await?;
        authorized(&b, session)?;
        let age = Utc::now() - b.summary.saved_at;
        if !session
            .granted_capabilities
            .contains(&agentlink_domain::Capability::Diagnostics)
            || a.target.content_sha256 != s.source_snapshot_sha256
            || b.summary.saved_at < s.reviewed_at
            || age < Duration::zero()
            || age > Duration::minutes(2)
        {
            return Err(mismatch());
        }
        let mut unknown = unknowns(&a);
        unknown.extend(unknowns(&b));
        let diff = compare(a, b)?;
        if session.is_closed() {
            return Err(mismatch());
        }
        Ok(OfflineRecheck {
            original: s.original,
            fresh: s.fresh,
            fresh_saved_at: diff.after.saved_at,
            differing_observed_facts: comparable(diff.observed_differences, &unknown)
                .into_iter()
                .map(|d| d.item)
                .collect(),
            inconclusive_facts: unknown.into_iter().collect(),
            mutation_authorized: false,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn explicit_preview_digest_expiry_and_no_overwrite(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = crate::test_support::PrivateTempDir::new()?;
        let output = root.path().join("support.json");
        let snapshot =
            crate::diagnostics::collect_live_snapshot(Some(root.path()), false, &[]).await?;
        let make = |created_at| -> Result<SupportPreview, DomainError> {
            let content = SupportContent {
                created_at,
                snapshots: vec![SupportSnapshot {
                    role: SnapshotRole::Current,
                    snapshot: snapshot.clone(),
                }],
                health: None,
                candidates: None,
                repair: None,
                redacted_log_excerpts_requested: false,
                redacted_log_excerpts: vec![],
                unresolved: vec![UnresolvedEvidence::CauseUnproven],
                cause_established: false,
            };
            Ok(SupportPreview {
                expires_at: created_at + Duration::minutes(30),
                package: SupportPackage {
                    schema_version: 1,
                    content_sha256: content_digest(&content)?,
                    content,
                },
            })
        };
        let preview = make(Utc::now())?;
        let digest = preview.package.content_sha256.clone();
        assert!(
            export_support_package(output.clone(), preview.clone(), "0".repeat(64))
                .await
                .is_err()
        );
        assert!(!output.exists());
        let expired = make(Utc::now() - Duration::hours(1))?;
        assert!(export_support_package(
            output.clone(),
            expired.clone(),
            expired.package.content_sha256
        )
        .await
        .is_err());
        export_support_package(output.clone(), preview.clone(), digest.clone()).await?;
        let imported = inspect_support_package(output.clone()).await?;
        assert_eq!(imported.content_sha256, digest);
        let bytes = std::fs::read(&output)?;
        assert!(export_support_package(output.clone(), preview, digest)
            .await
            .is_err());
        assert_eq!(std::fs::read(&output)?, bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(std::fs::metadata(&output)?.mode() & 0o077, 0);
        }
        let mut tampered: SupportPackage = serde_json::from_slice(&bytes)?;
        tampered.content.cause_established = true;
        assert!(tampered.verify().is_err());
        let scope = SupportSelection {
            current: RequestId::new(),
            health: None,
            candidates: None,
            repair: None,
            include_redacted_log_excerpts: false,
            confirm_scope: false,
        };
        assert!(scope.validate().is_err());
        Ok(())
    }
}
