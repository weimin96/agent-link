//! Controller-local durable pull identity. No remote message may enumerate it.
use super::TargetStore;
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullReceipt {
    pub transfer_id: RequestId,
    pub peer_id: DeviceId,
    pub peer_key_sha256: String,
    pub remote_root: String,
    pub remote_path: String,
    pub local_destination: String,
    pub expected_size: u64,
    pub expected_sha256: String,
    pub expires_at_epoch: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalPullReceipt {
    #[serde(flatten)]
    pub receipt: PullReceipt,
    pub state: String,
}
fn unknown() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "private pull receipt unavailable")
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "pull receipt unavailable, completed or conflicts",
    )
}
fn valid_sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn valid_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
impl PullReceipt {
    fn validate(&self) -> Result<(), DomainError> {
        if !valid_sha(&self.peer_key_sha256)
            || !valid_sha(&self.expected_sha256)
            || !valid_text(&self.remote_root, 128)
            || !valid_text(&self.remote_path, 4096)
            || !valid_text(&self.local_destination, 4096)
            || !std::path::Path::new(&self.local_destination).is_absolute()
            || self.expected_size > i64::MAX as u64
            || self.expires_at_epoch <= 0
        {
            return Err(DomainError::invalid_argument("invalid pull receipt"));
        }
        Ok(())
    }
}

pub(crate) fn migrate(conn: &Connection) -> Result<(), DomainError> {
    let applied: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=4)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| unknown())?;
    if !applied {
        conn.execute_batch(
            "BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS pull_receipts(
          transfer_id TEXT PRIMARY KEY, immutable_json TEXT NOT NULL,
          expected_size INTEGER NOT NULL CHECK(expected_size>=0),
          state TEXT NOT NULL CHECK(state IN ('staged','committed','aborted','unknown'))
        );
        INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(4,datetime('now'));
        COMMIT;",
        )
        .map_err(|_| unknown())?;
    }
    Ok(())
}
impl TargetStore {
    pub fn register_pull_receipt(
        &self,
        receipt: &PullReceipt,
        max_reserved: u64,
    ) -> Result<(), DomainError> {
        receipt.validate()?;
        if receipt.expires_at_epoch <= chrono::Utc::now().timestamp()
            || receipt.expires_at_epoch > chrono::Utc::now().timestamp() + 24 * 60 * 60
        {
            return Err(conflict());
        }
        let raw = serde_json::to_string(receipt).map_err(|_| unknown())?;
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| unknown())?;
        let (count,bytes):(u64,u64)=tx.query_row("SELECT COUNT(*),COALESCE(SUM(expected_size),0) FROM pull_receipts WHERE state IN ('staged','unknown')",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|unknown())?;
        if count >= 256 || bytes.saturating_add(receipt.expected_size) > max_reserved {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "retained pull quota exceeded; inspect or discard old pulls",
            ));
        }
        let n=tx.execute("INSERT OR IGNORE INTO pull_receipts(transfer_id,immutable_json,expected_size,state) VALUES(?1,?2,?3,'staged')",params![receipt.transfer_id.to_string(),raw,receipt.expected_size as i64]).map_err(|_|unknown())?;
        if n != 1 {
            return Err(conflict());
        }
        tx.commit().map_err(|_| unknown())
    }
    pub fn local_pull_receipt(&self, id: RequestId) -> Result<Option<PullReceipt>, DomainError> {
        let raw: Option<String> = self
            .lock()?
            .query_row(
                "SELECT immutable_json FROM pull_receipts WHERE transfer_id=?1 AND state='staged'",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| unknown())?;
        raw.map(|raw| {
            let r: PullReceipt = serde_json::from_str(&raw).map_err(|_| unknown())?;
            r.validate()?;
            if r.transfer_id != id {
                return Err(unknown());
            }
            Ok(r)
        })
        .transpose()
    }
    pub fn local_pull_receipts(&self) -> Result<Vec<LocalPullReceipt>, DomainError> {
        let lock = self.lock()?;
        let mut q=lock.prepare("SELECT immutable_json,state FROM pull_receipts WHERE state IN ('staged','unknown') ORDER BY transfer_id LIMIT 256").map_err(|_|unknown())?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|_| unknown())?;
        let mut out = Vec::new();
        for row in rows {
            let (raw, state) = row.map_err(|_| unknown())?;
            let receipt: PullReceipt = serde_json::from_str(&raw).map_err(|_| unknown())?;
            receipt.validate()?;
            out.push(LocalPullReceipt { receipt, state });
        }
        Ok(out)
    }
    pub fn discard_pull_receipt(&self, receipt: &LocalPullReceipt) -> Result<(), DomainError> {
        receipt.receipt.validate()?;
        let raw = serde_json::to_string(&receipt.receipt).map_err(|_| unknown())?;
        if !matches!(receipt.state.as_str(),"staged"|"unknown")||
            self.lock()?.execute("UPDATE pull_receipts SET state='aborted' WHERE transfer_id=?1 AND immutable_json=?2 AND state=?3",params![receipt.receipt.transfer_id.to_string(),raw,receipt.state]).map_err(|_|unknown())?!=1{
            return Err(conflict());
        }
        Ok(())
    }
    pub fn finish_pull_receipt(
        &self,
        receipt: &PullReceipt,
        committed: bool,
    ) -> Result<(), DomainError> {
        self.set_pull_state(receipt, if committed { "committed" } else { "aborted" })
    }
    pub fn mark_pull_unknown(&self, receipt: &PullReceipt) -> Result<(), DomainError> {
        self.set_pull_state(receipt, "unknown")
    }
    fn set_pull_state(&self, receipt: &PullReceipt, state: &str) -> Result<(), DomainError> {
        receipt.validate()?;
        let raw = serde_json::to_string(receipt).map_err(|_| unknown())?;
        if self.lock()?.execute("UPDATE pull_receipts SET state=?1 WHERE transfer_id=?2 AND immutable_json=?3 AND state='staged'",params![state,receipt.transfer_id.to_string(),raw]).map_err(|_|unknown())? !=1 {
            return Err(conflict());
        }
        Ok(())
    }
}
