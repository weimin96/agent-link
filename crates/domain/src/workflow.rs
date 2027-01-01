//! Bounded reviewable fixed-action workflows. No executable/argv from the controller.
use crate::{Capability, DeviceId, DomainError, ErrorCode, RequestId, SessionId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStep {
    pub request_id: RequestId,
    pub action_name: String,
    /// Controller observation deadline; not a remote-process cancellation.
    pub wait_seconds: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowPlan {
    pub plan_id: RequestId,
    pub title: String,
    pub steps: Vec<WorkflowStep>,
}
impl WorkflowPlan {
    pub fn digest(&self) -> Result<String, DomainError> {
        let mut ids = BTreeSet::new();
        if self.title.trim().is_empty()
            || self.title.len() > 256
            || self.steps.is_empty()
            || self.steps.len() > 8
            || self.steps.iter().any(|s| {
                s.action_name.trim().is_empty()
                    || s.action_name.len() > 128
                    || !(1..=3600).contains(&s.wait_seconds)
                    || !ids.insert(s.request_id)
            })
        {
            return Err(DomainError::invalid_argument(
                "workflow requires 1–8 distinct fixed-action steps and wait deadlines 1–3600s",
            ));
        }
        Ok(hex::encode(Sha256::digest(
            serde_json::to_vec(self).map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "cannot encode workflow plan")
            })?,
        )))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedWorkflowStep {
    pub request_id: RequestId,
    pub action_name: String,
    pub definition_sha256: String,
    pub runtime_timeout_seconds: u64,
    pub required_capability: Capability,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowReviewReceipt {
    pub session_id: SessionId,
    pub plan_id: RequestId,
    pub plan_sha256: String,
    pub steps: Vec<ReviewedWorkflowStep>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStepContext {
    pub plan_id: RequestId,
    pub plan_sha256: String,
    pub definition_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingWorkflowApproval {
    pub peer: DeviceId,
    pub plan: WorkflowPlan,
    pub review: WorkflowReviewReceipt,
}
/// 计算规范化请求的不可变 SHA-256 摘要（绑定 action_name + args）。
#[must_use]
pub fn compute_request_digest(action_name: &str, args: &[String]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(action_name.as_bytes());
    hasher.update([0u8]);
    for arg in args {
        hasher.update((arg.len() as u64).to_be_bytes());
        hasher.update(arg.as_bytes());
    }
    hex::encode(hasher.finalize())
}

pub fn submission_digest(
    action: &str,
    args: &[String],
    workflow: Option<&WorkflowStepContext>,
) -> String {
    match workflow {
        None => compute_request_digest(action, args),
        Some(ctx) => compute_request_digest(
            "workflow.step",
            &[
                ctx.plan_id.to_string(),
                ctx.plan_sha256.clone(),
                ctx.definition_sha256.clone(),
                action.to_owned(),
            ],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_action_digest_stays_compatible_with_existing_receipts() {
        assert_eq!(
            compute_request_digest("build", &[String::from("--offline")]),
            "6874e85b0e79c7f140e132240854fe560170cf6d1ee021658eb9676d5b98e01a"
        );
    }

    #[test]
    fn plan_digest_binds_order_and_rejects_reused_step_ids() -> Result<(), DomainError> {
        let step = WorkflowStep {
            request_id: RequestId::new(),
            action_name: "build".into(),
            wait_seconds: 120,
        };
        let mut plan = WorkflowPlan {
            plan_id: RequestId::new(),
            title: "fixture".into(),
            steps: vec![step.clone()],
        };
        let original = plan.digest()?;
        plan.steps.push(step.clone());
        assert!(plan.digest().is_err());
        plan.steps[1].request_id = RequestId::new();
        assert_ne!(plan.digest()?, original);
        let digest = plan.digest()?;
        plan.steps.reverse();
        assert_ne!(plan.digest()?, digest);
        plan.steps[0].wait_seconds = 0;
        assert!(plan.digest().is_err());
        Ok(())
    }
}
