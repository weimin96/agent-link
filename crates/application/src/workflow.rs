//! Session-local plan review and strict prerequisites over the existing task path.
#[cfg(feature = "native-adapters")]
mod adapters;
#[cfg(feature = "native-adapters")]
pub(crate) use adapters::BoundEvidence;

pub use agentlink_domain::workflow::{submission_digest, PendingWorkflowApproval};
use agentlink_domain::workflow::{
    ReviewedWorkflowStep, WorkflowPlan, WorkflowReviewReceipt, WorkflowStep, WorkflowStepContext,
};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId, TaskState};

/// A target-local snapshot of the action definition used for owner review.
pub trait WorkflowCatalog {
    fn review(&self, step: &WorkflowStep) -> Result<ReviewedWorkflowStep, DomainError>;
}
/// Receipt lookups are scoped by the adapter to the exact target grant and peer.
pub trait WorkflowEvidence {
    fn session(&self) -> SessionId;
    fn outcome(
        &self,
        id: RequestId,
        digest: &str,
    ) -> Result<Option<(TaskState, Option<i32>)>, DomainError>;
}
#[derive(Clone)]
pub struct WorkflowGrant {
    pub plan: WorkflowPlan,
    pub receipt: WorkflowReviewReceipt,
}
fn denied(msg: &str) -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, msg)
}
impl WorkflowGrant {
    pub fn preview(
        catalog: &dyn WorkflowCatalog,
        session: SessionId,
        plan: WorkflowPlan,
    ) -> Result<Self, DomainError> {
        let hash = plan.digest()?;
        let steps = plan
            .steps
            .iter()
            .map(|step| catalog.review(step))
            .collect::<Result<Vec<_>, _>>()?;
        let receipt = WorkflowReviewReceipt {
            session_id: session,
            plan_id: plan.plan_id,
            plan_sha256: hash,
            steps,
        };
        Ok(Self { plan, receipt })
    }
    pub fn verify_bound_step(
        &self,
        catalog: &dyn WorkflowCatalog,
        evidence: &dyn WorkflowEvidence,
        id: RequestId,
        action_name: &str,
        args: &[String],
        context: Option<&WorkflowStepContext>,
    ) -> Result<(), DomainError> {
        let session = evidence.session();
        let ctx = context.ok_or_else(|| denied("workflow context required"))?;
        if self.receipt.session_id != session
            || ctx.plan_id != self.plan.plan_id
            || ctx.plan_sha256 != self.receipt.plan_sha256
            || !args.is_empty()
        {
            return Err(denied("workflow review or arguments mismatch"));
        }
        let index = self
            .receipt
            .steps
            .iter()
            .position(|s| s.request_id == id)
            .ok_or_else(|| denied("step not in approved workflow"))?;
        let step = &self.receipt.steps[index];
        if step.action_name != action_name
            || step.definition_sha256 != ctx.definition_sha256
            || Self::preview(catalog, session, self.plan.clone())?.receipt != self.receipt
        {
            return Err(denied(
                "workflow action or definition changed; review a new plan",
            ));
        }
        for previous in &self.receipt.steps[..index] {
            let context = WorkflowStepContext {
                plan_id: ctx.plan_id,
                plan_sha256: ctx.plan_sha256.clone(),
                definition_sha256: previous.definition_sha256.clone(),
            };
            let digest = submission_digest(&previous.action_name, &[], Some(&context));
            let actual = evidence
                .outcome(previous.request_id, &digest)?
                .ok_or_else(|| denied("previous workflow step has no confirmed result"))?;
            if actual != (TaskState::Succeeded, Some(0)) {
                return Err(denied("previous workflow step not confirmed successful"));
            }
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "native-adapters"))]
mod tests {
    use super::*;
    use crate::TaskOrchestrator;
    use agentlink_domain::Capability;
    use agentlink_domain::DeviceId;
    use agentlink_protocol::TaskSubmitBody;
    use agentlink_runtime::{ActionDefinition, ActionRegistry};
    use agentlink_storage::TargetStore;
    use agentlink_storage::TaskBinding;
    use std::sync::Arc;
    #[test]
    fn step_guard_requires_exact_plan_context_and_prior_target_success(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = crate::test_support::PrivateTempDir::new()?;
        let store = Arc::new(TargetStore::open_for_execution(
            &root.path().join("tasks.sqlite"),
        )?);
        let mut reg = ActionRegistry::default();
        reg.register(ActionDefinition {
            name: "build".into(),
            description: "fixture".into(),
            program: "git".into(),
            fixed_args: vec!["--version".into()],
            allow_extra_args: false,
            required_capability: Capability::PredefinedAction,
            is_high_privilege: true,
            timeout_seconds: 10,
            working_dir: None,
        });
        let orch = TaskOrchestrator::new(store, Arc::new(reg));
        let session = SessionId::new();
        let peer = DeviceId::new();
        let binding = TaskBinding {
            peer_key_sha256: "a".repeat(64),
            grant_epoch: SessionId::new(),
        };
        let first = RequestId::new();
        let second = RequestId::new();
        let plan = WorkflowPlan {
            plan_id: RequestId::new(),
            title: "fixture".into(),
            steps: vec![
                agentlink_protocol::WorkflowStep {
                    request_id: first,
                    action_name: "build".into(),
                    wait_seconds: 30,
                },
                agentlink_protocol::WorkflowStep {
                    request_id: second,
                    action_name: "build".into(),
                    wait_seconds: 30,
                },
            ],
        };
        let grant = WorkflowGrant::preview(&orch, session, plan)?;
        let ctx = WorkflowStepContext {
            plan_id: grant.plan.plan_id,
            plan_sha256: grant.receipt.plan_sha256.clone(),
            definition_sha256: grant.receipt.steps[0].definition_sha256.clone(),
        };
        let req = TaskSubmitBody {
            action_name: "build".into(),
            args: vec![],
            request_digest_sha256: submission_digest("build", &[], Some(&ctx)),
            workflow: Some(ctx),
        };
        grant.verify_step(&orch, peer, session, first, &req, &binding)?;
        assert!(grant
            .verify_step(&orch, peer, session, second, &req, &binding)
            .is_err());
        assert!(grant
            .verify_step(&orch, peer, SessionId::new(), first, &req, &binding)
            .is_err());
        let mut altered = req.clone();
        altered.args.push("unapproved".into());
        assert!(grant
            .verify_step(&orch, peer, session, first, &altered, &binding)
            .is_err());
        Ok(())
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    use agentlink_domain::Capability;
    struct Fixture {
        session: SessionId,
        previous: RequestId,
        outcome: Option<(TaskState, Option<i32>)>,
        digest: String,
    }
    impl WorkflowCatalog for Fixture {
        fn review(&self, step: &WorkflowStep) -> Result<ReviewedWorkflowStep, DomainError> {
            Ok(ReviewedWorkflowStep {
                request_id: step.request_id,
                action_name: step.action_name.clone(),
                definition_sha256: self.digest.clone(),
                runtime_timeout_seconds: 5,
                required_capability: Capability::PredefinedAction,
            })
        }
    }
    impl WorkflowEvidence for Fixture {
        fn session(&self) -> SessionId {
            self.session
        }
        fn outcome(
            &self,
            id: RequestId,
            _: &str,
        ) -> Result<Option<(TaskState, Option<i32>)>, DomainError> {
            if id != self.previous {
                return Err(DomainError::invalid_argument("unexpected receipt lookup"));
            }
            Ok(self.outcome)
        }
    }
    #[test]
    fn only_a_correlated_confirmed_zero_exit_unlocks_the_next_step() -> Result<(), DomainError> {
        let mut facts = Fixture {
            session: SessionId::new(),
            previous: RequestId::new(),
            digest: "a".repeat(64),
            outcome: None,
        };
        let next = RequestId::new();
        let plan = WorkflowPlan {
            plan_id: RequestId::new(),
            title: "Build and check".into(),
            steps: [facts.previous, next]
                .into_iter()
                .map(|request_id| WorkflowStep {
                    request_id,
                    action_name: "build".into(),
                    wait_seconds: 5,
                })
                .collect(),
        };
        let grant = WorkflowGrant::preview(&facts, facts.session, plan)?;
        let context = WorkflowStepContext {
            plan_id: grant.plan.plan_id,
            plan_sha256: grant.receipt.plan_sha256.clone(),
            definition_sha256: facts.digest.clone(),
        };
        for outcome in [
            None,
            Some((TaskState::Running, None)),
            Some((TaskState::Succeeded, None)),
            Some((TaskState::Succeeded, Some(1))),
        ] {
            facts.outcome = outcome;
            assert!(grant
                .verify_bound_step(&facts, &facts, next, "build", &[], Some(&context))
                .is_err());
        }
        facts.outcome = Some((TaskState::Succeeded, Some(0)));
        grant.verify_bound_step(&facts, &facts, next, "build", &[], Some(&context))?;
        facts.digest = "b".repeat(64);
        assert!(grant
            .verify_bound_step(&facts, &facts, next, "build", &[], Some(&context))
            .is_err());
        Ok(())
    }
}
