//! Controller task capabilities, history, logs, and cancellation.
use super::*;

/// Distinguish a response authenticated and bound to this exact submission
/// from transport, revocation, or other unconfirmed failures.
pub enum TaskSubmissionReceipt {
    Accepted(TaskAcceptedBody),
    Rejected(DomainError),
}

impl ControllerSession {
    /// 列出目标端已注册的预定义动作（`devbridge action list --session`）。
    pub async fn list_actions(&self) -> Result<Vec<ActionSummary>, DomainError> {
        let _rpc = self.begin_rpc().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq,
            deadline: Utc::now() + Duration::seconds(30),
            body: MessageBody::ActionListRequest(ActionListRequestBody {}),
        };
        self.send_request(&msg, &mut receipt).await?;
        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match resp.body {
            MessageBody::ActionListResponse(body)
                if resp.session_id == self.session_id && resp.request_id == msg.request_id =>
            {
                receipt.confirm();
                Ok(body.actions)
            }
            MessageBody::Error(err)
                if resp.session_id == self.session_id && resp.request_id == msg.request_id =>
            {
                receipt.confirm();
                Err(DomainError::new(err.code, err.message))
            }
            MessageBody::SessionRevoke(rev) if resp.session_id == self.session_id => {
                Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    format!("session revoked: {}", rev.reason),
                ))
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected response to action.list.request",
            )),
        }
    }

    /// 提交远程预定义动作；同一授权内使用原 request_id 去重，新授权只能恢复历史回执，不可重放。
    pub async fn submit_task(
        &self,
        request_id: RequestId,
        action_name: &str,
        args: Vec<String>,
    ) -> Result<TaskAcceptedBody, DomainError> {
        match self
            .submit_task_receipt(request_id, action_name, args)
            .await?
        {
            TaskSubmissionReceipt::Accepted(body) => Ok(body),
            TaskSubmissionReceipt::Rejected(err) => Err(err),
        }
    }

    pub async fn submit_task_receipt(
        &self,
        request_id: RequestId,
        action_name: &str,
        args: Vec<String>,
    ) -> Result<TaskSubmissionReceipt, DomainError> {
        self.submit_task_with_context(request_id, action_name, args, None)
            .await
    }
    pub async fn submit_workflow_step(
        &self,
        request_id: RequestId,
        action_name: &str,
        context: devbridge_protocol::WorkflowStepContext,
    ) -> Result<TaskSubmissionReceipt, DomainError> {
        self.submit_task_with_context(request_id, action_name, Vec::new(), Some(context))
            .await
    }
    async fn submit_task_with_context(
        &self,
        request_id: RequestId,
        action_name: &str,
        args: Vec<String>,
        workflow: Option<devbridge_protocol::WorkflowStepContext>,
    ) -> Result<TaskSubmissionReceipt, DomainError> {
        let _rpc = self.begin_rpc().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let digest = crate::workflow::submission_digest(action_name, &args, workflow.as_ref());
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id,
            seq,
            deadline: Utc::now() + Duration::seconds(120),
            body: MessageBody::TaskSubmit(TaskSubmitBody {
                action_name: action_name.to_owned(),
                args,
                request_digest_sha256: digest,
                workflow,
            }),
        };
        self.send_request(&msg, &mut receipt).await?;
        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match resp.body {
            MessageBody::TaskAccepted(body)
                if resp.session_id == self.session_id && resp.request_id == request_id =>
            {
                receipt.confirm();
                Ok(TaskSubmissionReceipt::Accepted(body))
            }
            MessageBody::Error(err)
                if resp.session_id == self.session_id && resp.request_id == request_id =>
            {
                receipt.confirm();
                Ok(TaskSubmissionReceipt::Rejected(DomainError::new(
                    err.code,
                    err.message,
                )))
            }
            MessageBody::SessionRevoke(rev) if resp.session_id == self.session_id => {
                receipt.confirm();
                Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    format!("session revoked: {}", rev.reason),
                ))
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected response to task.submit",
            )),
        }
    }

    pub async fn request_task_history(
        &self,
        task_id: devbridge_domain::TaskId,
    ) -> Result<TaskHistoryGrantBody, DomainError> {
        self.request_task_history_impl(
            MessageBody::TaskHistoryRequest(TaskHistoryRequestBody { task_id }),
            Some(task_id),
        )
        .await
    }

    pub async fn request_task_history_by_request(
        &self,
        original_request_id: RequestId,
    ) -> Result<TaskHistoryGrantBody, DomainError> {
        self.request_task_history_impl(
            MessageBody::TaskHistoryByRequest(TaskHistoryByRequestBody {
                original_request_id,
            }),
            None,
        )
        .await
    }

    async fn request_task_history_impl(
        &self,
        body: MessageBody,
        expected_task_id: Option<devbridge_domain::TaskId>,
    ) -> Result<TaskHistoryGrantBody, DomainError> {
        let _rpc = self.begin_rpc().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let request_id = RequestId::new();
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id,
            seq: self.seq.fetch_add(1, Ordering::AcqRel),
            deadline: Utc::now() + Duration::seconds(90),
            body,
        };
        self.send_request(&msg, &mut receipt).await?;
        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match resp.body {
            MessageBody::SessionRevoke(rev) if resp.session_id == self.session_id => {
                receipt.confirm();
                Err(DomainError::new(ErrorCode::SessionRevoked, rev.reason))
            }
            MessageBody::TaskHistoryGrant(body)
                if resp.session_id == self.session_id
                    && resp.request_id == request_id
                    && expected_task_id.is_none_or(|id| body.task_id == id) =>
            {
                receipt.confirm();
                Ok(body)
            }
            MessageBody::Error(err)
                if resp.session_id == self.session_id && resp.request_id == request_id =>
            {
                receipt.confirm();
                Err(DomainError::new(err.code, err.message))
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected task history response",
            )),
        }
    }

    /// 查询远程任务状态与退出码。
    pub async fn task_status(
        &self,
        task_id: devbridge_domain::TaskId,
    ) -> Result<TaskStatusBody, DomainError> {
        let _rpc = self.begin_observation().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq,
            deadline: Utc::now() + Duration::seconds(30),
            body: MessageBody::TaskStatusRequest(TaskStatusRequestBody { task_id }),
        };
        self.send_request(&msg, &mut receipt).await?;
        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match resp.body {
            MessageBody::TaskStatus(body)
                if resp.session_id == self.session_id
                    && resp.request_id == msg.request_id
                    && body.task_id == task_id =>
            {
                receipt.confirm();
                body.verify_evidence()?;
                Ok(body)
            }
            MessageBody::Error(err)
                if resp.session_id == self.session_id && resp.request_id == msg.request_id =>
            {
                receipt.confirm();
                Err(DomainError::new(err.code, err.message))
            }
            MessageBody::SessionRevoke(rev) if resp.session_id == self.session_id => {
                Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    format!("session revoked: {}", rev.reason),
                ))
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected response to task.status.request",
            )),
        }
    }

    /// 分页读取远程任务脱敏日志或 JSONL 事件流（`after_seq` 游标）。
    pub async fn task_logs(
        &self,
        task_id: devbridge_domain::TaskId,
        offset: u64,
        limit: usize,
        after_seq: Option<i64>,
    ) -> Result<TaskLogsResponseBody, DomainError> {
        self.task_logs_extended(task_id, offset, limit, after_seq, None)
            .await
    }

    pub async fn search_task_logs(
        &self,
        task_id: devbridge_domain::TaskId,
        request: devbridge_protocol::LogSearchRequest,
    ) -> Result<devbridge_protocol::LogSearchPage, DomainError> {
        let response = self
            .task_logs_extended(task_id, request.offset, 0, None, Some(request.clone()))
            .await?;
        let page = response.search.ok_or_else(|| {
            DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "peer does not support full log search",
            )
        })?;
        if page.offset != request.offset
            || request.end.is_some_and(|end| end != page.end)
            || page.next_offset < page.offset
            || page.next_offset > page.end
            || (page.next_offset == page.offset && page.offset != page.end)
            || page.matches.len() > 128
            || page.matches.iter().any(|&at| {
                at < page.offset
                    || at >= page.next_offset
                    || at.saturating_add(request.query.len() as u64) > page.end
            })
            || page
                .matches
                .windows(2)
                .any(|pair| pair[0].saturating_add(request.query.len() as u64) > pair[1])
        {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid search cursor",
            ));
        }
        Ok(page)
    }

    async fn task_logs_extended(
        &self,
        task_id: devbridge_domain::TaskId,
        offset: u64,
        limit: usize,
        after_seq: Option<i64>,
        search: Option<devbridge_protocol::LogSearchRequest>,
    ) -> Result<TaskLogsResponseBody, DomainError> {
        let _rpc = self.begin_rpc().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq,
            deadline: Utc::now() + Duration::seconds(30),
            body: MessageBody::TaskLogsRequest(TaskLogsRequestBody {
                task_id,
                offset,
                limit,
                after_seq,
                search,
            }),
        };
        self.send_request(&msg, &mut receipt).await?;
        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match resp.body {
            MessageBody::TaskLogsResponse(body)
                if resp.session_id == self.session_id
                    && resp.request_id == msg.request_id
                    && body.task_id == task_id =>
            {
                receipt.confirm();
                Ok(body)
            }
            MessageBody::Error(err)
                if resp.session_id == self.session_id && resp.request_id == msg.request_id =>
            {
                receipt.confirm();
                Err(DomainError::new(err.code, err.message))
            }
            MessageBody::SessionRevoke(rev) if resp.session_id == self.session_id => {
                Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    format!("session revoked: {}", rev.reason),
                ))
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected response to task.logs.request",
            )),
        }
    }

    /// 取消远程正在运行的任务。
    pub async fn cancel_task(
        &self,
        task_id: devbridge_domain::TaskId,
    ) -> Result<TaskStatusBody, DomainError> {
        let _rpc = self.begin_control_rpc().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq,
            deadline: Utc::now() + Duration::seconds(30),
            body: MessageBody::TaskCancel(TaskCancelBody { task_id }),
        };
        self.send_request(&msg, &mut receipt).await?;
        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match resp.body {
            MessageBody::TaskStatus(body)
                if resp.session_id == self.session_id
                    && resp.request_id == msg.request_id
                    && body.task_id == task_id =>
            {
                receipt.confirm();
                body.verify_evidence()?;
                Ok(body)
            }
            MessageBody::Error(err)
                if resp.session_id == self.session_id && resp.request_id == msg.request_id =>
            {
                receipt.confirm();
                Err(DomainError::new(err.code, err.message))
            }
            MessageBody::SessionRevoke(rev) if resp.session_id == self.session_id => {
                Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    format!("session revoked: {}", rev.reason),
                ))
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected response to task.cancel",
            )),
        }
    }
}
