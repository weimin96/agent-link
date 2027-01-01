//! 目标端 SQLite 持久化层：独立迁移、幂等任务登记、审批摘要绑定、条件状态机流转、事件游标与脱敏审计。

mod auto_push_receipts;
mod transfer_owner_control;
pub use transfer_owner_control::{OwnerTransferStop, OwnerTransferStopKind};
pub mod baselines;
pub use auto_push_receipts::{AutoPushReceipt, AutoPushState};
mod change_receipts;
mod execution_lease;
#[cfg(any(unix, windows))]
pub use execution_lease::{
    ensure_private_directory, verify_private_directory, verify_private_file,
};
mod output_lease;
mod output_retention;
mod pull_receipts;
pub use change_receipts::{ChangeCheckEvidence, ChangeReceipt, ChangeState, StoredChange};
mod transfer_grants;
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId, SessionId, TaskId, TaskState};
use agentlink_identity::{AuditEvent, AuditSink};
use chrono::{DateTime, Utc};
pub use pull_receipts::{LocalPullReceipt, PullReceipt};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
pub use transfer_grants::{TransferGrant, TransferGrantState};

/// Durable target-side evidence that raw output passed the current line-safe pipeline.
pub const REMOTE_OUTPUT_POLICY_VERSION: &str = "line-safe-v2";

pub use agentlink_domain::workflow::compute_request_digest;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: TaskId,
    pub peer_id: DeviceId,
    pub session_id: SessionId,
    pub request_id: RequestId,
    pub action_name: String,
    pub request_digest: String,
    pub approval_digest: Option<String>,
    pub state: TaskState,
    pub revision: i64,
    pub exit_code: Option<i32>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Durable binding to the actual authenticated remote Noise static key and a
