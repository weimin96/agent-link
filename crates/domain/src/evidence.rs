//! A task receipt is evidence of a recorded action, not proof of the cause of a fault.
use crate::{DomainError, ErrorCode, RequestId, TaskId, TaskState};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub type EvidenceTime = DateTime<Utc>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationConclusion {
    CheckedActionSucceededCauseNotEstablished,
    CheckedActionFailedCauseNotEstablished,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskExecutionEvidence {
    /// Target-derived from the actual persisted ordinary no-extra-argument
    /// request digest. False includes change/workflow context or extra args;
    /// absent on legacy/unknown evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinary_fixed_action: Option<bool>,
    pub request_id: RequestId,
    pub action_name: String,
    pub approval_confirmed: Option<bool>,
    pub process_started_at: Option<DateTime<Utc>>,
    pub state_matches_persisted: bool,
    pub terminal_recorded_at: Option<DateTime<Utc>>,
    pub successful_exit: Option<bool>,
    pub saved_output_bytes: Option<u64>,
    pub output_truncated: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStatusBody {
    pub task_id: TaskId,
    pub state: TaskState,
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<TaskExecutionEvidence>,
}

impl TaskStatusBody {
    pub fn verify_evidence(&self) -> Result<(), DomainError> {
        let Some(e) = &self.evidence else {
            return Ok(());
        };
        let terminal = e.state_matches_persisted
            && self.state.is_terminal()
            && self.state != TaskState::Unknown;
        if e.terminal_recorded_at.is_some() != terminal
            || (e.successful_exit.is_some() && !terminal)
            || e.successful_exit.is_some_and(|yes| {
                self.exit_code.is_none()
                    || yes != (self.state == TaskState::Succeeded && self.exit_code == Some(0))
            })
            || e.action_name.is_empty()
            || e.action_name.len() > 128
            || e.output_truncated.is_some() != e.saved_output_bytes.is_some()
        {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "inconsistent task execution evidence",
            ));
        }
        Ok(())
    }
}
