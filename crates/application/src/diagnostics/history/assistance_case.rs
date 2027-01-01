//! A single explicitly selected investigation, projected from authoritative
//! sources. A retained snapshot is a locator, never a grant. Inspection has
//! no dispatch path and does not persist another copy of operational data.
use super::{
    compare,
    engineering::authorized,
    mismatch,
    repair::{
        ApplicationTimeline, CurrentChangeObservation, ObservedTransition, RepairReport,
        RepairSelection,
    },
    verification::{Hypothesis, ValidationConclusion},
    BaselineStore,
};
use crate::{
    diagnostics::DiagnosticDifference,
    workflow_runner::{case_workflow_history, CaseWorkflowHistory},
    ControllerSession,
};
use chrono::{DateTime, Utc};
use devbridge_domain::{
    Capability, DeviceId, DomainError, ErrorCode, RequestId, SessionId, TaskId, TaskState,
};
use devbridge_protocol::{
    ChangeRecoveryPreflight, ChangeReference, ChangeStatusResponse, ChangeStatusState,
    TaskStatusBody,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseSymptom {
    BuildFailure,
    StartupFailure,
    ServiceUnavailable,
    EnvironmentMismatch,
    Other,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaseSelection {
    pub baseline_id: RequestId,
    pub symptom: CaseSymptom,
    /// An explicitly selected earlier baseline, not an inferred normal state.
    pub reference_baseline_id: Option<RequestId>,
    pub workflow_plan_id: Option<RequestId>,
    pub evidence: Option<CaseEvidenceSelection>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CaseEvidenceSelection {
    Task {
        task_id: TaskId,
        request_id: RequestId,
    },
    Change {
        reference: ChangeReference,
    },
    Repair {
        selection: RepairSelection,
    },
}
#[derive(Debug, Serialize)]
pub struct CaseTask {
    pub task_id: TaskId,
    pub request_id: RequestId,
    pub state: TaskState,
    pub approved: Option<bool>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub terminal_recorded_at: Option<DateTime<Utc>>,
    pub successful_exit: Option<bool>,
}
fn task_projection(
    task: &TaskStatusBody,
    task_id: TaskId,
    request_id: RequestId,
) -> Result<CaseTask, DomainError> {
    task.verify_evidence()?;
    let e = task
        .evidence
        .as_ref()
        .filter(|e| {
            e.request_id == request_id && task.task_id == task_id && e.state_matches_persisted
        })
        .ok_or_else(|| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "original task receipt cannot be matched; inspect it without resubmitting",
            )
        })?;
    if matches!((e.process_started_at,e.terminal_recorded_at),(Some(a),Some(b)) if b<a) {
        return Err(DomainError::new(
            ErrorCode::ProtocolViolation,
            "task terminal receipt precedes execution",
        ));
    }
    Ok(CaseTask {
        task_id,
        request_id,
        state: task.state,
        approved: e.approval_confirmed,
        started_at: e.process_started_at,
        completed_at: e.process_started_at.and(e.terminal_recorded_at),
        terminal_recorded_at: e.terminal_recorded_at,
        successful_exit: e.successful_exit,
    })
}
#[derive(Debug, Serialize)]
pub struct CaseChange {
    pub reference: ChangeReference,
    pub state: ChangeStatusState,
    pub applied_at: Option<DateTime<Utc>>,
    pub matches_review: Option<bool>,
}
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryObservation {
    NotChecked,
    ReadyAtInspection,
    Blocked,
    Unknown,
    NotApplicable,
}
fn recovery(s: &ChangeStatusResponse) -> RecoveryObservation {
    match (s.state, s.recovery_preflight) {
        (ChangeStatusState::Applied, Some(ChangeRecoveryPreflight::Ready))
            if s.original_matches_review == Some(true) =>
        {
            RecoveryObservation::ReadyAtInspection
        }
        (ChangeStatusState::Applied, Some(ChangeRecoveryPreflight::Blocked)) => {
            RecoveryObservation::Blocked
        }
        (
            ChangeStatusState::Prepared
            | ChangeStatusState::Restored
            | ChangeStatusState::Discarded,
            Some(ChangeRecoveryPreflight::NotApplicable) | None,
        ) => RecoveryObservation::NotApplicable,
        _ => RecoveryObservation::Unknown,
    }
}
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CaseVerification {
    NotChecked,
    CriterionTransitionObserved,
    AlreadySatisfiedBefore,
    CriterionNotSatisfied,
    IndependentCheckFailed,
    ReviewedFilesChanged,
    Incomplete,
}
fn verify(r: &RepairReport) -> CaseVerification {
    if matches!(
        r.current_change_observation,
        CurrentChangeObservation::AppliedButReviewedFilesDiffer
    ) {
        return CaseVerification::ReviewedFilesChanged;
    }
    if !matches!(
        r.current_change_observation,
        CurrentChangeObservation::AppliedAndReviewedFilesMatch
    ) || r.application_timeline != ApplicationTimeline::RecordedBeforeIndependentCheck
    {
        return CaseVerification::Incomplete;
    }
    if matches!(
        r.independent_check.conclusion,
        ValidationConclusion::CheckedActionFailedCauseNotEstablished
    ) {
        return CaseVerification::IndependentCheckFailed;
    }
    match r.criterion.transition {
        ObservedTransition::ConfirmedTransition => CaseVerification::CriterionTransitionObserved,
        ObservedTransition::AlreadySatisfied => CaseVerification::AlreadySatisfiedBefore,
        ObservedTransition::NotSatisfied => CaseVerification::CriterionNotSatisfied,
        ObservedTransition::Indeterminate => CaseVerification::Incomplete,
    }
}
#[derive(Debug, Serialize)]
pub struct AssistanceCase {
    pub version: u8,
    /// One investigation per explicitly captured starting snapshot; repeat
    /// inspection reconciles the original locators rather than replaying work.
    pub case_id: RequestId,
    pub target_device_id: DeviceId,
    pub session_id: SessionId,
    pub symptom: CaseSymptom,
    pub reference_baseline_id: Option<RequestId>,
    pub after_baseline_id: Option<RequestId>,
    pub observed_differences: Vec<DiagnosticDifference>,
    pub hypotheses: Vec<Hypothesis>,
    pub workflow_history: Option<CaseWorkflowHistory>,
    pub change: Option<CaseChange>,
    pub staged_task_id: Option<TaskId>,
    pub staged_definition_matches_now: Option<bool>,
    pub task: Option<CaseTask>,
    pub criterion_fact: Option<String>,
    pub verification: CaseVerification,
    pub recovery: RecoveryObservation,
    pub cause_established: bool,
    pub guidance: CaseGuidance,
}
impl AssistanceCase {
    fn attach_change(&mut self, status: &ChangeStatusResponse) {
        self.change = Some(CaseChange {
            reference: ChangeReference {
                change_id: status.change_id,
                review_sha256: status.review_sha256.clone(),
            },
            state: status.state,
            applied_at: status.application_recorded_at,
            matches_review: status.original_matches_review,
        });
        self.recovery = recovery(status);
    }
}
impl BaselineStore {
    pub async fn assistance_case(
        &self,
        session: &ControllerSession,
        s: CaseSelection,
    ) -> Result<AssistanceCase, DomainError> {
        let baseline = self.read(s.baseline_id).await?;
        authorized(&baseline, session)?;
        if !session
            .granted_capabilities
            .contains(&Capability::Diagnostics)
        {
            return Err(mismatch());
        }
        let mut report = AssistanceCase {
            version: 1,
            case_id: s.baseline_id,
            target_device_id: session.target_device_id,
            session_id: session.session_id,
            symptom: s.symptom,
            reference_baseline_id: s.reference_baseline_id,
            after_baseline_id: None,
            observed_differences: vec![],
            hypotheses: vec![],
            workflow_history: None,
            change: None,
            staged_task_id: None,
            staged_definition_matches_now: None,
            task: None,
            criterion_fact: None,
            verification: CaseVerification::NotChecked,
            recovery: RecoveryObservation::NotChecked,
            cause_established: false,
            guidance: CaseGuidance {
                next: NextInspection::StopForOwnerReview,
                tool: None,
            },
        };
        if let Some(id) = s.reference_baseline_id {
            let comparison = compare(self.read(id).await?, baseline.clone())?;
            report.observed_differences = comparison.observed_differences;
            report.hypotheses = comparison.hypotheses;
        }
        if let Some(plan) = s.workflow_plan_id {
            report.workflow_history = Some(
                case_workflow_history(
                    self.root.clone(),
                    plan,
                    session.session_id,
                    session.target_device_id,
                    session.target_fingerprint.clone(),
                )
                .await?,
            );
        }
        match s.evidence {
            None => {}
            Some(CaseEvidenceSelection::Task {
                task_id,
                request_id,
            }) => {
                let t = session.task_status(task_id).await?;
                report.task = Some(task_projection(&t, task_id, request_id)?);
            }
            Some(CaseEvidenceSelection::Change { reference }) => {
                reference.validate()?;
                let scope = baseline.summary.project_scope_id.ok_or_else(mismatch)?;
                let status = session.change_status(reference.clone()).await?;
                if status.change_id != reference.change_id
                    || status.review_sha256 != reference.review_sha256
                    || status.baseline_scope_id != Some(scope)
                {
                    return Err(mismatch());
                }
                report.attach_change(&status);
            }
            Some(CaseEvidenceSelection::Repair { selection }) => {
                if selection.validation.before != s.baseline_id {
                    return Err(DomainError::invalid_argument(
                        "repair evidence must start at the case baseline",
                    ));
                }
                let (id, request) = (
                    selection.validation.task_id,
                    selection.validation.request_id,
                );
                let r = self.repair_report(session, selection).await?;
                report.verification = verify(&r);
                report.criterion_fact = Some(r.criterion.fact_id);
                report.task = Some(task_projection(
                    &r.independent_check.validation_task,
                    id,
                    request,
                )?);
                report.staged_task_id = Some(r.staged_validation_task.task_id);
                report.staged_definition_matches_now =
                    r.staged_validation.matches_current_definition;
                report.after_baseline_id = Some(r.independent_check.observations.after.id);
                report.attach_change(&r.current_change);
            }
        }
        if session.is_closed() {
            return Err(mismatch());
        }
        report.guidance = CaseGuidance::from_case(&report, &session.granted_capabilities);
        Ok(report)
    }
}

/// A recommendation, never a dispatch or an authority token. No arbitrary
/// terminal/browser fallback when a narrower diagnostic action is unavailable.
#[derive(Debug, Copy, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NextInspection {
    ReviewWorkflowReceipts,
    ReconcileOriginalTask,
    InspectReviewedChange,
    ListRegisteredChecks,
    CompareApprovedObservations,
    PresentVerifiedCriterion,
    StopForOwnerReview,
}
impl NextInspection {
    /// Availability refers to the narrow read-only tool, not to any subsequent execution.
    pub fn tool(self) -> Option<&'static str> {
        match self {
            Self::ReviewWorkflowReceipts => Some("workflow.observe"),
            Self::ReconcileOriginalTask | Self::InspectReviewedChange => Some("case.inspect"),
            Self::ListRegisteredChecks => Some("action.list"),
            Self::CompareApprovedObservations => Some("case.compare"),
            Self::PresentVerifiedCriterion | Self::StopForOwnerReview => None,
        }
    }
}
#[derive(Debug, Serialize)]
pub struct CaseGuidance {
    pub next: NextInspection,
    pub tool: Option<&'static str>,
}
impl CaseGuidance {
    fn from_case(c: &AssistanceCase, grants: &std::collections::BTreeSet<Capability>) -> Self {
        use crate::workflow_runner::{WorkflowStepEvidence as W, WorkflowVerificationState as V};
        use NextInspection::*;
        let next = if c.workflow_history.as_ref().is_some_and(|h| {
            h.consistency != V::Verified
                || h.steps.iter().any(|s| {
                    matches!(
                        s.historical_evidence,
                        W::Unknown | W::DispatchIntent | W::Accepted | W::ConfirmedUndispatched
                    )
                })
        }) {
            ReviewWorkflowReceipts
        } else if c
            .task
            .as_ref()
            .is_some_and(|t| !t.state.is_terminal() || t.state == TaskState::Unknown)
        {
            ReconcileOriginalTask
        } else if c.verification == CaseVerification::CriterionTransitionObserved {
            PresentVerifiedCriterion
        } else if c.change.is_some() {
            if c.recovery == RecoveryObservation::Blocked {
                StopForOwnerReview
            } else {
                InspectReviewedChange
            }
        } else if matches!(c.symptom, CaseSymptom::EnvironmentMismatch) {
            CompareApprovedObservations
        } else if grants.contains(&Capability::PredefinedAction) {
            ListRegisteredChecks
        } else {
            StopForOwnerReview
        };
        Self {
            next,
            tool: next.tool(),
        }
    }
}

#[cfg(test)]
mod tests;
