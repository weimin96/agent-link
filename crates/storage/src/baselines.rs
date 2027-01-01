//! Owner-local environment evidence. No network data is interpreted or executed here.
use crate::{execution_lease, TargetStore};
use devbridge_domain::{DomainError, ErrorCode, RequestId};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{fs, path::Path};

pub const MAX_RECORDS: usize = 64;
pub const MAX_BYTES: usize = 65536;
fn refused() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "baseline directory must be owner-private",
    )
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "environment history storage unavailable",
    )
}
fn db(root: &Path) -> Result<(Connection, execution_lease::ExecutionLease), DomainError> {
    let meta = fs::symlink_metadata(root).map_err(|_| refused())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(refused());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(refused());
        }
    }
    #[cfg(windows)]
    crate::verify_private_directory(root)?;
    #[cfg(not(any(unix, windows)))]
    return Err(refused());
    let (path, lease) = execution_lease::acquire(&root.join("environment-baselines-v1.sqlite"))?;
    let conn = Connection::open(path).map_err(|_| unavailable())?;
    conn.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS snapshots_v1(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, body BLOB NOT NULL CHECK(length(body)<=65536));").map_err(|_|unavailable())?;
    Ok((conn, lease))
}
pub fn append(root: &Path, id: RequestId, bytes: &[u8]) -> Result<(), DomainError> {
    if bytes.len() > MAX_BYTES {
        return Err(DomainError::invalid_argument("baseline too large"));
    }
    let (mut conn, _lease) = db(root)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| unavailable())?;
    tx.execute(
        "INSERT INTO snapshots_v1(id,body)VALUES(?1,?2)",
        params![id.to_string(), bytes],
    )
    .map_err(|_| unavailable())?;
    // The newest 64 user-requested snapshots are retained across process restarts.
    tx.execute("DELETE FROM snapshots_v1 WHERE seq <= (SELECT seq FROM snapshots_v1 ORDER BY seq DESC LIMIT 1 OFFSET ?1)",[MAX_RECORDS as i64]).map_err(|_|unavailable())?;
    tx.commit().map_err(|_| unavailable())
}
pub fn read(root: &Path, id: RequestId) -> Result<Vec<u8>, DomainError> {
    let (conn, _lease) = db(root)?;
    conn.query_row(
        "SELECT body FROM snapshots_v1 WHERE id=?1 AND length(body)<=?2",
        params![id.to_string(), MAX_BYTES as i64],
        |r| r.get(0),
    )
    .optional()
    .map_err(|_| unavailable())?
    .ok_or_else(|| DomainError::invalid_argument("baseline not found or unreadable"))
}
pub fn list(root: &Path) -> Result<Vec<(RequestId, Vec<u8>)>, DomainError> {
    let (conn, _lease) = db(root)?;
    let mut stmt=conn.prepare("SELECT id,CASE WHEN length(body)<=?1 THEN body ELSE NULL END FROM snapshots_v1 ORDER BY seq DESC LIMIT ?2").map_err(|_|unavailable())?;
    let rows = stmt
        .query_map(params![MAX_BYTES as i64, MAX_RECORDS as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })
        .map_err(|_| unavailable())?;
    let mut out = Vec::new();
    for row in rows {
        let (id, b) = row.map_err(|_| unavailable())?;
        out.push((RequestId::parse(&id)?, b));
    }
    Ok(out)
}
impl TargetStore {
    /// Mint opaque, controller-key-specific aliases only in a protected, target-owned
    /// execution database. Neither filesystem identity nor its local digest is shared.
    pub fn baseline_project_alias(
        &self,
        peer_key: &str,
        local_key: &str,
    ) -> Result<RequestId, DomainError> {
        if self._execution_lease.is_none()
            || [peer_key, local_key]
                .iter()
                .any(|k| k.len() != 64 || !k.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(refused());
        }
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| unavailable())?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS baseline_project_alias_v1(peer_key TEXT NOT NULL, local_key TEXT NOT NULL, alias TEXT UNIQUE NOT NULL, PRIMARY KEY(peer_key,local_key));").map_err(|_|unavailable())?;
        let existing = tx
            .query_row(
                "SELECT alias FROM baseline_project_alias_v1 WHERE peer_key=?1 AND local_key=?2",
                params![peer_key, local_key],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|_| unavailable())?;
        let id = if let Some(id) = existing {
            RequestId::parse(&id)?
        } else {
            let id = RequestId::new();
            if tx.execute("INSERT INTO baseline_project_alias_v1(peer_key,local_key,alias) SELECT ?1,?2,?3 WHERE (SELECT COUNT(*) FROM baseline_project_alias_v1)<1024",params![peer_key,local_key,id.to_string()]).map_err(|_|unavailable())?!=1{return Err(DomainError::new(ErrorCode::RateLimited,"target project baseline key capacity reached"));}
            id
        };
        tx.commit().map_err(|_| unavailable())?;
        Ok(id)
    }
}

