//! Private target-side immutable change review and state transitions.
use super::TargetStore;
use devbridge_domain::{DeviceId, DomainError, ErrorCode, RequestId, TaskId};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeState {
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
impl ChangeState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Prepared => "prepared",
            Self::Validating => "validating",
            Self::Applying => "applying",
            Self::Applied => "applied",
            Self::Restoring => "restoring",
            Self::Restored => "restored",
            Self::Discarding => "discarding",
            Self::Discarded => "discarded",
            Self::Unknown => "unknown",
        }
    }
    fn parse(s: &str) -> Result<Self, DomainError> {
        match s {
            "preparing" => Ok(Self::Preparing),
            "prepared" => Ok(Self::Prepared),
            "validating" => Ok(Self::Validating),
            "applying" => Ok(Self::Applying),
            "applied" => Ok(Self::Applied),
            "restoring" => Ok(Self::Restoring),
            "restored" => Ok(Self::Restored),
            "discarding" => Ok(Self::Discarding),
            "discarded" => Ok(Self::Discarded),
            "unknown" => Ok(Self::Unknown),
            _ => Err(unknown()),
        }
    }
    fn allows(self, next: Self) -> bool {
        matches!(
            (self, next),
            (
                Self::Prepared,
                Self::Validating | Self::Applying | Self::Discarding
            ) | (Self::Restored, Self::Discarding)
                | (Self::Discarding, Self::Discarded | Self::Unknown)
                | (Self::Validating, Self::Prepared | Self::Unknown)
                | (Self::Applying, Self::Applied | Self::Unknown)
                | (Self::Applied, Self::Restoring)
                | (Self::Restoring, Self::Restored | Self::Unknown)
                | (Self::Preparing, Self::Unknown)
        )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeReceipt {
    pub change_id: RequestId,
    pub peer_id: DeviceId,
    pub peer_key_sha256: String,
    pub project_sha256: String,
    pub review_sha256: String,
    pub review_json: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredChange {
    pub receipt: ChangeReceipt,
    pub state: ChangeState,
    pub patch: Option<Vec<u8>>,
    pub revision: u64,
}
/// A successful validation must reference an actually persisted target task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeCheckEvidence {
    pub action_name: String,
    pub task_id: TaskId,
    pub definition_sha256: String,
    pub result_sha256: String,
    pub verified_at: String,
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "private change receipt unavailable",
    )
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "change receipt state or identity conflict",
    )
}
fn is_sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
impl ChangeReceipt {
    fn validate(&self) -> Result<(), DomainError> {
        if !is_sha(&self.peer_key_sha256)
            || !is_sha(&self.project_sha256)
            || !is_sha(&self.review_sha256)
            || self.review_json.len() > 48 * 1024
            || hex::encode(Sha256::digest(self.review_json.as_bytes())) != self.review_sha256
        {
            return Err(DomainError::invalid_argument(
                "invalid private change review binding",
            ));
        }
        Ok(())
    }
}
pub(crate) fn migrate(conn: &Connection) -> Result<(), DomainError> {
    let applied: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=5)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| unknown())?;
    if !applied {
        conn.execute_batch("BEGIN IMMEDIATE;
      CREATE TABLE IF NOT EXISTS change_receipts(
        change_id TEXT PRIMARY KEY, immutable_json TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('preparing','prepared','validating','applying','applied','restoring','restored','discarding','discarded','unknown')),
        patch BLOB, patch_sha256 TEXT, revision INTEGER NOT NULL,
        CHECK((patch IS NULL AND patch_sha256 IS NULL) OR (patch IS NOT NULL AND patch_sha256 IS NOT NULL))
      );
      CREATE TABLE IF NOT EXISTS change_checks(
        change_id TEXT NOT NULL REFERENCES change_receipts(change_id),
        action_name TEXT NOT NULL, result_sha256 TEXT NOT NULL,
        PRIMARY KEY(change_id,action_name)
      );
      INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(5,datetime('now'));
      COMMIT;").map_err(|_|unknown())?;
    }
    // Separate evidence table: old proof hashes alone do not attest a task
    // or its currently configured action. Do not backfill invented identifiers.
    let evidence_v7: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=7)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| unknown())?;
    if !evidence_v7 {
        conn.execute_batch("BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS change_check_evidence(
          change_id TEXT NOT NULL, action_name TEXT NOT NULL, task_id TEXT NOT NULL REFERENCES tasks(id),
          definition_sha256 TEXT NOT NULL, verified_at TEXT NOT NULL,
          PRIMARY KEY(change_id,action_name),
          FOREIGN KEY(change_id,action_name) REFERENCES change_checks(change_id,action_name) ON DELETE CASCADE);
        INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(7,datetime('now'));
        COMMIT;").map_err(|_|unknown())?;
    }
    // Legacy applied receipts deliberately remain without timing/scope proof.
    let timing_v9: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=9)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| unknown())?;
    if !timing_v9 {
        conn.execute_batch(
            "BEGIN IMMEDIATE;
          CREATE TABLE IF NOT EXISTS change_apply_evidence(
            change_id TEXT PRIMARY KEY REFERENCES change_receipts(change_id),
            review_sha256 TEXT NOT NULL, revision INTEGER NOT NULL,
            local_scope_sha256 TEXT NOT NULL, recorded_at TEXT NOT NULL);
          INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(9,datetime('now'));
          COMMIT;",
        )
        .map_err(|_| unknown())?;
    }
    Ok(())
}
impl TargetStore {
    /// File synchronization has already succeeded; transition and timestamp
    /// are one CAS transaction. No timestamp is guessed for old receipts.
    pub fn finish_change_application(
        &self,
        r: &StoredChange,
        local_scope_sha256: &str,
    ) -> Result<(), DomainError> {
        r.receipt.validate()?;
        if r.state != ChangeState::Applying || !is_sha(local_scope_sha256) {
            return Err(conflict());
        }
        let raw = serde_json::to_string(&r.receipt).map_err(|_| unknown())?;
        let revision = r.revision.checked_add(1).ok_or_else(conflict)?;
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| unknown())?;
        if tx.execute("UPDATE change_receipts SET state='applied',revision=?1 WHERE change_id=?2 AND immutable_json=?3 AND state='applying' AND revision=?4",params![revision,r.receipt.change_id.to_string(),raw,r.revision]).map_err(|_|unknown())?!=1{return Err(conflict());}
        tx.execute("INSERT INTO change_apply_evidence(change_id,review_sha256,revision,local_scope_sha256,recorded_at)VALUES(?1,?2,?3,?4,?5)",params![r.receipt.change_id.to_string(),r.receipt.review_sha256,revision,local_scope_sha256,chrono::Utc::now().to_rfc3339()]).map_err(|_|unknown())?;
        tx.commit().map_err(|_| unknown())
    }
    /// Inspected in a read-only local projection as well as by the live target.
    /// Current state, review revision, full receipt bytes and directory identity
    /// must all match. The local scope key never leaves the target.
    pub fn application_recorded_at(
        &self,
        r: &StoredChange,
        local_scope_sha256: &str,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, DomainError> {
        if r.state != ChangeState::Applied || !is_sha(local_scope_sha256) {
            return Ok(None);
        }
        let raw = serde_json::to_string(&r.receipt).map_err(|_| unknown())?;
        let conn = self.lock()?;
        if !conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='change_apply_evidence')",[],|r|r.get::<_,bool>(0)).map_err(|_|unknown())? {return Ok(None);}
        let at=conn.query_row("SELECT a.recorded_at FROM change_apply_evidence a JOIN change_receipts c ON a.change_id=c.change_id WHERE a.change_id=?1 AND a.review_sha256=?2 AND a.revision=?3 AND a.local_scope_sha256=?4 AND c.state='applied' AND c.revision=a.revision AND c.immutable_json=?5",params![r.receipt.change_id.to_string(),r.receipt.review_sha256,r.revision,local_scope_sha256,raw],|r|r.get::<_,String>(0)).optional().map_err(|_|unknown())?;
        at.map(|s| s.parse().map_err(|_| unknown())).transpose()
    }

    pub fn register_change(&self, r: &ChangeReceipt) -> Result<(), DomainError> {
        r.validate()?;
        let raw = serde_json::to_string(r).map_err(|_| unknown())?;
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| unknown())?;
        let count: u64 = tx
            .query_row(
                "SELECT COUNT(*) FROM change_receipts WHERE state != 'discarded'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| unknown())?;
        if count >= 64 {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "retained change workspace quota reached",
            ));
        }
        if tx.execute("INSERT OR IGNORE INTO change_receipts(change_id,immutable_json,state,revision) VALUES(?1,?2,'preparing',1)",params![r.change_id.to_string(),raw]).map_err(|_|unknown())?!=1{return Err(conflict());}
        tx.commit().map_err(|_| unknown())
    }
    pub fn change_receipt(&self, id: RequestId) -> Result<Option<StoredChange>, DomainError> {
        type Row = (String, String, Option<Vec<u8>>, Option<String>, u64);
        let row:Option<Row>=self.lock()?.query_row("SELECT immutable_json,state,patch,patch_sha256,revision FROM change_receipts WHERE change_id=?1",[id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|_|unknown())?;
        row.map(|(raw, state, patch, hash, revision)| {
            let receipt: ChangeReceipt = serde_json::from_str(&raw).map_err(|_| unknown())?;
            receipt.validate()?;
            if id != receipt.change_id
                || revision == 0
                || match (&patch, &hash) {
                    (Some(p), Some(h)) => {
                        p.len() > 128 * 1024 || hex::encode(Sha256::digest(p)) != *h
                    }
                    (None, None) => false,
                    _ => true,
                }
            {
                return Err(unknown());
            }
            Ok(StoredChange {
                receipt,
                state: ChangeState::parse(&state)?,
                patch,
                revision,
            })
        })
        .transpose()
    }
    pub fn finish_change_preparation(
        &self,
        r: &ChangeReceipt,
        patch: &[u8],
    ) -> Result<(), DomainError> {
        r.validate()?;
        if patch.is_empty() || patch.len() > 128 * 1024 {
            return Err(DomainError::invalid_argument(
                "invalid private change patch",
            ));
        }
        let raw = serde_json::to_string(r).map_err(|_| unknown())?;
        let hash = hex::encode(Sha256::digest(patch));
        if self.lock()?.execute("UPDATE change_receipts SET state='prepared',patch=?1,patch_sha256=?2,revision=revision+1 WHERE change_id=?3 AND immutable_json=?4 AND state='preparing' AND patch IS NULL",params![patch,hash,r.change_id.to_string(),raw]).map_err(|_|unknown())?!=1{return Err(conflict());}
        Ok(())
    }
    pub fn transition_change(&self, r: &StoredChange, to: ChangeState) -> Result<(), DomainError> {
        r.receipt.validate()?;
        if !r.state.allows(to) {
            return Err(conflict());
        }
        let raw = serde_json::to_string(&r.receipt).map_err(|_| unknown())?;
        if self.lock()?.execute("UPDATE change_receipts SET state=?1,revision=revision+1 WHERE change_id=?2 AND immutable_json=?3 AND state=?4 AND revision=?5",params![to.as_str(),r.receipt.change_id.to_string(),raw,r.state.as_str(),r.revision]).map_err(|_|unknown())?!=1{return Err(conflict());}
        Ok(())
    }
    pub fn finish_change_validation(
        &self,
        r: &StoredChange,
        action: &str,
        evidence: Option<(TaskId, &str, &str)>,
    ) -> Result<(), DomainError> {
        r.receipt.validate()?;
        if r.state != ChangeState::Validating
            || action.is_empty()
            || action.len() > 128
            || evidence
                .is_some_and(|(_, definition, result)| !is_sha(definition) || !is_sha(result))
        {
            return Err(conflict());
        }
        let raw = serde_json::to_string(&r.receipt).map_err(|_| unknown())?;
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| unknown())?;
        if tx.execute("UPDATE change_receipts SET state='prepared',revision=revision+1 WHERE change_id=?1 AND immutable_json=?2 AND state='validating' AND revision=?3",params![r.receipt.change_id.to_string(),raw,r.revision]).map_err(|_|unknown())?!=1{return Err(conflict());}
        tx.execute(
            "DELETE FROM change_check_evidence WHERE change_id=?1 AND action_name=?2",
            params![r.receipt.change_id.to_string(), action],
        )
        .map_err(|_| unknown())?;
        tx.execute(
            "DELETE FROM change_checks WHERE change_id=?1 AND action_name=?2",
            params![r.receipt.change_id.to_string(), action],
        )
        .map_err(|_| unknown())?;
        if let Some((task, definition, sha)) = evidence {
            let request_digest = super::compute_request_digest(
                "change.validate",
                &[
                    r.receipt.change_id.to_string(),
                    r.receipt.review_sha256.clone(),
                    action.to_owned(),
                ],
            );
            let verified_at: Option<String> = tx.query_row(
                "SELECT t.updated_at FROM tasks t JOIN task_execution_bindings b ON t.id=b.task_id WHERE t.id=?1 AND t.peer_id=?2 AND t.action_name=?3 AND t.state='succeeded' AND t.exit_code=0 AND t.request_digest=?4 AND t.approval_digest=?4 AND b.peer_key_sha256=?5",
                params![task.to_string(), r.receipt.peer_id.to_string(), action,request_digest,r.receipt.peer_key_sha256], |row|row.get(0)
            ).optional().map_err(|_|unknown())?;
            let verified_at = verified_at.ok_or_else(conflict)?;
            let expected = hex::encode(Sha256::digest(
                format!(
                    "task={} review={} action={} definition={} exit=0",
                    task, r.receipt.review_sha256, action, definition
                )
                .as_bytes(),
            ));
            if expected != sha {
                return Err(conflict());
            }
            tx.execute(
                "INSERT INTO change_checks(change_id,action_name,result_sha256) VALUES(?1,?2,?3)",
                params![r.receipt.change_id.to_string(), action, sha],
            )
            .map_err(|_| unknown())?;
            tx.execute(
                "INSERT INTO change_check_evidence(change_id,action_name,task_id,definition_sha256,verified_at) VALUES(?1,?2,?3,?4,?5)",
                params![r.receipt.change_id.to_string(), action, task.to_string(), definition, verified_at],
            ).map_err(|_|unknown())?;
        }
        tx.commit().map_err(|_| unknown())
    }
    /// Owner-only inspection of bounded retained records; never exported by relay.
    pub fn retained_changes(&self) -> Result<Vec<StoredChange>, DomainError> {
        let ids = {
            let guard = self.lock()?;
            let mut q=guard.prepare("SELECT change_id FROM change_receipts WHERE state!='discarded' ORDER BY change_id LIMIT 64").map_err(|_|unknown())?;
            let rows = q
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|_| unknown())?;
            rows.collect::<Result<Vec<String>, _>>()
                .map_err(|_| unknown())?
        };
        ids.into_iter()
            .map(|raw| {
                self.change_receipt(RequestId::parse(&raw)?)?
                    .ok_or_else(unknown)
            })
            .collect()
    }
    pub fn change_validation_evidence(
        &self,
        receipt: &ChangeReceipt,
    ) -> Result<Vec<ChangeCheckEvidence>, DomainError> {
        receipt.validate()?;
        let guard = self.lock()?;
        let mut q=guard.prepare("SELECT e.action_name,e.task_id,e.definition_sha256,c.result_sha256,e.verified_at,t.request_digest FROM change_check_evidence e JOIN change_checks c USING(change_id,action_name) JOIN tasks t ON t.id=e.task_id JOIN task_execution_bindings b ON b.task_id=t.id WHERE e.change_id=?1 AND t.peer_id=?2 AND b.peer_key_sha256=?3 AND t.action_name=e.action_name AND t.state='succeeded' AND t.exit_code=0 AND t.approval_digest=t.request_digest ORDER BY e.action_name").map_err(|_|unknown())?;
        let rows = q
            .query_map(
                params![
                    receipt.change_id.to_string(),
                    receipt.peer_id.to_string(),
                    receipt.peer_key_sha256
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                },
            )
            .map_err(|_| unknown())?;
        rows.map(|row| {
            let (action_name, task, definition_sha256, result_sha256, verified_at, request_digest) =
                row.map_err(|_| unknown())?;
            let expected = super::compute_request_digest(
                "change.validate",
                &[
                    receipt.change_id.to_string(),
                    receipt.review_sha256.clone(),
                    action_name.clone(),
                ],
            );
            if expected != request_digest || !is_sha(&definition_sha256) || !is_sha(&result_sha256)
            {
                return Err(unknown());
            }
            Ok(ChangeCheckEvidence {
                action_name,
                task_id: TaskId::parse(&task)?,
                definition_sha256,
                result_sha256,
                verified_at,
            })
        })
        .collect()
    }
    pub fn change_validations(&self, id: RequestId) -> Result<Vec<String>, DomainError> {
        let guard = self.lock()?;
        let mut q = guard
            .prepare(
                "SELECT action_name FROM change_checks WHERE change_id=?1 ORDER BY action_name",
            )
            .map_err(|_| unknown())?;
        let rows = q
            .query_map([id.to_string()], |r| r.get(0))
            .map_err(|_| unknown())?;
        rows.collect::<Result<Vec<String>, _>>()
            .map_err(|_| unknown())
    }
    pub(crate) fn reconcile_interrupted_changes(&self) -> Result<(), DomainError> {
        self.lock()?.execute("UPDATE change_receipts SET state='unknown',revision=revision+1 WHERE state IN ('preparing','validating','applying','restoring','discarding')",[]).map_err(|_|unknown())?;
        Ok(())
    }
}

