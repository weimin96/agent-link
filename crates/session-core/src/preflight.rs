//! Read-only planning assessment; never a dispatch authorization.
//! Uses the same authenticated live session and target action catalogue as the
//! normal workflow review. Unknown runtime/environment/recovery facts remain
//! unknown: action descriptions cannot prove effects, bytes, or reversibility.
use crate::{daemon::SessionSummary, shared_daemon::SharedDaemonClient};
use agentlink_application::workflow_runner::WorkflowBudget;
use agentlink_domain::{Capability, DeviceId, DomainError, ErrorCode, RequestId, SessionId};
use agentlink_protocol::{ActionSummary, WorkflowPlan};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrecheckState {
    /// Known structural checks look consistent; target review is still required.
    ReviewRequired,
    Blocked,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryState {
    Registered,
    Missing,
    Unknown,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrecheckStep {
    pub request_id: RequestId,
    pub action_name: String,
    pub registry_state: RegistryState,
    pub required_capability: Option<Capability>,
    pub capability_granted: Option<bool>,
    pub high_privilege: Option<bool>,
    pub requires_owner_approval: bool,
    pub wait_seconds: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrecheckBlocker {
    pub code: String,
    pub request_id: Option<RequestId>,
    pub capability: Option<Capability>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrecheckBudget {
    pub max_actions: Option<u8>,
    pub max_elapsed_seconds: Option<u64>,
    pub steps: usize,
    pub action_limit_fits: bool,
    /// Sum of declared *observation* windows, not a task runtime estimate.
    pub declared_wait_seconds: u64,
    pub elapsed_fit: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanPrecheck {
    pub state: PrecheckState,
    pub session_id: SessionId,
    pub target_device_id: DeviceId,
    pub target_fingerprint: String,
    pub session_expires_at: Option<String>,
    pub plan_id: RequestId,
    pub plan_sha256: String,
    pub checked_at_ms: u64,
    pub granted_capabilities: BTreeSet<Capability>,
    pub required_capabilities: BTreeSet<Capability>,
    pub missing_capabilities: BTreeSet<Capability>,
    pub registry_lookup_error: Option<ErrorCode>,
    pub steps: Vec<PrecheckStep>,
    pub budget: PrecheckBudget,
    pub blockers: Vec<PrecheckBlocker>,
    /// Fixed-action metadata is not a project snapshot, a recovery proof, or a
    /// byte manifest, so none of these can be inferred by this read-only check.
    pub project_dirty: Option<bool>,
    pub recovery_state: String,
    pub estimated_transfer_bytes: Option<u64>,
    pub approval_granted: bool,
    pub dispatched: bool,
    pub can_run_without_approval: bool,
    pub unknowns: Vec<String>,
}
fn validate(plan: &WorkflowPlan, budget: WorkflowBudget) -> Result<String, DomainError> {
    budget.validate()?;
    let hash = plan.digest()?;
    if plan
        .steps
        .iter()
        .any(|s| s.action_name.chars().any(char::is_control))
        || plan.title.chars().any(char::is_control)
        || plan.plan_id.as_uuid().is_nil()
        || plan.steps.iter().any(|s| s.request_id.as_uuid().is_nil())
    {
        return Err(DomainError::invalid_argument(
            "invalid precheck title, action name or request UUID",
        ));
    }
    Ok(hash)
}
fn blocker(
    code: &str,
    request_id: Option<RequestId>,
    capability: Option<Capability>,
) -> PrecheckBlocker {
    PrecheckBlocker {
        code: code.into(),
        request_id,
        capability,
    }
}

/// Build the assessment from a verified session snapshot and actual catalogue.
/// No catalogue means unknown, never an empty/fully supported registry. Callers
/// must obtain these facts from the same live session; they are not user input.
pub fn precheck_from_session_and_actions(
    session: &SessionSummary,
    actions: Option<&[ActionSummary]>,
    plan: &WorkflowPlan,
    budget: WorkflowBudget,
) -> Result<PlanPrecheck, DomainError> {
    let hash = validate(plan, budget)?;
    // Workflow's actual InfoRequest review needs diagnostics and predefined
    // action, plus every selected action's capability; do not infer more.
    let mut required = BTreeSet::from([Capability::Diagnostics, Capability::PredefinedAction]);
    let mut blockers = Vec::new();
    let mut registry_unknown = actions.is_none();
    let steps = plan
        .steps
        .iter()
        .map(|step| {
            let (state, definition) = if let Some(actions) = actions {
                let mut matching = actions
                    .iter()
                    .filter(|action| action.name == step.action_name);
                match (matching.next(), matching.next()) {
                    (Some(one), None) => (RegistryState::Registered, Some(one)),
                    (None, None) => (RegistryState::Missing, None),
                    _ => (RegistryState::Unknown, None),
                }
            } else {
                (RegistryState::Unknown, None)
            };
            match state {
                RegistryState::Missing => {
                    blockers.push(blocker("unregistered_action", Some(step.request_id), None))
                }
                RegistryState::Unknown => registry_unknown = true,
                RegistryState::Registered => {}
            }
            let capability = definition.map(|a| a.required_capability);
            if let Some(c) = capability {
                required.insert(c);
            }
            PrecheckStep {
                request_id: step.request_id,
                action_name: step.action_name.clone(),
                registry_state: state,
                required_capability: capability,
                capability_granted: capability.map(|c| session.granted_capabilities.contains(&c)),
                high_privilege: definition.map(|a| a.is_high_privilege),
                requires_owner_approval: true,
                wait_seconds: step.wait_seconds,
            }
        })
        .collect::<Vec<_>>();
    let missing = required
        .difference(&session.granted_capabilities)
        .copied()
        .collect::<BTreeSet<_>>();
    for cap in &missing {
        blockers.push(blocker("missing_capability", None, Some(*cap)));
    }
    let action_limit_fits = budget
        .max_actions
        .is_none_or(|count| usize::from(count) >= steps.len());
    if !action_limit_fits {
        blockers.push(blocker("action_budget_too_small", None, None));
    }
    let state = if !blockers.is_empty() {
        PrecheckState::Blocked
    } else if registry_unknown || session.expires_at.is_none() {
        PrecheckState::Unknown
    } else {
        PrecheckState::ReviewRequired
    };
    let checked_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| u64::try_from(time.as_millis()).ok())
        .unwrap_or(0);
    let mut unknowns = vec![
        "project_scope_and_working_tree".into(),
        "runtime_and_elapsed_time".into(),
        "environment_requirements".into(),
        "recovery_and_side_effects".into(),
        "transfer_bytes".into(),
        "request_id_freshness".into(),
        "target_owner_decision_and_live_policy".into(),
    ];
    if registry_unknown {
        unknowns.push("action_registry".into());
    }
    if session.expires_at.is_none() {
        unknowns.push("session_expiry".into());
    }
    let budget = PrecheckBudget {
        max_actions: budget.max_actions,
        max_elapsed_seconds: budget.max_elapsed_seconds,
        steps: steps.len(),
        action_limit_fits,
        declared_wait_seconds: steps.iter().map(|s| s.wait_seconds).sum(),
        elapsed_fit: if budget.max_elapsed_seconds.is_some() {
            "unknown"
        } else {
            "unbounded"
        }
        .into(),
    };
    Ok(PlanPrecheck {
        state,
        session_id: session.session_id,
        target_device_id: session.target_device_id,
        target_fingerprint: session.target_fingerprint.clone(),
        session_expires_at: session.expires_at.clone(),
        plan_id: plan.plan_id,
        plan_sha256: hash,
        checked_at_ms,
        granted_capabilities: session.granted_capabilities.clone(),
        required_capabilities: required,
        missing_capabilities: missing,
        registry_lookup_error: None,
        steps,
        budget,
        blockers,
        project_dirty: None,
        recovery_state: "unknown".into(),
        estimated_transfer_bytes: None,
        approval_granted: false,
        dispatched: false,
        can_run_without_approval: false,
        unknowns,
    })
}

/// The desktop's locally owned controller uses the same evaluator as the
/// daemon-backed CLI/MCP. The desktop still verifies caller/active-session.
pub async fn precheck_controller_session(
    session: &agentlink_application::ControllerSession,
    plan: &WorkflowPlan,
    budget: WorkflowBudget,
) -> Result<PlanPrecheck, DomainError> {
    validate(plan, budget)?;
    let closed = || {
        DomainError::new(
            ErrorCode::SessionExpired,
            "precheck session is expired or closed",
        )
    };
    if session.is_closed() {
        return Err(closed());
    }
    let read = if session
        .granted_capabilities
        .contains(&Capability::Diagnostics)
    {
        Some(session.list_actions().await)
    } else {
        None
    };
    if session.is_closed() {
        return Err(closed());
    }
    let snapshot = SessionSummary::from_session(session);
    let catalogue = read
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(Vec::as_slice);
    let mut result = precheck_from_session_and_actions(&snapshot, catalogue, plan, budget)?;
    result.registry_lookup_error = read.and_then(Result::err).map(|e| e.code());
    Ok(result)
}

impl SharedDaemonClient {
    pub async fn precheck_workflow(
        &self,
        session_id: SessionId,
        plan: &WorkflowPlan,
        budget: WorkflowBudget,
    ) -> Result<PlanPrecheck, DomainError> {
        validate(plan, budget)?;
        let before = self.session(session_id).await?;
        if before.session_id != session_id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "precheck session identity mismatch",
            ));
        }
        // Do not attempt a registry read outside its diagnostics grant.
        let read = if before
            .granted_capabilities
            .contains(&Capability::Diagnostics)
        {
            Some(self.actions(session_id).await)
        } else {
            None
        };
        let after = self.session(session_id).await?;
        if after.session_id != session_id
            || before.target_device_id != after.target_device_id
            || before.target_fingerprint != after.target_fingerprint
            || before.granted_capabilities != after.granted_capabilities
            || before.until_disconnect != after.until_disconnect
            || (!before.until_disconnect && before.expires_at != after.expires_at)
        {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "session changed during precheck; result unavailable",
            ));
        }
        let actions = read
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice);
        let mut report = precheck_from_session_and_actions(&after, actions, plan, budget)?;
        report.registry_lookup_error = read.and_then(Result::err).map(|e| e.code());
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentlink_protocol::WorkflowStep;
    fn session() -> SessionSummary {
        SessionSummary {
            readiness: None,
            session_id: SessionId::new(),
            target_device_id: DeviceId::new(),
            target_fingerprint: "fixture".into(),
            target_alias: None,
            target_public_address: None,
            target_os: None,
            target_arch: None,
            inspection_tools_by_grant: vec![],
            transport_mode: "wss".into(),
            lan_file_lane: false,
            direct_file_kind: None,
            direct_file_lane_available: None,
            direct_file_negotiation: None,
            fallback_reason: None,
            granted_capabilities: BTreeSet::from([
                Capability::Diagnostics,
                Capability::PredefinedAction,
            ]),
            until_disconnect: false,
            connected_at: None,
            expires_at: Some("2099-01-01T00:00:00Z".into()),
            rpc_queue: None,
        }
    }
    fn plan(names: &[&str]) -> WorkflowPlan {
        WorkflowPlan {
            plan_id: RequestId::new(),
            title: "fixture".into(),
            steps: names
                .iter()
                .map(|n| WorkflowStep {
                    request_id: RequestId::new(),
                    action_name: (*n).into(),
                    wait_seconds: 10,
                })
                .collect(),
        }
    }
    fn action(name: &str, cap: Capability) -> ActionSummary {
        ActionSummary {
            name: name.into(),
            description: "not proof".into(),
            required_capability: cap,
            is_high_privilege: true,
            allow_extra_args: false,
        }
    }
    #[test]
    fn known_selections_still_require_owner_approval_and_unknown_effects() -> Result<(), DomainError>
    {
        let actions = [action("build", Capability::PredefinedAction)];
        let report = precheck_from_session_and_actions(
            &session(),
            Some(&actions),
            &plan(&["build"]),
            WorkflowBudget {
                max_actions: Some(1),
                max_elapsed_seconds: Some(1),
            },
        )?;
        assert_eq!(report.state, PrecheckState::ReviewRequired);
        assert_eq!(report.budget.elapsed_fit, "unknown");
        assert_eq!(report.budget.declared_wait_seconds, 10);
        assert!(report.budget.action_limit_fits);
        assert_eq!(report.steps[0].capability_granted, Some(true));
        assert!(report.steps[0].requires_owner_approval);
        assert!(!report.approval_granted && !report.dispatched && !report.can_run_without_approval);
        assert!(report.estimated_transfer_bytes.is_none() && report.project_dirty.is_none());
        Ok(())
    }
    #[test]
    fn missing_unknown_and_ambiguous_catalogue_or_budget_fail_closed() -> Result<(), DomainError> {
        let plan = plan(&["build", "other"]);
        let build = action("build", Capability::FileWrite);
        let actions = [build.clone()];
        let blocked = precheck_from_session_and_actions(
            &session(),
            Some(&actions),
            &plan,
            WorkflowBudget {
                max_actions: Some(1),
                max_elapsed_seconds: None,
            },
        )?;
        assert_eq!(blocked.state, PrecheckState::Blocked);
        assert!(blocked
            .missing_capabilities
            .contains(&Capability::FileWrite));
        assert!(!blocked.budget.action_limit_fits);
        assert_eq!(blocked.steps[1].registry_state, RegistryState::Missing);
        let unknown =
            precheck_from_session_and_actions(&session(), None, &plan, WorkflowBudget::default())?;
        assert_eq!(unknown.state, PrecheckState::Unknown);
        let duplicate = [
            build.clone(),
            build,
            action("other", Capability::PredefinedAction),
        ];
        let unknown = precheck_from_session_and_actions(
            &session(),
            Some(&duplicate),
            &plan,
            WorkflowBudget::default(),
        )?;
        assert_eq!(unknown.state, PrecheckState::Unknown);
        assert_eq!(unknown.steps[0].registry_state, RegistryState::Unknown);
        Ok(())
    }
}
