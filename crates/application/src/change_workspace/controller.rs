//! Controller operations retain the authenticated ordered RPC gate; a lost
//! receipt can only be recovered by exact original plan and target approval.
use crate::{ControllerSession, PendingReceipt};
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_protocol::{
    ChangePlan, ChangePlanReference, ChangeReference, ChangeStatusResponse,
    ChangeValidationRequest, InnerMessage, MessageBody, TaskAcceptedBody,
};
use chrono::{Duration, Utc};
use std::sync::atomic::Ordering;
fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolViolation,
        "unexpected or mismatched reviewed change response",
    )
}
impl ControllerSession {
    async fn change_rpc(
        &self,
        id: RequestId,
        body: MessageBody,
    ) -> Result<MessageBody, DomainError> {
        let _rpc = self.begin_rpc().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: id,
            seq: self.seq.fetch_add(1, Ordering::AcqRel),
            deadline: Utc::now() + Duration::seconds(120),
            body,
        };
        self.send_request(&msg, &mut receipt).await?;
        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        if resp.session_id != self.session_id || resp.request_id != id {
            return Err(invalid());
        }
        match resp.body {
            MessageBody::WorkspacePage(p) => {
                receipt.confirm();
                Ok(MessageBody::WorkspacePage(p))
            }
            MessageBody::ChangeContext(s) => {
                receipt.confirm();
                Ok(MessageBody::ChangeContext(s))
            }
            MessageBody::ChangeStatus(s) => {
                receipt.confirm();
                Ok(MessageBody::ChangeStatus(s))
            }
            MessageBody::TaskAccepted(a) => {
                receipt.confirm();
                Ok(MessageBody::TaskAccepted(a))
            }
            MessageBody::Error(e) => {
                receipt.confirm();
                Err(DomainError::new(e.code, e.message))
            }
            _ => Err(invalid()),
        }
    }
    async fn change_status_rpc(
        &self,
        body: MessageBody,
        id: RequestId,
        expected_plan: Option<&str>,
        expected_review: Option<&str>,
    ) -> Result<ChangeStatusResponse, DomainError> {
        match self.change_rpc(RequestId::new(), body).await? {
            MessageBody::ChangeStatus(s)
                if s.change_id == id
                    && expected_plan.is_none_or(|p| p == s.plan_sha256)
                    && expected_review.is_none_or(|r| r == s.review_sha256)
                    && (ChangeReference {
                        change_id: id,
                        review_sha256: s.review_sha256.clone(),
                    })
                    .validate()
                    .is_ok() =>
            {
                Ok(s)
            }
            _ => Err(invalid()),
        }
    }
    pub async fn explore_workspace(
        &self,
        request: agentlink_protocol::WorkspaceRequest,
    ) -> Result<agentlink_protocol::WorkspacePage, DomainError> {
        request.validate()?;
        let offset = request.offset;
        let limit = request.limit;
        match self
            .change_rpc(RequestId::new(), MessageBody::WorkspaceRequest(request))
            .await?
        {
            MessageBody::WorkspacePage(page)
                if page.entries.len() <= limit
                    && page
                        .next_offset
                        .is_none_or(|n| n > offset && n == offset + page.entries.len()) =>
            {
                Ok(page)
            }
            _ => Err(invalid()),
        }
    }
    pub async fn change_context(
        &self,
        request: agentlink_protocol::ChangeContextRequest,
    ) -> Result<agentlink_protocol::ChangeContextResponse, DomainError> {
        request.validate()?;
        let paths = request.paths.clone();
        match self
            .change_rpc(RequestId::new(), MessageBody::ChangeContextRequest(request))
            .await?
        {
            MessageBody::ChangeContext(c) if c.files.iter().map(|f| &f.path).eq(paths.iter()) => {
                Ok(c)
            }
            _ => Err(invalid()),
        }
    }
    pub async fn propose_change(
        &self,
        plan: ChangePlan,
    ) -> Result<ChangeStatusResponse, DomainError> {
        let sha = plan.validated_digest()?;
        let id = plan.change_id;
        self.change_status_rpc(MessageBody::ChangePropose(plan), id, Some(&sha), None)
            .await
    }
    pub async fn recover_change(
        &self,
        reference: ChangePlanReference,
    ) -> Result<ChangeStatusResponse, DomainError> {
        reference.validate()?;
        let id = reference.change_id;
        let sha = reference.plan_sha256.clone();
        self.change_status_rpc(MessageBody::ChangeRecover(reference), id, Some(&sha), None)
            .await
    }
    pub async fn change_status(
        &self,
        reference: ChangeReference,
    ) -> Result<ChangeStatusResponse, DomainError> {
        reference.validate()?;
        let id = reference.change_id;
        let sha = reference.review_sha256.clone();
        self.change_status_rpc(
            MessageBody::ChangeStatusRequest(reference),
            id,
            None,
            Some(&sha),
        )
        .await
    }
    pub async fn apply_change(
        &self,
        reference: ChangeReference,
        reverse: bool,
    ) -> Result<ChangeStatusResponse, DomainError> {
        reference.validate()?;
        let id = reference.change_id;
        let sha = reference.review_sha256.clone();
        let body = if reverse {
            MessageBody::ChangeRestore(reference)
        } else {
            MessageBody::ChangeApply(reference)
        };
        self.change_status_rpc(body, id, None, Some(&sha)).await
    }
    pub async fn discard_change(
        &self,
        reference: ChangeReference,
    ) -> Result<ChangeStatusResponse, DomainError> {
        reference.validate()?;
        let id = reference.change_id;
        let sha = reference.review_sha256.clone();
        self.change_status_rpc(MessageBody::ChangeDiscard(reference), id, None, Some(&sha))
            .await
    }
    pub async fn validate_change(
        &self,
        request_id: RequestId,
        request: ChangeValidationRequest,
    ) -> Result<TaskAcceptedBody, DomainError> {
        request.change.validate()?;
        match self
            .change_rpc(request_id, MessageBody::ChangeValidate(request))
            .await?
        {
            MessageBody::TaskAccepted(a) => Ok(a),
            _ => Err(invalid()),
        }
    }
}