#[cfg(test)]
mod application_evidence_tests {
    use super::*;
    #[test]
    fn applied_timestamp_is_atomic_and_revision_review_scope_bound(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let db = root.path().join("target.sqlite");
        let store = TargetStore::open(&db)?;
        let local_scope = "12".repeat(32);
        let new_receipt = || ChangeReceipt {
            change_id: RequestId::new(),
            peer_id: DeviceId::new(),
            peer_key_sha256: "ab".repeat(32),
            project_sha256: "cd".repeat(32),
            review_sha256: hex::encode(Sha256::digest(b"fixture review")),
            review_json: "fixture review".to_owned(),
        };
        let prepare = |r: &ChangeReceipt| -> Result<StoredChange, DomainError> {
            store.register_change(r)?;
            store.finish_change_preparation(r, b"fixture patch")?;
            let prepared = store.change_receipt(r.change_id)?.ok_or_else(unknown)?;
            store.transition_change(&prepared, ChangeState::Applying)?;
            store.change_receipt(r.change_id)?.ok_or_else(unknown)
        };
        let r = new_receipt();
        let pending = prepare(&r)?;
        assert!(store
            .application_recorded_at(&pending, &local_scope)?
            .is_none());
        store.finish_change_application(&pending, &local_scope)?;
        assert!(store
            .finish_change_application(&pending, &local_scope)
            .is_err());
        let applied = store.change_receipt(r.change_id)?.ok_or_else(unknown)?;
        let at = store
            .application_recorded_at(&applied, &local_scope)?
            .ok_or_else(unknown)?;
        assert_eq!(
            store.application_recorded_at(&applied, &"34".repeat(32))?,
            None
        );
        let mut wrong = applied.clone();
        wrong.receipt.review_sha256 = "ff".repeat(32);
        assert!(store
            .application_recorded_at(&wrong, &local_scope)?
            .is_none());
        let legacy = prepare(&new_receipt())?;
        store.transition_change(&legacy, ChangeState::Applied)?;
        let legacy = store
            .change_receipt(legacy.receipt.change_id)?
            .ok_or_else(unknown)?;
        assert!(store
            .application_recorded_at(&legacy, &local_scope)?
            .is_none());
        drop(store);
        let store = TargetStore::open(&db)?;
        assert_eq!(
            store.application_recorded_at(&applied, &local_scope)?,
            Some(at)
        );
        store.transition_change(&applied, ChangeState::Restoring)?;
        assert!(store
            .application_recorded_at(&applied, &local_scope)?
            .is_none());
        Ok(())
    }
}