/// fresh target-generated grant epoch (distinct from caller-selected session ID).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskBinding {
    pub peer_key_sha256: String,
    pub grant_epoch: SessionId,
}
impl TaskBinding {
    fn validate(&self) -> Result<(), DomainError> {
        if self.peer_key_sha256.len() != 64
            || !self
                .peer_key_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(DomainError::invalid_argument(
                "invalid task peer key digest",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationOutcome {
    Created,
    Deduplicated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEvent {
    pub task_id: TaskId,
    pub seq: i64,
    pub kind: String,
    pub offset_bytes: u64,
    pub payload: String,
    pub created_at: DateTime<Utc>,
}

/// 分页日志读取结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputPage {
    pub task_id: TaskId,
    pub offset: u64,
    pub next_offset: u64,
    pub total_bytes: u64,
    pub truncated: bool,
    pub data: String,
}

pub struct TargetStore {
    janitor: Option<output_retention::Janitor>,
    output_leases: Arc<output_lease::Leases>,
    conn: Arc<Mutex<Connection>>,
    retention_schema: bool,
    indexed_output: bool,
    // Keep last: close the SQLite connection before releasing execution ownership.
    _execution_lease: Option<execution_lease::ExecutionLease>,
}

impl TargetStore {
    pub fn open(db_path: &Path) -> Result<Self, DomainError> {
        let store = Self::connect(db_path)?;
        store.prune_expired_output()?;
        Ok(store)
    }

    fn connect(db_path: &Path) -> Result<Self, DomainError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "failed to create target data dir")
            })?;
        }
        let conn = Connection::open(db_path).map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "failed to open target SQLite")
        })?;
        conn.execute_batch(
            "PRAGMA secure_delete = ON;
             PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "failed to configure target SQLite",
            )
        })?;
        run_migrations(&conn)?;
        Ok(Self {
            janitor: None,
            output_leases: Arc::new(output_lease::Leases::for_db(db_path)),
            retention_schema: true,
            conn: Arc::new(Mutex::new(conn)),
            indexed_output: true,
            _execution_lease: None,
        })
    }

    /// Owner-only read-only inspection; never initializes or migrates a DB.
    pub fn open_for_inspection(path: &Path) -> Result<Self, DomainError> {
        let db = execution_lease::inspect_private(path)?;
        let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| {
                DomainError::new(
                    ErrorCode::PermissionDenied,
                    "cannot inspect private target DB",
                )
            })?;
        conn.execute_batch("PRAGMA query_only=ON; PRAGMA busy_timeout=5000;")
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "private DB inspection unavailable")
            })?;
        // Old databases remain inspectable without migration. Only modern
        // write-capable openings build the persistent index.
        let indexed_output: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=6)",
                [],
                |row| row.get(0),
            )
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "cannot inspect output schema")
            })?;
        let retention_schema = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=10)",
                [],
                |r| r.get(0),
            )
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "cannot inspect output retention")
            })?;
        Ok(Self {
            janitor: None,
            output_leases: Arc::new(output_lease::Leases::for_db(path)),
            retention_schema,
            conn: Arc::new(Mutex::new(conn)),
            indexed_output,
            _execution_lease: None,
        })
    }

    /// Actual execution entry point only. A new exclusive owner never replays
    /// interrupted work or assumes orphan processes were killed.
    pub fn open_for_execution(db_path: &Path) -> Result<Self, DomainError> {
        let (db, lease) = execution_lease::acquire(db_path)?;
        let mut store = Self::connect(&db)?;
        store._execution_lease = Some(lease);
        store.restart_output_owner()?;
        store.reconcile_interrupted(Utc::now())?;
        store.reconcile_interrupted_changes()?;
        Ok(store)
    }

    fn reconcile_interrupted(&self, now: DateTime<Utc>) -> Result<(), DomainError> {
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| {
                DomainError::new(
                    ErrorCode::StateUnknown,
                    "cannot begin task startup recovery",
                )
            })?;
        let rows = {
            let mut stmt=tx.prepare("SELECT id, state, revision FROM tasks WHERE state IN ('pending','awaiting_approval','accepted','running','cancelling')").map_err(|_|DomainError::new(ErrorCode::StateUnknown,"cannot inspect interrupted tasks"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "cannot query interrupted tasks")
                })?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "cannot read interrupted task data")
            })?
        };
        for (raw_id, raw_state, revision) in rows {
            let id = TaskId::parse(&raw_id)?;
            let old = str_to_state(&raw_state)?;
            let next = match old {
                TaskState::Pending | TaskState::AwaitingApproval => TaskState::Expired,
                TaskState::Accepted | TaskState::Running | TaskState::Cancelling => {
                    TaskState::Unknown
                }
                _ => {
                    return Err(DomainError::new(
                        ErrorCode::StateUnknown,
                        "unexpected recovery state",
                    ))
                }
            };
            if !old.can_transition_to(next) {
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "illegal startup recovery transition",
                ));
            }
            let rev = revision.checked_add(1).ok_or_else(|| {
                DomainError::new(ErrorCode::StateUnknown, "invalid interrupted task revision")
            })?;
            let count=tx.execute("UPDATE tasks SET state=?1,revision=?2,exit_code=NULL,updated_at=?3 WHERE id=?4 AND state=?5 AND revision=?6",params![state_to_str(next),rev,now.to_rfc3339(),raw_id,raw_state,revision]).map_err(|_|DomainError::new(ErrorCode::StateUnknown,"failed persisting startup recovery"))?;
            if count != 1 {
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "interrupted task changed during exclusive recovery",
                ));
            }
            append_event_in_tx(&tx, id, "state_changed", 0, state_to_str(next), now)?;
            append_event_in_tx(
                &tx,
                id,
                "owner_restart",
                0,
                "previous execution owner lost; no replay; verify uncertain outcome",
                now,
            )?;
        }
        tx.commit().map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "startup recovery was not durably committed",
            )
        })?;
        Ok(())
    }

    /// 原子幂等登记任务：
    /// - `(peer_id, session_id, request_id)` 首次出现 -> 写入新任务，返回 `Created`
    /// - 同键同摘要 -> 返回原任务与 `Deduplicated`
    /// - 同键异摘要 -> 返回 `RequestConflict`
    pub fn register_task(
        &self,
        peer_id: DeviceId,
        session_id: SessionId,
        request_id: RequestId,
        action_name: &str,
        request_digest: &str,
        now: DateTime<Utc>,
    ) -> Result<(TaskRecord, RegistrationOutcome), DomainError> {
        self.register_task_impl(
            peer_id,
            session_id,
            request_id,
            action_name,
            request_digest,
            now,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_bound_task(
        &self,
        peer_id: DeviceId,
        session_id: SessionId,
        request_id: RequestId,
        action_name: &str,
        request_digest: &str,
        now: DateTime<Utc>,
        binding: &TaskBinding,
    ) -> Result<(TaskRecord, RegistrationOutcome), DomainError> {
        binding.validate()?;
        self.register_task_impl(
            peer_id,
            session_id,
            request_id,
            action_name,
            request_digest,
            now,
            Some(binding),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn register_task_impl(
        &self,
        peer_id: DeviceId,
        session_id: SessionId,
        request_id: RequestId,
        action_name: &str,
        request_digest: &str,
        now: DateTime<Utc>,
        binding: Option<&TaskBinding>,
    ) -> Result<(TaskRecord, RegistrationOutcome), DomainError> {
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "failed starting task register tx")
            })?;

        if let Some(existing) = fetch_task_by_key(&tx, peer_id, session_id, request_id)? {
            if let Some(binding) = binding {
                if fetch_task_binding(&tx, existing.id)?.as_ref() != Some(binding) {
                    return Err(DomainError::new(ErrorCode::RequestConflict,"request belongs to a previous grant or unauthenticated legacy row; no replay"));
                }
            }
            tx.commit().map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "failed committing lookup tx")
            })?;
            if existing.request_digest == request_digest {
                return Ok((existing, RegistrationOutcome::Deduplicated));
            }
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "request_id reused with different request digest",
            ));
        }

        if binding.is_some() {
            reject_cross_session_request(&tx, peer_id, request_id)?;
        }
        let id = TaskId::new();
        let now_str = now.to_rfc3339();
        let state_str = state_to_str(TaskState::AwaitingApproval);
        tx.execute(
            "INSERT INTO tasks
                (id, peer_id, session_id, request_id, action_name, request_digest, approval_digest, state, revision, exit_code, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, 1, NULL, ?8, ?8)",
            params![
                id.to_string(),
                peer_id.to_string(),
                session_id.to_string(),
                request_id.to_string(),
                action_name,
                request_digest,
                state_str,
                &now_str
            ],
        )
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed inserting task"))?;

        if let Some(binding) = binding {
            tx.execute("INSERT INTO task_execution_bindings(task_id,peer_key_sha256,grant_epoch) VALUES (?1,?2,?3)",params![id.to_string(),binding.peer_key_sha256,binding.grant_epoch.to_string()]).map_err(|_|DomainError::new(ErrorCode::InternalError,"failed atomically binding task execution"))?;
        }
        tx.execute(
            "INSERT INTO task_events (task_id, seq, kind, offset_bytes, payload, created_at)
             VALUES (?1, 1, 'state_changed', 0, ?2, ?3)",
            params![id.to_string(), state_str, &now_str],
        )
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed inserting init event"))?;

        tx.commit().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "failed committing task register")
        })?;

        Ok((
            TaskRecord {
                id,
                peer_id,
                session_id,
                request_id,
                action_name: action_name.to_owned(),
                request_digest: request_digest.to_owned(),
                approval_digest: None,
                state: TaskState::AwaitingApproval,
                revision: 1,
                exit_code: None,
                created_at: now,
                updated_at: now,
            },
            RegistrationOutcome::Created,
        ))
    }

    /// Read-only idempotency lookup; can replay a previous receipt even when
    /// admission of new tasks is temporarily disabled.
    pub fn lookup_request(
        &self,
        peer: DeviceId,
        session: SessionId,
        request: RequestId,
        digest: &str,
    ) -> Result<Option<TaskRecord>, DomainError> {
        let guard = self.lock()?;
        match fetch_task_by_key(&guard, peer, session, request)? {
            Some(record) if record.request_digest != digest => Err(DomainError::new(
                ErrorCode::RequestConflict,
                "request_id reused with different request digest",
            )),
            other => Ok(other),
        }
    }

    pub fn lookup_bound_request(
        &self,
        peer: DeviceId,
        session: SessionId,
        req: RequestId,
        digest: &str,
        binding: &TaskBinding,
    ) -> Result<Option<TaskRecord>, DomainError> {
        binding.validate()?;
        let guard = self.lock()?;
        if let Some(task) = fetch_task_by_key(&guard, peer, session, req)? {
            if task.request_digest != digest
                || fetch_task_binding(&guard, task.id)?.as_ref() != Some(binding)
            {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "request conflicts with an earlier grant or digest; no replay",
                ));
            }
            return Ok(Some(task));
        }
        reject_cross_session_request(&guard, peer, req)?;
        Ok(None)
    }
    /// Resolve an exact prior request from the same authenticated device.
    /// No data is returned for unknown, unbound, current-grant or ambiguous rows.
    /// This is an internal resolution step, never permission to share the task.
    pub fn find_historical_task_by_request(
        &self,
        peer: DeviceId,
        request: RequestId,
        binding: &TaskBinding,
    ) -> Result<Option<TaskId>, DomainError> {
        binding.validate()?;
        let guard = self.lock()?;
        let mut stmt=guard.prepare("SELECT t.id FROM tasks t JOIN task_execution_bindings b ON b.task_id=t.id WHERE t.peer_id=?1 AND t.request_id=?2 AND b.peer_key_sha256=?3 AND b.grant_epoch<>?4 LIMIT 2").map_err(|_|DomainError::new(ErrorCode::StateUnknown,"task receipt lookup unavailable"))?;
        let mut rows = stmt
            .query(params![
                peer.to_string(),
                request.to_string(),
                binding.peer_key_sha256,
                binding.grant_epoch.to_string()
            ])
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "task receipt lookup unavailable")
            })?;
        let Some(row) = rows.next().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "task receipt lookup unavailable")
        })?
        else {
            return Ok(None);
        };
        let raw: String = row.get(0).map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "task receipt lookup unavailable")
        })?;
        if rows
            .next()
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "task receipt lookup unavailable")
            })?
            .is_some()
        {
            return Ok(None);
        }
        Ok(Some(TaskId::parse(&raw)?))
    }

    pub fn get_task_binding(&self, id: TaskId) -> Result<Option<TaskBinding>, DomainError> {
        let guard = self.lock()?;
        fetch_task_binding(&guard, id)
    }

    pub fn get_task(&self, task_id: TaskId) -> Result<Option<TaskRecord>, DomainError> {
        let guard = self.lock()?;
        fetch_task_by_id(&guard, task_id)
    }

    /// 绑定目标端用户审批到不可变请求摘要，流转 `awaiting_approval -> accepted`。
    pub fn approve_task(
        &self,
        task_id: TaskId,
        approved_digest: &str,
        now: DateTime<Utc>,
    ) -> Result<TaskRecord, DomainError> {
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "failed starting approve tx")
            })?;

        let Some(task) = fetch_task_by_id(&tx, task_id)? else {
            return Err(DomainError::invalid_argument("task not found"));
        };
        if task.request_digest != approved_digest {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "approved digest does not match registered task digest",
            ));
        }
        if !task.state.can_transition_to(TaskState::Accepted) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                format!("cannot approve task in state {:?}", task.state),
            ));
        }

        let next_rev = task.revision + 1;
        let now_str = now.to_rfc3339();
        let updated = tx
            .execute(
                "UPDATE tasks SET state = ?1, approval_digest = ?2, revision = ?3, updated_at = ?4
                 WHERE id = ?5 AND revision = ?6",
                params![
                    state_to_str(TaskState::Accepted),
                    approved_digest,
                    next_rev,
                    &now_str,
                    task_id.to_string(),
                    task.revision
                ],
            )
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "approve update failed"))?;
        if updated != 1 {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "concurrent modification while approving task",
            ));
        }
        append_event_in_tx(&tx, task_id, "state_changed", 0, "accepted", now)?;
        tx.commit()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "approve commit failed"))?;

        Ok(TaskRecord {
            approval_digest: Some(approved_digest.to_owned()),
            state: TaskState::Accepted,
            revision: next_rev,
            updated_at: now,
            ..task
        })
    }

    /// 条件更新从 `accepted` 领取唯一启动权（防止并发或重试重复拉起进程）。
    pub fn claim_for_execution(
        &self,
        task_id: TaskId,
        expected_revision: i64,
        now: DateTime<Utc>,
    ) -> Result<TaskRecord, DomainError> {
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed starting claim tx"))?;

        let Some(task) = fetch_task_by_id(&tx, task_id)? else {
            return Err(DomainError::invalid_argument("task not found"));
        };
        if task.state != TaskState::Accepted
            || task.revision != expected_revision
            || task.approval_digest.as_deref() != Some(task.request_digest.as_str())
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "task cannot be claimed for execution",
            ));
        }

        let next_rev = task.revision + 1;
        let now_str = now.to_rfc3339();
        let updated = tx
            .execute(
                "UPDATE tasks SET state = ?1, revision = ?2, updated_at = ?3
                 WHERE id = ?4 AND state = 'accepted' AND revision = ?5",
                params![
                    state_to_str(TaskState::Running),
                    next_rev,
                    &now_str,
                    task_id.to_string(),
                    expected_revision
                ],
            )
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "claim update failed"))?;
        if updated != 1 {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "task launch already claimed",
            ));
        }
        append_event_in_tx(&tx, task_id, "state_changed", 0, "running", now)?;
        tx.commit()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "claim commit failed"))?;

        Ok(TaskRecord {
            state: TaskState::Running,
            revision: next_rev,
            updated_at: now,
            ..task
        })
    }

    /// 按状态机合法性与乐观锁版本号推进任务状态。
    pub fn transition_state(
        &self,
        task_id: TaskId,
        expected_revision: i64,
        next_state: TaskState,
        exit_code: Option<i32>,
        now: DateTime<Utc>,
    ) -> Result<TaskRecord, DomainError> {
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "failed starting transition tx")
            })?;

        let Some(task) = fetch_task_by_id(&tx, task_id)? else {
            return Err(DomainError::invalid_argument("task not found"));
        };
        if task.revision != expected_revision {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "stale task revision",
            ));
        }
        if !task.state.can_transition_to(next_state) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                format!(
                    "illegal task transition {:?} -> {:?}",
                    task.state, next_state
                ),
            ));
        }

        let next_rev = task.revision + 1;
        let state_str = state_to_str(next_state);
        let now_str = now.to_rfc3339();
        let updated = tx
            .execute(
                "UPDATE tasks SET state = ?1, revision = ?2, exit_code = COALESCE(?3, exit_code), updated_at = ?4
                 WHERE id = ?5 AND revision = ?6",
                params![
                    state_str,
                    next_rev,
                    exit_code,
                    &now_str,
                    task_id.to_string(),
                    expected_revision
                ],
            )
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "transition update failed"))?;
        if updated != 1 {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "concurrent task transition",
            ));
        }
        append_event_in_tx(&tx, task_id, "state_changed", 0, state_str, now)?;
        tx.commit()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "transition commit failed"))?;

        Ok(TaskRecord {
            state: next_state,
            revision: next_rev,
            exit_code: exit_code.or(task.exit_code),
            updated_at: now,
            ..task
        })
    }

    /// Only the actual ProcessRunner records this before any subprocess starts.
    pub fn mark_remote_output_policy(
        &self,
        task_id: TaskId,
        now: DateTime<Utc>,
    ) -> Result<i64, DomainError> {
        self.append_event(
            task_id,
            "output_policy",
            0,
            REMOTE_OUTPUT_POLICY_VERSION,
            now,
        )
    }

    /// Never release legacy stdout/stderr rows with no prior safe-pipeline receipt.
    /// Empty logs and system state events remain queryable.
    pub fn verify_remote_output_policy(&self, task_id: TaskId) -> Result<(), DomainError> {
        let guard = self.lock()?;
        let safe:bool=guard.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM task_events e WHERE e.task_id=?1 AND e.kind IN ('stdout','stderr')) OR EXISTS(SELECT 1 FROM task_events p WHERE p.task_id=?1 AND p.kind='output_policy' AND p.payload=?2 AND p.seq<(SELECT MIN(e.seq) FROM task_events e WHERE e.task_id=?1 AND e.kind IN ('stdout','stderr')))",
            params![task_id.to_string(),REMOTE_OUTPUT_POLICY_VERSION],|r|r.get(0)
        ).map_err(|_|DomainError::new(ErrorCode::StateUnknown,"cannot verify output sanitization receipt"))?;
        if !safe {
            return Err(DomainError::new(ErrorCode::PermissionDenied,"legacy task logs lack a verified target-side sanitization receipt; inspect locally"));
        }
        Ok(())
    }

    pub fn append_event(
        &self,
        task_id: TaskId,
        kind: &str,
        offset_bytes: u64,
        payload: &str,
        now: DateTime<Utc>,
    ) -> Result<i64, DomainError> {
        let mut guard = self.lock()?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed starting event tx"))?;
        if matches!(kind, "stdout" | "stderr")
            && (now <= Utc::now() - chrono::Duration::days(1)
                || !self.output_visible(&tx, task_id)?)
        {
            // Dropped output is not a process failure. Never persist late pipe
            // bytes or let them perturb durable execution/exit receipts.
            return tx
                .query_row(
                    "SELECT COALESCE((SELECT MAX(seq) FROM task_events WHERE task_id=t.id),0) FROM tasks t WHERE t.id=?1",
                    [task_id.to_string()],
                    |r| r.get(0),
                )
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "output cursor unavailable")
                });
        }
        let seq = append_event_in_tx(&tx, task_id, kind, offset_bytes, payload, now)?;
        tx.commit()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed committing event"))?;
        Ok(seq)
    }

    /// Bounded durable task receipt facts. Absence of a process marker
    /// does not prove no process started (legacy records and crashes).
    pub fn task_receipt_facts(
        &self,
        id: TaskId,
    ) -> Result<(TaskRecord, Option<DateTime<Utc>>), DomainError> {
        let guard = self.lock()?;
        let tx = guard.unchecked_transaction().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "task receipt snapshot unavailable")
        })?;
        let record = fetch_task_by_id(&tx, id)?
            .ok_or_else(|| DomainError::invalid_argument("task not found"))?;
        let started:Option<String>=tx.query_row("SELECT created_at FROM task_events WHERE task_id=?1 AND kind='process_started' ORDER BY seq LIMIT 1",[id.to_string()],|r|r.get(0)).optional().map_err(|_|DomainError::new(ErrorCode::StateUnknown,"process receipt unavailable"))?;
        let started = started
            .map(|raw| DateTime::parse_from_rfc3339(&raw).map(|at| at.with_timezone(&Utc)))
            .transpose()
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "invalid process receipt time")
            })?;
        Ok((record, started))
    }

    pub fn read_events_after(
        &self,
        task_id: TaskId,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<TaskEvent>, DomainError> {
        let conn = self.lock()?;
        let guard = conn
            .unchecked_transaction()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "event snapshot unavailable"))?;
        let visible = self.retention_schema && self.output_visible(&guard, task_id)?;
        let capped = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
        let mut stmt = guard
            .prepare(
                "SELECT seq, kind, offset_bytes, payload, created_at
                 FROM task_events
                 WHERE task_id = ?1 AND seq > ?2 AND (?4 OR kind NOT IN ('stdout','stderr'))
                 ORDER BY seq ASC
                 LIMIT ?3",
            )
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "events prepare failed"))?;

        let rows = stmt
            .query_map(
                params![task_id.to_string(), after_seq, capped, visible],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "events query failed"))?;

        let mut out = Vec::new();
        for item in rows {
            let (seq, kind, offset_i64, payload, ts) = item
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "event row read failed"))?;
            let created_at = DateTime::parse_from_rfc3339(&ts)
                .map(|d| d.with_timezone(&Utc))
                .map_err(|_| {
                    DomainError::new(ErrorCode::InternalError, "corrupted event timestamp")
                })?;
            out.push(TaskEvent {
                task_id,
                seq,
                kind,
                offset_bytes: u64::try_from(offset_i64).unwrap_or(0),
                payload,
                created_at,
            });
        }
        Ok(out)
    }

    /// 按字节游标安全分页读取任务输出（流式扫描 DB，保持 UTF-8 字符边界完整，避免中文乱码）。
    pub fn read_output_page(
        &self,
        task_id: TaskId,
        offset: u64,
        limit: usize,
    ) -> Result<OutputPage, DomainError> {
        let connection = self.lock()?;
        // The total/flag/range must describe one SQLite read snapshot even
        // when an independent inspection connection observes a running task.
        let guard = connection.unchecked_transaction().map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "output snapshot unavailable")
        })?;
        if !self.retention_schema || !self.output_visible(&guard, task_id)? {
            return Ok(OutputPage {
                task_id,
                offset: 0,
                next_offset: 0,
                total_bytes: 0,
                truncated: false,
                data: String::new(),
            });
        }
        let truncated: bool = guard
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM task_events
                    WHERE task_id = ?1 AND kind = 'output_truncated'
                )",
                params![task_id.to_string()],
                |r| r.get(0),
            )
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "truncated flag query failed")
            })?;

        // Seek directly to the first event whose exclusive byte end exceeds
        // the requested offset. Canonical byte ends are indexed and computed
        // from the persisted (sanitized) UTF-8 text, not caller offsets.
        let total_bytes = if self.indexed_output {
            output_length(&guard, task_id)?
        } else {
            let length: i64 = guard
                .query_row(
                    "SELECT COALESCE(SUM(length(CAST(payload AS BLOB))),0) FROM task_events
                 WHERE task_id=?1 AND kind IN ('stdout','stderr')",
                    params![task_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "legacy output length unavailable")
                })?;
            u64::try_from(length).map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "invalid legacy output length")
            })?
        };
        let target_start = offset.min(total_bytes);
        let query = if self.indexed_output {
            "SELECT payload, output_end FROM task_events
             WHERE task_id = ?1 AND output_end IS NOT NULL AND output_end > ?2
             ORDER BY output_end ASC, seq ASC"
        } else {
            // Explicit read-only compatibility path: no on-disk mutation.
            "WITH legacy AS (
                SELECT payload, seq, SUM(length(CAST(payload AS BLOB))) OVER (
                 ORDER BY seq ROWS UNBOUNDED PRECEDING
                ) AS output_end FROM task_events
                WHERE task_id=?1 AND kind IN ('stdout','stderr')
             ) SELECT payload, output_end FROM legacy WHERE output_end > ?2
             ORDER BY output_end, seq"
        };
        let mut stmt = guard
            .prepare(query)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "output prepare failed"))?;
        let mut rows = stmt
            .query(params![
                task_id.to_string(),
                i64::try_from(target_start).unwrap_or(i64::MAX)
            ])
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "output query failed"))?;

        if limit == 0 {
            return Ok(OutputPage {
                task_id,
                offset: target_start,
                next_offset: target_start,
                total_bytes,
                truncated,
                data: String::new(),
            });
        }
        let mut page_start: Option<u64> = None;
        let mut collected = String::new();
        let mut collected_bytes: usize = 0;

        while let Some(row) = rows
            .next()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "output row read failed"))?
        {
            let payload: String = row.get(0).map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "output payload decode failed")
            })?;
            let end: i64 = row.get(1).map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "output end decode failed")
            })?;
            let cursor_bytes = u64::try_from(end)
                .ok()
                .and_then(|value| value.checked_sub(payload.len() as u64))
                .ok_or_else(|| {
                    DomainError::new(ErrorCode::StateUnknown, "invalid output byte index")
                })?;
            let bytes = payload.as_bytes();
            let mut local_idx = if cursor_bytes < target_start {
                usize::try_from(target_start - cursor_bytes)
                    .unwrap_or(bytes.len())
                    .min(bytes.len())
            } else {
                0
            };
            // 若起始偏移落在多字节 UTF-8 字符中间，对齐到该字符之后或当前合法边界
            while local_idx < bytes.len() && !payload.is_char_boundary(local_idx) {
                local_idx += 1;
            }

            if page_start.is_none() && local_idx < bytes.len() {
                page_start =
                    Some(cursor_bytes.saturating_add(u64::try_from(local_idx).unwrap_or(0)));
            }

            if local_idx < bytes.len() {
                let tail = &payload[local_idx..];
                for ch in tail.chars() {
                    let ch_len = ch.len_utf8();
                    // 若 limit 为 0 则不取；若当前页为空且单字符大于 limit，仍完整返回该字符以保证游标前进且不乱码
                    if collected_bytes > 0 && collected_bytes.saturating_add(ch_len) > limit {
                        let start_off = page_start.unwrap_or(target_start);
                        return Ok(OutputPage {
                            task_id,
                            offset: start_off,
                            next_offset: start_off
                                .saturating_add(u64::try_from(collected_bytes).unwrap_or(0)),
                            total_bytes,
                            truncated,
                            data: collected,
                        });
                    }
                    collected.push(ch);
                    collected_bytes = collected_bytes.saturating_add(ch_len);
                    if collected_bytes >= limit {
                        let start_off = page_start.unwrap_or(target_start);
                        return Ok(OutputPage {
                            task_id,
                            offset: start_off,
                            next_offset: start_off
                                .saturating_add(u64::try_from(collected_bytes).unwrap_or(0)),
                            total_bytes,
                            truncated,
                            data: collected,
                        });
                    }
                }
            }
        }

        let start_off = page_start.unwrap_or(total_bytes);
        Ok(OutputPage {
            task_id,
            offset: start_off,
            next_offset: start_off.saturating_add(u64::try_from(collected_bytes).unwrap_or(0)),
            total_bytes,
            truncated,
            data: collected,
        })
    }

    pub fn list_audit_events(&self, limit: usize) -> Result<Vec<AuditEvent>, DomainError> {
        let guard = self.lock()?;
        let capped = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
        let mut stmt = guard
            .prepare(
                "SELECT id, actor, action, decision, result, at
                 FROM audit WHERE unixepoch(at)+2592000>unixepoch('now') ORDER BY rowid DESC LIMIT ?1",
            )
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "audit prepare failed"))?;

        let rows = stmt
            .query_map(params![capped], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "audit query failed"))?;

        let mut out = Vec::new();
        for item in rows {
            let (id_s, actor, action, decision, result, at_s) =
                item.map_err(|_| DomainError::new(ErrorCode::InternalError, "audit row failed"))?;
            let event_id = uuid::Uuid::parse_str(&id_s)
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "corrupted audit id"))?;
            let at = DateTime::parse_from_rfc3339(&at_s)
                .map(|d| d.with_timezone(&Utc))
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "corrupted audit time"))?;
            out.push(AuditEvent {
                event_id,
                actor,
                action,
                decision,
                result,
                at,
            });
        }
        Ok(out)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, DomainError> {
        self.conn
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "target db lock poisoned"))
    }
}

