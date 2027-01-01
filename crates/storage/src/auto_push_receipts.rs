//! Controller-local immutable upload bindings. A target ACK authorizes a
//! checkpoint, never future permissions or an inferred commit.
use super::{transfer_owner_control, OwnerTransferStop, OwnerTransferStopKind, TargetStore};
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoPushReceipt {
    pub transfer_id: RequestId,
    pub peer_id: DeviceId,
    pub peer_key_sha256: String,
    pub remote_root: String,
    pub remote_path: String,
    pub local_source: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub expires_at_epoch: i64,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AutoPushState {
    Prepared,
    Staged,
    Committing,
    Committed,
    Aborted,
}
impl AutoPushState {
    fn code(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Staged => "staged",
            Self::Committing => "committing",
            Self::Committed => "committed",
            Self::Aborted => "aborted",
        }
    }
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "private upload receipt unavailable; verify original transfer",
    )
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "retained upload source, destination or identity differs; verify original transfer",
    )
}
fn valid_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
fn valid_sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
impl AutoPushReceipt {
    fn validate(&self) -> Result<(), DomainError> {
        if !valid_sha(&self.peer_key_sha256)
            || !valid_sha(&self.sha256)
            || !valid_text(&self.remote_root, 128)
            || !valid_text(&self.remote_path, 4096)
            || !valid_text(&self.local_source, 4096)
            || !std::path::Path::new(&self.local_source).is_absolute()
            || self.size_bytes > i64::MAX as u64
            || self.expires_at_epoch <= 0
        {
            return Err(DomainError::invalid_argument(
                "invalid private upload receipt",
            ));
        }
        Ok(())
    }
}
pub(crate) fn migrate(conn: &Connection) -> Result<(), DomainError> {
    let applied: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=12)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| unknown())?;
    if !applied {
        conn.execute_batch("BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS auto_push_receipts(
              transfer_id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, remote_root TEXT NOT NULL,
              remote_path TEXT NOT NULL, destination_key TEXT NOT NULL, immutable_json TEXT NOT NULL,
              state TEXT NOT NULL CHECK(state IN ('prepared','staged','committing','committed','aborted')),
              changed_at INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_auto_push_active_destination
            ON auto_push_receipts(peer_id,remote_root,destination_key)
            WHERE state IN ('prepared','staged','committing');
            INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(12,datetime('now'));
            COMMIT;").map_err(|_|unknown())?;
    }
    Ok(())
}
type AutoPushDbRow = (String, String, String, Option<String>, Option<i64>, i64);
impl TargetStore {
    /// Never infer a source from target-only historical transfer observations.
    /// Prepared and committing are intentionally blocking unknown states.
    pub fn match_auto_push(
        &self,
        candidate: &AutoPushReceipt,
    ) -> Result<Option<AutoPushReceipt>, DomainError> {
        self.match_auto_push_inner(candidate, None)
            .map(|value| value.map(|(receipt, _)| receipt))
    }
    /// Explicit continuation of an exact same-owner task, not an automatic
    /// match. A pending/unconfirmed stop and a cancelled task remain blocked.
    pub fn match_auto_push_for_resume(
        &self,
        candidate: &AutoPushReceipt,
        id: RequestId,
    ) -> Result<(AutoPushReceipt, Option<OwnerTransferStop>), DomainError> {
        self.match_auto_push_inner(candidate, Some(id))?
            .ok_or_else(conflict)
    }
    fn match_auto_push_inner(
        &self,
        candidate: &AutoPushReceipt,
        explicit: Option<RequestId>,
    ) -> Result<Option<(AutoPushReceipt, Option<OwnerTransferStop>)>, DomainError> {
        candidate.validate()?;
        let row: Option<AutoPushDbRow> = self.lock()?.query_row(
            "SELECT transfer_id,immutable_json,state,owner_stop_kind,owner_stop_offset,owner_stop_confirmed FROM auto_push_receipts
              WHERE peer_id=?1 AND remote_root=?2 AND destination_key=?3 AND state IN ('prepared','staged','committing')",
            params![candidate.peer_id.to_string(),candidate.remote_root,candidate.remote_path.to_lowercase()],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))
        ).optional().map_err(|_|unknown())?;
        let Some((id, raw, state, kind, offset, confirmed)) = row else {
            return Ok(None);
        };
        let old: AutoPushReceipt = serde_json::from_str(&raw).map_err(|_| unknown())?;
        old.validate().map_err(|_| unknown())?;
        let owner = transfer_owner_control::decode(kind, offset, confirmed)?;
        if old.transfer_id.to_string() != id
            || explicit.is_some_and(|expected| expected != old.transfer_id)
        {
            return Err(conflict());
        }
        match owner {
            None if state == "staged" => {}
            Some(stop)
                if state == "prepared"
                    && explicit == Some(old.transfer_id)
                    && stop.kind == OwnerTransferStopKind::Pause
                    && stop.confirmed
                    && stop.confirmed_offset <= old.size_bytes => {}
            Some(_) => {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "explicit paused transfer continuation required",
                ))
            }
            _ => return Err(unknown()),
        }
        if old.peer_id != candidate.peer_id
            || old.peer_key_sha256 != candidate.peer_key_sha256
            || old.remote_root != candidate.remote_root
            || old.remote_path != candidate.remote_path
            || old.local_source != candidate.local_source
            || old.sha256 != candidate.sha256
            || old.size_bytes != candidate.size_bytes
            || old.expires_at_epoch <= chrono::Utc::now().timestamp()
        {
            return Err(conflict());
        }
        Ok(Some((old, owner)))
    }

    /// Called only at a confirmed data-window boundary, before issuing the
    /// stop RPC. Legacy 'prepared' blocks automatic replay if the process
    /// dies before the target replies. Do not change the immutable receipt.
    pub fn begin_auto_push_owner_stop(
        &self,
        row: &AutoPushReceipt,
        kind: OwnerTransferStopKind,
        offset: u64,
    ) -> Result<(), DomainError> {
        row.validate()?;
        if offset > row.size_bytes {
            return Err(conflict());
        }
        let raw = serde_json::to_string(row).map_err(|_| unknown())?;
        if self.lock()?.execute("UPDATE auto_push_receipts SET state='prepared',owner_stop_kind=?1,owner_stop_offset=?2,owner_stop_confirmed=0,changed_at=?3
            WHERE transfer_id=?4 AND immutable_json=?5 AND state='staged' AND owner_stop_kind IS NULL",
            params![kind.code(),offset as i64,chrono::Utc::now().timestamp(),row.transfer_id.to_string(),raw]).map_err(|_|unknown())?!=1{return Err(unknown());}
        Ok(())
    }
    /// Exact SuspendAck is required before either a paused or cancelled local
    /// receipt. Cancelling is abandonment of this task, not remote file deletion.
    pub fn confirm_auto_push_owner_stop(
        &self,
        row: &AutoPushReceipt,
        kind: OwnerTransferStopKind,
        offset: u64,
    ) -> Result<(), DomainError> {
        row.validate()?;
        if offset > row.size_bytes {
            return Err(conflict());
        }
        let raw = serde_json::to_string(row).map_err(|_| unknown())?;
        let next = if kind == OwnerTransferStopKind::Cancel {
            "aborted"
        } else {
            "prepared"
        };
        if self.lock()?.execute("UPDATE auto_push_receipts SET state=?1,owner_stop_confirmed=1,changed_at=?2
            WHERE transfer_id=?3 AND immutable_json=?4 AND state='prepared' AND owner_stop_kind=?5 AND owner_stop_offset=?6 AND owner_stop_confirmed=0",
            params![next,chrono::Utc::now().timestamp(),row.transfer_id.to_string(),raw,kind.code(),offset as i64]).map_err(|_|unknown())?!=1{return Err(unknown());}
        Ok(())
    }
    /// The fresh resume ACK and validated local prefix must already exist.
    pub fn activate_owner_paused_push(
        &self,
        row: &AutoPushReceipt,
        offset: u64,
    ) -> Result<(), DomainError> {
        row.validate()?;
        if offset > row.size_bytes || row.expires_at_epoch <= chrono::Utc::now().timestamp() {
            return Err(conflict());
        }
        let raw = serde_json::to_string(row).map_err(|_| unknown())?;
        if self.lock()?.execute("UPDATE auto_push_receipts SET state='staged',owner_stop_kind=NULL,owner_stop_offset=NULL,owner_stop_confirmed=0,changed_at=?1
            WHERE transfer_id=?2 AND immutable_json=?3 AND state='prepared' AND owner_stop_kind='pause' AND owner_stop_offset=?4 AND owner_stop_confirmed=1",
            params![chrono::Utc::now().timestamp(),row.transfer_id.to_string(),raw,offset as i64]).map_err(|_|unknown())?!=1{return Err(unknown());}
        Ok(())
    }
    /// Abandon a previously confirmed, still paused owner task. The target's
    /// uncommitted private staging may expire under its normal policy.
    pub fn cancel_owner_paused_push(
        &self,
        row: &AutoPushReceipt,
        offset: u64,
    ) -> Result<(), DomainError> {
        row.validate()?;
        if offset > row.size_bytes {
            return Err(conflict());
        }
        let raw = serde_json::to_string(row).map_err(|_| unknown())?;
        if self.lock()?.execute("UPDATE auto_push_receipts SET state='aborted',owner_stop_kind='cancel',changed_at=?1
            WHERE transfer_id=?2 AND immutable_json=?3 AND state='prepared' AND owner_stop_kind='pause' AND owner_stop_offset=?4 AND owner_stop_confirmed=1",
            params![chrono::Utc::now().timestamp(),row.transfer_id.to_string(),raw,offset as i64]).map_err(|_|unknown())?!=1{return Err(unknown());}
        Ok(())
    }
    /// Owner-local listing; never expose source paths or controls to the
    /// remote peer. Older inspection-only DBs return no owner-control rows.
    pub fn local_auto_push_stops(
        &self,
    ) -> Result<Vec<(AutoPushReceipt, OwnerTransferStop)>, DomainError> {
        let lock = self.lock()?;
        if !transfer_owner_control::has_schema(&lock)? {
            return Ok(vec![]);
        }
        let mut query=lock.prepare("SELECT immutable_json,owner_stop_kind,owner_stop_offset,owner_stop_confirmed FROM auto_push_receipts WHERE owner_stop_kind IS NOT NULL ORDER BY changed_at DESC LIMIT 256").map_err(|_|unknown())?;
        let rows = query
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(|_| unknown())?;
        let mut result = Vec::new();
        for row in rows {
            let (raw, kind, offset, confirmed) = row.map_err(|_| unknown())?;
            let receipt: AutoPushReceipt = serde_json::from_str(&raw).map_err(|_| unknown())?;
            receipt.validate().map_err(|_| unknown())?;
            let control =
                transfer_owner_control::decode(kind, offset, confirmed)?.ok_or_else(unknown)?;
            if control.confirmed_offset > receipt.size_bytes {
                return Err(unknown());
            }
            result.push((receipt, control));
        }
        Ok(result)
    }
    pub fn reserve_auto_push(&self, row: &AutoPushReceipt) -> Result<(), DomainError> {
        row.validate()?;
        let now = chrono::Utc::now().timestamp();
        if row.expires_at_epoch <= now || row.expires_at_epoch > now + 24 * 60 * 60 {
            return Err(conflict());
        }
        let raw = serde_json::to_string(row).map_err(|_| unknown())?;
        let mut lock = self.lock()?;
        let tx = lock
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| unknown())?;
        let n:u64=tx.query_row("SELECT COUNT(*) FROM auto_push_receipts WHERE state IN ('prepared','staged','committing')",[],|r|r.get(0)).map_err(|_|unknown())?;
        if n >= 256 {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "retained upload receipt quota exceeded; inspect original transfers",
            ));
        }
        // Restrict completed/declined local bookkeeping, never prune unknowns.
        tx.execute("DELETE FROM auto_push_receipts WHERE transfer_id IN (SELECT transfer_id FROM auto_push_receipts WHERE state IN ('committed','aborted') ORDER BY changed_at DESC, transfer_id LIMIT -1 OFFSET 256)",[]).map_err(|_|unknown())?;
        if tx.execute("INSERT OR IGNORE INTO auto_push_receipts(transfer_id,peer_id,remote_root,remote_path,destination_key,immutable_json,state,changed_at)
            VALUES(?1,?2,?3,?4,?5,?6,'prepared',?7)",params![row.transfer_id.to_string(),row.peer_id.to_string(),row.remote_root,row.remote_path,row.remote_path.to_lowercase(),raw,now]).map_err(|_|unknown())?!=1 {return Err(conflict());}
        tx.commit().map_err(|_| unknown())
    }
    pub fn transition_auto_push(
        &self,
        row: &AutoPushReceipt,
        old: AutoPushState,
        new: AutoPushState,
    ) -> Result<(), DomainError> {
        if !matches!(
            (old, new),
            (
                AutoPushState::Prepared,
                AutoPushState::Staged | AutoPushState::Aborted
            ) | (AutoPushState::Staged, AutoPushState::Committing)
                | (AutoPushState::Committing, AutoPushState::Committed)
        ) {
            return Err(conflict());
        }
        row.validate()?;
        let raw = serde_json::to_string(row).map_err(|_| unknown())?;
        if self.lock()?.execute("UPDATE auto_push_receipts SET state=?1,changed_at=?2 WHERE transfer_id=?3 AND immutable_json=?4 AND state=?5 AND owner_stop_kind IS NULL",
            params![new.code(),chrono::Utc::now().timestamp(),row.transfer_id.to_string(),raw,old.code()]).map_err(|_|unknown())?!=1 {return Err(unknown());}
        Ok(())
    }
}
