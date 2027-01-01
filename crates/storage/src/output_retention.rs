//! Output bodies are disposable; execution facts, idempotency keys, and transfer
//! receipts have other lifetimes. Never delete a task to expire its stdout.
use super::*;
use std::{
    sync::{mpsc, Arc},
    thread::{self, JoinHandle},
    time::Duration,
};

const STATE: &str = "task output retention unavailable";
fn unavailable(_: rusqlite::Error) -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, STATE)
}

pub(super) fn migrate(conn: &Connection) -> Result<(), DomainError> {
    let already: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=10)",
            [],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    if already {
        return Ok(());
    }
    // Existing raw bodies have no durable proof of an unexpired original
    // grant. Expire them during migration; never rewrite execution receipts.
    conn.execute_batch(
        "UPDATE task_events SET kind='output_expired',payload='',offset_bytes=0,output_end=NULL
           WHERE id IN (SELECT MAX(id) FROM task_events WHERE kind IN ('stdout','stderr') GROUP BY task_id);
         DELETE FROM task_events WHERE kind IN ('stdout','stderr');"
    ).map_err(unavailable)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS task_output_grants(
            epoch TEXT PRIMARY KEY, until_ms INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_task_output_bodies ON task_events(task_id,seq)
            WHERE kind IN ('stdout','stderr');
         CREATE INDEX idx_output_event_age ON task_events(task_id,COALESCE(unixepoch(created_at),0))
            WHERE kind IN ('stdout','stderr');
         CREATE INDEX idx_output_tombstone ON task_events(task_id) WHERE kind='output_expired';
         CREATE INDEX idx_output_epoch ON task_execution_bindings(grant_epoch);
         CREATE INDEX idx_target_audit_age ON audit(COALESCE(unixepoch(at),0));
         CREATE VIEW IF NOT EXISTS readable_task_output AS
         SELECT t.id FROM tasks t
         LEFT JOIN task_execution_bindings b ON b.task_id=t.id
         LEFT JOIN task_output_grants g ON g.epoch=b.grant_epoch
         WHERE unixepoch(t.created_at)+86400 > unixepoch('now')
           AND (b.task_id IS NULL OR g.until_ms > unixepoch('subsec')*1000)
           AND NOT EXISTS(SELECT 1 FROM task_events e WHERE e.task_id=t.id AND e.kind='output_expired')
           AND NOT EXISTS(SELECT 1 FROM task_events e WHERE e.task_id=t.id
             AND e.kind IN ('stdout','stderr') AND COALESCE(unixepoch(e.created_at),0)<=unixepoch('now')-86400);
         INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(10,datetime('now'));",
    )
    .map_err(unavailable)
}

fn sweep(conn: &Connection, leases: &output_lease::Leases) -> Result<(), DomainError> {
    let tx = rusqlite::Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    // Also remove leases whose durable revoke failed. A live process owns
    // the kernel lock throughout a grant, including through any competing DB
    // writer. No grant can be created halfway through this IMMEDIATE transaction.
    {
        let mut stmt = tx
            .prepare("SELECT epoch FROM task_output_grants")
            .map_err(unavailable)?;
        let epochs = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(unavailable)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(unavailable)?;
        for raw in epochs {
            if !leases.live(SessionId::parse(&raw)?)? {
                tx.execute("DELETE FROM task_output_grants WHERE epoch=?1", [raw])
                    .map_err(unavailable)?;
            }
        }
    }
    // Preserve the last output sequence as one body-free tombstone, so that
    // followers never skip a subsequent state change due to a reused cursor.
    tx.execute_batch(
        "DELETE FROM task_output_grants WHERE until_ms <= unixepoch('subsec')*1000;
         UPDATE task_events SET kind='output_expired',payload='',offset_bytes=0,output_end=NULL
         WHERE (task_id,seq) IN (
           SELECT e.task_id, MAX(e.seq) FROM task_events e WHERE e.kind IN ('stdout','stderr')
           GROUP BY e.task_id HAVING NOT EXISTS(SELECT 1 FROM readable_task_output r WHERE r.id=e.task_id)
         );
         DELETE FROM task_events WHERE kind IN ('stdout','stderr')
          AND task_id IN (SELECT task_id FROM task_events WHERE kind='output_expired');
         DELETE FROM audit WHERE COALESCE(unixepoch(at),0)<=unixepoch('now')-2592000;",
    )
    .map_err(unavailable)?;
    tx.commit().map_err(unavailable)
}

