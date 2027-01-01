//! Explicit baseline retention. Historical data is a local observation, never remote authorization.
use super::{compare_diagnostics, DiagnosticBundle, DiagnosticDifference};
use crate::{ControllerSession, HostServices};
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId, SessionId};
use agentlink_protocol::{BaselineApproval, EnvironmentRequest};
use agentlink_storage::baselines;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
pub mod assistance_case;
pub mod device_comparison;
pub mod engineering;
pub mod repair;
#[cfg(test)]
mod tests;
pub mod verification;

fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "baseline record or scope could not be verified",
    )
}
fn mismatch() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "baseline requires the same verified target, project identity and exact probe scope",
    )
}
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, DomainError> + Send + 'static,
) -> Result<T, DomainError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| unknown())?
}
async fn project_key(scope: Arc<agentlink_files::FileScope>) -> Result<String, DomainError> {
    blocking(move || scope.local_baseline_scope_key()).await
}
#[derive(Default)]
pub(crate) struct SessionProjectAlias {
    last_approved: Option<(String, RequestId)>,
}

impl SessionProjectAlias {
    /// Only return an identifier already issued for an approved retention in
    /// this session, and only while the actual directory identity still matches.
    pub(crate) async fn current_approved(&self, services: &HostServices) -> Option<RequestId> {
        let (key, id) = self.last_approved.as_ref()?;
        let current = project_key(services.file_scope.clone()?).await.ok()?;
        (current == *key).then_some(*id)
    }
    fn alias_for(&mut self, key: String) -> RequestId {
        if let Some((prior, id)) = &self.last_approved {
            if prior == &key {
                return *id;
            }
        }
        let id = RequestId::new();
        self.last_approved = Some((key, id));
        id
    }
}
/// Entry only after target checked capabilities and approved this specific request.
pub(crate) async fn collect_approved_snapshot(
    services: &HostServices,
    peer_key: &str,
    project: Option<&Path>,
    req: &EnvironmentRequest,
    retain: bool,
    ephemeral: &mut SessionProjectAlias,
) -> Result<(DiagnosticBundle, Option<BaselineApproval>), DomainError> {
    let project_scope = if retain && req.include_project {
        Some(services.file_scope.clone().ok_or_else(mismatch)?)
    } else {
        None
    };
    // Fail closed if the directory is replaced during collection; no path or
    // dictionary-testable hash is transmitted to the controller.
    let before = if let Some(scope) = &project_scope {
        Some(project_key(scope.clone()).await?)
    } else {
        None
    };
    let report =
        super::collect_live_snapshot(project, req.probe_tools, &req.loopback_ports).await?;
    let (project_scope_id, session_only) = if let (Some(scope), Some(key)) = (project_scope, before)
    {
        if project_key(scope).await? != key {
            return Err(mismatch());
        }
        let store = services
            .transfer_journal
            .clone()
            .or_else(|| {
                services
                    .task_orchestrator
                    .as_ref()
                    .map(|o| o.store().clone())
            })
            .or_else(|| services.terminal_audit.clone());
        if let Some(store) = store {
            let peer_key = peer_key.to_owned();
            let key_for_store = key.clone();
            let id =
                blocking(move || store.baseline_project_alias(&peer_key, &key_for_store)).await?;
            ephemeral.last_approved = Some((key, id));
            (Some(id), false)
        } else {
            (Some(ephemeral.alias_for(key)), true)
        }
    } else {
        (None, false)
    };
    Ok((
        report,
        retain.then_some(BaselineApproval {
            project_scope_id,
            session_only,
        }),
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaselineSummary {
    pub id: RequestId,
    pub target_device_id: DeviceId,
    pub target_fingerprint: String,
    pub session_id: SessionId,
    pub request: EnvironmentRequest,
    pub collected_at: DateTime<Utc>,
    pub saved_at: DateTime<Utc>,
    pub project_scope_id: Option<RequestId>,
    pub project_session_only: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaselineRecord {
    pub version: u8,
    pub summary: BaselineSummary,
    // Full authenticated public-key digest, not merely the displayed short fingerprint.
    target_key_sha256: String,
    pub target: DiagnosticBundle,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineComparison {
    pub before: BaselineSummary,
    pub after: BaselineSummary,
    pub observed_differences: Vec<DiagnosticDifference>,
    pub hypotheses: Vec<verification::Hypothesis>,
}
fn validate(record: &BaselineRecord) -> Result<(), DomainError> {
    let s = &record.summary;
    s.request.validate()?;
    record.target.validate()?;
    let c = &record.target.content;
    let digest = hex::decode(&record.target_key_sha256).map_err(|_| unknown())?;
    let short = hex::encode_upper(digest.get(..8).ok_or_else(unknown)?);
    let pretty = short
        .as_bytes()
        .chunks(4)
        .map(|s| std::str::from_utf8(s).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("-");
    let ports = c
        .loopback_ports
        .as_ref()
        .map(|m| m.keys().copied().collect::<Vec<_>>())
        .unwrap_or_default();
    if record.version != 1
        || digest.len() != 32
        || pretty != s.target_fingerprint
        || s.id.as_uuid().is_nil()
        || s.session_id.as_uuid().is_nil()
        || s.target_device_id.as_uuid().is_nil()
        || s.project_scope_id.is_some_and(|i| i.as_uuid().is_nil())
        || c.collected_at != s.collected_at
        || (s.request.include_project != s.project_scope_id.is_some())
        || (s.project_session_only && !s.request.include_project)
        || s.request.include_project != c.project_markers.is_some()
        || s.request.include_project != c.project_facts.is_some()
        || ports != s.request.loopback_ports
        || c.tool_versions
            .values()
            .any(|v| matches!(v, super::ToolProbe::NotRequested) == s.request.probe_tools)
    {
        return Err(unknown());
    }
    Ok(())
}
fn encode(record: &BaselineRecord) -> Result<Vec<u8>, DomainError> {
    validate(record)?;
    serde_json::to_vec(record).map_err(|_| unknown())
}
fn decode(id: RequestId, bytes: &[u8]) -> Result<BaselineRecord, DomainError> {
    let record: BaselineRecord = serde_json::from_slice(bytes).map_err(|_| unknown())?;
    if record.summary.id != id {
        return Err(unknown());
    };
    validate(&record)?;
    Ok(record)
}
fn compare(a: BaselineRecord, b: BaselineRecord) -> Result<BaselineComparison, DomainError> {
    validate(&a)?;
    validate(&b)?;
    let (x, y) = (&a.summary, &b.summary);
    if x.id == y.id
        || x.saved_at > y.saved_at
        || x.collected_at > y.collected_at
        || x.target_device_id != y.target_device_id
        || a.target_key_sha256 != b.target_key_sha256
        || x.target_fingerprint != y.target_fingerprint
        || x.request != y.request
        || x.project_session_only != y.project_session_only
        || (x.project_session_only && x.session_id != y.session_id)
        || (x.request.include_project
            && (x.project_scope_id.is_none() || x.project_scope_id != y.project_scope_id))
    {
        return Err(mismatch());
    }
    let observed_differences = compare_diagnostics(&a.target, &b.target)?;
    let hypotheses = verification::hypotheses(&observed_differences);
    Ok(BaselineComparison {
        before: a.summary,
        after: b.summary,
        observed_differences,
        hypotheses,
    })
}
/// `owner_private_dir` is an existing app-owned directory, never an arbitrary caller-provided DB path.
/// Only the newest 64 snapshots are retained; reading records grants no network access.
#[derive(Clone)]
pub struct BaselineStore {
    root: PathBuf,
}
impl BaselineStore {
    pub fn new(owner_private_dir: PathBuf) -> Self {
        Self {
            root: owner_private_dir,
        }
    }
    pub async fn capture(
        &self,
        session: &ControllerSession,
        mut request: EnvironmentRequest,
    ) -> Result<BaselineSummary, DomainError> {
        request.validate()?;
        request.loopback_ports.sort_unstable();
        let (target, approval) = session
            .query_bound_environment(request.clone(), true)
            .await?;
        if session.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "baseline session stopped",
            ));
        }
        let approval = approval.ok_or_else(mismatch)?;
        let summary = BaselineSummary {
            id: RequestId::new(),
            session_id: session.session_id,
            target_device_id: session.target_device_id,
            target_fingerprint: session.target_fingerprint.clone(),
            request,
            collected_at: target.content.collected_at,
            saved_at: Utc::now(),
            project_scope_id: approval.project_scope_id,
            project_session_only: approval.session_only,
        };
        let record = BaselineRecord {
            version: 1,
            summary: summary.clone(),
            target_key_sha256: hex::encode(Sha256::digest(session.authenticated_target_key())),
            target,
        };
        let root = self.root.clone();
        blocking(move || baselines::append(&root, record.summary.id, &encode(&record)?)).await?;
        Ok(summary)
    }
    pub async fn list(&self) -> Result<Vec<BaselineSummary>, DomainError> {
        let root = self.root.clone();
        blocking(move || {
            baselines::list(&root)?
                .into_iter()
                .map(|(id, b)| Ok(decode(id, &b)?.summary))
                .collect()
        })
        .await
    }
    pub async fn read(&self, id: RequestId) -> Result<BaselineRecord, DomainError> {
        let root = self.root.clone();
        blocking(move || decode(id, &baselines::read(&root, id)?)).await
    }
    pub async fn compare(
        &self,
        before: RequestId,
        after: RequestId,
    ) -> Result<BaselineComparison, DomainError> {
        compare(self.read(before).await?, self.read(after).await?)
    }
}