impl AuditSink for TargetStore {
    fn record(&self, event: AuditEvent) -> Result<(), DomainError> {
        let guard = self.lock()?;
        guard
            .execute(
                "INSERT INTO audit (id, actor, action, decision, result, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    event.event_id.to_string(),
                    event.actor,
                    event.action,
                    event.decision,
                    event.result,
                    event.at.to_rfc3339()
                ],
            )
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed recording audit"))?;
        Ok(())
    }
}

fn output_length(conn: &Connection, task_id: TaskId) -> Result<u64, DomainError> {
    let end: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(output_end), 0) FROM task_events
         WHERE task_id = ?1 AND output_end IS NOT NULL",
            params![task_id.to_string()],
            |row| row.get(0),
        )
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "output length query failed"))?;
    u64::try_from(end)
        .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "invalid output length"))
}

fn append_event_in_tx(
    conn: &Connection,
    task_id: TaskId,
    kind: &str,
    offset_bytes: u64,
    payload: &str,
    now: DateTime<Utc>,
) -> Result<i64, DomainError> {
    let next_seq: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM task_events WHERE task_id = ?1",
            params![task_id.to_string()],
            |r| r.get(0),
        )
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed computing event seq"))?;
    conn.execute(
        "INSERT INTO task_events (task_id, seq, kind, offset_bytes, payload, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            task_id.to_string(),
            next_seq,
            kind,
            i64::try_from(offset_bytes).unwrap_or(i64::MAX),
            payload,
            now.to_rfc3339()
        ],
    )
    .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed inserting task event"))?;
    Ok(next_seq)
}

