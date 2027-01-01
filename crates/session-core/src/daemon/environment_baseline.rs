//! Local controller endpoint only. No caller supplies a DB path, public key or snapshot.
use agentlink_application::diagnostics::history::{
    assistance_case::CaseSelection,
    device_comparison::DeviceSelections,
    engineering::{support::SupportSelection, CandidateSelection, HealthSelection},
    repair::RepairSelection,
    verification::ValidationSelection,
};
use agentlink_domain::{RequestId, SessionId};
use agentlink_protocol::EnvironmentRequest;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EnvironmentBaselineOperation {
    Capture {
        session_id: SessionId,
        request: EnvironmentRequest,
    },
    List,
    Read {
        id: RequestId,
    },
    Compare {
        before: RequestId,
        after: RequestId,
    },
    Options {
        session_id: SessionId,
    },
    CompareDevices {
        selection: DeviceSelections,
    },
    AssistanceCase {
        session_id: SessionId,
        selection: Box<CaseSelection>,
    },
    EngineeringHealth {
        session_id: SessionId,
        selection: HealthSelection,
    },
    CompareCandidates {
        session_id: SessionId,
        selection: CandidateSelection,
    },
    SupportPackage {
        session_id: SessionId,
        selection: Box<SupportSelection>,
    },
    OfflineRecheck {session_id:SessionId, selection:agentlink_application::diagnostics::history::engineering::support::OfflineRecheckSelection},
    SupportPreviewRead {
        content_sha256: String,
    },
    RepairReport {
        session_id: SessionId,
        selection: RepairSelection,
    },
    Verify {
        session_id: SessionId,
        selection: ValidationSelection,
    },
}
#[cfg(any(unix, windows))]
pub(super) async fn dispatch(
    state: &super::DaemonState,
    op: EnvironmentBaselineOperation,
) -> Result<serde_json::Value, agentlink_domain::DomainError> {
    use agentlink_application::diagnostics::history::{
        verification::validation_options, BaselineStore,
    };
    use agentlink_domain::{DomainError, ErrorCode};
    let root = state
        .socket_path
        .parent()
        .ok_or_else(|| DomainError::invalid_argument("baseline storage parent unavailable"))?;
    let store = BaselineStore::new(root.to_owned());
    use EnvironmentBaselineOperation::*;
    let encoded = match op {
        Capture {
            session_id,
            request,
        } => {
            let session = state.get_session(session_id).await?;
            serde_json::to_value(store.capture(&session, request).await?)
        }
        List => serde_json::to_value(store.list().await?),
        Read { id } => serde_json::to_value(store.read(id).await?),
        Compare { before, after } => serde_json::to_value(store.compare(before, after).await?),
        Options { session_id } => {
            let session = state.get_session(session_id).await?;
            serde_json::to_value(validation_options(&session).await?)
        }
        CompareDevices { selection } => {
            let all = selection.checked()?;
            let mut sessions = Vec::new();
            for o in &all {
                sessions.push(state.get_session(o.session_id).await?);
            }
            let result = store.compare_devices(&selection, &sessions).await?;
            // Re-read local revocations/replacements, don't return partial results on failure.
            for (o, session) in all.iter().zip(&sessions) {
                if !std::sync::Arc::ptr_eq(session, &state.get_session(o.session_id).await?) {
                    return Err(DomainError::new(
                        ErrorCode::SessionRevoked,
                        "selected device session changed",
                    ));
                }
            }
            serde_json::to_value(result)
        }
        AssistanceCase {
            session_id,
            selection,
        } => {
            let session = state.get_session(session_id).await?;
            serde_json::to_value(Box::pin(store.assistance_case(&session, *selection)).await?)
        }
        EngineeringHealth {
            session_id,
            selection,
        } => {
            let session = state.get_session(session_id).await?;
            serde_json::to_value(store.engineering_health(&session, selection).await?)
        }
        CompareCandidates {
            session_id,
            selection,
        } => {
            let session = state.get_session(session_id).await?;
            serde_json::to_value(store.compare_candidates(&session, selection).await?)
        }
        SupportPackage {
            session_id,
            selection,
        } => {
            let session = state.get_session(session_id).await?;
            serde_json::to_value(store.support_package(&session, *selection).await?)
        }
        OfflineRecheck {
            session_id,
            selection,
        } => {
            let c = state.get_session(session_id).await?;
            let result = store.recheck_offline(&c, selection).await?;
            state.get_session(session_id).await?;
            serde_json::to_value(result)
        }
        SupportPreviewRead { content_sha256 } => {
            serde_json::to_value(store.read_support_preview(content_sha256).await?)
        }
        RepairReport {
            session_id,
            selection,
        } => {
            let session = state.get_session(session_id).await?;
            serde_json::to_value(store.repair_report(&session, selection).await?)
        }
        Verify {
            session_id,
            selection,
        } => {
            let session = state.get_session(session_id).await?;
            serde_json::to_value(store.inspect_validation(&session, selection).await?)
        }
    };
    encoded.map_err(|_| {
        DomainError::new(
            ErrorCode::StateUnknown,
            "could not serialize baseline result",
        )
    })
}
