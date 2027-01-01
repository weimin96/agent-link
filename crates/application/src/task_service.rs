//! 幂等任务编排服务（B05/B06）：
//! 结合 TargetStore（幂等登记 + 审批摘要绑定 + CAS 启动权）、ActionRegistry 与 ProcessRunner，
//! 保证提交确认丢失、网络重试或中继重启均不会导致同一 `request_id` 重复执行。

use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, RequestId, SessionId, TaskId, TaskState,
};
use agentlink_identity::LocalSessionAuthority;
use agentlink_runtime::{ActionRegistry, ExecutionConfig, ExecutionResult, ProcessRunner};
use agentlink_storage::{
    compute_request_digest, OutputPage, RegistrationOutcome, TargetStore, TaskBinding, TaskEvent,
    TaskRecord,
};
use chrono::Utc;
use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

pub struct TaskOrchestrator {
    store: Arc<TargetStore>,
    registry: Arc<ActionRegistry>,
    runner: ProcessRunner,
    unresolved: Arc<Mutex<HashSet<TaskId>>>,
}

impl TaskOrchestrator {
    #[must_use]
    pub fn new(store: Arc<TargetStore>, registry: Arc<ActionRegistry>) -> Self {
        let runner = ProcessRunner::new(Arc::clone(&store));
        Self {
            store,
            registry,
            runner,
            unresolved: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// 幂等提交并按目标端审批执行：
    /// - 首次提交：校验会话权限 -> 校验预定义动作 -> 幂等登记 -> 审批 -> 条件领取启动权 -> 执行
    /// - 重复提交（同 `request_id` + 同摘要）：直接返回已有任务记录，**绝不重复启动进程**
    /// - 冲突提交（同 `request_id` + 异摘要）：返回 `RequestConflict` (exit 9)
    #[allow(clippy::too_many_arguments)]
    pub async fn submit_and_execute(
        &self,
        authority: &LocalSessionAuthority,
        peer_id: DeviceId,
        session_id: SessionId,
        request_id: RequestId,
        action_name: &str,
        args: &[String],
        owner_approved: bool,
        exec_cfg: &ExecutionConfig,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<(TaskRecord, Option<ExecutionResult>), DomainError> {
        let (def, argv) = self.registry.resolve(action_name, args)?;
        authority.authorize(session_id, peer_id, def.required_capability)?;

        let digest = compute_request_digest(action_name, args);
        let (record, outcome) =
            self.register_or_replay(peer_id, session_id, request_id, action_name, &digest, true)?;

        // 幂等去重：该 request_id 已登记过，绝不重复启动
        if outcome == RegistrationOutcome::Deduplicated {
            return Ok((self.project_outcome(record)?, None));
        }

        if !owner_approved {
            let denied = self.store.transition_state(
                record.id,
                record.revision,
                TaskState::Denied,
                None,
                Utc::now(),
            )?;
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                format!("task {} denied by target owner", denied.id),
            ));
        }

        let accepted = self.store.approve_task(record.id, &digest, Utc::now())?;
        let running = self
            .store
            .claim_for_execution(accepted.id, accepted.revision, Utc::now())?;

        let result = self
            .execute_claimed(
                &running,
                &def.program,
                &argv,
                def.working_dir.as_deref(),
                exec_cfg,
                cancel_rx,
            )
            .await?;
        Ok((self.get_status(running.id)?, Some(result)))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_or_replay(
        &self,
        peer: DeviceId,
        session: SessionId,
        request: RequestId,
        action: &str,
        digest: &str,
        allow_new: bool,
    ) -> Result<(TaskRecord, RegistrationOutcome), DomainError> {
        if let Some(record) = self.store.lookup_request(peer, session, request, digest)? {
            return Ok((
                self.project_outcome(record)?,
                RegistrationOutcome::Deduplicated,
            ));
        }
        if !allow_new {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "target concurrent task limit reached",
            ));
        }
        self.ensure_new_tasks_allowed()?;
        self.store
            .register_task(peer, session, request, action, digest, Utc::now())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_or_replay_bound(
        &self,
        peer: DeviceId,
        session: SessionId,
        request: RequestId,
        action: &str,
        digest: &str,
        allow_new: bool,
        binding: &TaskBinding,
    ) -> Result<(TaskRecord, RegistrationOutcome), DomainError> {
        if let Some(record) = self
            .store
            .lookup_bound_request(peer, session, request, digest, binding)?
        {
            return Ok((
                self.project_outcome(record)?,
                RegistrationOutcome::Deduplicated,
            ));
        }
        if !allow_new {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "target concurrent task limit reached",
            ));
        }
        self.ensure_new_tasks_allowed()?;
        self.store
            .register_bound_task(peer, session, request, action, digest, Utc::now(), binding)
    }

    pub fn get_bound_status(
        &self,
        task_id: TaskId,
        session: SessionId,
        peer: DeviceId,
        binding: &TaskBinding,
    ) -> Result<TaskRecord, DomainError> {
        self.get_grant_status(task_id, peer, binding, Some(session))
    }

    pub fn get_historical_status(
        &self,
        task_id: TaskId,
        peer: DeviceId,
        binding: &TaskBinding,
    ) -> Result<TaskRecord, DomainError> {
        self.get_grant_status(task_id, peer, binding, None)
    }

    fn get_grant_status(
        &self,
        task_id: TaskId,
        peer: DeviceId,
        binding: &TaskBinding,
        current_session: Option<SessionId>,
    ) -> Result<TaskRecord, DomainError> {
        let denied = || {
            DomainError::new(
                ErrorCode::PermissionDenied,
                "task unavailable for this authenticated grant",
            )
        };
        let unavailable = |_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "task state or binding storage unavailable",
            )
        };
        let task = self
            .store
            .get_task(task_id)
            .map_err(unavailable)?
            .filter(|r| r.peer_id == peer)
            .ok_or_else(denied)?;
        let saved = self
            .store
            .get_task_binding(task_id)
            .map_err(unavailable)?
            .ok_or_else(denied)?;
        if saved.peer_key_sha256 != binding.peer_key_sha256
            || match current_session {
                Some(session) => {
                    task.session_id != session || saved.grant_epoch != binding.grant_epoch
                }
                None => saved.grant_epoch == binding.grant_epoch,
            }
        {
            return Err(denied());
        }
        self.project_outcome(task)
    }

    /// All actual execution paths report unconfirmed terminal receipts to one
    /// shared fault book. No worker may leave a stale Running row masquerading
    /// as live work after its execution ended.
    pub async fn execute_claimed(
        &self,
        running: &TaskRecord,
        program: &str,
        args: &[String],
        working_dir: Option<&Path>,
        exec_cfg: &ExecutionConfig,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<ExecutionResult, DomainError> {
        let result = self
            .runner
            .run_task(
                running.id,
                running.revision,
                program,
                args,
                working_dir,
                exec_cfg,
                cancel_rx,
            )
            .await;
        if matches!(&result,Err(e) if e.code()==ErrorCode::StateUnknown) {
            self.note_unconfirmed(running.id)?;
        }
        result
    }

    /// Record uncertainty first, attempt durable reconciliation if the exact
    /// task row can still be read. Unresolved writes never allow new launches.
    pub fn note_unconfirmed(&self, id: TaskId) -> Result<(), DomainError> {
        self.unresolved
            .lock()
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "task outcome tracking unavailable")
            })?
            .insert(id);
        if let Ok(Some(record)) = self.store.get_task(id) {
            let _ = self.project_outcome(record)?;
        }
        Ok(())
    }

    pub fn ensure_new_tasks_allowed(&self) -> Result<(), DomainError> {
        let ids = self
            .unresolved
            .lock()
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "task outcome tracking unavailable")
            })?
            .iter()
            .copied()
            .collect::<Vec<_>>();
        for id in ids {
            if let Ok(Some(record)) = self.store.get_task(id) {
                let _ = self.project_outcome(record)?;
            }
        }
        if !self
            .unresolved
            .lock()
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "task outcome tracking unavailable")
            })?
            .is_empty()
        {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "previous task outcome not durably confirmed; new task launch paused",
            ));
        }
        Ok(())
    }

    fn project_outcome(&self, mut record: TaskRecord) -> Result<TaskRecord, DomainError> {
        let outstanding = self
            .unresolved
            .lock()
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "task outcome tracking unavailable")
            })?
            .contains(&record.id);
        if !outstanding {
            return Ok(record);
        }
        if !record.state.is_terminal() && record.state != TaskState::Unknown {
            if record.state.can_transition_to(TaskState::Unknown) {
                match self.store.transition_state(
                    record.id,
                    record.revision,
                    TaskState::Unknown,
                    None,
                    Utc::now(),
                ) {
                    Ok(updated) => record = updated,
                    Err(_) => {
                        // The DB may be read-only or locked. Return the known
                        // in-memory uncertainty, not a fabricated successful
                        // receipt or an invented new persisted revision.
                        record.state = TaskState::Unknown;
                        record.exit_code = None;
                        return Ok(record);
                    }
                }
            } else {
                record.state = TaskState::Unknown;
                record.exit_code = None;
                return Ok(record);
            }
        }
        self.unresolved
            .lock()
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "task outcome tracking unavailable")
            })?
            .remove(&record.id);
        Ok(record)
    }

    pub fn get_status(&self, task_id: TaskId) -> Result<TaskRecord, DomainError> {
        let record = self
            .store
            .get_task(task_id)
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "task state storage unavailable")
            })?
            .ok_or_else(|| DomainError::invalid_argument("task not found"))?;
        self.project_outcome(record)
    }

    /// Project factual evidence without elevating an in-memory unknown
    /// outcome to a durable receipt. Legacy task records never invent starts.
    pub fn execution_evidence(
        &self,
        observed: &TaskRecord,
    ) -> agentlink_protocol::TaskExecutionEvidence {
        task_execution_evidence(&self.store, observed)
    }
    pub fn read_logs_page(
        &self,
        task_id: TaskId,
        offset: u64,
        limit: usize,
    ) -> Result<OutputPage, DomainError> {
        self.store.verify_remote_output_policy(task_id)?;
        self.store.read_output_page(task_id, offset, limit)
    }

    /// Bounded search of policy-verified persisted UTF-8 output.
    pub fn search_logs(
        &self,
        task_id: TaskId,
        request: &agentlink_protocol::LogSearchRequest,
    ) -> Result<agentlink_protocol::LogSearchPage, DomainError> {
        if request.query.is_empty() || request.query.len() > 256 {
            return Err(DomainError::invalid_argument(
                "search must be 1–256 UTF-8 bytes",
            ));
        }
        let page = self.read_logs_page(task_id, request.offset, 64 * 1024)?;
        let end = request.end.unwrap_or(page.total_bytes);
        if end > page.total_bytes || request.offset > end || page.offset != request.offset {
            return Err(DomainError::invalid_argument(
                "search cursor or snapshot changed",
            ));
        }
        let mut len = page.data.len().min((end - page.offset) as usize);
        if !page.data.is_char_boundary(len) {
            return Err(DomainError::invalid_argument(
                "search end is not a UTF-8 boundary",
            ));
        }
        let text = &page.data[..len];
        if page.next_offset < end {
            len = len.saturating_sub(request.query.len() - 1);
            while !text.is_char_boundary(len) {
                len -= 1;
            }
        }
        let mut matches = Vec::new();
        let mut next = len;
        for (at, matched) in text.match_indices(&request.query) {
            if at >= len {
                break;
            }
            matches.push(page.offset + at as u64);
            next = next.max(at + matched.len());
            if matches.len() == 128 {
                next = at + matched.len();
                break;
            }
        }
        Ok(agentlink_protocol::LogSearchPage {
            offset: page.offset,
            next_offset: page.offset + next as u64,
            end,
            matches,
            truncated: page.truncated,
        })
    }

    pub fn read_events_jsonl(
        &self,
        task_id: TaskId,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<TaskEvent>, DomainError> {
        self.store.verify_remote_output_policy(task_id)?;
        let events = self.store.read_events_after(task_id, after_seq, limit)?;
        if events.iter().any(|event| {
            !matches!(
                event.kind.as_str(),
                "state_changed"
                    | "owner_restart"
                    | "output_policy"
                    | "process_started"
                    | "stdout"
                    | "stderr"
                    | "output_truncated"
            )
        }) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "unverified local event type; inspect locally",
            ));
        }
        Ok(events)
    }

    /// 辅助检查：用于验证仅具备 Diagnostics 的会话无法运行高权限 PredefinedAction。
    #[must_use]
    pub fn required_capability(&self, action_name: &str) -> Option<Capability> {
        self.registry
            .resolve(action_name, &[])
            .ok()
            .map(|(def, _)| def.required_capability)
    }

    #[must_use]
    pub fn list_action_definitions(&self) -> Vec<agentlink_runtime::ActionDefinition> {
        self.registry.list()
    }

    #[must_use]
    pub fn store(&self) -> &Arc<TargetStore> {
        &self.store
    }

    #[must_use]
    pub fn registry(&self) -> &Arc<ActionRegistry> {
        &self.registry
    }
}