fn fetch_task_binding(conn: &Connection, id: TaskId) -> Result<Option<TaskBinding>, DomainError> {
    let row = conn
        .query_row(
            "SELECT peer_key_sha256,grant_epoch FROM task_execution_bindings WHERE task_id=?1",
            params![id.to_string()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "task binding read failed"))?;
    row.map(|(peer_key_sha256, epoch)| {
        let binding = TaskBinding {
            peer_key_sha256,
            grant_epoch: SessionId::parse(&epoch)?,
        };
        binding.validate()?;
        Ok(binding)
    })
    .transpose()
}
fn reject_cross_session_request(
    conn: &Connection,
    peer: DeviceId,
    request: RequestId,
) -> Result<(), DomainError> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE peer_id=?1 AND request_id=?2)",
            params![peer.to_string(), request.to_string()],
            |r| r.get(0),
        )
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "task replay guard failed"))?;
    if exists {
        return Err(DomainError::new(ErrorCode::RequestConflict,"request id previously used by this device; recover by explicit historical approval; no replay"));
    }
    Ok(())
}

fn fetch_task_by_key(
    conn: &Connection,
    peer_id: DeviceId,
    session_id: SessionId,
    request_id: RequestId,
) -> Result<Option<TaskRecord>, DomainError> {
    let row = conn
        .query_row(
            "SELECT id, peer_id, session_id, request_id, action_name, request_digest, approval_digest,
                    state, revision, exit_code, created_at, updated_at
             FROM tasks
             WHERE peer_id = ?1 AND session_id = ?2 AND request_id = ?3",
            params![
                peer_id.to_string(),
                session_id.to_string(),
                request_id.to_string()
            ],
            decode_task_row,
        )
        .optional()
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lookup by key failed"))?;
    row.transpose()
}

