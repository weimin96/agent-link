use super::{conflict, invalid, unavailable, State};
use agentlink_domain::{DomainError, RequestId, SessionId};
use agentlink_files::{private_staging, FileScope};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::path::Path;
const DB: &str = "collection.sqlite";
const VERSION: i64 = 1;
const APP_ID: i64 = 0x44424331;
fn configure(db: &Connection) -> Result<(), DomainError> {
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY;",
    )
    .map_err(|_| unavailable())
}
fn scope(dir: &Path) -> Result<(FileScope, private_staging::PrivateDirectory), DomainError> {
    let guard = private_staging::verify_dir(dir)?;
    let scope = FileScope::new("LOCAL_COLLECTION", dir, None)?;
    Ok((scope, guard))
}

pub(super) struct PrivateJournal {
    db: Connection,
    _root: private_staging::PrivateDirectory,
}
impl std::ops::Deref for PrivateJournal {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.db
    }
}
impl std::ops::DerefMut for PrivateJournal {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.db
    }
}

pub(super) fn create(dir: &Path, id: RequestId) -> Result<PrivateJournal, DomainError> {
    let (s, guard) = scope(dir)?;
    drop(private_staging::create_file(&dir.join(DB))?);
    let db = Connection::open_with_flags(
        dir.join(DB),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| unavailable())?;
    configure(&db)?;
    db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA application_id=1145193265; PRAGMA user_version=1;
        CREATE TABLE collection(single INTEGER PRIMARY KEY CHECK(single=1),id TEXT NOT NULL,key TEXT NOT NULL,session TEXT,ready INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE pages(n INTEGER PRIMARY KEY CHECK(n BETWEEN 1 AND 1024),manifest TEXT NOT NULL,members INTEGER NOT NULL CHECK(members BETWEEN 1 AND 128),bytes INTEGER NOT NULL CHECK(bytes BETWEEN 0 AND 4194304),
        state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','unconfirmed','delivered')),sha TEXT);
        CREATE INDEX page_state ON pages(state,n);").map_err(|_|unavailable())?;
    db.execute(
        "INSERT INTO collection(single,id,key) VALUES(1,?,?)",
        params![id.to_string(), s.local_baseline_scope_key()?],
    )
    .map_err(|_| unavailable())?;
    Ok(PrivateJournal { db, _root: guard })
}
pub(super) fn open(dir: &Path, write: bool) -> Result<PrivateJournal, DomainError> {
    let (scope, guard) = scope(dir)?;
    let (path, file) = scope.open_read(DB)?;
    private_staging::verify_file(&file)?;
    // SQLite may open existing transaction artifacts during recovery.
    for name in [
        "collection.sqlite-journal",
        "collection.sqlite-wal",
        "collection.sqlite-shm",
    ] {
        match std::fs::symlink_metadata(dir.join(name)) {
            Ok(_) => private_staging::verify_file(&scope.open_read(name)?.1)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(unavailable()),
        }
    }
    if file.metadata().map_err(|_| unavailable())?.len() > 8 * 1024 * 1024 {
        return Err(invalid());
    }
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(|_| unavailable())?;
    configure(&db)?;
    for (pragma, expected) in [("application_id", APP_ID), ("user_version", VERSION)] {
        if db
            .pragma_query_value(None, pragma, |r| r.get::<_, i64>(0))
            .map_err(|_| unavailable())?
            != expected
        {
            return Err(invalid());
        }
    }
    let (key, id): (String, String) = db
        .query_row(
            "SELECT key,id FROM collection WHERE single=1 AND ready=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| invalid())?;
    if key != scope.local_baseline_scope_key()? || RequestId::parse(&id).is_err() {
        return Err(invalid());
    }
    Ok(PrivateJournal { db, _root: guard })
}
pub(super) fn summary(db: &Connection) -> Result<Value, DomainError> {
    db.query_row("SELECT id,session,COUNT(n),COALESCE(SUM(members),0),COALESCE(SUM(bytes),0),COALESCE(SUM(state='pending'),0),COALESCE(SUM(state='unconfirmed'),0),COALESCE(SUM(state='delivered'),0) FROM collection LEFT JOIN pages ON 1=1 WHERE single=1 GROUP BY id,session",[],|r|Ok(json!({
      "collection_id":r.get::<_,String>(0)?,"session_id":r.get::<_,Option<String>>(1)?,"pages":r.get::<_,i64>(2)?,"members":r.get::<_,i64>(3)?,"content_bytes":r.get::<_,i64>(4)?,"pending":r.get::<_,i64>(5)?,"unconfirmed":r.get::<_,i64>(6)?,"delivered":r.get::<_,i64>(7)?
    }))).map_err(|_|unavailable())
}
pub(super) fn status(
    dir: &Path,
    after: u32,
    limit: u16,
    state: Option<State>,
) -> Result<Value, DomainError> {
    let mut db = open(dir, false)?;
    let tx = db.transaction().map_err(|_| unavailable())?;
    let mut stmt=tx.prepare("SELECT n,state,members,bytes,manifest,sha FROM pages WHERE n>?1 AND (?2 IS NULL OR state=?2) ORDER BY n LIMIT ?3").map_err(|_|unavailable())?;
    let mut rows=stmt.query_map(params![after,state.map(State::label),u32::from(limit)+1],|r|Ok(json!({"page":r.get::<_,u32>(0)?,"state":r.get::<_,String>(1)?,"members":r.get::<_,u32>(2)?,"bytes":r.get::<_,u64>(3)?,"manifest_sha256":r.get::<_,String>(4)?,"package_sha256":r.get::<_,Option<String>>(5)?}))).map_err(|_|unavailable())?.collect::<Result<Vec<_>,_>>().map_err(|_|unavailable())?;
    let more = rows.len() > usize::from(limit);
    rows.truncate(usize::from(limit));
    let after = if more {
        rows.last().and_then(|r| r["page"].as_u64())
    } else {
        None
    };
    Ok(
        json!({"summary":summary(&tx)?,"pages":rows,"next_after":after,"member_import_verified":false}),
    )
}
type Page = (RequestId, u32, String, u32);
fn check(db: &Connection, s: SessionId) -> Result<(), DomainError> {
    let valid:bool=db.query_row("SELECT (session IS NULL OR session=?1) AND NOT EXISTS(SELECT 1 FROM pages WHERE state='unconfirmed') FROM collection WHERE single=1",[s.to_string()],|r|r.get(0)).map_err(|_|unavailable())?;
    if valid {
        Ok(())
    } else {
        Err(conflict())
    }
}
pub(super) fn next(db: &Connection, session: SessionId) -> Result<Option<Page>, DomainError> {
    check(db, session)?;
    let row:Option<(String,u32,String,u32)>=db.query_row("SELECT id,n,manifest,members FROM pages,collection WHERE single=1 AND state='pending' ORDER BY n LIMIT 1",[],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|_|unavailable())?;
    row.map(|(id, n, m, c)| Ok((RequestId::parse(&id)?, n, m, c)))
        .transpose()
}
pub(super) fn claim(db: &mut Connection, s: SessionId, page: u32) -> Result<(), DomainError> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| conflict())?;
    check(&tx, s)?;
    tx.execute(
        "UPDATE collection SET session=? WHERE single=1",
        [s.to_string()],
    )
    .map_err(|_| unavailable())?;
    if tx.execute("UPDATE pages SET state='unconfirmed' WHERE n=? AND state='pending' AND n=(SELECT min(n) FROM pages WHERE state='pending')",[page]).map_err(|_|unavailable())?!=1{return Err(conflict())}
    tx.commit().map_err(|_| unavailable())
}
pub(super) fn complete(
    dir: &Path,
    id: RequestId,
    page: u32,
    s: SessionId,
    digest: &str,
) -> Result<(), DomainError> {
    let db = open(dir, true)?;
    if db.execute("UPDATE pages SET state='delivered',sha=?1 WHERE n=?2 AND state='unconfirmed' AND EXISTS(SELECT 1 FROM collection WHERE single=1 AND session=?3 AND id=?4)",params![digest,page,s.to_string(),id.to_string()]).map_err(|_|unavailable())?!=1{return Err(conflict())}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_owners_cannot_claim_the_same_page_and_receipts_bind_both_ids(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let work = tempfile::tempdir()?;
        let src = work.path().join("source");
        std::fs::create_dir(&src)?;
        std::fs::write(src.join("a.txt"), b"a")?;
        let manifest = work.path().join("selection.json");
        std::fs::write(&manifest, br#"["a.txt"]"#)?;
        let result = super::super::prepare::build(&src, &manifest, work.path())?;
        let queue = Path::new(result["queue"].as_str().ok_or_else(invalid)?);
        let mut a = open(queue, true)?;
        let mut b = open(queue, true)?;
        let s = SessionId::new();
        let (id, page, _, _) = next(&a, s)?.ok_or_else(invalid)?;
        assert_eq!(next(&b, s)?.ok_or_else(invalid)?.1, page);
        claim(&mut a, s, page)?;
        assert!(claim(&mut b, s, page).is_err());
        assert!(next(&b, s).is_err());
        assert!(complete(queue, RequestId::new(), page, s, "not-a-receipt").is_err());
        assert!(complete(queue, id, page, SessionId::new(), "not-a-receipt").is_err());
        assert_eq!(summary(&b)?["unconfirmed"], 1);
        complete(queue, id, page, s, &"0".repeat(64))?;
        assert!(next(&a, s)?.is_none());
        assert!(next(&b, SessionId::new()).is_err());
        assert_eq!(summary(&b)?["delivered"], 1);
        Ok(())
    }
}
