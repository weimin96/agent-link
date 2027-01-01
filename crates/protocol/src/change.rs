//! Bounded reviewable UTF-8 plan and authenticated change operation contracts.
use agentlink_domain::{DomainError, ErrorCode, RequestId, TaskId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
fn invalid(message: &str) -> DomainError {
    DomainError::new(ErrorCode::InvalidArgument, message)
}
fn io_failure() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "cannot encode change plan")
}
fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
fn ascii_hex(s: &str) -> bool {
    s.bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn valid_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && ascii_hex(s)
}
const MAX_FILES: usize = 16;
const MAX_TEXT_BYTES: usize = 24 * 1024;
const MAX_PATH_BYTES: usize = 512;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedFileChange {
    pub path: String,
    /// None for a new file. Existing content must have an exact SHA-256.
    pub before_sha256: Option<String>,
    /// None for deletion. This is literal UTF-8 content, never shell input.
    pub after_utf8: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePlan {
    pub change_id: RequestId,
    pub base_commit: String,
    pub files: Vec<ProposedFileChange>,
    /// Names of proposed preconfigured checks, not commands. Each later run
    /// needs a separate target-owner approval.
    pub validation_actions: Vec<String>,
}
fn valid_sha(s: &str) -> bool {
    s.len() == 64 && ascii_hex(s)
}
fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !path.chars().any(char::is_control)
        && !path.contains(['\\', ':'])
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".." && !p.ends_with(['.', ' ']))
}
impl ChangePlan {
    pub fn validated_digest(&self) -> Result<String, DomainError> {
        if !valid_oid(&self.base_commit)
            || self.files.is_empty()
            || self.files.len() > MAX_FILES
            || self.validation_actions.len() > 8
        {
            return Err(invalid("invalid or oversized change plan"));
        }
        let mut paths = BTreeSet::new();
        let mut bytes = 0usize;
        for file in &self.files {
            if !valid_path(&file.path)
                || !paths.insert(file.path.to_lowercase())
                || file.before_sha256.as_ref().is_some_and(|s| !valid_sha(s))
                || (file.before_sha256.is_none() && file.after_utf8.is_none())
            {
                return Err(invalid("invalid or duplicate change path or digest"));
            }
            if let Some(content) = &file.after_utf8 {
                if content.contains('\0') {
                    return Err(invalid("binary changes are not supported"));
                }
                bytes = bytes.saturating_add(content.len());
            }
        }
        if bytes > MAX_TEXT_BYTES
            || self
                .validation_actions
                .iter()
                .any(|a| a.is_empty() || a.len() > 128 || a.chars().any(char::is_control))
        {
            return Err(invalid("change plan exceeds text or action limits"));
        }
        let raw = serde_json::to_vec(self).map_err(|_| io_failure())?;
        // A single plan must fit the existing encrypted control frame after JSON escaping.
        if raw.len() > 40 * 1024 {
            return Err(invalid("encoded change plan exceeds safe frame budget"));
        }
        Ok(digest(&raw))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeReference {
    pub change_id: RequestId,
    pub review_sha256: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeValidationRequest {
    pub change: ChangeReference,
    pub action_name: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeStatusState {
    Preparing,
    Prepared,
    Validating,
    Applying,
    Applied,
    Restoring,
    Restored,
    Discarding,
    Discarded,
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeValidationEvidence {
    pub action_name: String,
    pub task_id: TaskId,
    pub definition_sha256: String,
    pub result_sha256: String,
    pub verified_at: String,
    /// None for historical receipts; false means a new validation is required.
    pub matches_current_definition: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeStatusResponse {
    /// Optional, already approved baseline identifier for the actual current
    /// project scope in this same session. Not an applied-at receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_scope_id: Option<RequestId>,
    /// Target wall-clock timestamp recorded in the same state CAS transaction
    /// after file synchronization; omitted for old or unbound applied receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_recorded_at: Option<chrono::DateTime<chrono::Utc>>,

    pub change_id: RequestId,
    pub state: ChangeStatusState,
    pub review_sha256: String,
    pub plan_sha256: String,
    pub base_commit: String,
    pub file_count: usize,
    pub validation_actions: Vec<String>,
    pub completed_validations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_evidence: Option<Vec<ChangeValidationEvidence>>,
    /// An inspection, not a guarantee that later restore/apply will succeed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_matches_review: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_preflight: Option<ChangeRecoveryPreflight>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeRecoveryPreflight {
    Ready,
    Blocked,
    Unknown,
    NotApplicable,
}
impl ChangeReference {
    pub fn validate(&self) -> Result<(), DomainError> {
        if valid_sha(&self.review_sha256) {
            Ok(())
        } else {
            Err(invalid("invalid change review digest"))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePlanReference {
    pub change_id: RequestId,
    pub plan_sha256: String,
}
impl ChangePlanReference {
    pub fn validate(&self) -> Result<(), DomainError> {
        if valid_sha(&self.plan_sha256) {
            Ok(())
        } else {
            Err(invalid("invalid original plan digest"))
        }
    }
}

/// Read the current committed HEAD and explicitly selected bounded text files.
/// No arbitrary Git revision or history access is exposed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeContextRequest {
    pub paths: Vec<String>,
}
impl ChangeContextRequest {
    pub fn validate(&self) -> Result<(), DomainError> {
        let mut paths = BTreeSet::new();
        if self.paths.len() > MAX_FILES
            || self
                .paths
                .iter()
                .any(|p| !valid_path(p) || !paths.insert(p.to_lowercase()))
        {
            return Err(invalid("invalid committed context path selection"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeContextFile {
    pub path: String,
    pub utf8: Option<String>,
    pub sha256: Option<String>,
    pub mode: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeContextResponse {
    pub base_commit: String,
    pub files: Vec<ChangeContextFile>,
}

impl ChangeContextResponse {
    pub fn validate(&self) -> Result<(), DomainError> {
        if !valid_oid(&self.base_commit) || self.files.len() > MAX_FILES {
            return Err(invalid("invalid committed context response"));
        }
        let mut bytes = 0usize;
        let mut paths = BTreeSet::new();
        for f in &self.files {
            if !valid_path(&f.path) || !paths.insert(f.path.to_lowercase()) {
                return Err(invalid("invalid context response path"));
            }
            match (&f.utf8, &f.sha256, &f.mode) {
                (None, None, None) => {}
                (Some(text), Some(sha), Some(mode))
                    if matches!(mode.as_str(), "100644" | "100755")
                        && digest(text.as_bytes()) == *sha
                        && !text.contains('\0') =>
                {
                    bytes = bytes.saturating_add(text.len());
                }
                _ => return Err(invalid("committed context checksum or mode mismatch")),
            }
        }
        if bytes > MAX_TEXT_BYTES {
            return Err(invalid("context response exceeds budget"));
        }
        Ok(())
    }
}