fn fetch_task_by_id(conn: &Connection, task_id: TaskId) -> Result<Option<TaskRecord>, DomainError> {
    let row = conn
        .query_row(
            "SELECT id, peer_id, session_id, request_id, action_name, request_digest, approval_digest,
                    state, revision, exit_code, created_at, updated_at
             FROM tasks WHERE id = ?1",
            params![task_id.to_string()],
            decode_task_row,
        )
        .optional()
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lookup by id failed"))?;
    row.transpose()
}

fn decode_task_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<TaskRecord, DomainError>> {
    let id_s: String = r.get(0)?;
    let peer_s: String = r.get(1)?;
    let sess_s: String = r.get(2)?;
    let req_s: String = r.get(3)?;
    let action_name: String = r.get(4)?;
    let request_digest: String = r.get(5)?;
    let approval_digest: Option<String> = r.get(6)?;
    let state_s: String = r.get(7)?;
    let revision: i64 = r.get(8)?;
    let exit_code: Option<i32> = r.get(9)?;
    let created_s: String = r.get(10)?;
    let updated_s: String = r.get(11)?;

    let parsed = (|| -> Result<TaskRecord, DomainError> {
        Ok(TaskRecord {
            id: TaskId::parse(&id_s)?,
            peer_id: DeviceId::parse(&peer_s)?,
            session_id: SessionId::parse(&sess_s)?,
            request_id: RequestId::parse(&req_s)?,
            action_name,
            request_digest,
            approval_digest,
            state: str_to_state(&state_s)?,
            revision,
            exit_code,
            created_at: DateTime::parse_from_rfc3339(&created_s)
                .map(|d| d.with_timezone(&Utc))
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "corrupted created_at"))?,
            updated_at: DateTime::parse_from_rfc3339(&updated_s)
                .map(|d| d.with_timezone(&Utc))
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "corrupted updated_at"))?,
        })
    })();
    Ok(parsed)
}

