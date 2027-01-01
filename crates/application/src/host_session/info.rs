//! No transport ownership here: session ordering, revocation pumping and delivery
//! of the correlated receipt remain in the authenticated host loop.
use super::*;
use crate::diagnostics::history::SessionProjectAlias;
use crate::workflow::{BoundEvidence, PendingWorkflowApproval, WorkflowGrant};
use devbridge_protocol::{
    BaselineApproval, EnvironmentRequest, WorkflowPlan, WorkflowReviewReceipt,
};

pub(super) struct InfoHost<'a> {
    pub session: SessionId,
    pub peer: DeviceId,
    pub services: &'a HostServices,
    pub authority: &'a LocalSessionAuthority,
    pub prompt: &'a dyn ApprovalPrompt,
    pub live_until: chrono::DateTime<Utc>,
    pub binding: &'a TaskBinding,
    pub admitted: &'a (dyn Fn() -> bool + Sync),
}
impl InfoHost<'_> {
    fn require(&self, capability: Capability) -> Result<(), DomainError> {
        self.authority
            .authorize(self.session, self.peer, capability)?;
        if !(self.admitted)() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "inspection no longer admitted",
            ));
        }
        Ok(())
    }
    fn remaining(&self, seconds: u64) -> std::time::Duration {
        (self.live_until - Utc::now())
            .to_std()
            .unwrap_or_default()
            .min(std::time::Duration::from_secs(seconds))
    }
    async fn approved<F>(&self, revoke: &mut watch::Receiver<bool>, future: F) -> bool
    where
        F: std::future::Future<Output = bool>,
    {
        if *revoke.borrow() || revoke.has_changed().is_err() {
            return false;
        }
        tokio::select! {biased;
            _=revoke.changed()=>false,
            result=tokio::time::timeout(self.remaining(90),future)=>result.unwrap_or(false)
        }
    }

    async fn review(
        &self,
        plan: WorkflowPlan,
        grants: &mut HashMap<RequestId, WorkflowGrant>,
        revoke: &mut watch::Receiver<bool>,
    ) -> Result<WorkflowReviewReceipt, DomainError> {
        self.require(Capability::PredefinedAction)?;
        let orch = self.services.task_orchestrator.as_deref().ok_or_else(|| {
            DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "workflow target has no action registry",
            )
        })?;
        let grant = WorkflowGrant::preview(orch, self.session, plan)?;
        let permitted = || {
            grant
                .receipt
                .steps
                .iter()
                .all(|s| self.require(s.required_capability).is_ok())
        };
        if !permitted() {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "workflow requests ungranted action capability",
            ));
        }
        if grants.contains_key(&grant.plan.plan_id) {
            return Err(DomainError::new(ErrorCode::RequestConflict,"workflow already reviewed; inspect original journal, never start a second run with the same plan"));
        }
        if grants.len() >= 16
            || grants.values().flat_map(|g| &g.plan.steps).any(|a| {
                grant
                    .plan
                    .steps
                    .iter()
                    .any(|b| a.request_id == b.request_id)
            })
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "workflow limit or reused step request id",
            ));
        }
        let evidence = BoundEvidence {
            orchestrator: orch,
            peer: self.peer,
            session: self.session,
            binding: self.binding,
        };
        for step in &grant.receipt.steps {
            let ctx = devbridge_protocol::WorkflowStepContext {
                plan_id: grant.plan.plan_id,
                plan_sha256: grant.receipt.plan_sha256.clone(),
                definition_sha256: step.definition_sha256.clone(),
            };
            let digest = crate::workflow::submission_digest(&step.action_name, &[], Some(&ctx));
            if !evidence.is_fresh(step.request_id, &digest)? {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "workflow contains an existing request id",
                ));
            }
        }
        let pending = PendingWorkflowApproval {
            peer: self.peer,
            plan: grant.plan.clone(),
            review: grant.receipt.clone(),
        };
        if !self
            .approved(revoke, self.prompt.approve_workflow(&pending))
            .await
            || !permitted()
            || *revoke.borrow()
            || revoke.has_changed().is_err()
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "workflow review was not approved or session no longer authorized",
            ));
        }
        let receipt = grant.receipt.clone();
        grants.insert(grant.plan.plan_id, grant);
        Ok(receipt)
    }

    async fn environment(
        &self,
        request: EnvironmentRequest,
        retain: bool,
        alias: &mut SessionProjectAlias,
        revoke: &mut watch::Receiver<bool>,
    ) -> Result<(serde_json::Value, Option<BaselineApproval>), DomainError> {
        request.validate()?;
        let project = if request.include_project {
            self.require(Capability::FileRead)?;
            Some(
                self.services
                    .file_scope
                    .as_ref()
                    .ok_or_else(|| {
                        DomainError::new(
                            ErrorCode::CapabilityUnavailable,
                            "target has no authorized project scope",
                        )
                    })?
                    .canonical_root()
                    .to_path_buf(),
            )
        } else {
            None
        };
        let can_collect = || {
            self.require(Capability::Diagnostics).is_ok()
                && (!request.include_project || self.require(Capability::FileRead).is_ok())
        };
        let needs_approval = retain
            || request.probe_tools
            || request.include_project
            || !request.loopback_ports.is_empty();
        if needs_approval {
            let pending = crate::diagnostics::PendingEnvironmentApproval {
                retain_baseline: retain,
                peer: self.peer,
                session: self.session,
                request: request.clone(),
                local_project: project.clone(),
            };
            if !self
                .approved(revoke, self.prompt.approve_environment(&pending))
                .await
            {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "environment inspection was not approved or is no longer authorized",
                ));
            }
        }
        if !can_collect() || *revoke.borrow() || revoke.has_changed().is_err() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "environment inspection no longer authorized",
            ));
        }
        let (bundle, approval) = tokio::select! {biased;
            _=revoke.changed()=>Err(DomainError::new(ErrorCode::SessionRevoked,"environment inspection stopped")),
            r=tokio::time::timeout(self.remaining(25),crate::diagnostics::history::collect_approved_snapshot(self.services,&self.binding.peer_key_sha256,project.as_deref(),&request,retain,alias))=>r.unwrap_or_else(|_|Err(DomainError::new(ErrorCode::Timeout,"environment inspection timed out"))),
        }?;
        if !can_collect() || *revoke.borrow() || revoke.has_changed().is_err() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "environment inspection no longer authorized",
            ));
        }
        let encoded = serde_json::to_value(bundle).map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "cannot encode environment snapshot",
            )
        })?;
        Ok((encoded, approval))
    }

    pub(super) async fn inspect(
        &self,
        request: InfoRequestBody,
        mut response: InfoResponseBody,
        grants: &mut HashMap<RequestId, WorkflowGrant>,
        alias: &mut SessionProjectAlias,
        revoke: &mut watch::Receiver<bool>,
    ) -> Result<InfoResponseBody, DomainError> {
        match (request.workflow, request.diagnostics) {
            (Some(_), Some(_)) => {
                return Err(DomainError::invalid_argument(
                    "review workflow and environment separately",
                ))
            }
            (Some(plan), None) => {
                response.workflow_review = Some(self.review(plan, grants, revoke).await?)
            }
            (None, Some(req)) => {
                let (bundle, approval) = self
                    .environment(req, request.retain_environment_baseline, alias, revoke)
                    .await?;
                response.environment = Some(bundle);
                response.baseline_approval = approval;
            }
            (None, None) => {}
        }
        self.require(Capability::Diagnostics)?;
        Ok(response)
    }
}
