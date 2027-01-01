//! Product-level read-only engineering checks. Facts, selected expectations,
//! action outcomes, and hypotheses remain separate kinds of evidence.
pub mod support;

use super::{
    compare, mismatch,
    repair::{criterion_observation, select_stage_proof, stage_interval, RepairCriterion},
    verification::{
        validation_options, Hypothesis, ObservedValidation, ValidationOptions, ValidationSelection,
    },
    BaselineRecord, BaselineStore, BaselineSummary,
};
use crate::{
    diagnostics::{DiagnosticDifference, ProjectFact, ToolProbe},
    ControllerSession,
};
use agentlink_domain::{Capability, DomainError, ErrorCode, RequestId, SessionId};
use agentlink_protocol::{
    ChangeReference, ChangeStatusResponse, ChangeValidationEvidence, TaskStatusBody,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "engineering evidence could not be confirmed",
    )
}
fn bounded<T: Serialize>(report: T) -> Result<T, DomainError> {
    if serde_json::to_vec(&report).map_err(|_| unknown())?.len() > 128 * 1024 {
        return Err(DomainError::new(
            ErrorCode::MessageTooLarge,
            "engineering report exceeds bounded response capacity",
        ));
    }
    Ok(report)
}
fn invalid(message: &str) -> DomainError {
    DomainError::invalid_argument(message)
}
pub(super) fn authorized(
    record: &BaselineRecord,
    session: &ControllerSession,
) -> Result<(), DomainError> {
    if record.summary.target_device_id != session.target_device_id
        || record.summary.session_id != session.session_id
        || record.target_key_sha256
            != hex::encode(Sha256::digest(session.authenticated_target_key()))
        || session.is_closed()
    {
        return Err(mismatch());
    }
    Ok(())
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeTool {
    Node,
    Java,
    Git,
    Cargo,
    Go,
    Python3,
}
impl RuntimeTool {
    fn key(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Java => "java",
            Self::Git => "git",
            Self::Cargo => "cargo",
            Self::Go => "go",
            Self::Python3 => "python3",
        }
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Lockfile {
    Npm,
    Pnpm,
    Yarn,
    Cargo,
    Go,
    Python,
    Uv,
}
impl Lockfile {
    fn key(self) -> &'static str {
        match self {
            Self::Npm => "lock.npm",
            Self::Pnpm => "lock.pnpm",
            Self::Yarn => "lock.yarn",
            Self::Cargo => "lock.cargo",
            Self::Go => "lock.go",
            Self::Python => "lock.python",
            Self::Uv => "lock.uv",
        }
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthProfile {
    #[serde(default)]
    pub runtime_tools: Vec<RuntimeTool>,
    #[serde(default)]
    pub lockfiles: Vec<Lockfile>,
    #[serde(default)]
    pub required: Vec<RepairCriterion>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthSelection {
    pub current: RequestId,
    pub reference: Option<RequestId>,
    pub profile: HealthProfile,
    #[serde(default)]
    pub checks: Vec<ValidationSelection>,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Assessment {
    Observed,
    MatchesReference,
    DiffersFromReference,
    Satisfied,
    NotSatisfied,
    Unknown,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HealthBasis {
    VersionProbe,
    LockDigest,
    MarkerPresence,
    TcpLoopback,
    NoApplicationProtocolProbe,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthRow {
    pub item: String,
    pub basis: HealthBasis,
    pub assessment: Assessment,
    pub reference: Value,
    pub current: Value,
}
#[derive(Debug, Serialize)]
pub struct HealthReport {
    pub version: u8,
    pub current: BaselineSummary,
    pub reference: Option<BaselineSummary>,
    pub rows: Vec<HealthRow>,
    pub actual_checks: Vec<ObservedValidation>,
    pub observed_differences: Vec<DiagnosticDifference>,
    pub hypotheses: Vec<Hypothesis>,
    pub available_checks: Option<ValidationOptions>,
    pub cause_established: bool,
}
fn criterion_key(criterion: &RepairCriterion) -> String {
    use super::repair::{Artifact, Configuration, IpFamily};
    match criterion {
        RepairCriterion::ArtifactPresent { artifact } => format!(
            "project.artifact.{}",
            match artifact {
                Artifact::Dist => "dist",
                Artifact::Build => "build",
                Artifact::Target => "target",
            }
        ),
        RepairCriterion::ConfigurationPresent { configuration } => format!(
            "project.config.{}",
            match configuration {
                Configuration::Env => "env",
                Configuration::EnvExample => "env_example",
            }
        ),
        RepairCriterion::LoopbackReachable { port, family } => format!(
            "loopback.{port}.{}",
            match family {
                IpFamily::Ipv4 => "ipv4",
                IpFamily::Ipv6 => "ipv6",
            }
        ),
    }
}
fn unique<T: Ord>(values: impl Iterator<Item = T>) -> bool {
    let mut seen = BTreeSet::new();
    values.into_iter().all(|v| seen.insert(v))
}
impl HealthSelection {
    fn validate(&self) -> Result<(), DomainError> {
        if self.profile.runtime_tools.len() > 6
            || self.profile.lockfiles.len() > 7
            || self.profile.required.len() > 16
            || self.checks.len() > 4
            || !unique(self.profile.runtime_tools.iter())
            || !unique(self.profile.lockfiles.iter())
            || !unique(self.profile.required.iter().map(criterion_key))
            || !unique(self.checks.iter().map(|c| c.task_id))
            || self
                .profile
                .required
                .iter()
                .any(|x| matches!(x, RepairCriterion::LoopbackReachable { port: 0, .. }))
            || self
                .checks
                .iter()
                .any(|c| Some(c.before) != self.reference || c.after != self.current)
        {
            return Err(invalid("bounded unique health checks and matching reference/current task selections required"));
        }
        Ok(())
    }
}
fn compare_known<T: PartialEq>(
    reference: Option<&T>,
    current: Option<&T>,
    has_reference: bool,
) -> Assessment {
    match (reference, current, has_reference) {
        (_, None, _) | (None, Some(_), true) => Assessment::Unknown,
        (_, Some(_), false) => Assessment::Observed,
        (Some(a), Some(b), true) if a == b => Assessment::MatchesReference,
        _ => Assessment::DiffersFromReference,
    }
}
fn known_tool(p: Option<&ToolProbe>) -> Option<&ToolProbe> {
    p.filter(|v| matches!(v, ToolProbe::Version { .. }))
}
fn known_lock(p: Option<&ProjectFact>) -> Option<&ProjectFact> {
    p.filter(|v| matches!(v, ProjectFact::Fingerprint { .. } | ProjectFact::Missing))
}
fn rows(
    reference: Option<&BaselineRecord>,
    current: &BaselineRecord,
    profile: &HealthProfile,
) -> Vec<HealthRow> {
    let mut result = Vec::new();
    for tool in &profile.runtime_tools {
        let key = tool.key();
        let a = reference.and_then(|r| r.target.content.tool_versions.get(key));
        let b = current.target.content.tool_versions.get(key);
        result.push(HealthRow {
            item: format!("tool.{key}"),
            basis: HealthBasis::VersionProbe,
            assessment: compare_known(known_tool(a), known_tool(b), reference.is_some()),
            reference: json!(a),
            current: json!(b),
        });
    }
    for lock in &profile.lockfiles {
        let key = lock.key();
        let fact = |r: &BaselineRecord| {
            r.target
                .content
                .project_facts
                .as_ref()
                .and_then(|m| m.get(key))
                .cloned()
        };
        let a = reference.and_then(fact);
        let b = fact(current);
        result.push(HealthRow {
            item: format!("project.{key}"),
            basis: HealthBasis::LockDigest,
            assessment: compare_known(
                known_lock(a.as_ref()),
                known_lock(b.as_ref()),
                reference.is_some(),
            ),
            reference: json!(a),
            current: json!(b),
        });
    }
    for criterion in &profile.required {
        // Uncollected (out-of-approved-scope) remains unknown; no new probe.
        let observe = |r: &BaselineRecord| criterion_observation(&r.target, criterion).ok();
        let a = reference.and_then(observe);
        let b = observe(current);
        let basis = if matches!(criterion, RepairCriterion::LoopbackReachable { .. }) {
            HealthBasis::TcpLoopback
        } else {
            HealthBasis::MarkerPresence
        };
        let assessment = match b.as_ref().and_then(|x| x.2) {
            Some(true) => Assessment::Satisfied,
            Some(false) => Assessment::NotSatisfied,
            None => Assessment::Unknown,
        };
        result.push(HealthRow {
            item: criterion_key(criterion),
            basis,
            assessment,
            reference: a.map_or(Value::Null, |x| x.1),
            current: b.map_or(Value::Null, |x| x.1),
        });
    }
    // Nothing in the environment probe authenticates to a database or
    // requests an application health endpoint. A TCP connection is not that.
    for item in ["database.connectivity", "application.health"] {
        result.push(HealthRow {
            item: item.to_owned(),
            basis: HealthBasis::NoApplicationProtocolProbe,
            assessment: Assessment::Unknown,
            reference: Value::Null,
            current: Value::Null,
        });
    }
    result
}
impl BaselineStore {
    /// Existing target-approved captures and selected task receipts only.
    /// No new probes, arbitrary commands, or changes are launched.
    pub async fn engineering_health(
        &self,
        session: &ControllerSession,
        selection: HealthSelection,
    ) -> Result<HealthReport, DomainError> {
        selection.validate()?;
        let current = self.read(selection.current).await?;
        authorized(&current, session)?;
        let reference = if let Some(id) = selection.reference {
            Some(self.read(id).await?)
        } else {
            None
        };
        let comparisons = reference
            .as_ref()
            .map(|before| compare(before.clone(), current.clone()))
            .transpose()?;
        let rows = rows(reference.as_ref(), &current, &selection.profile);
        let mut actual_checks = Vec::new();
        for check in selection.checks {
            let observed = self.inspect_validation(session, check).await?;
            if observed
                .validation_task
                .evidence
                .as_ref()
                .and_then(|e| e.ordinary_fixed_action)
                != Some(true)
            {
                return Err(unknown());
            }
            actual_checks.push(observed);
        }
        let available_checks = if session
            .granted_capabilities
            .contains(&Capability::PredefinedAction)
        {
            Some(validation_options(session).await?)
        } else {
            None
        };
        if session.is_closed() {
            return Err(mismatch());
        }
        let (observed_differences, hypotheses) =
            comparisons.map_or((vec![], vec![]), |c| (c.observed_differences, c.hypotheses));
        bounded(HealthReport {
            version: 1,
            current: current.summary,
            reference: reference.map(|r| r.summary),
            rows,
            actual_checks,
            observed_differences,
            hypotheses,
            available_checks,
            cause_established: false,
        })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateSelection {
    pub baseline_id: RequestId,
    pub candidates: Vec<ChangeReference>,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CandidateCheckState {
    VerifiedCurrentDefinition,
    VerifiedHistoricalDefinition,
    DefinitionChanged,
    NotVerified,
}
#[derive(Debug, Serialize)]
pub struct CandidateCheck {
    pub action_name: String,
    pub state: CandidateCheckState,
    pub stage_proof: Option<ChangeValidationEvidence>,
    pub task: Option<TaskStatusBody>,
}
#[derive(Debug, Serialize)]
pub struct CandidateObservation {
    pub current_change: ChangeStatusResponse,
    pub checks: Vec<CandidateCheck>,
    pub current_definition_verified: usize,
    pub historical_definition_verified: usize,
    pub planned_checks: usize,
}
#[derive(Debug, Serialize)]
pub struct CandidateComparison {
    pub version: u8,
    pub session_id: SessionId,
    pub baseline: BaselineSummary,
    /// Identical names are not proof of identical executable definitions.
    pub same_action_names: bool,
    pub observations: Vec<CandidateObservation>,
    pub dependency_changes_known: bool,
    pub configuration_changes_known: bool,
    pub cause_established: bool,
}
impl BaselineStore {
    /// Query real reviewed references in precisely the current authenticated
    /// project scope. A missing success receipt is never a failed test or pass.
    pub async fn compare_candidates(
        &self,
        session: &ControllerSession,
        selection: CandidateSelection,
    ) -> Result<CandidateComparison, DomainError> {
        if !(2..=4).contains(&selection.candidates.len())
            || !unique(selection.candidates.iter().map(|r| r.change_id))
        {
            return Err(invalid("select two to four distinct reviewed candidates"));
        }
        let baseline = self.read(selection.baseline_id).await?;
        authorized(&baseline, session)?;
        let scope = baseline.summary.project_scope_id.ok_or_else(mismatch)?;
        let mut observations = Vec::new();
        for reference in &selection.candidates {
            reference.validate()?;
            let status = session.change_status(reference.clone()).await?;
            if status.change_id != reference.change_id
                || status.review_sha256 != reference.review_sha256
                || status.baseline_scope_id != Some(scope)
                || status.file_count == 0
                || status.file_count > 16
                || status.validation_actions.len() > 8
                || !unique(status.validation_actions.iter())
            {
                return Err(mismatch());
            }
            let mut checks = Vec::new();
            for action in &status.validation_actions {
                let proof = status
                    .validation_evidence
                    .as_ref()
                    .and_then(|p| p.iter().find(|p| &p.action_name == action));
                let (state, stage_proof, task) = match proof {
                    None => (CandidateCheckState::NotVerified, None, None),
                    Some(proof) if proof.matches_current_definition == Some(false) => {
                        (CandidateCheckState::DefinitionChanged, None, None)
                    }
                    Some(proof) => {
                        let proof = select_stage_proof(&status, proof.task_id)?;
                        let task = session.task_status(proof.task_id).await?;
                        stage_interval(&proof, &task)?;
                        let state = if proof.matches_current_definition == Some(true) {
                            CandidateCheckState::VerifiedCurrentDefinition
                        } else {
                            CandidateCheckState::VerifiedHistoricalDefinition
                        };
                        (state, Some(proof), Some(task))
                    }
                };
                checks.push(CandidateCheck {
                    action_name: action.clone(),
                    state,
                    stage_proof,
                    task,
                });
            }
            // Confirm no change of persisted review/status during observations.
            if session.change_status(reference.clone()).await? != status {
                return Err(unknown());
            }
            let current_definition_verified = checks
                .iter()
                .filter(|c| c.state == CandidateCheckState::VerifiedCurrentDefinition)
                .count();
            let historical_definition_verified = checks
                .iter()
                .filter(|c| c.state == CandidateCheckState::VerifiedHistoricalDefinition)
                .count();
            observations.push(CandidateObservation {
                planned_checks: checks.len(),
                current_change: status,
                checks,
                current_definition_verified,
                historical_definition_verified,
            });
        }
        for (reference, observation) in selection.candidates.iter().zip(&observations) {
            if session.change_status(reference.clone()).await? != observation.current_change {
                return Err(unknown());
            }
        }
        let first = observations.first().ok_or_else(unknown)?;
        if observations
            .iter()
            .any(|x| x.current_change.base_commit != first.current_change.base_commit)
        {
            return Err(mismatch());
        }
        let names = first
            .current_change
            .validation_actions
            .iter()
            .collect::<BTreeSet<_>>();
        let same_action_names = observations.iter().all(|x| {
            x.current_change
                .validation_actions
                .iter()
                .collect::<BTreeSet<_>>()
                == names
        });
        if session.is_closed() {
            return Err(mismatch());
        }
        bounded(CandidateComparison {
            version: 1,
            session_id: session.session_id,
            baseline: baseline.summary,
            same_action_names,
            observations,
            dependency_changes_known: false,
            configuration_changes_known: false,
            cause_established: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::collect_live_snapshot;
    async fn record(root: &std::path::Path) -> Result<BaselineRecord, DomainError> {
        let key = [7u8; 32];
        let target = collect_live_snapshot(Some(root), false, &[]).await?;
        Ok(BaselineRecord {
            version: 1,
            summary: BaselineSummary {
                id: RequestId::new(),
                target_device_id: agentlink_domain::DeviceId::new(),
                target_fingerprint: agentlink_identity::public_key_fingerprint(&key),
                session_id: SessionId::new(),
                request: agentlink_protocol::EnvironmentRequest {
                    probe_tools: false,
                    include_project: true,
                    loopback_ports: vec![],
                },
                collected_at: target.content.collected_at,
                saved_at: chrono::Utc::now(),
                project_scope_id: Some(RequestId::new()),
                project_session_only: false,
            },
            target_key_sha256: hex::encode(Sha256::digest(key)),
            target,
        })
    }
    #[tokio::test]
    async fn known_presence_unknown_probe_and_lock_facts_remain_distinct(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use super::super::repair::{Artifact, Configuration, IpFamily};
        let dir = tempfile::tempdir()?;
        let a = record(dir.path()).await?;
        std::fs::write(dir.path().join("package-lock.json"), "synthetic")?;
        std::fs::create_dir(dir.path().join("dist"))?;
        let b = record(dir.path()).await?;
        let profile = HealthProfile {
            runtime_tools: vec![RuntimeTool::Node],
            lockfiles: vec![Lockfile::Npm],
            required: vec![
                RepairCriterion::ArtifactPresent {
                    artifact: Artifact::Dist,
                },
                RepairCriterion::ConfigurationPresent {
                    configuration: Configuration::EnvExample,
                },
                RepairCriterion::LoopbackReachable {
                    port: 3000,
                    family: IpFamily::Ipv4,
                },
            ],
        };
        let rows = rows(Some(&a), &b, &profile);
        assert_eq!(rows[0].assessment, Assessment::Unknown);
        assert_eq!(rows[1].assessment, Assessment::DiffersFromReference);
        assert_eq!(rows[2].assessment, Assessment::Satisfied);
        assert_eq!(rows[3].assessment, Assessment::NotSatisfied);
        assert_eq!(rows[4].assessment, Assessment::Unknown);
        assert!(rows[5..].iter().all(|r| r.assessment == Assessment::Unknown
            && r.basis == HealthBasis::NoApplicationProtocolProbe));
        let selection = HealthSelection {
            current: b.summary.id,
            reference: Some(a.summary.id),
            profile: HealthProfile {
                runtime_tools: vec![RuntimeTool::Node, RuntimeTool::Node],
                ..Default::default()
            },
            checks: vec![],
        };
        assert!(selection.validate().is_err());
        Ok(())
    }
}
