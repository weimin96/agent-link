//! Owner-local task observation, session binding, and bounded log caches.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopTaskDto {
    pub history_read_only: bool,
    pub peer_device_id: DeviceId,
    pub request_id: Option<RequestId>,
    pub original_session_id: Option<SessionId>,
    pub id: String,
    pub name: String,
    pub device_alias: String,
    pub state: String,
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub evidence: Option<devbridge_protocol::TaskExecutionEvidence>,
    pub truncated: bool,
    pub remote_truncated: bool,
    pub cache_truncated: bool,
    pub log_start_offset: u64,
    pub total_output_bytes: Option<u64>,
    pub logs: Vec<String>,
    pub next_offset: u64,
    pub session_id: SessionId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRefreshDto {
    pub has_more: bool,
    pub latest_unavailable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedTaskLogDelta {
    pub start_offset: u64,
    pub next_offset: u64,
    pub from_offset: u64,
    pub reset: bool,
    pub chunks: Vec<String>,
}
const TASK_LOG_PAGE_BYTES: usize = 8192;
const TASK_LOG_MAX_PAGES: usize = 8;
const TASK_LOG_TAIL_BYTES: u64 = 32 * 1024;
const TASK_LOG_CACHE_BYTES: usize = 128 * 1024;
const ALL_TASK_LOG_CACHE_BYTES: usize = 1024 * 1024;

impl DesktopTaskDto {
    pub(super) fn metadata(&self) -> Self {
        Self {
            history_read_only: self.history_read_only,
            peer_device_id: self.peer_device_id,
            request_id: self.request_id,
            original_session_id: self.original_session_id,
            id: self.id.clone(),
            name: self.name.clone(),
            device_alias: self.device_alias.clone(),
            state: self.state.clone(),
            exit_code: self.exit_code,
            evidence: self.evidence.clone(),
            truncated: self.truncated,
            remote_truncated: self.remote_truncated,
            cache_truncated: self.cache_truncated,
            log_start_offset: self.log_start_offset,
            total_output_bytes: self.total_output_bytes,
            logs: Vec::new(),
            next_offset: self.next_offset,
            session_id: self.session_id,
        }
    }

    fn discard_first_log_chunk(&mut self) {
        if !self.logs.is_empty() {
            let bytes = self.logs.remove(0).len() as u64;
            self.log_start_offset = self.log_start_offset.saturating_add(bytes);
            self.cache_truncated = true;
            self.truncated = true;
        }
    }

    fn cache_bytes(&self) -> usize {
        self.logs.iter().map(String::len).sum()
    }
}

fn enforce_task_log_budget(tasks: &mut [DesktopTaskDto], selected: (SessionId, TaskId)) {
    let task_id = selected.1.to_string();
    let index = tasks
        .iter()
        .position(|task| task.session_id == selected.0 && task.id == task_id);
    if let Some(i) = index {
        while tasks[i].cache_bytes() > TASK_LOG_CACHE_BYTES {
            tasks[i].discard_first_log_chunk();
        }
    }
    // Keep the recently refreshed task, drop oldest historical caches first.
    let mut total: usize = tasks.iter().map(DesktopTaskDto::cache_bytes).sum();
    for (i, task) in tasks.iter_mut().enumerate() {
        if Some(i) == index {
            continue;
        }
        while total > ALL_TASK_LOG_CACHE_BYTES && !task.logs.is_empty() {
            let removed = task.logs[0].len();
            task.discard_first_log_chunk();
            total = total.saturating_sub(removed);
        }
        if total <= ALL_TASK_LOG_CACHE_BYTES {
            break;
        }
    }
}

impl DesktopAppCore {
    pub fn get_cached_task_log(
        &self,
        caller_user: &str,
        session_id: SessionId,
        task_id: TaskId,
        known_end: Option<u64>,
    ) -> Result<CachedTaskLogDelta, DomainError> {
        self.guard.verify_caller(caller_user)?;
        let tasks = self
            .tasks
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "task state unavailable"))?;
        let task = tasks
            .iter()
            .find(|t| t.session_id == session_id && t.id == task_id.to_string())
            .ok_or_else(|| DomainError::new(ErrorCode::InvalidArgument, "cached task not found"))?;
        let mut from = known_end
            .filter(|end| *end >= task.log_start_offset && *end <= task.next_offset)
            .unwrap_or(task.log_start_offset);
        let mut reset = known_end != Some(from);
        let mut chunks = Vec::new();
        let mut cursor = task.log_start_offset;
        for chunk in &task.logs {
            let end = cursor.saturating_add(chunk.len() as u64);
            if from < end {
                let skip = from.saturating_sub(cursor) as usize;
                if !chunk.is_char_boundary(skip) {
                    reset = true;
                    break;
                }
                chunks.push(chunk[skip..].to_owned());
            }
            cursor = end;
        }
        if reset {
            from = task.log_start_offset;
            chunks = task.logs.clone();
        }
        Ok(CachedTaskLogDelta {
            start_offset: task.log_start_offset,
            next_offset: task.next_offset,
            from_offset: from,
            reset,
            chunks,
        })
    }

    pub async fn remote_run_task(
        &self,
        caller: &str,
        action: String,
        request_id: RequestId,
    ) -> Result<String, DomainError> {
        self.remote_run_task_for(caller, None, action, request_id)
            .await
            .map(|receipt| receipt.task_id.to_string())
    }
    pub(super) async fn remote_run_task_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        action: String,
        request_id: RequestId,
    ) -> Result<devbridge_protocol::TaskAcceptedBody, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        // Retain only the request identifier in the local audit before any
        // network side effect, so a lost response or app restart can recover it.
        let audit = self.audit.clone();
        let session_id = controller.session_id;
        tokio::task::spawn_blocking(move || {
            audit.record_scoped(
                AuditEvent {
                    event_id: Uuid::new_v4(),
                    actor: "local-controller".to_owned(),
                    action: "task.request".to_owned(),
                    decision: "prepared_not_confirmed".to_owned(),
                    result: request_id.to_string(),
                    at: Utc::now(),
                },
                session_id,
                Some(request_id),
            )
        })
        .await
        .map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "local request receipt unavailable")
        })??;
        let result = controller.submit_task(request_id, &action, vec![]).await?;
        let mut tasks = self
            .tasks
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lock poisoned"))?;
        let id = result.task_id.to_string();
        if !tasks
            .iter()
            .any(|t| t.id == id && t.session_id == controller.session_id)
        {
            tasks.push(DesktopTaskDto {
                history_read_only: false,
                peer_device_id: controller.target_device_id,
                request_id: Some(request_id),
                original_session_id: None,
                id: id.clone(),
                name: action,
                device_alias: controller.target_fingerprint.clone(),
                state: task_state_label(result.state),
                exit_code: None,
                evidence: None,
                truncated: false,
                remote_truncated: false,
                cache_truncated: false,
                log_start_offset: 0,
                total_output_bytes: None,
                logs: vec![],
                next_offset: 0,
                session_id: controller.session_id,
            });
        }
        Ok(result)
    }
    pub async fn remote_request_task_history(
        &self,
        caller: &str,
        task_id: TaskId,
    ) -> Result<String, DomainError> {
        self.remote_request_task_history_for(caller, None, task_id)
            .await
    }
    pub(super) async fn remote_request_task_history_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        task_id: TaskId,
    ) -> Result<String, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let grant = controller.request_task_history(task_id).await?;
        self.add_history_task(
            &controller,
            grant.task_id,
            grant.action_name,
            grant.state,
            grant.exit_code,
            grant.original_session_id,
            None,
        )
    }
    pub async fn remote_request_task_history_by_request(
        &self,
        caller: &str,
        original_request_id: RequestId,
    ) -> Result<String, DomainError> {
        self.remote_request_task_history_by_request_for(caller, None, original_request_id)
            .await
    }
    pub(super) async fn remote_request_task_history_by_request_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        original_request_id: RequestId,
    ) -> Result<String, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let grant = controller
            .request_task_history_by_request(original_request_id)
            .await?;
        self.add_history_task(
            &controller,
            grant.task_id,
            grant.action_name,
            grant.state,
            grant.exit_code,
            grant.original_session_id,
            Some(original_request_id),
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn add_history_task(
        &self,
        controller: &ControllerSession,
        task_id: TaskId,
        action_name: String,
        state: TaskState,
        exit_code: Option<i32>,
        original_session_id: SessionId,
        request_id: Option<RequestId>,
    ) -> Result<String, DomainError> {
        let id = task_id.to_string();
        let mut tasks = self
            .tasks
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lock poisoned"))?;
        tasks.retain(|t| t.id != id || t.session_id != controller.session_id);
        tasks.push(DesktopTaskDto {
            history_read_only: true,
            peer_device_id: controller.target_device_id,
            request_id,
            original_session_id: Some(original_session_id),
            id: id.clone(),
            name: action_name,
            device_alias: controller.target_fingerprint.clone(),
            state: task_state_label(state),
            exit_code,
            evidence: None,
            truncated: false,
            remote_truncated: false,
            cache_truncated: false,
            log_start_offset: 0,
            total_output_bytes: None,
            logs: vec![],
            next_offset: 0,
            session_id: controller.session_id,
        });
        Ok(id)
    }
    pub async fn remote_refresh_task(
        &self,
        caller: &str,
        task_id: TaskId,
    ) -> Result<(), DomainError> {
        self.remote_refresh_task_bound(caller, task_id, None).await
    }
    pub async fn remote_refresh_task_bound(
        &self,
        caller: &str,
        task_id: TaskId,
        expected_session: Option<SessionId>,
    ) -> Result<(), DomainError> {
        self.remote_refresh_task_batch(caller, task_id, expected_session, false)
            .await
            .map(|_| ())
    }

    /// Bounded catch-up: release the session RPC gate between each individual
    /// page. Never fetch more than eight pages/one short time slice per UI call.
    pub async fn remote_refresh_task_batch(
        &self,
        caller: &str,
        task_id: TaskId,
        expected_session: Option<SessionId>,
        latest: bool,
    ) -> Result<TaskRefreshDto, DomainError> {
        let controller = self.controller(caller)?;
        if expected_session.is_some_and(|id| id != controller.session_id) {
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "task session changed",
            ));
        }
        let id = task_id.to_string();
        let initial_offset = self
            .tasks
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lock poisoned"))?
            .iter()
            .find(|t| t.id == id && t.session_id == controller.session_id)
            .map(|t| t.next_offset)
            .ok_or_else(|| {
                DomainError::new(ErrorCode::PermissionDenied, "task not in current session")
            })?;
        let status = controller.task_status(task_id).await?;
        if status.task_id != task_id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "task status identity mismatch",
            ));
        }
        let mut cursor = initial_offset;
        let mut expected_offset = initial_offset;
        let mut reset_cache = false;
        let mut latest_unavailable = false;
        if latest {
            let probe = controller
                .task_logs(task_id, initial_offset, 1, None)
                .await?;
            if probe.task_id != task_id {
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "task log identity mismatch",
                ));
            }
            if let Some(total) = probe.total_output_bytes {
                cursor = total.saturating_sub(TASK_LOG_TAIL_BYTES);
                reset_cache = true;
            } else {
                // Never tell an old peer we reached the latest without proof.
                latest_unavailable = true;
            }
        }
        let started = std::time::Instant::now();
        let mut has_more = false;
        for _ in 0..TASK_LOG_MAX_PAGES {
            let logs = controller
                .task_logs(task_id, cursor, TASK_LOG_PAGE_BYTES, None)
                .await?;
            let valid_offset = logs.offset == cursor
                || (reset_cache && logs.offset >= cursor && logs.offset - cursor <= 3)
                || (logs.data.is_empty()
                    && logs.total_output_bytes == Some(logs.offset)
                    && logs.offset <= cursor);
            if logs.task_id != task_id
                || !valid_offset
                || logs.next_offset.checked_sub(logs.offset) != Some(logs.data.len() as u64)
                || logs
                    .total_output_bytes
                    .is_some_and(|total| total < logs.next_offset)
                || logs.data.len() > TASK_LOG_PAGE_BYTES
            {
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "invalid task log page",
                ));
            }
            if controller.is_closed() {
                return Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    "session stopped",
                ));
            }
            let progress = logs.next_offset > cursor && !logs.data.is_empty();
            has_more = logs
                .total_output_bytes
                .map_or(progress, |total| logs.next_offset < total);
            {
                let mut tasks = self.tasks.lock().map_err(|_| {
                    DomainError::new(ErrorCode::InternalError, "task lock poisoned")
                })?;
                let t = tasks
                    .iter_mut()
                    .find(|t| t.id == id && t.session_id == controller.session_id)
                    .ok_or_else(|| {
                        DomainError::new(ErrorCode::SessionExpired, "task session changed")
                    })?;
                if t.next_offset != expected_offset {
                    return Ok(TaskRefreshDto {
                        has_more: true,
                        latest_unavailable,
                    });
                }
                t.state = task_state_label(status.state);
                t.exit_code = status.exit_code;
                t.evidence = status
                    .evidence
                    .clone()
                    .filter(|e| t.request_id.is_none_or(|id| id == e.request_id));
                t.remote_truncated |= logs.truncated;
                if reset_cache {
                    t.logs.clear();
                    t.log_start_offset = logs.offset;
                    t.cache_truncated = logs.offset > 0;
                } else if t.logs.is_empty() {
                    t.log_start_offset = logs.offset;
                }
                t.truncated = t.remote_truncated || t.cache_truncated;
                t.next_offset = logs.next_offset;
                t.total_output_bytes = logs.total_output_bytes;
                if !logs.data.is_empty() {
                    t.logs.push(logs.data);
                }
                enforce_task_log_budget(&mut tasks, (controller.session_id, task_id));
            }
            cursor = logs.next_offset;
            expected_offset = cursor;
            reset_cache = false;
            if !progress {
                has_more = false;
            }
            if !has_more || started.elapsed() >= std::time::Duration::from_millis(1200) {
                break;
            }
            tokio::task::yield_now().await;
        }
        Ok(TaskRefreshDto {
            has_more,
            latest_unavailable,
        })
    }
    /// Explicit earlier-page navigation does not move the live tail cursor.
    /// A previous local cache from another session is not an authorization.
    pub async fn remote_read_task_log_before(
        &self,
        caller: &str,
        task_id: TaskId,
        session_id: SessionId,
        before: u64,
    ) -> Result<devbridge_protocol::TaskLogsResponseBody, DomainError> {
        let controller = self.controller(caller)?;
        if controller.session_id != session_id {
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "task session changed",
            ));
        }
        let known_offset = self
            .tasks
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lock poisoned"))?
            .iter()
            .find(|task| task.session_id == session_id && task.id == task_id.to_string())
            .map(|task| task.next_offset)
            .ok_or_else(|| {
                DomainError::new(ErrorCode::PermissionDenied, "task not in current session")
            })?;
        if before == 0 || before > known_offset {
            return Err(DomainError::invalid_argument(
                "earlier page cursor not observed",
            ));
        }
        // Use a page size supported even by the previous protocol implementation.
        let offset = before.saturating_sub(4096);
        let mut page = controller
            .task_logs(task_id, offset, (before - offset) as usize, None)
            .await?;
        if page.task_id != task_id
            || page.offset < offset
            || page.offset > before
            || page.next_offset.checked_sub(page.offset) != Some(page.data.len() as u64)
        {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid earlier log page",
            ));
        }
        if page.next_offset > before {
            let len = (before - page.offset) as usize;
            if !page.data.is_char_boundary(len) {
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "earlier cursor not a valid UTF-8 boundary",
                ));
            }
            page.data.truncate(len);
            page.next_offset = before;
        }
        if controller.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session stopped",
            ));
        }
        Ok(page)
    }
    /// Exact task/session binding, independently of the live tail cursor.
    pub async fn remote_read_task_log_at(
        &self,
        caller: &str,
        task_id: TaskId,
        session_id: SessionId,
        offset: u64,
    ) -> Result<devbridge_protocol::TaskLogsResponseBody, DomainError> {
        let controller = self.controller(caller)?;
        if controller.session_id != session_id
            || !self
                .tasks
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lock poisoned"))?
                .iter()
                .any(|task| task.session_id == session_id && task.id == task_id.to_string())
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "task not in selected session",
            ));
        }
        let page = controller.task_logs(task_id, offset, 4096, None).await?;
        if controller.is_closed()
            || page.offset != offset
            || page.next_offset.checked_sub(page.offset) != Some(page.data.len() as u64)
        {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "log cursor or session changed",
            ));
        }
        Ok(page)
    }
    pub async fn remote_search_task_logs(
        &self,
        caller: &str,
        task_id: TaskId,
        session_id: SessionId,
        request: devbridge_protocol::LogSearchRequest,
    ) -> Result<devbridge_protocol::LogSearchPage, DomainError> {
        let controller = self.controller(caller)?;
        if controller.session_id != session_id
            || !self
                .tasks
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lock poisoned"))?
                .iter()
                .any(|task| task.session_id == session_id && task.id == task_id.to_string())
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "task not in selected session",
            ));
        }
        let page = controller.search_task_logs(task_id, request).await?;
        if controller.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session stopped",
            ));
        }
        Ok(page)
    }
    pub async fn remote_cancel_task(
        &self,
        caller_user: &str,
        task_id: TaskId,
    ) -> Result<(), DomainError> {
        self.remote_cancel_task_bound(caller_user, task_id, None)
            .await
    }
    pub async fn remote_cancel_task_bound(
        &self,
        caller_user: &str,
        task_id: TaskId,
        expected_session: Option<SessionId>,
    ) -> Result<(), DomainError> {
        let controller = self.controller(caller_user)?;
        if expected_session.is_some_and(|id| id != controller.session_id) {
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "task session changed",
            ));
        }
        let read_only = self
            .tasks
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "task lock poisoned"))?
            .iter()
            .find(|t| t.id == task_id.to_string() && t.session_id == controller.session_id)
            .map(|t| t.history_read_only)
            .ok_or_else(|| {
                DomainError::new(ErrorCode::PermissionDenied, "task not in current session")
            })?;
        if read_only {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "historical task is read only",
            ));
        }
        let result = controller.cancel_task(task_id).await?;
        if let Ok(mut tasks) = self.tasks.lock() {
            if let Some(t) = tasks
                .iter_mut()
                .find(|t| t.id == task_id.to_string() && t.session_id == controller.session_id)
            {
                t.state = task_state_label(result.state);
                t.exit_code = result.exit_code;
                t.evidence = result
                    .evidence
                    .clone()
                    .filter(|e| t.request_id.is_none_or(|id| id == e.request_id));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod log_cache_tests {
    use super::*;
    fn row(size: usize) -> DesktopTaskDto {
        DesktopTaskDto {
            history_read_only: false,
            peer_device_id: DeviceId::new(),
            request_id: None,
            original_session_id: None,
            id: TaskId::new().to_string(),
            name: "synthetic".into(),
            device_alias: "fixture".into(),
            state: "succeeded".into(),
            exit_code: Some(0),
            evidence: None,
            truncated: false,
            remote_truncated: false,
            cache_truncated: false,
            log_start_offset: 0,
            total_output_bytes: Some(size as u64),
            logs: (0..size / 8192).map(|_| "a".repeat(8192)).collect(),
            next_offset: size as u64,
            session_id: SessionId::new(),
        }
    }
    #[test]
    fn cache_global_budget_drops_old_content_not_cursor_or_records(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut rows = (0..12)
            .map(|_| row(TASK_LOG_CACHE_BYTES))
            .collect::<Vec<_>>();
        rows.push(row(TASK_LOG_CACHE_BYTES + 8192));
        let selected = rows.last().ok_or("fixture missing")?;
        let selected_key = (selected.session_id, TaskId::parse(&selected.id)?);
        enforce_task_log_budget(&mut rows, selected_key);
        assert_eq!(rows.len(), 13);
        assert!(
            rows.iter().map(DesktopTaskDto::cache_bytes).sum::<usize>() <= ALL_TASK_LOG_CACHE_BYTES
        );
        for row in &rows {
            assert_eq!(
                row.next_offset - row.log_start_offset,
                row.cache_bytes() as u64
            );
            assert!(!row.remote_truncated);
        }
        assert!(rows[0].cache_truncated);
        let selected = rows.last().ok_or("fixture missing")?;
        assert_eq!(selected.cache_bytes(), TASK_LOG_CACHE_BYTES);
        assert!(selected.cache_truncated);
        assert_eq!(selected.log_start_offset, 8192);
        Ok(())
    }
}