/// Read-only projection shared by the authenticated target and local inspector.
pub fn task_execution_evidence(
    store: &TargetStore,
    observed: &TaskRecord,
) -> agentlink_protocol::TaskExecutionEvidence {
    let facts = store.task_receipt_facts(observed.id).ok();
    let matched = facts.as_ref().is_some_and(|(record, _)| {
        record.state == observed.state
            && record.revision == observed.revision
            && record.exit_code == observed.exit_code
    });
    let terminal = matched && observed.state.is_terminal() && observed.state != TaskState::Unknown;
    let output = store
        .verify_remote_output_policy(observed.id)
        .and_then(|()| store.read_output_page(observed.id, 0, 0))
        .ok();
    agentlink_protocol::TaskExecutionEvidence {
        ordinary_fixed_action: facts.as_ref().filter(|_| matched).map(|(record, _)| {
            record.request_digest
                == agentlink_storage::compute_request_digest(&record.action_name, &[])
        }),
        request_id: observed.request_id,
        action_name: observed.action_name.clone(),
        approval_confirmed: facts
            .as_ref()
            .map(|(record, _)| record.approval_digest.as_ref() == Some(&record.request_digest)),
        process_started_at: facts.as_ref().and_then(|(_, at)| *at),
        state_matches_persisted: matched,
        terminal_recorded_at: terminal.then_some(observed.updated_at),
        successful_exit: if terminal {
            observed
                .exit_code
                .map(|code| observed.state == TaskState::Succeeded && code == 0)
        } else {
            None
        },
        saved_output_bytes: output.as_ref().map(|p| p.total_bytes),
        output_truncated: output.as_ref().map(|p| p.truncated),
    }
}
