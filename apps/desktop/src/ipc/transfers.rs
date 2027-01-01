//! Desktop transfer observation, retained downloads, and file operations.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopTransferDto {
    pub transfer_request_id: Option<String>,
    pub id: Uuid,
    pub session_id: SessionId,
    pub direction: String,
    pub target_path: String,
    pub state: String,
    pub transferred_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_path: Option<agentlink_application::TransferDataPath>,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
}
struct TransferObservation {
    rows: Arc<Mutex<Vec<DesktopTransferDto>>>,
    id: Uuid,
}
impl TransferObservation {
    fn observe(&self, progress: agentlink_application::TransferProgress) {
        use agentlink_application::TransferPhase::*;
        if let Ok(mut rows) = self.rows.lock() {
            if let Some(row) = rows.iter_mut().find(|r| r.id == self.id) {
                if matches!(
                    row.state.as_str(),
                    "failed" | "completed" | "suspended" | "paused" | "cancelled"
                ) || (row.state == "unknown" && progress.phase != Verified)
                {
                    return;
                }
                if progress.phase == Verified {
                    row.error = None;
                }
                row.transferred_bytes = progress.transferred_bytes;
                if let Some(sent) = progress.sent_bytes {
                    row.sent_bytes = Some(sent);
                }
                if let Some(path) = progress.data_path {
                    row.data_path = Some(path);
                }
                row.total_bytes = progress.total_bytes;
                row.state = match progress.phase {
                    Preparing => "preparing",
                    AwaitingApproval => "awaiting_approval",
                    Streaming => "streaming",
                    Verifying => "verifying",
                    Verified => "completed",
                    Suspended => "suspended",
                    Paused => "paused",
                    Cancelled => "cancelled",
                }
                .to_owned();
            }
        }
    }
    fn fail(&self, error: &DomainError) {
        if let Ok(mut rows) = self.rows.lock() {
            if let Some(row) = rows.iter_mut().find(|r| r.id == self.id) {
                // Commit response loss is ambiguous, so never report aborted or rolled back.
                row.state = if matches!(
                    error.code(),
                    ErrorCode::NetworkFailure
                        | ErrorCode::Timeout
                        | ErrorCode::SessionRevoked
                        | ErrorCode::StateUnknown
                        | ErrorCode::ProtocolViolation
                ) {
                    "unknown"
                } else {
                    "failed"
                }
                .to_owned();
                row.error = Some(format!("{:?}", error.code()));
            }
        }
    }
}
impl Drop for TransferObservation {
    fn drop(&mut self) {
        if let Ok(mut rows) = self.rows.lock() {
            if let Some(row) = rows.iter_mut().find(|r| r.id == self.id) {
                if !matches!(
                    row.state.as_str(),
                    "completed" | "failed" | "unknown" | "suspended" | "paused" | "cancelled"
                ) {
                    row.state = "unknown".to_owned();
                    row.error = Some("Interrupted".to_owned());
                }
            }
        }
    }
}