fn state_to_str(state: TaskState) -> &'static str {
    match state {
        TaskState::Pending => "pending",
        TaskState::AwaitingApproval => "awaiting_approval",
        TaskState::Accepted => "accepted",
        TaskState::Running => "running",
        TaskState::Cancelling => "cancelling",
        TaskState::Succeeded => "succeeded",
        TaskState::Failed => "failed",
        TaskState::Denied => "denied",
        TaskState::Expired => "expired",
        TaskState::Cancelled => "cancelled",
        TaskState::Unknown => "unknown",
    }
}

fn str_to_state(s: &str) -> Result<TaskState, DomainError> {
    match s {
        "pending" => Ok(TaskState::Pending),
        "awaiting_approval" => Ok(TaskState::AwaitingApproval),
        "accepted" => Ok(TaskState::Accepted),
        "running" => Ok(TaskState::Running),
        "cancelling" => Ok(TaskState::Cancelling),
        "succeeded" => Ok(TaskState::Succeeded),
        "failed" => Ok(TaskState::Failed),
        "denied" => Ok(TaskState::Denied),
        "expired" => Ok(TaskState::Expired),
        "cancelled" => Ok(TaskState::Cancelled),
        "unknown" => Ok(TaskState::Unknown),
        _ => Err(DomainError::new(
            ErrorCode::InternalError,
            "unknown task state in storage",
        )),
    }
}

