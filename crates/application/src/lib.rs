//! Portable business use cases. The default native composition is retained
//! for existing clients; disable default features for a domain-and-ports build.
mod host_admission;
#[cfg(any(feature = "native-adapters", test))]
pub(crate) mod resource_lifecycle;
pub mod verification;
pub mod workflow;
pub use host_admission::{HostOperationGate, PendingAdmission};

#[cfg(feature = "native-adapters")]
include!("native.rs");

#[cfg(feature = "native-adapters")]
mod transfer_speed;
#[cfg(feature = "native-adapters")]
pub use transfer_speed::TransferRateMeter;

#[cfg(feature = "native-adapters")]
pub use transfer_memory_metrics::{transfer_memory_snapshot, TransferMemorySnapshot};

/// Normalize the existing owner-controlled stream receipt. In directory mode
/// archive bytes are transport progress; content bytes are disclosed only
/// when known from the validated data-only manifest.
#[cfg(feature = "native-adapters")]
pub(crate) fn directory_transfer_receipt(
    value: &mut serde_json::Value,
    remote: &str,
    summary: Option<&agentlink_files::directory_bundle::DirectorySummary>,
) -> Result<(), agentlink_domain::DomainError> {
    let map = value.as_object_mut().ok_or_else(|| {
        agentlink_domain::DomainError::new(
            agentlink_domain::ErrorCode::ProtocolViolation,
            "invalid directory receipt",
        )
    })?;
    let state = if let Some(state) = map.get("state").and_then(serde_json::Value::as_str) {
        state.to_owned()
    } else if map.get("cancelled").and_then(serde_json::Value::as_bool) == Some(true) {
        "cancelled".into()
    } else if map.get("paused").and_then(serde_json::Value::as_bool) == Some(true) {
        "paused".into()
    } else if map.get("suspended").and_then(serde_json::Value::as_bool) == Some(true) {
        "suspended".into()
    } else if summary.is_some_and(|s| {
        map.get("size_bytes").and_then(serde_json::Value::as_u64) == Some(s.archive_bytes)
    }) && map
        .get("transfer_id")
        .and_then(serde_json::Value::as_str)
        .is_some()
        && map
            .get("sha256")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|sha| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        "completed".into()
    } else {
        return Err(agentlink_domain::DomainError::new(
            agentlink_domain::ErrorCode::StateUnknown,
            "directory outcome unconfirmed",
        ));
    };
    let completed = state == "completed";
    let archive = summary
        .map(|s| s.archive_bytes)
        .or_else(|| map.get("archive_bytes").and_then(serde_json::Value::as_u64))
        .or_else(|| map.get("size_bytes").and_then(serde_json::Value::as_u64));
    if completed
        && (archive.is_none()
            || map
                .get("sha256")
                .and_then(serde_json::Value::as_str)
                .is_none())
    {
        return Err(agentlink_domain::DomainError::new(
            agentlink_domain::ErrorCode::StateUnknown,
            "directory publication receipt incomplete",
        ));
    }
    map.insert("entry_kind".into(), serde_json::json!("directory"));
    map.insert("state".into(), serde_json::json!(state));
    map.insert("completed".into(), serde_json::json!(completed));
    map.insert("relative_path".into(), serde_json::json!(remote));
    if let Some(bytes) = archive {
        map.insert("archive_bytes".into(), serde_json::json!(bytes));
        if completed {
            map.insert("confirmed_offset".into(), serde_json::json!(bytes));
        }
    }
    if let Some(s) = summary {
        map.insert("size_bytes".into(), serde_json::json!(s.content_bytes));
        map.insert("files_count".into(), serde_json::json!(s.files_count));
        map.insert(
            "directories_count".into(),
            serde_json::json!(s.directories_count),
        );
    } else if !completed {
        map.remove("size_bytes");
    }
    Ok(())
}