impl TargetStore {
    pub(super) fn output_visible(
        &self,
        conn: &Connection,
        id: TaskId,
    ) -> Result<bool, DomainError> {
        let row:Option<Option<String>>=conn.query_row("SELECT b.grant_epoch FROM readable_task_output r LEFT JOIN task_execution_bindings b ON b.task_id=r.id WHERE r.id=?1",
            [id.to_string()],|r|r.get(0)).optional().map_err(unavailable)?;
        match row {
            None => Ok(false),
            Some(None) => Ok(true),
            Some(Some(raw)) => self.output_leases.live(SessionId::parse(&raw)?),
        }
    }

    /// The target creates a fresh epoch only after verifying and granting the
    /// session. Missing leases, including all pre-migration bindings, are closed.
    pub fn begin_output_grant(
        &self,
        epoch: SessionId,
        until: DateTime<Utc>,
    ) -> Result<(), DomainError> {
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let changed=tx.execute(
            "INSERT INTO task_output_grants(epoch,until_ms) SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM task_execution_bindings WHERE grant_epoch=?1)",
            params![epoch.to_string(),until.timestamp_millis()]).map_err(unavailable)?;
        if changed != 1 {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "cannot reopen a previous task output grant",
            ));
        }
        self.output_leases.acquire(epoch)?;
        if let Err(e) = tx.commit() {
            self.output_leases.release(epoch)?;
            return Err(unavailable(e));
        }
        Ok(())
    }

    pub fn refresh_output_grant(
        &self,
        epoch: SessionId,
        until: DateTime<Utc>,
    ) -> Result<(), DomainError> {
        let changed=self.lock()?.execute(
            "UPDATE task_output_grants SET until_ms=?2 WHERE epoch=?1 AND until_ms>unixepoch('subsec')*1000",
            params![epoch.to_string(),until.timestamp_millis()]).map_err(unavailable)?;
        if changed != 1 {
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "task output grant ended",
            ));
        }
        Ok(())
    }

    pub fn end_output_grant(&self, epoch: SessionId) -> Result<(), DomainError> {
        // Drop the independent kernel lock before attempting any DB write.
        let release = self.output_leases.release(epoch);
        let guard = self.lock()?;
        // Commit revocation BEFORE cleanup: even if deletion fails or a worker
        // is still draining pipes, reads and writes are already denied.
        guard
            .execute(
                "DELETE FROM task_output_grants WHERE epoch=?1",
                [epoch.to_string()],
            )
            .map_err(unavailable)?;
        sweep(&guard, &self.output_leases)?;
        release
    }

    pub fn prune_expired_output(&self) -> Result<(), DomainError> {
        let guard = self.lock()?;
        sweep(&guard, &self.output_leases)
    }

    pub(super) fn restart_output_owner(&mut self) -> Result<(), DomainError> {
        self.lock()?
            .execute("DELETE FROM task_output_grants", [])
            .map_err(unavailable)?;
        self.output_leases.clear_stale()?;
        self.prune_expired_output()?;
        self.janitor = Some(Janitor::start(
            self.conn.clone(),
            self.output_leases.clone(),
        )?);
        Ok(())
    }
}

// Active execution stores retry cleanup even when idle. Inspection never starts
// a thread or mutates a database. Queries independently enforce the deadline.
pub(super) struct Janitor {
    stop: mpsc::SyncSender<()>,
    worker: Option<JoinHandle<()>>,
}
impl Janitor {
    fn start(
        conn: Arc<Mutex<Connection>>,
        leases: Arc<output_lease::Leases>,
    ) -> Result<Self, DomainError> {
        let (stop, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("task-retention".into())
            .spawn(move || {
                let mut failed = false;
                while matches!(
                    rx.recv_timeout(Duration::from_secs(30)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    let result = conn.lock().ok().is_some_and(|c| sweep(&c, &leases).is_ok());
                    if !result && !failed {
                        eprintln!("task output cleanup deferred; will retry");
                    }
                    failed = !result;
                }
            })
            .map_err(|_| {
                DomainError::new(
                    ErrorCode::StateUnknown,
                    "cannot start task retention cleanup",
                )
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}
impl Drop for Janitor {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
