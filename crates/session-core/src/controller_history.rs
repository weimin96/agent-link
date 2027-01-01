//! Bounded, private controller receipt/event journal. Never stores raw code,
//! task/terminal output, credentials, invites, or a remote authorization grant.
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId, SessionId, TaskId, TaskState};
use agentlink_protocol::ChangeStatusResponse;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
const EVENT_LIMIT: i64 = 2_000;
const RECEIPT_LIMIT: i64 = 1_000;
const PAGE_LIMIT: i64 = 200;
const MAX_PAYLOAD: usize = 16 * 1024;
fn error() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "local controller history unavailable",
    )
}
fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryPayload {
    Session {
        state: String,
        transport: String,
    },
    Task {
        task_id: TaskId,
        request_id: Option<RequestId>,
        #[serde(default)]
        original_session_id: Option<SessionId>,
        action_name: String,
        state: TaskState,
        exit_code: Option<i32>,
        history_read_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<agentlink_protocol::TaskExecutionEvidence>,
    },
    Change {
        status: ChangeStatusResponse,
    },
    Transfer {
        id: RequestId,
        transfer_id: Option<RequestId>,
        direction: String,
        relative_path: String,
        state: String,
        transferred_bytes: u64,
        total_bytes: Option<u64>,
        error: Option<String>,
    },
}
impl HistoryPayload {
    fn key(&self) -> (&'static str, String) {
        match self {
            Self::Session { .. } => ("session", "session".into()),
            Self::Task { task_id, .. } => ("task", task_id.to_string()),
            Self::Change { status } => ("change", status.change_id.to_string()),
            Self::Transfer { id, .. } => ("transfer", id.to_string()),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub seq: i64,
    pub at_ms: i64,
    pub session_id: SessionId,
    pub device_id: DeviceId,
    pub payload: HistoryPayload,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistoryView {
    pub events: Vec<HistoryRecord>,
    pub receipts: Vec<HistoryRecord>,
    #[serde(default)]
    pub pending_actions: Vec<PendingActionReceipt>,
}
/// A controller-side receipt; it conveys no remote authorization.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingActionReceipt {
    pub session_id: SessionId,
    pub device_id: DeviceId,
    pub request_id: RequestId,
    pub action_name: String,
    pub created_at_ms: i64,
    pub retry_without_args: bool,
    pub confirmed_task_id: Option<TaskId>,
    #[serde(default)]
    pub rejected_code: Option<ErrorCode>,
}
#[derive(Clone)]
pub(crate) struct ActionReceiptDraft {
    pub session: SessionId,
    pub device: DeviceId,
    pub authenticated_key: [u8; 32],
    pub request: RequestId,
    pub action: String,
    pub digest: String,
    pub retry_without_args: bool,
}

pub(crate) struct HistoryStore {
    db: Mutex<Connection>,
}
fn history_path(socket: &Path) -> Result<Option<PathBuf>, DomainError> {
    let Some(path) = crate::device_book::storage_path(socket)? else {
        return Ok(None);
    };
    let mut basename = socket.file_name().ok_or_else(error)?.to_os_string();
    basename.push(".history.sqlite");
    Ok(Some(path.parent().ok_or_else(error)?.join(basename)))
}
fn private_file(path: &Path) -> Result<bool, DomainError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(error()),
    };
    if !meta.is_file() {
        return Err(error());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(error());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(error());
        }
    }
    Ok(true)
}
impl HistoryStore {
    pub fn open(socket: &Path) -> Result<Self, DomainError> {
        let path = history_path(socket)?.ok_or_else(error)?;
        if !private_file(&path)? {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            opts.open(&path).map_err(|_| error())?;
        }
        let db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| error())?;
        db.busy_timeout(std::time::Duration::from_secs(2))
            .map_err(|_| error())?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS history_events(seq INTEGER PRIMARY KEY AUTOINCREMENT,at_ms INTEGER NOT NULL,session_id TEXT NOT NULL,device_id TEXT NOT NULL,kind TEXT NOT NULL,entity TEXT NOT NULL,payload TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS history_event_device ON history_events(device_id,seq DESC);
            CREATE INDEX IF NOT EXISTS history_event_session ON history_events(session_id,seq DESC);
            CREATE TABLE IF NOT EXISTS history_latest(session_id TEXT NOT NULL,device_id TEXT NOT NULL,kind TEXT NOT NULL,entity TEXT NOT NULL,seq INTEGER NOT NULL,at_ms INTEGER NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(session_id,kind,entity));
            CREATE INDEX IF NOT EXISTS history_latest_device ON history_latest(device_id,seq DESC);
            CREATE INDEX IF NOT EXISTS history_latest_seq ON history_latest(seq DESC);
            CREATE TABLE IF NOT EXISTS history_forgotten(session_id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS pending_actions(request_id TEXT PRIMARY KEY,session_id TEXT NOT NULL,device_id TEXT NOT NULL,peer_key BLOB NOT NULL,action_name TEXT NOT NULL,digest TEXT NOT NULL,created_at_ms INTEGER NOT NULL,retry_without_args INTEGER NOT NULL,confirmed_task_id TEXT,rejected_code TEXT);
            CREATE INDEX IF NOT EXISTS pending_actions_device ON pending_actions(device_id,created_at_ms);
            CREATE INDEX IF NOT EXISTS pending_actions_session ON pending_actions(session_id,created_at_ms);").map_err(|_|error())?;
        if !Self::has_rejection_column(&db)? {
            db.execute(
                "ALTER TABLE pending_actions ADD COLUMN rejected_code TEXT",
                [],
            )
            .map_err(|_| error())?;
        }
        Ok(Self { db: Mutex::new(db) })
    }
    fn has_rejection_column(db: &Connection) -> Result<bool, DomainError> {
        db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_actions') WHERE name='rejected_code')",[],|r|r.get(0)).map_err(|_|error())
    }
    pub fn inspect(
        socket: &Path,
        device: Option<DeviceId>,
        session: Option<SessionId>,
    ) -> Result<HistoryView, DomainError> {
        let Some(path) = history_path(socket)? else {
            return Ok(HistoryView::default());
        };
        if !private_file(&path)? {
            return Ok(HistoryView::default());
        }
        let db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| error())?;
        Self { db: Mutex::new(db) }.list(device, session)
    }
    pub fn record(
        &self,
        session: SessionId,
        device: DeviceId,
        payload: HistoryPayload,
    ) -> Result<bool, DomainError> {
        let (kind, entity) = payload.key();
        let raw = serde_json::to_string(&payload).map_err(|_| error())?;
        if raw.len() > MAX_PAYLOAD {
            return Err(error());
        }
        let mut db = self.db.lock().map_err(|_| error())?;
        let tx = db.transaction().map_err(|_| error())?;
        let sid = session.to_string();
        let did = device.to_string();
        let forgotten: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM history_forgotten WHERE session_id=?1)",
                params![sid],
                |r| r.get(0),
            )
            .map_err(|_| error())?;
        if forgotten {
            return Ok(false);
        }
        let old: Option<String> = tx
            .query_row(
                "SELECT payload FROM history_latest WHERE session_id=?1 AND kind=?2 AND entity=?3",
                params![sid, kind, entity],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| error())?;
        if old.as_deref() == Some(raw.as_str()) {
            return Ok(false);
        }
        let time = now_ms();
        tx.execute("INSERT INTO history_events(at_ms,session_id,device_id,kind,entity,payload) VALUES(?1,?2,?3,?4,?5,?6)",params![time,sid,did,kind,entity,raw]).map_err(|_|error())?;
        let seq = tx.last_insert_rowid();
        tx.execute("INSERT INTO history_latest(session_id,device_id,kind,entity,seq,at_ms,payload) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(session_id,kind,entity) DO UPDATE SET seq=excluded.seq,at_ms=excluded.at_ms,payload=excluded.payload",params![sid,did,kind,entity,seq,time,raw]).map_err(|_|error())?;
        tx.execute(
            "DELETE FROM history_events WHERE seq <= ?1",
            params![seq - EVENT_LIMIT],
        )
        .map_err(|_| error())?;
        tx.execute("DELETE FROM history_latest WHERE seq IN(SELECT seq FROM history_latest ORDER BY seq DESC LIMIT -1 OFFSET ?1)",params![RECEIPT_LIMIT]).map_err(|_|error())?;
        tx.commit().map_err(|_| error())?;
        Ok(true)
    }
    /// Commit before any possible sending; unresolved records are never evicted.
    pub(crate) fn prepare_action(&self, draft: &ActionReceiptDraft) -> Result<bool, DomainError> {
        if draft.action.is_empty()
            || draft.action.len() > 256
            || draft.action.chars().any(char::is_control)
            || draft.digest.len() != 64
            || !draft.digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(DomainError::invalid_argument(
                "invalid action receipt metadata",
            ));
        }
        let mut db = self.db.lock().map_err(|_| error())?;
        let tx = db.transaction().map_err(|_| error())?;
        let request = draft.request.to_string();
        let session = draft.session.to_string();
        let device = draft.device.to_string();
        let already:Option<(bool,Option<String>)>=tx.query_row(
            "SELECT session_id=?2 AND device_id=?3 AND peer_key=?4 AND action_name=?5 AND digest=?6,rejected_code FROM pending_actions WHERE request_id=?1",
            params![request,session,device,draft.authenticated_key.as_slice(),draft.action,draft.digest],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|error())?;
        if let Some((matches, rejection)) = already {
            if !matches {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "operation ID already bound to another payload or authorized session",
                ));
            }
            if let Some(code) = rejection {
                let code: ErrorCode = serde_json::from_str(&code).map_err(|_| error())?;
                return Err(DomainError::new(
                    code,
                    "authenticated target previously rejected this exact request",
                ));
            }
            return Ok(false);
        }
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM pending_actions WHERE confirmed_task_id IS NULL AND rejected_code IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(|_| error())?;
        let device_count:i64=tx.query_row("SELECT COUNT(*) FROM pending_actions WHERE confirmed_task_id IS NULL AND rejected_code IS NULL AND device_id=?1",params![device],|r|r.get(0)).map_err(|_|error())?;
        if count >= 1000 || device_count >= 64 {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "unconfirmed operation receipt limit reached; reconcile earlier requests",
            ));
        }
        tx.execute("INSERT INTO pending_actions(request_id,session_id,device_id,peer_key,action_name,digest,created_at_ms,retry_without_args) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![request,session,device,draft.authenticated_key.as_slice(),draft.action,draft.digest,now_ms(),draft.retry_without_args]).map_err(|_|error())?;
        tx.commit().map_err(|_| error())?;
        Ok(true)
    }
    pub(crate) fn record_first_rejection(
        &self,
        session: SessionId,
        device: DeviceId,
        key: [u8; 32],
        request: RequestId,
        code: ErrorCode,
    ) -> Result<(), DomainError> {
        let raw = serde_json::to_string(&code).map_err(|_| error())?;
        let mut db = self.db.lock().map_err(|_| error())?;
        let tx = db.transaction().map_err(|_| error())?;
        let n=tx.execute("UPDATE pending_actions SET rejected_code=?5 WHERE request_id=?1 AND session_id=?2 AND device_id=?3 AND peer_key=?4 AND confirmed_task_id IS NULL AND rejected_code IS NULL",
           params![request.to_string(),session.to_string(),device.to_string(),key.as_slice(),raw]).map_err(|_|error())?;
        if n != 1 {
            return Err(error());
        }
        Self::prune_resolved(&tx)?;
        tx.commit().map_err(|_| error())
    }
    fn prune_resolved(tx: &rusqlite::Transaction<'_>) -> Result<(), DomainError> {
        tx.execute("DELETE FROM pending_actions WHERE request_id IN (SELECT request_id FROM pending_actions WHERE confirmed_task_id IS NOT NULL OR rejected_code IS NOT NULL ORDER BY created_at_ms DESC LIMIT -1 OFFSET ?1)",params![RECEIPT_LIMIT]).map_err(|_|error())?;
        Ok(())
    }
    /// An authenticated acceptance/history grant may settle this receipt, never a guessed match.
    pub(crate) fn confirm_action(
        &self,
        session: SessionId,
        device: DeviceId,
        peer_key: [u8; 32],
        request: RequestId,
        task: TaskId,
    ) -> Result<(), DomainError> {
        self.confirm_action_inner(session, device, peer_key, request, task, false)
    }
    pub(crate) fn reconcile_action(
        &self,
        session: SessionId,
        device: DeviceId,
        peer_key: [u8; 32],
        request: RequestId,
        task: TaskId,
    ) -> Result<(), DomainError> {
        self.confirm_action_inner(session, device, peer_key, request, task, true)
    }
    fn confirm_action_inner(
        &self,
        session: SessionId,
        device: DeviceId,
        peer_key: [u8; 32],
        request: RequestId,
        task: TaskId,
        allow_absent: bool,
    ) -> Result<(), DomainError> {
        let mut db = self.db.lock().map_err(|_| error())?;
        let tx = db.transaction().map_err(|_| error())?;
        let request = request.to_string();
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pending_actions WHERE request_id=?1)",
                params![request],
                |r| r.get(0),
            )
            .map_err(|_| error())?;
        if !exists && allow_absent {
            return Ok(());
        }
        let updated=tx.execute("UPDATE pending_actions SET confirmed_task_id=?5,rejected_code=NULL WHERE request_id=?1 AND session_id=?2 AND device_id=?3 AND peer_key=?4 AND (confirmed_task_id IS NULL OR confirmed_task_id=?5)",
           params![request,session.to_string(),device.to_string(),peer_key.as_slice(),task.to_string()]).map_err(|_|error())?;
        if updated != 1 {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "operation receipt cannot be reconciled to authenticated task",
            ));
        }
        Self::prune_resolved(&tx)?;
        tx.commit().map_err(|_| error())
    }
    fn pending_receipts(
        db: &Connection,
        device: Option<&str>,
        session: Option<&str>,
    ) -> Result<Vec<PendingActionReceipt>, DomainError> {
        // Older archives can be inspected read-only without creating the table.
        let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='pending_actions')",[],|r|r.get(0)).map_err(|_|error())?;
        if !exists {
            return Ok(vec![]);
        }
        let rejection_column = if Self::has_rejection_column(db)? {
            "rejected_code"
        } else {
            "NULL"
        };
        let sql=format!("SELECT session_id,device_id,request_id,action_name,created_at_ms,retry_without_args,confirmed_task_id,{rejection_column} FROM pending_actions WHERE (?1 IS NULL OR device_id=?1) AND (?2 IS NULL OR session_id=?2) ORDER BY (confirmed_task_id IS NOT NULL OR {rejection_column} IS NOT NULL),created_at_ms DESC LIMIT 200");
        let mut stmt = db.prepare(&sql).map_err(|_| error())?;
        let mut rows = stmt.query(params![device, session]).map_err(|_| error())?;
        let mut out = vec![];
        while let Some(r) = rows.next().map_err(|_| error())? {
            let session: String = r.get(0).map_err(|_| error())?;
            let device: String = r.get(1).map_err(|_| error())?;
            let request: String = r.get(2).map_err(|_| error())?;
            let task: Option<String> = r.get(6).map_err(|_| error())?;
            let rejected: Option<String> = r.get(7).map_err(|_| error())?;
            out.push(PendingActionReceipt {
                session_id: SessionId::parse(&session)?,
                device_id: DeviceId::parse(&device)?,
                request_id: RequestId::parse(&request)?,
                action_name: r.get(3).map_err(|_| error())?,
                created_at_ms: r.get(4).map_err(|_| error())?,
                retry_without_args: r.get(5).map_err(|_| error())?,
                confirmed_task_id: task.as_deref().map(TaskId::parse).transpose()?,
                rejected_code: rejected
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .map_err(|_| error())?,
            });
        }
        Ok(out)
    }
    pub fn forget_session(&self, session: SessionId) -> Result<usize, DomainError> {
        let mut db = self.db.lock().map_err(|_| error())?;
        let tx = db.transaction().map_err(|_| error())?;
        let sid = session.to_string();
        let pending:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM pending_actions WHERE session_id=?1 AND confirmed_task_id IS NULL AND rejected_code IS NULL)",params![sid],|r|r.get(0)).map_err(|_|error())?;
        if pending {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "unconfirmed task requests must be reconciled before clearing history",
            ));
        }
        tx.execute(
            "DELETE FROM pending_actions WHERE session_id=?1",
            params![sid],
        )
        .map_err(|_| error())?;
        tx.execute(
            "INSERT OR IGNORE INTO history_forgotten(session_id) VALUES(?1)",
            params![sid],
        )
        .map_err(|_| error())?;
        tx.execute("DELETE FROM history_forgotten WHERE rowid IN(SELECT rowid FROM history_forgotten ORDER BY rowid DESC LIMIT -1 OFFSET ?1)",params![EVENT_LIMIT]).map_err(|_|error())?;
        let removed = tx
            .execute(
                "DELETE FROM history_events WHERE session_id=?1",
                params![sid],
            )
            .map_err(|_| error())?;
        tx.execute(
            "DELETE FROM history_latest WHERE session_id=?1",
            params![sid],
        )
        .map_err(|_| error())?;
        tx.commit().map_err(|_| error())?;
        Ok(removed)
    }
    pub fn list(
        &self,
        device: Option<DeviceId>,
        session: Option<SessionId>,
    ) -> Result<HistoryView, DomainError> {
        let db = self.db.lock().map_err(|_| error())?;
        let did = device.map(|d| d.to_string());
        let sid = session.map(|s| s.to_string());
        fn rows(
            db: &Connection,
            table: &str,
            did: Option<&str>,
            sid: Option<&str>,
        ) -> Result<Vec<HistoryRecord>, DomainError> {
            let condition = match (did, sid) {
                (Some(_), Some(_)) => "WHERE device_id=?1 AND session_id=?2",
                (Some(_), None) => "WHERE device_id=?1",
                (None, Some(_)) => "WHERE session_id=?1",
                (None, None) => "",
            };
            let sql=format!("SELECT seq,at_ms,session_id,device_id,payload FROM {table} {condition} ORDER BY seq DESC LIMIT {PAGE_LIMIT}");
            let mut stmt = db.prepare(&sql).map_err(|_| error())?;
            let mut result = match (did, sid) {
                (Some(d), Some(s)) => stmt.query(params![d, s]),
                (Some(d), None) => stmt.query(params![d]),
                (None, Some(s)) => stmt.query(params![s]),
                (None, None) => stmt.query([]),
            }
            .map_err(|_| error())?;
            let mut out = Vec::new();
            while let Some(row) = result.next().map_err(|_| error())? {
                let sid: String = row.get(2).map_err(|_| error())?;
                let did: String = row.get(3).map_err(|_| error())?;
                let raw: String = row.get(4).map_err(|_| error())?;
                if raw.len() > MAX_PAYLOAD {
                    return Err(error());
                }
                out.push(HistoryRecord {
                    seq: row.get(0).map_err(|_| error())?,
                    at_ms: row.get(1).map_err(|_| error())?,
                    session_id: SessionId::parse(&sid)?,
                    device_id: DeviceId::parse(&did)?,
                    payload: serde_json::from_str(&raw).map_err(|_| error())?,
                });
            }
            Ok(out)
        }
        Ok(HistoryView {
            events: rows(&db, "history_events", did.as_deref(), sid.as_deref())?,
            receipts: rows(&db, "history_latest", did.as_deref(), sid.as_deref())?,
            pending_actions: Self::pending_receipts(&db, did.as_deref(), sid.as_deref())?,
        })
    }
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn pending_action_survives_reopen_and_rejects_changed_scope_or_payload(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700))?;
        let socket = root.path().join("core.sock");
        let device = DeviceId::new();
        let session = SessionId::new();
        let request = RequestId::new();
        let key = [7; 32];
        let store = HistoryStore::open(&socket)?;
        let digest = agentlink_storage::compute_request_digest("build", &[]);
        let draft = ActionReceiptDraft {
            session,
            device,
            authenticated_key: key,
            request,
            action: "build".into(),
            digest: digest.clone(),
            retry_without_args: true,
        };
        store.prepare_action(&draft)?;
        drop(store);
        let view = HistoryStore::inspect(&socket, Some(device), None)?;
        assert_eq!(view.pending_actions.len(), 1);
        assert_eq!(view.pending_actions[0].request_id, request);
        assert_eq!(view.pending_actions[0].confirmed_task_id, None);
        let store = HistoryStore::open(&socket)?;
        assert!(store.prepare_action(&draft).is_ok());
        assert!(store
            .prepare_action(&ActionReceiptDraft {
                session: SessionId::new(),
                ..draft.clone()
            })
            .is_err());
        assert!(store
            .prepare_action(&ActionReceiptDraft {
                authenticated_key: [8; 32],
                ..draft.clone()
            })
            .is_err());
        assert!(store
            .prepare_action(&ActionReceiptDraft {
                digest: "a".repeat(64),
                ..draft.clone()
            })
            .is_err());
        assert!(store.forget_session(session).is_err());
        let task = TaskId::new();
        store.confirm_action(session, device, key, request, task)?;
        assert_eq!(
            store.list(Some(device), None)?.pending_actions[0].confirmed_task_id,
            Some(task)
        );
        assert!(store
            .confirm_action(session, device, key, request, TaskId::new())
            .is_err());
        Ok(())
    }
    #[test]
    fn authenticated_rejection_is_resolved_and_never_replayed(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700))?;
        let socket = root.path().join("core.sock");
        let store = HistoryStore::open(&socket)?;
        let draft = ActionReceiptDraft {
            session: SessionId::new(),
            device: DeviceId::new(),
            authenticated_key: [7; 32],
            request: RequestId::new(),
            action: "build".into(),
            digest: agentlink_storage::compute_request_digest("build", &[]),
            retry_without_args: true,
        };
        assert!(store.prepare_action(&draft)?);
        store.record_first_rejection(
            draft.session,
            draft.device,
            draft.authenticated_key,
            draft.request,
            ErrorCode::PermissionDenied,
        )?;
        drop(store);
        let view = HistoryStore::inspect(&socket, Some(draft.device), None)?;
        assert_eq!(
            view.pending_actions[0].rejected_code,
            Some(ErrorCode::PermissionDenied)
        );
        let store = HistoryStore::open(&socket)?;
        assert_eq!(
            store.prepare_action(&draft).err().map(|e| e.code()),
            Some(ErrorCode::PermissionDenied)
        );
        assert!(store.forget_session(draft.session).is_ok());
        Ok(())
    }
    #[test]
    fn bounded_persistent_events_deduplicate_identical_state_and_scope(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700))?;
        let socket = root.path().join("core.sock");
        let d = DeviceId::new();
        let a = SessionId::new();
        let b = SessionId::new();
        let store = HistoryStore::open(&socket)?;
        let state = |s: &str| HistoryPayload::Session {
            state: s.into(),
            transport: "wss".into(),
        };
        store.record(a, d, state("connected"))?;
        store.record(a, d, state("connected"))?;
        store.record(a, d, state("local_stopped"))?;
        store.record(b, d, state("connected"))?;
        let history = store.list(Some(d), Some(a))?;
        assert_eq!(history.events.len(), 2);
        assert_eq!(history.receipts.len(), 1);
        assert_eq!(store.list(Some(DeviceId::new()), None)?.events.len(), 0);
        assert_eq!(store.forget_session(a)?, 2);
        store.record(a, d, state("late"))?;
        assert!(store.list(Some(d), Some(a))?.events.is_empty());
        drop(store);
        assert_eq!(
            HistoryStore::inspect(&socket, Some(d), None)?.events.len(),
            1
        );
        Ok(())
    }
}
