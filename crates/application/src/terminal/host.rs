//! Per-session target terminal lifecycle. At most one active terminal; old
//! terminal IDs never reopen and all output is scoped by the active Noise grant.
use super::{
    actor::{ActorHandle, Command, Reply, IDLE_LEASE_SECONDS},
    PendingTerminalApproval,
};
use crate::ApprovalPrompt;
use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, MessageId, RequestId, SessionId, TerminalState,
};
use agentlink_identity::{AuditEvent, AuditSink, LocalSessionAuthority};
use agentlink_protocol::{
    MessageBody, TerminalClosedBody, TerminalInputAckBody, TerminalLineEnding, TerminalOpenedBody,
    TerminalOutputBody,
};
use agentlink_runtime::{InteractivePty, TerminalConfig};
use agentlink_transport::TransportCapabilities;
use base64::Engine;
use chrono::{DateTime, Utc};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;
pub(crate) struct SessionTerminal {
    config: Option<TerminalConfig>,
    active: Option<ActorHandle>,
    seen: BTreeSet<RequestId>,
    closed: HashMap<RequestId, TerminalClosedBody>,
    audit: Arc<dyn AuditSink>,
    peer: DeviceId,
    session: SessionId,
    cleanup_unconfirmed: bool,
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "target has not enabled a verified local terminal",
    )
}
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "terminal operation denied, paused, expired or revoked",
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
            active: None,
            seen: BTreeSet::new(),
            closed: HashMap::new(),
            audit,
            peer,
            session,
            cleanup_unconfirmed: false,
        }
    }
    fn record(
        &self,
        id: RequestId,
        action: &str,
        decision: &str,
        result: &str,
    ) -> Result<(), DomainError> {
        self.audit.record(AuditEvent {
            event_id: MessageId::new().as_uuid(),
            actor: "local-owner".into(),
            action: action.into(),
            decision: decision.into(),
            result: format!(
                "terminal={id} session={} peer={} {result}",
                self.session, self.peer
            ),
            at: Utc::now(),
        })
    }
    fn collect_closed(&mut self) {
        if let Some(result) = self.active.as_ref().and_then(ActorHandle::closed) {
            self.active.take();
            if result.state == TerminalState::CleanupUnknown {
                self.cleanup_unconfirmed = true;
            }
            self.closed.insert(result.terminal_id, result);
        }
    }
    fn active(&self, id: RequestId) -> Result<&ActorHandle, DomainError> {
        self.active
            .as_ref()
            .filter(|actor| actor.id() == id)
            .ok_or_else(|| match self.closed.get(&id) {
                Some(closed) if closed.state == TerminalState::CleanupUnknown => DomainError::new(
                    ErrorCode::StateUnknown,
                    "terminal cleanup unconfirmed; verify target before opening another",
                ),
                Some(closed) => match closed.reason {
                    Some(reason) => {
                        DomainError::new(ErrorCode::RequestConflict, reason.description())
                    }
                    None => conflict(),
                },
                None => conflict(),
            })
    }
    async fn close_id(&mut self, id: RequestId) -> Result<TerminalClosedBody, DomainError> {
        self.collect_closed();
        if let Some(result) = self.closed.get(&id) {
            return Ok(result.clone());
        }
        if self.active.as_ref().is_none_or(|a| a.id() != id) {
            return Err(conflict());
        }
        let mut actor = self.active.take().ok_or_else(conflict)?;
        let result = actor.close().await;
        if result.state == TerminalState::CleanupUnknown {
            self.cleanup_unconfirmed = true;
        }
        self.closed.insert(id, result.clone());
        Ok(result)
    }
    pub async fn stop(&mut self) -> Result<(), DomainError> {
        self.collect_closed();
        if let Some(id) = self.active.as_ref().map(ActorHandle::id) {
            let _ = self.close_id(id).await?;
        }
        if self.cleanup_unconfirmed {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "terminal cleanup or audit unconfirmed; inspect target",
            ));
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
        agentlink_runtime::ensure_pty_allowed(caps, &BTreeSet::from([Capability::FullTerminal]))?;
        let session = self.session;
        let peer = self.peer;
        let ensure = |revoke: &watch::Receiver<bool>| {
            if *revoke.borrow()
                || revoke.has_changed().is_err()
                || !admitted()
                || Utc::now() >= expires
            {
                return Err(denied());
            }
            authority.authorize(session, peer, Capability::FullTerminal)
        };
        ensure(revoke)?;
        self.collect_closed();
        match body {
            MessageBody::TerminalOpen(open) => {
                open.validate()?;
                let config = self.config.clone().ok_or_else(unavailable)?;
                if self.cleanup_unconfirmed
                    || self.active.is_some()
                    || self.seen.len() >= 32
                    || !self.seen.insert(open.terminal_id)
                {
                    return Err(conflict());
                }
                let pending = PendingTerminalApproval {
                    peer: self.peer,
                    session: self.session,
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
                    let _ = self.record(
                        open.terminal_id,
                        "terminal.open",
                        "denied_or_expired",
                        "no process launched",
                    );
                    return Err(denied());
                }
                self.record(
                    open.terminal_id,
                    "terminal.open",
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
                let spawned =
                    tokio::task::spawn_blocking(move || InteractivePty::spawn(&config, cols, rows))
                        .await
                        .map_err(|_| {
                            DomainError::new(
                                ErrorCode::StateUnknown,
                                "terminal launch receipt unavailable",
                            )
                        })?;
                let mut pty = match spawned {
                    Ok(pty) => pty,
                    Err(err) => {
                        let _ = self.record(
                            open.terminal_id,
                            "terminal.open",
                            "failed",
                            "native launch rejected",
                        );
                        return Err(err);
                    }
                };
                if ensure(revoke).is_err() {
                    let state = pty.close();
                    let _ = self.record(
                        open.terminal_id,
                        "terminal.close",
                        if state == TerminalState::Closed {
                            "confirmed"
                        } else {
                            "unconfirmed"
                        },
                        "approval revoked during launch",
                    );
                    return Err(denied());
                }
                if let Err(err) = self.record(
                    open.terminal_id,
                    "terminal.opened",
                    "confirmed",
                    "verified isolated native shell started",
                ) {
                    let state = pty.close();
                    if state == TerminalState::CleanupUnknown {
                        self.cleanup_unconfirmed = true;
                    }
                    return Err(err);
                }
                self.active = Some(ActorHandle::launch(
                    open.terminal_id,
                    pty,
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
