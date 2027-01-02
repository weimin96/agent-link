//! A PTY that has not yet been published to the verified session. A dropped
//! dispatcher (even while spawn_blocking is running) closes it and records why.
use crate::resource_lifecycle::ResourceScope;
use agentlink_domain::{DomainError, ErrorCode, MessageId, RequestId, TerminalState};
use agentlink_identity::{AuditEvent, AuditSink};
use agentlink_protocol::{TerminalCloseReason, TerminalClosedBody};
use agentlink_runtime::{InteractivePty, TerminalConfig};
use chrono::{DateTime, Utc};
use std::sync::Arc;
use tokio::sync::{oneshot, watch};

pub(super) fn record(
    audit: &dyn AuditSink,
    scope: ResourceScope,
    id: RequestId,
    action: &str,
    decision: &str,
    result: &str,
) -> Result<(), DomainError> {
    audit.record(AuditEvent {
        event_id: MessageId::new().as_uuid(),
        actor: "local-owner".into(),
        action: action.into(),
        decision: decision.into(),
        result: format!(
            "terminal={id} session={} peer={} {result}",
            scope.session, scope.peer
        ),
        at: Utc::now(),
    })
}

pub(super) struct UnpublishedPty {
    pty: Option<InteractivePty>,
    audit: Arc<dyn AuditSink>,
    scope: ResourceScope,
    id: RequestId,
}
impl UnpublishedPty {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn spawn(
        config: TerminalConfig,
        cols: u16,
        rows: u16,
        audit: Arc<dyn AuditSink>,
        scope: ResourceScope,
        id: RequestId,
        revoke: watch::Receiver<bool>,
        expires: DateTime<Utc>,
    ) -> Result<Self, DomainError> {
        let (tx, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            // A queued blocking job may begin after its parent future is gone.
            let result = if tx.is_closed()
                || *revoke.borrow()
                || revoke.has_changed().is_err()
                || Utc::now() >= expires
            {
                Err(super::host::denied())
            } else {
                InteractivePty::spawn(&config, cols, rows).map(|pty| Self {
                    pty: Some(pty),
                    audit,
                    scope,
                    id,
                })
            };
            // Failed delivery drops the unpublished PTY on this worker.
            let _ = tx.send(result);
        });
        rx.await.map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "terminal launch receipt unavailable",
            )
        })?
    }
    pub(super) fn close(
        &mut self,
        reason: TerminalCloseReason,
        detail: &str,
    ) -> TerminalClosedBody {
        let (state, exit_code) = self
            .pty
            .take()
            .map_or((TerminalState::CleanupUnknown, None), |mut p| {
                (p.close(), p.exit_code())
            });
        let recorded = record(
            &*self.audit,
            self.scope,
            self.id,
            "terminal.close",
            if state == TerminalState::Closed {
                "confirmed"
            } else {
                "unconfirmed"
            },
            detail,
        );
        TerminalClosedBody {
            terminal_id: self.id,
            reason: Some(reason),
            exit_code,
            state: if recorded.is_ok() {
                state
            } else {
                TerminalState::CleanupUnknown
            },
        }
    }
    pub(super) fn publish(mut self) -> Result<InteractivePty, DomainError> {
        self.pty.take().ok_or_else(|| {
            DomainError::new(ErrorCode::StateUnknown, "terminal launch no longer owned")
        })
    }
}
impl Drop for UnpublishedPty {
    fn drop(&mut self) {
        if self.pty.is_some() {
            self.close(
                TerminalCloseReason::SessionDropped,
                "terminal launch abandoned before publication",
            );
        }
    }
}
