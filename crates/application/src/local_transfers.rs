//! Local target administration. These APIs are used by owner-facing CLI/IPC,
//! never by any authenticated remote message.
use crate::root_digest;
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_files::{FileScope, TransferManager, TransferOffer};
use agentlink_storage::{TargetStore, TransferGrant, TransferGrantState};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalTransferReceipt {
    pub transfer_id: RequestId,
    pub relative_path: String,
    pub expected_size: u64,
    pub expires_at_epoch: i64,
    pub expired: bool,
}
pub fn local_transfer_receipts(
    root: &Path,
    db: &Path,
) -> Result<Vec<LocalTransferReceipt>, DomainError> {
    let scope = FileScope::new("PROJECT", root, None)?;
    let db = crate::local_resources::private_db_path(&scope, db)?;
    if !db.exists() {
        return Ok(Vec::new());
    }
    let store = TargetStore::open_for_inspection(&db)?;
    let now = chrono::Utc::now().timestamp();
    Ok(store
        .local_transfer_grants(&root_digest(&scope))?
        .into_iter()
        .map(|g| LocalTransferReceipt {
            transfer_id: g.transfer_id,
            relative_path: g.relative_path,
            expected_size: g.expected_size,
            expires_at_epoch: g.expires_at_epoch,
            expired: g.expires_at_epoch <= now,
        })
        .collect())
}
pub fn discard_local_transfer(root: &Path, db: &Path, id: RequestId) -> Result<(), DomainError> {
    let scope = FileScope::new("PROJECT", root, None)?;
    let db = crate::local_resources::private_db_path(&scope, db)?;
    if !db.exists() {
        return Err(DomainError::invalid_argument("no local transfer journal"));
    }
    let store = TargetStore::open_for_execution(&db)?;
    let mgr = TransferManager::new(scope.clone(), agentlink_files::DEFAULT_MAX_TEMP_BYTES);
    let grant = store
        .local_transfer_grant(id, &root_digest(&scope))?
        .ok_or_else(|| {
            DomainError::invalid_argument("no retained transfer with this identifier")
        })?;
    discard(&mgr, &store, &grant)
}
fn discard(
    mgr: &TransferManager,
    store: &TargetStore,
    grant: &TransferGrant,
) -> Result<(), DomainError> {
    // Revoke eligibility durably even if the staging artifacts were moved or
    // corrupted. Only remove artifacts whose immutable binding still matches.
    store.transition_transfer_grant(grant, TransferGrantState::Aborted)?;
    let offer = TransferOffer {
        transfer_id: grant.transfer_id,
        relative_path: grant.relative_path.clone(),
        expected_size: grant.expected_size,
        expected_sha256: grant.expected_sha256.clone(),
    };
    mgr.abort_bound(&offer, grant.existing_sha256.as_deref())
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "resume eligibility revoked; unverified staging preserved for local inspection",
            )
        })
}
pub(crate) fn cleanup_expired(
    mgr: &TransferManager,
    store: &TargetStore,
) -> Result<(usize, usize), DomainError> {
    let mut removed = 0;
    let mut preserved = 0;
    let now = chrono::Utc::now().timestamp();
    for grant in store.local_transfer_grants(&root_digest(mgr.scope()))? {
        if grant.expires_at_epoch <= now {
            if discard(mgr, store, &grant).is_ok() {
                removed += 1;
            } else {
                preserved += 1;
            }
        }
    }
    Ok((removed, preserved))
}
