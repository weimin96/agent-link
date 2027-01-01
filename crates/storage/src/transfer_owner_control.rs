//! Durable, owner-local stop intent for auto transfer journals. The underlying
//! transfer receipts and pinned source/version remain unchanged. Paused and
//! pending-stop rows use a legacy-blocking state so an older application also
//! refuses automatic replay instead of silently treating a pause as resumable.
use agentlink_domain::{DomainError, ErrorCode};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerTransferStopKind {
    Pause,
    Cancel,
}
impl OwnerTransferStopKind {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Cancel => "cancel",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerTransferStop {
    pub kind: OwnerTransferStopKind,
    pub confirmed_offset: u64,
    /// False if the stop was recorded locally but its controller/target
    /// receipt is still uncertain. Such a row is NEVER auto-resumed.
    pub confirmed: bool,
}
pub(crate) fn decode(
    kind: Option<String>,
    offset: Option<i64>,
    confirmed: i64,
) -> Result<Option<OwnerTransferStop>, DomainError> {
    match (kind.as_deref(), offset, confirmed) {
        (None, None, 0) => Ok(None),
        (Some(kind), Some(offset), confirmed @ (0 | 1)) if offset >= 0 => {
            let kind = match kind {
                "pause" => OwnerTransferStopKind::Pause,
                "cancel" => OwnerTransferStopKind::Cancel,
                _ => return Err(unknown()),
            };
            Ok(Some(OwnerTransferStop {
                kind,
                confirmed_offset: offset as u64,
                confirmed: confirmed == 1,
            }))
        }
        _ => Err(unknown()),
    }
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "private owner transfer control receipt unavailable",
    )
}
pub(crate) fn has_schema(conn: &Connection) -> Result<bool, DomainError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=13)",
        [],
        |r| r.get(0),
    )
    .map_err(|_| unknown())
}
pub(crate) fn migrate(conn: &Connection) -> Result<(), DomainError> {
    if !has_schema(conn)? {
        conn.execute_batch("BEGIN IMMEDIATE;
            ALTER TABLE auto_push_receipts ADD COLUMN owner_stop_kind TEXT CHECK(owner_stop_kind IS NULL OR owner_stop_kind IN ('pause','cancel'));
            ALTER TABLE auto_push_receipts ADD COLUMN owner_stop_offset INTEGER CHECK(owner_stop_offset IS NULL OR owner_stop_offset>=0);
            ALTER TABLE auto_push_receipts ADD COLUMN owner_stop_confirmed INTEGER NOT NULL DEFAULT 0 CHECK(owner_stop_confirmed IN (0,1));
            ALTER TABLE pull_receipts ADD COLUMN owner_stop_kind TEXT CHECK(owner_stop_kind IS NULL OR owner_stop_kind IN ('pause','cancel'));
            ALTER TABLE pull_receipts ADD COLUMN owner_stop_offset INTEGER CHECK(owner_stop_offset IS NULL OR owner_stop_offset>=0);
            ALTER TABLE pull_receipts ADD COLUMN owner_stop_confirmed INTEGER NOT NULL DEFAULT 0 CHECK(owner_stop_confirmed IN (0,1));
            INSERT INTO schema_migrations(version,applied_at) VALUES(13,datetime('now'));
            COMMIT;").map_err(|_| unknown())?;
    }
    Ok(())
}
