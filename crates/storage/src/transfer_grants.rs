//! Private target-owned binding for resumable writes. Shared project metadata
//! is not proof of authorization. A previous binding is only evidence for a
//! fresh local approval; callers must never expose it as a granted capability.
use super::{TargetStore, TaskBinding};
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId, SessionId};
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferGrantState {
    Staged,
    Suspended,
    Committed,
    Aborted,
    Unknown,
}
impl TransferGrantState {
    fn code(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Suspended => "suspended",
            Self::Committed => "committed",
            Self::Aborted => "aborted",
            Self::Unknown => "unknown",
        }
    }
    fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "staged" => Ok(Self::Staged),
            "suspended" => Ok(Self::Suspended),
            "committed" => Ok(Self::Committed),
            "aborted" => Ok(Self::Aborted),
            "unknown" => Ok(Self::Unknown),
            _ => Err(unavailable()),
        }
    }
    fn resumable(self) -> bool {
        matches!(self, Self::Staged | Self::Suspended)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferGrant {
    pub transfer_id: RequestId,
    pub peer_id: DeviceId,
    pub binding: TaskBinding,
    pub root_sha256: String,
    pub root_id: String,
    pub relative_path: String,
    pub expected_size: u64,
    pub expected_sha256: String,
    pub existing_sha256: Option<String>,
    pub state: TransferGrantState,
    pub revision: i64,
    pub expires_at_epoch: i64,
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "private transfer binding unavailable",
    )
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "transfer binding or state conflict",
    )
}
fn valid_sha(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
impl TransferGrant {
    fn validate(&self) -> Result<(), DomainError> {
        self.binding.validate()?;
        if !valid_sha(&self.root_sha256)
            || !valid_sha(&self.expected_sha256)
            || self.existing_sha256.as_ref().is_some_and(|s| !valid_sha(s))
            || self.root_id.is_empty()
            || self.root_id.len() > 128
            || self.root_id.chars().any(char::is_control)
            || self.relative_path.is_empty()
            || self.relative_path.len() > 4096
            || self.relative_path.chars().any(char::is_control)
            || self.expected_size > i64::MAX as u64
            || self.revision < 1
            || self.expires_at_epoch <= 0
        {
            return Err(DomainError::invalid_argument(
                "invalid private transfer binding",
            ));
        }
        Ok(())
    }
}
pub(crate) fn migrate(conn: &Connection) -> Result<(), DomainError> {
    let applied: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=3)",
            [],
            |row| row.get(0),
        )
        .map_err(|_| unavailable())?;
    if !applied {
        conn.execute_batch("BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS transfer_grants(
          transfer_id TEXT PRIMARY KEY, peer_id TEXT NOT NULL,
          peer_key_sha256 TEXT NOT NULL CHECK(length(peer_key_sha256)=64),
          grant_epoch TEXT NOT NULL, root_sha256 TEXT NOT NULL CHECK(length(root_sha256)=64),
          root_id TEXT NOT NULL, relative_path TEXT NOT NULL, expected_size INTEGER NOT NULL CHECK(expected_size>=0),
          expected_sha256 TEXT NOT NULL CHECK(length(expected_sha256)=64), existing_sha256 TEXT,
          state TEXT NOT NULL CHECK(state IN ('staged','suspended','committed','aborted','unknown')),
          revision INTEGER NOT NULL CHECK(revision>0),
          expires_at_epoch INTEGER NOT NULL CHECK(expires_at_epoch>0)
        );
        CREATE INDEX IF NOT EXISTS idx_transfer_grants_root_state ON transfer_grants(root_sha256,state,expires_at_epoch);
        INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(3,datetime('now'));
        COMMIT;").map_err(|_|unavailable())?;
    }
    Ok(())
}
impl TargetStore {
    pub fn register_transfer_grant(&self, grant: &TransferGrant) -> Result<(), DomainError> {
        grant.validate()?;
        if grant.state != TransferGrantState::Staged
            || grant.revision != 1
            || grant.expires_at_epoch <= chrono::Utc::now().timestamp()
            || grant.expires_at_epoch > chrono::Utc::now().timestamp() + 24 * 60 * 60
        {
            return Err(conflict());
        }
        // Never replace an old immutable identity or destination binding.
        let result=self.lock()?.execute("INSERT OR IGNORE INTO transfer_grants(transfer_id,peer_id,peer_key_sha256,grant_epoch,root_sha256,root_id,relative_path,expected_size,expected_sha256,existing_sha256,state,revision,expires_at_epoch) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'staged',1,?11)",params![grant.transfer_id.to_string(),grant.peer_id.to_string(),grant.binding.peer_key_sha256,grant.binding.grant_epoch.to_string(),grant.root_sha256,grant.root_id,grant.relative_path,grant.expected_size as i64,grant.expected_sha256,grant.existing_sha256,grant.expires_at_epoch]).map_err(|_|unavailable())?;
        if result != 1 {
            return Err(conflict());
        }
        Ok(())
    }
    /// Exact target-internal lookup, only historical authenticated grant.
    /// This does not grant access, and never returns a different peer's metadata.
    /// A same-session restart is permitted only for an explicitly suspended,
    /// durably recorded checkpoint. A still-staged/uncertain same-session
    /// operation must never be adopted or replayed concurrently.
    pub fn lookup_resume_grant(
        &self,
        id: RequestId,
        peer: DeviceId,
        binding: &TaskBinding,
        root_sha256: &str,
    ) -> Result<Option<TransferGrant>, DomainError> {
        binding.validate()?;
        if !valid_sha(root_sha256) {
            return Err(DomainError::invalid_argument(
                "invalid transfer root binding",
            ));
        }
        let guard = self.lock()?;
        let raw=guard.query_row("SELECT grant_epoch,root_id,relative_path,expected_size,expected_sha256,existing_sha256,state,revision,expires_at_epoch FROM transfer_grants WHERE transfer_id=?1 AND peer_id=?2 AND peer_key_sha256=?3 AND root_sha256=?4 AND (grant_epoch<>?5 OR state='suspended') AND state IN ('staged','suspended') AND expires_at_epoch>?6",params![id.to_string(),peer.to_string(),binding.peer_key_sha256,root_sha256,binding.grant_epoch.to_string(),chrono::Utc::now().timestamp()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<String>>(5)?,r.get::<_,String>(6)?,r.get::<_,i64>(7)?,r.get::<_,i64>(8)?))).optional().map_err(|_|unavailable())?;
        let Some((
            epoch,
            root_id,
            relative_path,
            size,
            expected_sha256,
            existing_sha256,
            state,
            revision,
            expires_at_epoch,
        )) = raw
        else {
            return Ok(None);
        };
        let grant = TransferGrant {
            transfer_id: id,
            peer_id: peer,
            binding: TaskBinding {
                peer_key_sha256: binding.peer_key_sha256.clone(),
                grant_epoch: SessionId::parse(&epoch).map_err(|_| unavailable())?,
            },
            root_sha256: root_sha256.to_owned(),
            root_id,
            relative_path,
            expected_size: u64::try_from(size).map_err(|_| unavailable())?,
            expected_sha256,
            existing_sha256,
            state: TransferGrantState::parse(&state)?,
            revision,
            expires_at_epoch,
        };
        grant.validate().map_err(|_| unavailable())?;
        Ok(Some(grant))
    }
    /// Local owner administration only. Never expose this listing over the relay.
    pub fn local_transfer_grants(
        &self,
        root_sha256: &str,
    ) -> Result<Vec<TransferGrant>, DomainError> {
        if !valid_sha(root_sha256) {
            return Err(DomainError::invalid_argument(
                "invalid transfer root binding",
            ));
        }
        let guard = self.lock()?;
        let exists:bool=guard.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='transfer_grants')",[],|r|r.get(0)).map_err(|_|unavailable())?;
        if !exists {
            return Ok(Vec::new());
        }
        let mut stmt=guard.prepare("SELECT transfer_id,peer_id,peer_key_sha256,grant_epoch,root_id,relative_path,expected_size,expected_sha256,existing_sha256,state,revision,expires_at_epoch FROM transfer_grants WHERE root_sha256=?1 AND state IN ('staged','suspended') ORDER BY expires_at_epoch LIMIT 256").map_err(|_|unavailable())?;
        let mut rows = stmt.query([root_sha256]).map_err(|_| unavailable())?;
        let mut records = Vec::new();
        while let Some(r) = rows.next().map_err(|_| unavailable())? {
            let record = decode_local(r, root_sha256)?;
            records.push(record);
        }
        Ok(records)
    }
    /// Local owner exact lookup. No remote caller is authorized by this API.
    pub fn local_transfer_grant(
        &self,
        id: RequestId,
        root_sha256: &str,
    ) -> Result<Option<TransferGrant>, DomainError> {
        if !valid_sha(root_sha256) {
            return Err(DomainError::invalid_argument(
                "invalid transfer root binding",
            ));
        }
        let guard = self.lock()?;
        let mut stmt=guard.prepare("SELECT transfer_id,peer_id,peer_key_sha256,grant_epoch,root_id,relative_path,expected_size,expected_sha256,existing_sha256,state,revision,expires_at_epoch FROM transfer_grants WHERE transfer_id=?1 AND root_sha256=?2 AND state IN ('staged','suspended')").map_err(|_|unavailable())?;
        let mut rows = stmt
            .query(params![id.to_string(), root_sha256])
            .map_err(|_| unavailable())?;
        rows.next()
            .map_err(|_| unavailable())?
            .map(|row| decode_local(row, root_sha256))
            .transpose()
    }

    /// Call only after fresh target-local approval. CAS on old grant and revision.
    pub fn adopt_transfer_grant(
        &self,
        previous: &TransferGrant,
        fresh: &TaskBinding,
    ) -> Result<TransferGrant, DomainError> {
        previous.validate()?;
        fresh.validate()?;
        if !previous.state.resumable()
            || previous.binding.peer_key_sha256 != fresh.peer_key_sha256
            || (previous.binding.grant_epoch == fresh.grant_epoch
                && previous.state != TransferGrantState::Suspended)
            || previous.expires_at_epoch <= chrono::Utc::now().timestamp()
        {
            return Err(conflict());
        }
        let next = previous.revision.checked_add(1).ok_or_else(conflict)?;
        let guard = self.lock()?;
        let changed=guard.execute("UPDATE transfer_grants SET grant_epoch=?1,state='staged',revision=?2 WHERE transfer_id=?3 AND peer_id=?4 AND peer_key_sha256=?5 AND grant_epoch=?6 AND root_sha256=?7 AND revision=?8 AND state=?9 AND root_id=?10 AND relative_path=?11 AND expected_size=?12 AND expected_sha256=?13 AND existing_sha256 IS ?14 AND expires_at_epoch=?15 AND expires_at_epoch>?16",params![fresh.grant_epoch.to_string(),next,previous.transfer_id.to_string(),previous.peer_id.to_string(),previous.binding.peer_key_sha256,previous.binding.grant_epoch.to_string(),previous.root_sha256,previous.revision,previous.state.code(),previous.root_id,previous.relative_path,previous.expected_size as i64,previous.expected_sha256,previous.existing_sha256,previous.expires_at_epoch,chrono::Utc::now().timestamp()]).map_err(|_|unavailable())?;
        if changed != 1 {
            return Err(conflict());
        }
        Ok(TransferGrant {
            binding: fresh.clone(),
            state: TransferGrantState::Staged,
            revision: next,
            ..previous.clone()
        })
    }
    pub fn transition_transfer_grant(
        &self,
        previous: &TransferGrant,
        state: TransferGrantState,
    ) -> Result<TransferGrant, DomainError> {
        previous.validate()?;
        if !previous.state.resumable()
            || state == TransferGrantState::Staged
            || (state == TransferGrantState::Committed
                && previous.state != TransferGrantState::Staged)
        {
            return Err(conflict());
        }
        let next = previous.revision.checked_add(1).ok_or_else(conflict)?;
        let changed=self.lock()?.execute("UPDATE transfer_grants SET state=?1,revision=?2 WHERE transfer_id=?3 AND peer_id=?4 AND peer_key_sha256=?5 AND grant_epoch=?6 AND root_sha256=?7 AND revision=?8 AND state=?9 AND root_id=?10 AND relative_path=?11 AND expected_size=?12 AND expected_sha256=?13 AND existing_sha256 IS ?14 AND expires_at_epoch=?15",params![state.code(),next,previous.transfer_id.to_string(),previous.peer_id.to_string(),previous.binding.peer_key_sha256,previous.binding.grant_epoch.to_string(),previous.root_sha256,previous.revision,previous.state.code(),previous.root_id,previous.relative_path,previous.expected_size as i64,previous.expected_sha256,previous.existing_sha256,previous.expires_at_epoch]).map_err(|_|unavailable())?;
        if changed != 1 {
            return Err(conflict());
        }
        Ok(TransferGrant {
            state,
            revision: next,
            ..previous.clone()
        })
    }
}

fn decode_local(r: &rusqlite::Row<'_>, root_sha256: &str) -> Result<TransferGrant, DomainError> {
    let text = |i| r.get::<_, String>(i).map_err(|_| unavailable());
    let grant = TransferGrant {
        transfer_id: RequestId::parse(&text(0)?).map_err(|_| unavailable())?,
        peer_id: DeviceId::parse(&text(1)?).map_err(|_| unavailable())?,
        binding: TaskBinding {
            peer_key_sha256: text(2)?,
            grant_epoch: SessionId::parse(&text(3)?).map_err(|_| unavailable())?,
        },
        root_sha256: root_sha256.to_owned(),
        root_id: text(4)?,
        relative_path: text(5)?,
        expected_size: u64::try_from(r.get::<_, i64>(6).map_err(|_| unavailable())?)
            .map_err(|_| unavailable())?,
        expected_sha256: text(7)?,
        existing_sha256: r.get(8).map_err(|_| unavailable())?,
        state: TransferGrantState::parse(&text(9)?)?,
        revision: r.get(10).map_err(|_| unavailable())?,
        expires_at_epoch: r.get(11).map_err(|_| unavailable())?,
    };
    grant.validate().map_err(|_| unavailable())?;
    Ok(grant)
}
