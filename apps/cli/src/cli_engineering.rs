//! Explicit operator selection, local preview and exclusive package export.
use devbridge_application::diagnostics::history::engineering::support::{
    export_support_package, inspect_support_package, SupportPreview,
};
use devbridge_cli::daemon::{default_socket_path, EnvironmentBaselineOperation as Op};
use devbridge_cli::shared_daemon::SharedDaemonClient;
use devbridge_domain::{DomainError, ErrorCode, SessionId};
use serde::de::DeserializeOwned;
use std::{io::Read, path::PathBuf};

pub async fn selection<T: DeserializeOwned + Send + 'static>(
    path: PathBuf,
) -> Result<T, DomainError> {
    tokio::task::spawn_blocking(move || {
        let err = || DomainError::invalid_argument("selection must be a bounded regular JSON file");
        let file = std::fs::File::open(path).map_err(|_| err())?;
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 64 * 1024)
        {
            return Err(err());
        }
        let mut data = Vec::new();
        file.take(64 * 1024 + 1)
            .read_to_end(&mut data)
            .map_err(|_| err())?;
        if data.len() > 64 * 1024 {
            return Err(err());
        }
        serde_json::from_slice(&data).map_err(|_| err())
    })
    .await
    .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "cannot read health selection"))?
}
pub async fn invoke(
    socket: &Option<PathBuf>,
    operation: Op,
) -> Result<serde_json::Value, DomainError> {
    let session = match &operation {
        Op::CompareDevices { selection } => selection.reference.session_id,
        Op::OfflineRecheck { session_id, .. }
        | Op::AssistanceCase { session_id, .. }
        | Op::EngineeringHealth { session_id, .. }
        | Op::CompareCandidates { session_id, .. }
        | Op::SupportPackage { session_id, .. } => *session_id,
        Op::SupportPreviewRead { .. } => SessionId::new(), // strictly local; never sent to a target
        _ => {
            return Err(DomainError::invalid_argument(
                "not an engineering report operation",
            ))
        }
    };
    SharedDaemonClient::at(socket.clone().unwrap_or_else(default_socket_path))
        .environment_baseline(session, operation)
        .await
}
pub async fn export(
    socket: &Option<PathBuf>,
    digest: String,
    out: PathBuf,
    confirm: bool,
) -> Result<serde_json::Value, DomainError> {
    if !confirm {
        return Err(DomainError::new(
            ErrorCode::ApprovalRequired,
            "review the support preview and confirm the exact digest before saving",
        ));
    }
    let value = invoke(
        socket,
        Op::SupportPreviewRead {
            content_sha256: digest.clone(),
        },
    )
    .await?;
    let preview: SupportPreview = serde_json::from_value(value)
        .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "invalid cached support preview"))?;
    export_support_package(out, preview, digest.clone()).await?;
    Ok(serde_json::json!({"saved":true,"content_sha256":digest}))
}
pub async fn inspect(path: PathBuf) -> Result<serde_json::Value, DomainError> {
    let package = inspect_support_package(path).await?;
    let offline_plan = package.offline_case_plan()?;
    Ok(
        serde_json::json!({"inspection":"historical_local_document_not_authorization","package":package,"offline_plan":offline_plan}),
    )
}
