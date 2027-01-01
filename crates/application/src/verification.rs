//! Selection and outcome policy; no file, network, process or database access.
use devbridge_domain::{
    evidence::{EvidenceTime, TaskStatusBody, ValidationConclusion},
    Capability, DomainError, ErrorCode, RequestId, TaskId, TaskState,
};
use std::collections::BTreeSet;

pub struct ValidationScope<'a> {
    pub before: EvidenceTime,
    pub after: EvidenceTime,
    pub task_id: TaskId,
    pub request_id: RequestId,
    pub action_name: &'a str,
}

#[must_use]
pub fn eligible_action(
    grants: &BTreeSet<Capability>,
    name: &str,
    required: Capability,
    accepts_extra: bool,
) -> bool {
    required == Capability::PredefinedAction
        && grants.contains(&required)
        && !accepts_extra
        && !name.is_empty()
        && name.len() <= 128
        && !name.chars().any(char::is_control)
}

pub fn verify_action_outcome(
    task: &TaskStatusBody,
    scope: &ValidationScope<'_>,
) -> Result<ValidationConclusion, DomainError> {
    fn missing() -> DomainError {
        DomainError::new(
            ErrorCode::StateUnknown,
            "matching approved execution evidence in the observation interval is missing",
        )
    }
    task.verify_evidence()?;
    let e = task.evidence.as_ref().ok_or_else(missing)?;
    let (Some(start), Some(end)) = (e.process_started_at, e.terminal_recorded_at) else {
        return Err(missing());
    };
    if task.task_id != scope.task_id
        || e.request_id != scope.request_id
        || e.action_name != scope.action_name
        || e.ordinary_fixed_action != Some(true)
        || e.approval_confirmed != Some(true)
        || !e.state_matches_persisted
        || start < scope.before
        || end < start
        || end > scope.after
    {
        return Err(missing());
    }
    match (task.state, task.exit_code, e.successful_exit) {
        (TaskState::Succeeded, Some(0), Some(true)) => {
            Ok(ValidationConclusion::CheckedActionSucceededCauseNotEstablished)
        }
        (TaskState::Failed, Some(code), Some(false)) if code != 0 => {
            Ok(ValidationConclusion::CheckedActionFailedCauseNotEstablished)
        }
        _ => Err(missing()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devbridge_domain::evidence::TaskExecutionEvidence;
    #[test]
    fn zero_exit_is_not_verification_without_matching_independent_evidence(
    ) -> Result<(), DomainError> {
        let before = EvidenceTime::from_timestamp(120, 0)
            .ok_or_else(|| DomainError::invalid_argument("fixture time"))?;
        let after = EvidenceTime::from_timestamp(135, 0)
            .ok_or_else(|| DomainError::invalid_argument("fixture time"))?;
        let scope = ValidationScope {
            before,
            after,
            task_id: TaskId::new(),
            request_id: RequestId::new(),
            action_name: "test",
        };
        let e = TaskExecutionEvidence {
            ordinary_fixed_action: Some(true),
            request_id: scope.request_id,
            action_name: scope.action_name.into(),
            approval_confirmed: Some(true),
            process_started_at: Some(before),
            state_matches_persisted: true,
            terminal_recorded_at: Some(after),
            successful_exit: Some(true),
            saved_output_bytes: None,
            output_truncated: None,
        };
        let mut task = TaskStatusBody {
            task_id: scope.task_id,
            state: TaskState::Succeeded,
            exit_code: Some(0),
            evidence: Some(e.clone()),
        };
        assert!(matches!(
            verify_action_outcome(&task, &scope),
            Ok(ValidationConclusion::CheckedActionSucceededCauseNotEstablished)
        ));
        for invalid in [
            TaskExecutionEvidence {
                ordinary_fixed_action: None,
                ..e.clone()
            },
            TaskExecutionEvidence {
                approval_confirmed: None,
                ..e.clone()
            },
            TaskExecutionEvidence {
                request_id: RequestId::new(),
                ..e.clone()
            },
            TaskExecutionEvidence {
                process_started_at: Some(after),
                terminal_recorded_at: Some(before),
                ..e.clone()
            },
        ] {
            task.evidence = Some(invalid);
            assert!(verify_action_outcome(&task, &scope).is_err());
        }
        task.evidence = None;
        assert!(verify_action_outcome(&task, &scope).is_err());
        Ok(())
    }
}