impl DesktopAppCore {
    pub async fn remote_list_files(
        &self,
        caller: &str,
        path: &str,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_list_files_for(caller, None, path, None, None)
            .await
    }
    pub(super) async fn remote_list_files_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        path: &str,
        cursor: Option<String>,
        limit: Option<u16>,
    ) -> Result<serde_json::Value, DomainError> {
        let entries = self
            .controller_for(caller, expected)?
            .file_list_page("PROJECT", path, cursor, limit)
            .await?;
        serde_json::to_value(entries)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot encode files"))
    }
    fn start_transfer(
        &self,
        controller: &ControllerSession,
        direction: &str,
        path: &str,
        request_id: Option<RequestId>,
    ) -> Result<TransferObservation, DomainError> {
        let mut rows = self
            .transfers
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "transfer lock poisoned"))?;
        while rows.len() >= 100 {
            let Some(pos) = rows
                .iter()
                .position(|row| matches!(row.state.as_str(), "completed" | "failed" | "cancelled"))
            else {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "too many active transfers",
                ));
            };
            rows.remove(pos);
        }
        let id = Uuid::new_v4();
        rows.push(DesktopTransferDto {
            transfer_request_id: request_id.map(|id| id.to_string()),
            id,
            session_id: controller.session_id,
            direction: direction.to_owned(),
            target_path: path.to_owned(),
            state: "preparing".to_owned(),
            transferred_bytes: 0,
            sent_bytes: None,
            data_path: None,
            total_bytes: None,
            error: None,
        });
        Ok(TransferObservation {
            rows: self.transfers.clone(),
            id,
        })
    }

    pub async fn remote_push(
        &self,
        caller: &str,
        local: PathBuf,
        remote: &str,
        preview: bool,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_push_for(caller, None, local, remote, preview)
            .await
    }
    pub(super) async fn remote_push_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        local: PathBuf,
        remote: &str,
        preview: bool,
    ) -> Result<serde_json::Value, DomainError> {
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let controller = self.controller_for(caller, expected)?;
        if preview {
            return controller.push_file(&local, "PROJECT", remote, true).await;
        }
        let observation = self.start_transfer(&controller, "push", remote, None)?;
        let result = controller
            .push_file_observed(&local, "PROJECT", remote, false, &|p| {
                observation.observe(p)
            })
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub(super) async fn remote_push_auto_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        local: PathBuf,
        remote: &str,
    ) -> Result<serde_json::Value, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let journal = agentlink_application::auto_push_journal(
            &self.data_dir.join("controller-pulls.sqlite"),
        );
        let prepared = controller
            .prepare_auto_push(&local, "PROJECT", remote, &journal)
            .await?;
        if !prepared.is_resume() {
            let rows = self.transfers.lock().map_err(|_| {
                DomainError::new(
                    ErrorCode::StateUnknown,
                    "prior upload observation unavailable",
                )
            })?;
            let mut completed = std::collections::HashSet::new();
            for row in rows.iter().rev().filter(|row| {
                row.session_id == controller.session_id
                    && row.direction == "push"
                    && row.target_path.to_lowercase() == remote.to_lowercase()
            }) {
                let id = row
                    .transfer_request_id
                    .clone()
                    .unwrap_or_else(|| row.id.to_string());
                if row.state == "completed" {
                    completed.insert(id);
                    continue;
                }
                if !completed.contains(&id) && !matches!(row.state.as_str(), "failed" | "completed")
                {
                    return Err(DomainError::new(
                        ErrorCode::StateUnknown,
                        "prior upload lacks exact source receipt; verify original transfer",
                    ));
                }
            }
        }
        let observation =
            self.start_transfer(&controller, "push", remote, Some(prepared.transfer_id()))?;
        let result = controller
            .push_auto_observed(prepared, &|p| observation.observe(p))
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub(super) async fn remote_pull_auto_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        remote: &str,
        local: PathBuf,
    ) -> Result<serde_json::Value, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let prepared = controller
            .prepare_auto_pull(
                "PROJECT",
                remote,
                &local,
                &self.data_dir.join("controller-pulls.sqlite"),
            )
            .await?;
        let observation =
            self.start_transfer(&controller, "pull", remote, Some(prepared.transfer_id()))?;
        let result = controller
            .pull_auto_observed(prepared, &|p| observation.observe(p))
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub async fn remote_push_resumable(
        &self,
        caller: &str,
        local: PathBuf,
        remote: &str,
        options: agentlink_application::ResumablePush,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_push_resumable_for(caller, None, local, remote, options)
            .await
    }
    pub(super) async fn remote_push_resumable_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        local: PathBuf,
        remote: &str,
        options: agentlink_application::ResumablePush,
    ) -> Result<serde_json::Value, DomainError> {
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let controller = self.controller_for(caller, expected)?;
        let audit = self.audit.clone();
        let transfer_id = options.transfer_id;
        tokio::task::spawn_blocking(move || {
            audit.record(AuditEvent {
                event_id: Uuid::new_v4(),
                actor: "local-controller".to_owned(),
                action: "transfer.request".to_owned(),
                decision: "prepared_not_confirmed".to_owned(),
                result: transfer_id.to_string(),
                at: Utc::now(),
            })
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local transfer receipt unavailable",
            )
        })??;
        let observation = self.start_transfer(&controller, "push", remote, Some(transfer_id))?;
        let result = controller
            .push_file_resumable_observed(&local, "PROJECT", remote, options, &|p| {
                observation.observe(p)
            })
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub async fn remote_pull_resumable(
        &self,
        caller: &str,
        remote: &str,
        local: PathBuf,
        options: agentlink_application::ResumablePull,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_pull_resumable_for(caller, None, remote, local, options)
            .await
    }
    pub(super) async fn remote_pull_resumable_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        remote: &str,
        local: PathBuf,
        options: agentlink_application::ResumablePull,
    ) -> Result<serde_json::Value, DomainError> {
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let controller = self.controller_for(caller, expected)?;
        let audit = self.audit.clone();
        let transfer_id = options.transfer_id;
        tokio::task::spawn_blocking(move || {
            audit.record(AuditEvent {
                event_id: Uuid::new_v4(),
                actor: "local-controller".to_owned(),
                action: "pull.request".to_owned(),
                decision: "prepared_not_confirmed".to_owned(),
                result: transfer_id.to_string(),
                at: Utc::now(),
            })
        })
        .await
        .map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "local pull receipt unavailable")
        })??;
        let observation = self.start_transfer(&controller, "pull", remote, Some(transfer_id))?;
        let result = controller
            .pull_file_resumable(
                "PROJECT",
                remote,
                &local,
                &self.data_dir.join("controller-pulls.sqlite"),
                options,
                &|p| observation.observe(p),
            )
            .await;
        if let Err(e) = &result {
            observation.fail(e);
        }
        result
    }
    pub async fn local_pull_receipts(
        &self,
        caller: &str,
    ) -> Result<serde_json::Value, DomainError> {
        self.guard.verify_caller(caller)?;
        let journal = self.data_dir.join("controller-pulls.sqlite");
        tokio::task::spawn_blocking(move || {
            let rows = agentlink_application::local_pull_receipts(&journal)?;
            serde_json::to_value(rows).map_err(|_| {
                DomainError::new(
                    ErrorCode::InternalError,
                    "cannot serialize local pull receipts",
                )
            })
        })
        .await
        .map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "local pull inspection unavailable")
        })?
    }
    pub async fn discard_local_pull(&self, caller: &str, id: RequestId) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let journal = self.data_dir.join("controller-pulls.sqlite");
        tokio::task::spawn_blocking(move || agentlink_application::discard_local_pull(&journal, id))
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "local pull discard unavailable")
            })?
    }
    pub async fn remote_pull(
        &self,
        caller: &str,
        remote: &str,
        local: PathBuf,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_pull_for(caller, None, remote, local).await
    }
    pub(super) async fn remote_pull_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        remote: &str,
        local: PathBuf,
    ) -> Result<serde_json::Value, DomainError> {
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let controller = self.controller_for(caller, expected)?;
        let observation = self.start_transfer(&controller, "pull", remote, None)?;
        let result = controller
            .pull_file_profiled("PROJECT", remote, &local, &|p| observation.observe(p))
            .await;
        match result {
            Ok((size, sha256, performance)) => {
                Ok(serde_json::json!({"size_bytes":size,"sha256":sha256,"performance":performance}))
            }
            Err(e) => {
                observation.fail(&e);
                Err(e)
            }
        }
    }
    pub async fn local_transfer_receipts(
        &self,
        caller: &str,
    ) -> Result<Vec<agentlink_application::LocalTransferReceipt>, DomainError> {
        let Some((root, db)) = self.local_receipt_paths(caller)? else {
            return Ok(Vec::new());
        };
        tokio::task::spawn_blocking(move || {
            agentlink_application::local_transfer_receipts(&root, &db)
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local transfer inspection unavailable",
            )
        })?
    }
    pub async fn discard_local_transfer(
        &self,
        caller: &str,
        id: RequestId,
    ) -> Result<(), DomainError> {
        let (root, db) = self
            .local_receipt_paths(caller)?
            .ok_or_else(|| DomainError::invalid_argument("no local retained transfer journal"))?;
        tokio::task::spawn_blocking(move || {
            agentlink_application::discard_local_transfer(&root, &db, id)
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local transfer cleanup unconfirmed",
            )
        })?
    }
}
