//! Per-session target terminal lifecycle. At most one active terminal; old
//! terminal IDs never reopen and all output is scoped by the active Noise grant.
use super::{
    actor::{ActorHandle, Command, Reply, IDLE_LEASE_SECONDS},
    launch::{record, UnpublishedPty},
    PendingTerminalApproval,
};
use crate::{
    resource_lifecycle::{ResourceRegistry, ResourceScope},
    ApprovalPrompt,
};
use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, RequestId, SessionId, TerminalState,
};
use agentlink_identity::{AuditSink, LocalSessionAuthority};
use agentlink_protocol::{
    MessageBody, TerminalCloseReason, TerminalClosedBody, TerminalInputAckBody, TerminalLineEnding,
    TerminalOpenedBody, TerminalOutputBody,
};
use agentlink_runtime::TerminalConfig;
use agentlink_transport::TransportCapabilities;
use base64::Engine;
use chrono::{DateTime, Utc};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::sync::watch;
pub(crate) struct SessionTerminal {
    config: Option<TerminalConfig>,
    resources: ResourceRegistry<ActorHandle, TerminalClosedBody>,
    audit: Arc<dyn AuditSink>,
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "target has not enabled a verified local terminal",
    )
}
pub(super) fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "terminal operation denied, paused, expired or revoked",
    )
}
fn cleanup_unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "terminal cleanup or audit unconfirmed; inspect target",
    )
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "terminal ID is inactive, previously used or conflicts",
    )
}
impl SessionTerminal {
    pub fn new(
        config: Option<TerminalConfig>,
        audit: Arc<dyn AuditSink>,
        peer: DeviceId,
        session: SessionId,
    ) -> Self {
        Self {
            config,
            resources: ResourceRegistry::new(
                ResourceScope {
                    session,
                    peer,
                    kind: Capability::FullTerminal,
                },
                1,
                32,
            ),
            audit,
        }
    }
    fn collect_closed(&mut self) {
        let result = self
            .resources
            .handles()
            .find_map(|(_, actor)| actor.closed());
        if let Some(receipt) = result {
            let confirmed = receipt.state == TerminalState::Closed;
            self.resources
                .finish_close(receipt.terminal_id, receipt, confirmed);
        }
    }
    fn active(&self, id: RequestId) -> Result<&ActorHandle, DomainError> {
        self.resources.active(id).ok_or_else(|| {
            if self.resources.unconfirmed(id) {
                return cleanup_unknown();
            }
            self.resources
                .receipt(id)
                .and_then(|r| r.reason)
                .map_or_else(conflict, |r| {
                    DomainError::new(ErrorCode::RequestConflict, r.description())
                })
        })
    }
    async fn close_id(&mut self, id: RequestId) -> Result<TerminalClosedBody, DomainError> {
        self.collect_closed();
        if let Some(result) = self.resources.receipt(id) {
            return Ok(result.clone());
        }
        if self.resources.unconfirmed(id) {
            return Err(cleanup_unknown());
        }
        let actor = self.resources.begin_close(id).ok_or_else(conflict)?;
        let result = actor.close().await;
        self.resources
            .finish_close(id, result.clone(), result.state == TerminalState::Closed);
        Ok(result)
    }
    pub async fn stop(&mut self) -> Result<(), DomainError> {
        self.collect_closed();
        let live = self.resources.handles().next().map(|(id, _)| id);
        if let Some(id) = live {
            self.close_id(id).await?;
        }
        if self.resources.has_unconfirmed() {
            return Err(cleanup_unknown());
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch(
        &mut self,
        body: MessageBody,
        prompt: &dyn ApprovalPrompt,
        authority: &LocalSessionAuthority,
        caps: TransportCapabilities,
        expires: DateTime<Utc>,
        revoke: &mut watch::Receiver<bool>,
        admitted: impl Fn() -> bool,
        command_preauthorized: bool,
    ) -> Result<MessageBody, DomainError> {
        let scope = self.resources.scope();
        let ResourceScope {
            session,
            peer,
            kind,
        } = scope;
        agentlink_runtime::ensure_pty_allowed(caps, &BTreeSet::from([kind]))?;
        let ensure = |revoke: &watch::Receiver<bool>| {
            if *revoke.borrow()
                || revoke.has_changed().is_err()
                || !admitted()
                || Utc::now() >= expires
            {
                return Err(denied());
            }
            authority.authorize(session, peer, kind)
        };
        ensure(revoke)?;
        self.collect_closed();
        match body {
            MessageBody::TerminalOpen(open) => {
                open.validate()?;
                let config = self.config.clone().ok_or_else(unavailable)?;
                let mut reservation = self
                    .resources
                    .reserve(open.terminal_id)
                    .ok_or_else(conflict)?;
                let audit_open = |decision, detail| {
                    record(
                        &*self.audit,
                        scope,
                        open.terminal_id,
                        "terminal.open",
                        decision,
                        detail,
                    )
                };
                let pending = PendingTerminalApproval {
                    peer,
                    session,
                    terminal_id: open.terminal_id,
                    config: config.clone(),
                    cols: open.cols,
                    rows: open.rows,
                    expires_at: expires,
                };
                let approved = if command_preauthorized {
                    true
                } else {
                    tokio::select! {
                        biased;
                        _=revoke.changed()=>false,
                        result=tokio::time::timeout((expires-Utc::now()).to_std().unwrap_or_default().min(Duration::from_secs(90)),prompt.approve_terminal(&pending))=>result.unwrap_or(false),
                    }
                };
                if !approved || ensure(revoke).is_err() {
                    let _ = audit_open("denied_or_expired", "no process launched");
                    return Err(denied());
                }
                audit_open(
                    "approved",
                    if command_preauthorized {
                        "session command grant; full user terminal; raw data not persisted"
                    } else {
                        "full user terminal; raw data not persisted"
                    },
                )?;
                ensure(revoke)?;
                let cols = open.cols;
                let rows = open.rows;
                reservation.starting();
                let mut unpublished = match UnpublishedPty::spawn(
                    config,
                    cols,
                    rows,
                    self.audit.clone(),
                    scope,
                    open.terminal_id,
                    revoke.clone(),
                    expires,
                )
                .await
                {
                    Ok(pty) => pty,
                    Err(err) => {
                        if err.code() != ErrorCode::StateUnknown {
                            reservation.no_resource();
                            let _ = audit_open("failed", "native launch rejected");
                        } else {
                            let _ =
                                audit_open("unconfirmed", "native launch or cleanup unconfirmed");
                        }
                        return Err(err);
                    }
                };
                let ready = || {
                    ensure(revoke).map_err(|e| {
                        (
                            e,
                            TerminalCloseReason::AuthorizationEnded,
                            "approval revoked during launch",
                        )
                    })?;
                    record(
                        &*self.audit,
                        scope,
                        open.terminal_id,
                        "terminal.opened",
                        "confirmed",
                        "verified isolated native shell started",
                    )
                    .map_err(|e| {
                        (
                            e,
                            TerminalCloseReason::IoUnconfirmed,
                            "terminal launch audit failed",
                        )
                    })?;
                    ensure(revoke).map_err(|e| {
                        (
                            e,
                            TerminalCloseReason::AuthorizationEnded,
                            "authorization ended before publication",
                        )
                    })
                };
                if let Err((err, reason, detail)) = ready() {
                    let receipt = unpublished.close(reason, detail);
                    let confirmed = receipt.state == TerminalState::Closed;
                    reservation.closed(receipt, confirmed);
                    return Err(err);
                }
                reservation.install(ActorHandle::launch(
                    open.terminal_id,
                    unpublished.publish()?,
                    revoke.clone(),
                    expires,
                    self.audit.clone(),
                    peer,
                    session,
                ));
                Ok(MessageBody::TerminalOpened(TerminalOpenedBody {
                    terminal_id: open.terminal_id,
                    cols,
                    rows,
                    state: TerminalState::Running,
                    idle_lease_seconds: IDLE_LEASE_SECONDS,
                    supports_input_end: true,
                    line_ending: TerminalLineEnding::for_current_platform(),
                }))
            }
            MessageBody::TerminalInput(input) => {
                let bytes = input.bytes()?;
                let Reply::Input(accepted) = self
                    .active(input.terminal_id)?
                    .request(Command::Input(bytes))
                    .await?
                else {
                    return Err(conflict());
                };
                Ok(MessageBody::TerminalInputAck(TerminalInputAckBody {
                    terminal_id: input.terminal_id,
                    accepted_bytes: accepted as u32,
                }))
            }
            MessageBody::TerminalInputEnd(end) => {
                let Reply::Input(0) = self
                    .active(end.terminal_id)?
                    .request(Command::EndInput)
                    .await?
                else {
                    return Err(conflict());
                };
                Ok(MessageBody::TerminalInputAck(TerminalInputAckBody {
                    terminal_id: end.terminal_id,
                    accepted_bytes: 0,
                }))
            }
            MessageBody::TerminalRead(read) => {
                read.validate()?;
                let Reply::Read(chunk) = self
                    .active(read.terminal_id)?
                    .request(Command::Read(read.cursor, read.limit as usize))
                    .await?
                else {
                    return Err(conflict());
                };
                // Recheck after reading but before packaging raw authorized bytes.
                ensure(revoke)?;
                Ok(MessageBody::TerminalOutput(TerminalOutputBody {
                    terminal_id: read.terminal_id,
                    start_offset: chunk.start_offset,
                    next_offset: chunk.next_offset,
                    produced_offset: chunk.produced_offset,
                    gap: chunk.gap,
                    data_b64: base64::engine::general_purpose::STANDARD.encode(&chunk.data),
                    state: chunk.state,
                    exit_code: chunk.exit_code,
                }))
            }
            MessageBody::TerminalResize(size) => {
                size.validate()?;
                let Reply::Resize = self
                    .active(size.terminal_id)?
                    .request(Command::Resize(size.cols, size.rows))
                    .await?
                else {
                    return Err(conflict());
                };
                Ok(MessageBody::TerminalResized(size))
            }
            MessageBody::TerminalClose(close) => Ok(MessageBody::TerminalClosed(
                self.close_id(close.terminal_id).await?,
            )),
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "not a terminal operation",
            )),
        }
    }
}

#[cfg(all(test, unix))]
#[path = "host_tests.rs"]
mod tests;
