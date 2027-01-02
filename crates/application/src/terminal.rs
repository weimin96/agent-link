//! User-authorized real WSS terminal adapter. No raw terminal bytes in audit.
mod actor;
pub(crate) mod host;
mod launch;
use crate::{ControllerSession, PendingReceipt};
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId, SessionId, TerminalState};
use agentlink_protocol::{
    InnerMessage, MessageBody, TerminalClosedBody, TerminalInputAckBody, TerminalInputBody,
    TerminalOpenBody, TerminalOpenedBody, TerminalOutputBody, TerminalReadBody, TerminalRefBody,
    TerminalResizeBody,
};
use agentlink_runtime::TerminalConfig;
use base64::Engine;
use chrono::{Duration, Utc};
use std::sync::atomic::Ordering;
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingTerminalApproval {
    pub peer: DeviceId,
    pub session: SessionId,
    pub terminal_id: RequestId,
    pub config: TerminalConfig,
    pub cols: u16,
    pub rows: u16,
    pub expires_at: chrono::DateTime<Utc>,
}
fn invalid() -> DomainError {
    DomainError::new(ErrorCode::ProtocolViolation, "unexpected terminal response")
}
impl ControllerSession {
    async fn terminal_rpc(&self, body: MessageBody) -> Result<MessageBody, DomainError> {
        agentlink_runtime::ensure_pty_allowed(
            self.transport.capabilities(),
            &self.granted_capabilities,
        )?;
        let _gate = match &body {
            MessageBody::TerminalClose(_) => self.begin_control_rpc().await?,
            MessageBody::TerminalInput(_)
            | MessageBody::TerminalInputEnd(_)
            | MessageBody::TerminalRead(_)
            | MessageBody::TerminalResize(_) => self.begin_terminal_activity().await?,
            _ => self.begin_rpc().await?,
        };
        let mut receipt = PendingReceipt::new(&self.closing);
        let request_id = RequestId::new();
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id,
            seq: self.seq.fetch_add(1, Ordering::AcqRel),
            deadline: Utc::now() + Duration::seconds(120),
            body,
        };
        self.send_request(&msg, &mut receipt).await?;
        let response = self.recv_response_for(msg.request_id, msg.deadline).await?;
        if response.session_id != self.session_id {
            return Err(invalid());
        }
        if let MessageBody::SessionRevoke(rev) = response.body {
            receipt.confirm();
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                format!("terminal session revoked: {}", rev.reason),
            ));
        }
        if response.request_id != request_id {
            return Err(invalid());
        }
        match response.body {
            MessageBody::Error(e) => {
                receipt.confirm();
                Err(DomainError::new(e.code, e.message))
            }
            body @ (MessageBody::TerminalOpened(_)
            | MessageBody::TerminalInputAck(_)
            | MessageBody::TerminalOutput(_)
            | MessageBody::TerminalResized(_)
            | MessageBody::TerminalClosed(_)) => {
                receipt.confirm();
                Ok(body)
            }
            _ => Err(invalid()),
        }
    }
    pub async fn terminal_open(
        &self,
        terminal_id: RequestId,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalOpenedBody, DomainError> {
        let req = TerminalOpenBody {
            terminal_id,
            cols,
            rows,
        };
        req.validate()?;
        match self.terminal_rpc(MessageBody::TerminalOpen(req)).await? {
            MessageBody::TerminalOpened(r)
                if r.terminal_id == terminal_id
                    && r.cols == cols
                    && r.rows == rows
                    && r.state == TerminalState::Running
                    && (1..=60).contains(&r.idle_lease_seconds) =>
            {
                Ok(r)
            }
            _ => Err(invalid()),
        }
    }
    pub async fn terminal_input(
        &self,
        terminal_id: RequestId,
        data: &[u8],
    ) -> Result<TerminalInputAckBody, DomainError> {
        let req = TerminalInputBody {
            terminal_id,
            data_b64: base64::engine::general_purpose::STANDARD.encode(data),
        };
        req.bytes()?;
        match self.terminal_rpc(MessageBody::TerminalInput(req)).await? {
            MessageBody::TerminalInputAck(r)
                if r.terminal_id == terminal_id && r.accepted_bytes as usize == data.len() =>
            {
                Ok(r)
            }
            _ => Err(invalid()),
        }
    }
    /// Half-close input without destroying unread output or replaying bytes.
    pub async fn terminal_input_end(
        &self,
        terminal_id: RequestId,
    ) -> Result<TerminalInputAckBody, DomainError> {
        match self
            .terminal_rpc(MessageBody::TerminalInputEnd(TerminalRefBody {
                terminal_id,
            }))
            .await?
        {
            MessageBody::TerminalInputAck(ack)
                if ack.terminal_id == terminal_id && ack.accepted_bytes == 0 =>
            {
                Ok(ack)
            }
            _ => Err(invalid()),
        }
    }
    pub async fn terminal_read(
        &self,
        terminal_id: RequestId,
        cursor: u64,
        limit: u32,
    ) -> Result<TerminalOutputBody, DomainError> {
        let req = TerminalReadBody {
            terminal_id,
            cursor,
            limit,
        };
        req.validate()?;
        match self.terminal_rpc(MessageBody::TerminalRead(req)).await? {
            MessageBody::TerminalOutput(r)
                if r.terminal_id == terminal_id
                    && r.start_offset >= cursor
                    && r.gap == (r.start_offset > cursor)
                    && r.bytes()?.len() <= limit as usize =>
            {
                Ok(r)
            }
            _ => Err(invalid()),
        }
    }
    pub async fn terminal_resize(
        &self,
        terminal_id: RequestId,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalResizeBody, DomainError> {
        let req = TerminalResizeBody {
            terminal_id,
            cols,
            rows,
        };
        req.validate()?;
        match self.terminal_rpc(MessageBody::TerminalResize(req)).await? {
            MessageBody::TerminalResized(r)
                if r.terminal_id == terminal_id && r.cols == cols && r.rows == rows =>
            {
                Ok(r)
            }
            _ => Err(invalid()),
        }
    }
    pub async fn terminal_close(
        &self,
        terminal_id: RequestId,
    ) -> Result<TerminalClosedBody, DomainError> {
        match self
            .terminal_rpc(MessageBody::TerminalClose(TerminalRefBody { terminal_id }))
            .await?
        {
            MessageBody::TerminalClosed(r)
                if r.terminal_id == terminal_id
                    && matches!(
                        r.state,
                        TerminalState::Closed | TerminalState::CleanupUnknown
                    ) =>
            {
                Ok(r)
            }
            _ => Err(invalid()),
        }
    }
}