/// Owner-local short-lived support previews. These are not remote grants.
/// Cache size and TTL bound retained metadata; SQLite deletion is not a
/// physical-media erasure guarantee.
pub const MAX_SUPPORT_BYTES: usize = 96 * 1024;
fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn support_db(root: &Path) -> Result<(Connection, execution_lease::ExecutionLease), DomainError> {
    let (conn, lease) = db(root)?;
    conn.execute_batch("PRAGMA secure_delete=ON; CREATE TABLE IF NOT EXISTS support_previews_v1(
         seq INTEGER PRIMARY KEY AUTOINCREMENT, digest TEXT UNIQUE NOT NULL, expires_epoch INTEGER NOT NULL, body BLOB NOT NULL CHECK(length(body)<=98304));").map_err(|_|unavailable())?;
    Ok((conn, lease))
}
pub fn cache_support_preview(
    root: &Path,
    digest: &str,
    expires_epoch: i64,
    body: &[u8],
) -> Result<(), DomainError> {
    let now = chrono::Utc::now().timestamp();
    if !valid_digest(digest)
        || body.len() > MAX_SUPPORT_BYTES
        || expires_epoch <= now
        || expires_epoch > now + 1800
    {
        return Err(DomainError::invalid_argument(
            "invalid support preview limit or digest",
        ));
    }
    let (mut conn, _lease) = support_db(root)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| unavailable())?;
    tx.execute(
        "DELETE FROM support_previews_v1 WHERE expires_epoch<=?1",
        [now],
    )
    .map_err(|_| unavailable())?;
    tx.execute(
        "INSERT OR IGNORE INTO support_previews_v1(digest,expires_epoch,body)VALUES(?1,?2,?3)",
        params![digest, expires_epoch, body],
    )
    .map_err(|_| unavailable())?;
    // Identical digest is never silently replaced with a different preview.
    let matches: bool = tx
        .query_row(
            "SELECT expires_epoch=?1 AND body=?2 FROM support_previews_v1 WHERE digest=?3",
            params![expires_epoch, body, digest],
            |r| r.get(0),
        )
        .map_err(|_| unavailable())?;
    if !matches {
        return Err(DomainError::new(
            ErrorCode::RequestConflict,
            "support preview digest conflict",
        ));
    }
    tx.execute("DELETE FROM support_previews_v1 WHERE seq<=(SELECT seq FROM support_previews_v1 ORDER BY seq DESC LIMIT 1 OFFSET 4)",[]).map_err(|_|unavailable())?;
    tx.commit().map_err(|_| unavailable())
}
pub fn read_support_preview(root: &Path, digest: &str) -> Result<Vec<u8>, DomainError> {
    if !valid_digest(digest) {
        return Err(DomainError::invalid_argument(
            "invalid support preview digest",
        ));
    }
    let (conn, _lease) = support_db(root)?;
    let now = chrono::Utc::now().timestamp();
    conn.execute(
        "DELETE FROM support_previews_v1 WHERE expires_epoch<=?1",
        [now],
    )
    .map_err(|_| unavailable())?;
    conn.query_row("SELECT body FROM support_previews_v1 WHERE digest=?1 AND expires_epoch>?2 AND length(body)<=?3",params![digest,now,MAX_SUPPORT_BYTES as i64],|r|r.get(0)).optional().map_err(|_|unavailable())?.ok_or_else(||DomainError::invalid_argument("support preview not found or expired"))
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn support_cache_bound_digest_and_expiry() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir()?;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))?;
        let now = chrono::Utc::now().timestamp();
        let digest = |i: u8| format!("{i:02x}").repeat(32);
        for i in 0..5 {
            cache_support_preview(root.path(), &digest(i), now + 100, &[i])?;
        }
        assert!(read_support_preview(root.path(), &digest(0)).is_err());
        assert_eq!(read_support_preview(root.path(), &digest(4))?, vec![4]);
        assert!(cache_support_preview(root.path(), &digest(4), now + 100, &[9]).is_err());
        assert!(cache_support_preview(root.path(), &digest(9), now - 1, &[9]).is_err());
        let (conn, lease) = support_db(root.path())?;
        conn.execute(
            "UPDATE support_previews_v1 SET expires_epoch=?1 WHERE digest=?2",
            params![now - 1, digest(4)],
        )?;
        drop(conn);
        drop(lease);
        assert!(read_support_preview(root.path(), &digest(4)).is_err());
        Ok(())
    }
}
