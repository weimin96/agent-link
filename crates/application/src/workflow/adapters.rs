//! Runtime catalog and grant-bound task ledger adapters for the workflow policy.
use super::*;
use crate::TaskOrchestrator;
use agentlink_domain::DeviceId;
use agentlink_protocol::TaskSubmitBody;
use agentlink_storage::TaskBinding;
use sha2::{Digest, Sha256};
impl WorkflowCatalog for TaskOrchestrator {
    fn review(&self, step: &WorkflowStep) -> Result<ReviewedWorkflowStep, DomainError> {
        let (def, _) = self.registry().resolve(&step.action_name, &[])?;
        let bytes = serde_json::to_vec(def).map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "cannot encode action definition")
        })?;
        Ok(ReviewedWorkflowStep {
            request_id: step.request_id,
            action_name: step.action_name.clone(),
            definition_sha256: hex::encode(Sha256::digest(bytes)),
            runtime_timeout_seconds: def.timeout_seconds,
            required_capability: def.required_capability,
        })
    }
}

pub(crate) struct BoundEvidence<'a> {
    pub orchestrator: &'a TaskOrchestrator,
    pub peer: DeviceId,
    pub session: SessionId,
    pub binding: &'a TaskBinding,
}
impl BoundEvidence<'_> {
    pub(crate) fn is_fresh(&self, id: RequestId, digest: &str) -> Result<bool, DomainError> {
        Ok(self
            .orchestrator
            .store()
            .lookup_bound_request(self.peer, self.session, id, digest, self.binding)?
            .is_none())
    }
}
impl WorkflowEvidence for BoundEvidence<'_> {
    fn session(&self) -> SessionId {
        self.session
    }
    fn outcome(
        &self,
        id: RequestId,
        digest: &str,
    ) -> Result<Option<(TaskState, Option<i32>)>, DomainError> {
        let Some(row) = self.orchestrator.store().lookup_bound_request(
            self.peer,
            self.session,
            id,
            digest,
            self.binding,
        )?
        else {
            return Ok(None);
        };
        let projected =
            self.orchestrator
                .get_bound_status(row.id, self.session, self.peer, self.binding)?;
        Ok(Some((projected.state, projected.exit_code)))
    }
}
impl WorkflowGrant {
    pub fn verify_step(
        &self,
        orch: &TaskOrchestrator,
        peer: DeviceId,
        session: SessionId,
        id: RequestId,
        submit: &TaskSubmitBody,
        binding: &TaskBinding,
    ) -> Result<(), DomainError> {
        self.verify_bound_step(
            orch,
            &BoundEvidence {
                orchestrator: orch,
                peer,
                session,
                binding,
            },
            id,
            &submit.action_name,
            &submit.args,
            submit.workflow.as_ref(),
        )
    }
}
