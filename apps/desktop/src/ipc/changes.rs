//! Desktop reviewed change and local retained worktree management.
use super::*;

impl DesktopAppCore {
    pub async fn local_change_receipts(
        &self,
        caller: &str,
    ) -> Result<Vec<agentlink_application::change_workspace::LocalChangeReceipt>, DomainError> {
        let Some((root, db)) = self.local_receipt_paths(caller)? else {
            return Ok(Vec::new());
        };
        tokio::task::spawn_blocking(move || {
            agentlink_application::change_workspace::local_change_receipts(&root, &db)
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local changes inspection unavailable",
            )
        })?
    }
    pub async fn discard_local_change(
        &self,
        caller: &str,
        id: RequestId,
    ) -> Result<(), DomainError> {
        let (root, db) = self
            .local_receipt_paths(caller)?
            .ok_or_else(|| DomainError::invalid_argument("no local change journal"))?;
        tokio::task::spawn_blocking(move || {
            agentlink_application::change_workspace::discard_local_change(&root, &db, id)
                .map(|_| ())
        })
        .await
        .map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "local worktree cleanup unconfirmed",
            )
        })?
    }
    pub async fn remote_change(
        &self,
        caller: &str,
        operation: DesktopChangeOperation,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_change_for(caller, None, operation).await
    }
    pub(super) async fn remote_change_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        operation: DesktopChangeOperation,
    ) -> Result<serde_json::Value, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let request_correlation = match &operation {
            DesktopChangeOperation::Propose(plan) => Some(plan.change_id),
            DesktopChangeOperation::Validate { request_id, .. } => Some(*request_id),
            _ => None,
        };
        let activity = match &operation {
            DesktopChangeOperation::Propose(plan) => Some((
                "change.request",
                format!("{} {}", plan.change_id, plan.validated_digest()?),
            )),
            DesktopChangeOperation::Validate { request_id, .. } => {
                Some(("change.validation.request", request_id.to_string()))
            }
            _ => None,
        };
        if let Some((action, result)) = activity {
            let audit = self.audit.clone();
            let session_id = controller.session_id;
            tokio::task::spawn_blocking(move || {
                audit.record_scoped(
                    AuditEvent {
                        event_id: Uuid::new_v4(),
                        actor: "local-controller".to_owned(),
                        action: action.to_owned(),
                        decision: "prepared_not_confirmed".to_owned(),
                        result,
                        at: Utc::now(),
                    },
                    session_id,
                    request_correlation,
                )
            })
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "local change receipt unavailable")
            })??;
        }
        let status = match operation {
            DesktopChangeOperation::Context(r) => {
                return serde_json::to_value(controller.change_context(r).await?).map_err(|_| {
                    DomainError::new(ErrorCode::InternalError, "cannot encode committed context")
                })
            }
            DesktopChangeOperation::Propose(plan) => controller.propose_change(plan).await?,
            DesktopChangeOperation::Recover(r) => controller.recover_change(r).await?,
            DesktopChangeOperation::Status(r) => controller.change_status(r).await?,
            DesktopChangeOperation::Apply(r) => controller.apply_change(r, false).await?,
            DesktopChangeOperation::Discard(r) => controller.discard_change(r).await?,
            DesktopChangeOperation::Restore(r) => controller.apply_change(r, true).await?,
            DesktopChangeOperation::Validate {
                request_id,
                request,
            } => {
                let name = format!("变更验证: {}", request.action_name);
                let result = controller.validate_change(request_id, request).await?;
                let mut tasks = self.tasks.lock().map_err(|_| {
                    DomainError::new(ErrorCode::InternalError, "task lock poisoned")
                })?;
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
                        name,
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
                return Ok(serde_json::json!(result));
            }
        };
        serde_json::to_value(status)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot encode change state"))
    }
}
