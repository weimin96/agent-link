//! A difference can motivate a target-approved test; it cannot establish a cause.
use super::{BaselineComparison, BaselineStore, DiagnosticDifference};
use crate::ControllerSession;
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId, TaskId};
use agentlink_protocol::{ActionSummary, TaskStatusBody};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HypothesisKind {
    RuntimeCompatibility,
    DependencyDrift,
    ServiceReachability,
    ConfigurationOrArtifact,
    PlatformDifference,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hypothesis {
    pub fact_id: String,
    pub possible_explanation: HypothesisKind,
}
pub(super) fn hypotheses(diffs: &[DiagnosticDifference]) -> Vec<Hypothesis> {
    diffs
        .iter()
        .map(|d| {
            let kind = if d.item.starts_with("tool.") {
                HypothesisKind::RuntimeCompatibility
            } else if d.item.starts_with("project.lock.") {
                HypothesisKind::DependencyDrift
            } else if d.item.starts_with("loopback.") {
                HypothesisKind::ServiceReachability
            } else if d.item.starts_with("project.") {
                HypothesisKind::ConfigurationOrArtifact
            } else {
                HypothesisKind::PlatformDifference
            };
            Hypothesis {
                fact_id: d.item.clone(),
                possible_explanation: kind,
            }
        })
        .collect()
}
#[derive(Debug, Clone, Serialize)]
pub struct ValidationOptions {
    pub session_id: SessionId,
    pub registered_fixed_actions: Vec<String>,
    pub high_privilege_actions: Vec<String>,
    pub requires_target_approval: bool,
}
#[derive(Debug, Serialize)]
pub struct ObservedValidation {
    pub observations: BaselineComparison,
    pub session_id: SessionId,
    pub validation_task: TaskStatusBody,
    /// Only the registered action's outcome and observed scope are verified.
    /// A successful build cannot by itself prove a hypothesized root cause.
    pub conclusion: ValidationConclusion,
}
pub use agentlink_domain::evidence::ValidationConclusion;
fn ineligible() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "validation must use an advertised, permitted, fixed action on the same target",
    )
}
fn eligible(session: &ControllerSession, a: &ActionSummary) -> bool {
    crate::verification::eligible_action(
        &session.granted_capabilities,
        &a.name,
        a.required_capability,
        a.allow_extra_args,
    )
}
pub async fn validation_options(
    session: &ControllerSession,
) -> Result<ValidationOptions, DomainError> {
    let actions: Vec<_> = session
        .list_actions()
        .await?
        .into_iter()
        .filter(|a| eligible(session, a))
        .collect();
    let mut high_privilege_actions: Vec<_> = actions
        .iter()
        .filter(|a| a.is_high_privilege)
        .map(|a| a.name.clone())
        .collect();
    high_privilege_actions.sort();
    high_privilege_actions.dedup();
    let mut names: Vec<_> = actions.into_iter().map(|a| a.name).collect();
    names.sort();
    names.dedup();
    Ok(ValidationOptions {
        session_id: session.session_id,
        registered_fixed_actions: names,
        high_privilege_actions,
        requires_target_approval: true,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationSelection {
    pub before: RequestId,
    pub after: RequestId,
    pub task_id: TaskId,
    pub request_id: RequestId,
    pub action_name: String,
}
fn verify_evidence(
    s: &ValidationSelection,
    ob: &BaselineComparison,
    task: &TaskStatusBody,
) -> Result<ValidationConclusion, DomainError> {
    crate::verification::verify_action_outcome(
        task,
        &crate::verification::ValidationScope {
            task_id: s.task_id,
            request_id: s.request_id,
            action_name: &s.action_name,
            before: ob.before.collected_at,
            after: ob.after.collected_at,
        },
    )
}
impl BaselineStore {
    /// Inspection only: never dispatch, repeat, cancel or approve a task.
    pub async fn inspect_validation(
        &self,
        session: &ControllerSession,
        selection: ValidationSelection,
    ) -> Result<ObservedValidation, DomainError> {
        let before = self.read(selection.before).await?;
        let after = self.read(selection.after).await?;
        use sha2::{Digest, Sha256};
        let key = hex::encode(Sha256::digest(session.authenticated_target_key()));
        if [&before, &after].iter().any(|r| {
            r.summary.session_id != session.session_id
                || r.summary.target_device_id != session.target_device_id
                || r.target_key_sha256 != key
        }) {
            return Err(ineligible());
        }
        let observations = super::compare(before, after)?;
        if !validation_options(session)
            .await?
            .registered_fixed_actions
            .contains(&selection.action_name)
        {
            return Err(ineligible());
        }
        let validation_task = session.task_status(selection.task_id).await?;
        let conclusion = verify_evidence(&selection, &observations, &validation_task)?;
        if session.is_closed() {
            return Err(ineligible());
        }
        Ok(ObservedValidation {
            observations,
            session_id: session.session_id,
            validation_task,
            conclusion,
        })
    }
}
