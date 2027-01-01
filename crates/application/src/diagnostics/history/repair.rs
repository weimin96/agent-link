//! Read-only, explicitly associated repair evidence. A successful verification
//! NEVER promotes a hypothesis to an established root cause.
use super::{
    verification::{ObservedValidation, ValidationSelection},
    BaselineStore,
};
use crate::{
    diagnostics::{DiagnosticBundle, PortReachability, ProjectFact},
    ControllerSession,
};
use agentlink_domain::{DomainError, ErrorCode, SessionId, TaskId, TaskState};
use agentlink_protocol::{
    ChangeReference, ChangeStatusResponse, ChangeStatusState, ChangeValidationEvidence,
    TaskStatusBody,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "matching repair transaction or validation evidence unavailable",
    )
}
fn mismatch() -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied,"selected change and observations must be from the same approved project and current target session")
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Artifact {
    Dist,
    Build,
    Target,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Configuration {
    Env,
    EnvExample,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpFamily {
    Ipv4,
    Ipv6,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RepairCriterion {
    ArtifactPresent { artifact: Artifact },
    ConfigurationPresent { configuration: Configuration },
    LoopbackReachable { port: u16, family: IpFamily },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairSelection {
    pub validation: ValidationSelection,
    pub change: ChangeReference,
    pub change_validation_task_id: TaskId,
    pub criterion: RepairCriterion,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ObservedTransition {
    ConfirmedTransition,
    AlreadySatisfied,
    NotSatisfied,
    Indeterminate,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionEvidence {
    pub criterion: RepairCriterion,
    pub fact_id: String,
    pub before: Value,
    pub after: Value,
    pub transition: ObservedTransition,
}
/// 'None' preserves unavailability and timeout as unknown, rather than
/// converting either into a known absence or known unreachable service.
pub(super) fn criterion_observation(
    report: &DiagnosticBundle,
    criterion: &RepairCriterion,
) -> Result<(String, Value, Option<bool>), DomainError> {
    let project_item = match criterion {
        RepairCriterion::ArtifactPresent { artifact } => Some(match artifact {
            Artifact::Dist => "artifact.dist",
            Artifact::Build => "artifact.build",
            Artifact::Target => "artifact.target",
        }),
        RepairCriterion::ConfigurationPresent { configuration } => Some(match configuration {
            Configuration::Env => "config.env",
            Configuration::EnvExample => "config.env_example",
        }),
        RepairCriterion::LoopbackReachable { .. } => None,
    };
    if let Some(item) = project_item {
        let fact = report
            .content
            .project_facts
            .as_ref()
            .and_then(|m| m.get(item))
            .ok_or_else(mismatch)?;
        let known = match fact {
            ProjectFact::Present => Some(true),
            ProjectFact::Missing => Some(false),
            _ => None,
        };
        return Ok((format!("project.{item}"), json!(fact), known));
    }
    let RepairCriterion::LoopbackReachable { port, family } = criterion else {
        return Err(unknown());
    };
    let probes = report
        .content
        .loopback_ports
        .as_ref()
        .and_then(|m| m.get(port))
        .ok_or_else(mismatch)?;
    let (name, value) = match family {
        IpFamily::Ipv4 => ("ipv4", &probes.ipv4),
        IpFamily::Ipv6 => ("ipv6", &probes.ipv6),
    };
    let known = match value {
        PortReachability::Reachable => Some(true),
        PortReachability::Refused => Some(false),
        _ => None,
    };
    Ok((format!("loopback.{port}.{name}"), json!(value), known))
}
fn criterion_evidence(
    a: &DiagnosticBundle,
    b: &DiagnosticBundle,
    criterion: RepairCriterion,
) -> Result<CriterionEvidence, DomainError> {
    let (fact_id, before, x) = criterion_observation(a, &criterion)?;
    let (_, after, y) = criterion_observation(b, &criterion)?;
    let transition = match (x, y) {
        (Some(false), Some(true)) => ObservedTransition::ConfirmedTransition,
        (Some(true), Some(true)) => ObservedTransition::AlreadySatisfied,
        (_, Some(false)) => ObservedTransition::NotSatisfied,
        _ => ObservedTransition::Indeterminate,
    };
    Ok(CriterionEvidence {
        criterion,
        fact_id,
        before,
        after,
        transition,
    })
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationTimeline {
    /// Target recorded its durable application transition after the first
    /// snapshot and after staging validation; the independent action started
    /// after that timestamp and terminated before the second snapshot.
    RecordedBeforeIndependentCheck,
    /// Older receipts or unavailable directory/timing evidence.
    Unknown,
    OutsideSelectedIntervalOrOrder,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurrentChangeObservation {
    AppliedAndReviewedFilesMatch,
    AppliedButReviewedFilesDiffer,
    AppliedMatchUnknown,
    NotCurrentlyApplied,
    StateUnknown,
}
#[derive(Debug, Serialize)]
pub struct RepairReport {
    pub version: u8,
    pub session_id: SessionId,
    pub criterion: CriterionEvidence,
    pub current_change: ChangeStatusResponse,
    pub current_change_observation: CurrentChangeObservation,
    pub staged_validation: ChangeValidationEvidence,
    pub staged_validation_task: TaskStatusBody,
    pub independent_check: ObservedValidation,
    pub application_timeline: ApplicationTimeline,
    /// All associations are selected by the operator. No root-cause proof,
    /// business-health certification, or durable recovery guarantee is made.
    pub cause_established: bool,
}
fn valid_sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub(super) fn select_stage_proof(
    status: &ChangeStatusResponse,
    task_id: TaskId,
) -> Result<ChangeValidationEvidence, DomainError> {
    let entries = status.validation_evidence.as_deref().ok_or_else(unknown)?;
    if entries.len() > 8 {
        return Err(unknown());
    }
    let mut matched = entries.iter().filter(|p| p.task_id == task_id);
    let proof = matched.next().ok_or_else(unknown)?;
    if matched.next().is_some()
        || proof.matches_current_definition == Some(false)
        || !valid_sha(&proof.definition_sha256)
        || !valid_sha(&proof.result_sha256)
        || !status.validation_actions.contains(&proof.action_name)
        || !status.completed_validations.contains(&proof.action_name)
    {
        return Err(unknown());
    }
    let expected = hex::encode(Sha256::digest(
        format!(
            "task={} review={} action={} definition={} exit=0",
            task_id, status.review_sha256, proof.action_name, proof.definition_sha256
        )
        .as_bytes(),
    ));
    if expected != proof.result_sha256 {
        return Err(unknown());
    }
    Ok(proof.clone())
}
pub(super) fn stage_interval(
    proof: &ChangeValidationEvidence,
    task: &TaskStatusBody,
) -> Result<(DateTime<Utc>, DateTime<Utc>), DomainError> {
    task.verify_evidence()?;
    let e = task.evidence.as_ref().ok_or_else(unknown)?;
    let (Some(start), Some(end)) = (e.process_started_at, e.terminal_recorded_at) else {
        return Err(unknown());
    };
    let at: DateTime<Utc> = proof.verified_at.parse().map_err(|_| unknown())?;
    if task.task_id != proof.task_id
        || e.action_name != proof.action_name
        || task.state != TaskState::Succeeded
        || task.exit_code != Some(0)
        || e.approval_confirmed != Some(true)
        || !e.state_matches_persisted
        || e.successful_exit != Some(true)
        || end < start
        || end != at
    {
        return Err(unknown());
    }
    Ok((start, end))
}
fn application_timeline(
    status: &ChangeStatusResponse,
    before: DateTime<Utc>,
    after: DateTime<Utc>,
    stage: (DateTime<Utc>, DateTime<Utc>),
    independent: &TaskStatusBody,
) -> ApplicationTimeline {
    let Some(applied) = status.application_recorded_at else {
        return ApplicationTimeline::Unknown;
    };
    let Some(start) = independent
        .evidence
        .as_ref()
        .and_then(|e| e.process_started_at)
    else {
        return ApplicationTimeline::Unknown;
    };
    if status.state == ChangeStatusState::Applied
        && stage.0 >= before
        && stage.1 <= applied
        && applied <= start
        && start <= after
    {
        ApplicationTimeline::RecordedBeforeIndependentCheck
    } else {
        ApplicationTimeline::OutsideSelectedIntervalOrOrder
    }
}
fn current_observation(status: &ChangeStatusResponse) -> CurrentChangeObservation {
    match status.state {
        ChangeStatusState::Applied => match status.original_matches_review {
            Some(true) => CurrentChangeObservation::AppliedAndReviewedFilesMatch,
            Some(false) => CurrentChangeObservation::AppliedButReviewedFilesDiffer,
            None => CurrentChangeObservation::AppliedMatchUnknown,
        },
        ChangeStatusState::Prepared
        | ChangeStatusState::Restored
        | ChangeStatusState::Discarded => CurrentChangeObservation::NotCurrentlyApplied,
        _ => CurrentChangeObservation::StateUnknown,
    }
}
impl BaselineStore {
    /// Explicit inspection only. Baseline captures, approval, review, staged
    /// validation, delivery and the independent check remain separate actions.
    pub async fn repair_report(
        &self,
        session: &ControllerSession,
        selection: RepairSelection,
    ) -> Result<RepairReport, DomainError> {
        selection.change.validate()?;
        if selection.validation.task_id == selection.change_validation_task_id {
            return Err(DomainError::invalid_argument(
                "select a separate independent check task",
            ));
        }
        let first = self.read(selection.validation.before).await?;
        let last = self.read(selection.validation.after).await?;
        if !first.summary.request.include_project
            || first.summary.project_scope_id.is_none()
            || first.summary.session_id != session.session_id
            || last.summary.session_id != session.session_id
        {
            return Err(mismatch());
        }
        let expected_scope = first.summary.project_scope_id;
        // Existing inspector enforces both full authenticated keys, exact
        // collection scope, request ID/action/terminal approval evidence.
        let independent_check = self
            .inspect_validation(session, selection.validation)
            .await?;
        if independent_check
            .validation_task
            .evidence
            .as_ref()
            .and_then(|e| e.ordinary_fixed_action)
            != Some(true)
        {
            return Err(unknown());
        }
        let criterion = criterion_evidence(&first.target, &last.target, selection.criterion)?;
        let current_change = session.change_status(selection.change.clone()).await?;
        if current_change.change_id != selection.change.change_id
            || current_change.review_sha256 != selection.change.review_sha256
            || current_change.baseline_scope_id != expected_scope
        {
            return Err(mismatch());
        }
        let staged_validation =
            select_stage_proof(&current_change, selection.change_validation_task_id)?;
        let staged_validation_task = session.task_status(staged_validation.task_id).await?;
        let stage = stage_interval(&staged_validation, &staged_validation_task)?;
        // Another read verifies that the authoritative change didn't drift
        // while its validation evidence was being queried.
        let latest = session.change_status(selection.change).await?;
        if latest != current_change || session.is_closed() {
            return Err(unknown());
        }
        let application_timeline = application_timeline(
            &current_change,
            first.summary.collected_at,
            last.summary.collected_at,
            stage,
            &independent_check.validation_task,
        );
        let current_change_observation = current_observation(&current_change);
        Ok(RepairReport {
            version: 1,
            session_id: session.session_id,
            criterion,
            current_change,
            current_change_observation,
            staged_validation,
            staged_validation_task,
            independent_check,
            application_timeline,
            cause_established: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn criteria_are_exact_facts_and_never_turn_unknown_into_success(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let p = tempfile::tempdir()?;
        let a = crate::diagnostics::collect_live_snapshot(Some(p.path()), false, &[]).await?;
        std::fs::create_dir(p.path().join("dist"))?;
        let b = crate::diagnostics::collect_live_snapshot(Some(p.path()), false, &[]).await?;
        let select = RepairCriterion::ArtifactPresent {
            artifact: Artifact::Dist,
        };
        assert_eq!(
            criterion_evidence(&a, &b, select.clone())?.transition,
            ObservedTransition::ConfirmedTransition
        );
        assert_eq!(
            criterion_evidence(&b, &b, select.clone())?.transition,
            ObservedTransition::AlreadySatisfied
        );
        assert_eq!(
            criterion_evidence(&b, &a, select.clone())?.transition,
            ObservedTransition::NotSatisfied
        );
        let mut unavailable = a.clone();
        unavailable
            .content
            .project_facts
            .as_mut()
            .ok_or_else(unknown)?
            .insert("artifact.dist".into(), ProjectFact::Unavailable);
        assert_eq!(
            criterion_evidence(&unavailable, &b, select)?.transition,
            ObservedTransition::Indeterminate
        );
        assert!(criterion_evidence(
            &a,
            &b,
            RepairCriterion::LoopbackReachable {
                port: 1,
                family: IpFamily::Ipv4
            }
        )
        .is_err());
        Ok(())
    }
}