fn run_migrations(conn: &Connection) -> Result<(), DomainError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL
         );",
    )
    .map_err(|_| DomainError::new(ErrorCode::InternalError, "target migrations table failed"))?;

    let applied_v1: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 1)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "target migration check failed"))?;

    if !applied_v1 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE tasks (
                 id TEXT PRIMARY KEY,
                 peer_id TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 request_id TEXT NOT NULL,
                 action_name TEXT NOT NULL,
                 request_digest TEXT NOT NULL,
                 approval_digest TEXT,
                 state TEXT NOT NULL,
                 revision INTEGER NOT NULL DEFAULT 1,
                 exit_code INTEGER,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 UNIQUE(peer_id, session_id, request_id)
             );
             CREATE INDEX idx_tasks_session ON tasks(session_id, created_at);
             CREATE TABLE task_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                 seq INTEGER NOT NULL,
                 kind TEXT NOT NULL,
                 offset_bytes INTEGER NOT NULL DEFAULT 0,
                 payload TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 UNIQUE(task_id, seq)
             );
             CREATE INDEX idx_task_events_cursor ON task_events(task_id, seq);
             CREATE TABLE audit (
                 id TEXT PRIMARY KEY,
                 actor TEXT NOT NULL,
                 action TEXT NOT NULL,
                 decision TEXT NOT NULL,
                 result TEXT NOT NULL,
                 at TEXT NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES (1, datetime('now'));
             COMMIT;",
        )
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "target v1 migration failed"))?;
    }
    let applied_v2: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 2)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "task binding migration check failed",
            )
        })?;
    if !applied_v2 {
        conn.execute_batch(
            "BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS task_execution_bindings (
            task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
            peer_key_sha256 TEXT NOT NULL CHECK(length(peer_key_sha256)=64),
            grant_epoch TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_tasks_peer_request ON tasks(peer_id,request_id);
        INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(2,datetime('now'));
        COMMIT;",
        )
        .map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "task execution binding migration failed",
            )
        })?;
    }
    transfer_grants::migrate(conn)?;
    pull_receipts::migrate(conn)?;
    auto_push_receipts::migrate(conn)?;
    transfer_owner_control::migrate(conn)?;
    change_receipts::migrate(conn)?;
    let v8 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=8)",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "task evidence migration unavailable",
            )
        })?;
    if !v8 {
        conn.execute_batch("BEGIN IMMEDIATE; CREATE INDEX IF NOT EXISTS idx_task_process_started ON task_events(task_id,seq) WHERE kind='process_started'; INSERT OR IGNORE INTO schema_migrations(version,applied_at) VALUES(8,datetime('now')); COMMIT;").map_err(|_|DomainError::new(ErrorCode::StateUnknown,"task evidence migration failed"))?;
    }
    let tx = rusqlite::Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(
        |_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "output index migration lock unavailable",
            )
        },
    )?;
    let applied_v6: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=6)",
            [],
            |row| row.get(0),
        )
        .map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "output index migration check failed",
            )
        })?;
    if !applied_v6 {
        tx.execute_batch(
            "ALTER TABLE task_events ADD COLUMN output_end INTEGER
               CHECK(output_end IS NULL OR (typeof(output_end)='integer' AND output_end>=0));
             WITH ends AS MATERIALIZED (
               SELECT id, SUM(length(CAST(payload AS BLOB))) OVER (
                 PARTITION BY task_id ORDER BY seq ROWS UNBOUNDED PRECEDING
               ) AS byte_end
               FROM task_events WHERE kind IN ('stdout', 'stderr')
             )
             UPDATE task_events SET output_end = (SELECT byte_end FROM ends WHERE ends.id=task_events.id)
             WHERE kind IN ('stdout','stderr');
             CREATE INDEX idx_task_output_end ON task_events(task_id, output_end, seq)
               WHERE output_end IS NOT NULL;
             CREATE INDEX idx_task_output_truncated ON task_events(task_id)
               WHERE kind='output_truncated';
             CREATE TRIGGER task_output_end_after_insert AFTER INSERT ON task_events
               WHEN NEW.kind IN ('stdout','stderr') AND NEW.output_end IS NULL
               BEGIN
                 UPDATE task_events SET output_end =
                   COALESCE((SELECT MAX(output_end) FROM task_events
                      WHERE task_id=NEW.task_id AND output_end IS NOT NULL),0)
                   + length(CAST(NEW.payload AS BLOB))
                 WHERE id=NEW.id;
               END;
             INSERT INTO schema_migrations(version,applied_at) VALUES(6,datetime('now'));",
        ).map_err(|_| DomainError::new(ErrorCode::InternalError, "output index migration failed"))?;
    }

    output_retention::migrate(&tx)?;
    // The UNIQUE(task_id,seq) autoindex already serves ordered event paging.
    // DDL and the version marker commit or roll back together, including on reopen.
    let applied_v11: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=11)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "task cursor migration check failed",
            )
        })?;
    if !applied_v11 {
        tx.execute_batch(
            "DROP INDEX IF EXISTS idx_task_events_cursor;
            INSERT INTO schema_migrations(version,applied_at) VALUES(11,datetime('now'));",
        )
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "task cursor migration failed"))?;
    }
    tx.commit().map_err(|_| {
        DomainError::new(
            ErrorCode::StateUnknown,
            "output index migration commit failed",
        )
    })?;
    Ok(())
}
