//! A terminal is an independent target-local actor: no stalled approval,
//! unrelated file request or controller-only relay disconnection can retain an
//! unattended shell beyond the explicit short terminal lease.
use crate::resource_lifecycle::IdleLease;
use agentlink_domain::{
    DeviceId, DomainError, ErrorCode, MessageId, RequestId, SessionId, TerminalState,
};
use agentlink_identity::{AuditEvent, AuditSink};
use agentlink_protocol::{TerminalCloseReason, TerminalClosedBody};
use agentlink_runtime::{InteractivePty, TerminalRead};
use chrono::{DateTime, Utc};
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot, watch};

pub const IDLE_LEASE_SECONDS: u16 = 12;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
pub enum Command {
    Input(Vec<u8>),
    EndInput,
    Read(u64, usize),
    Resize(u16, u16),
    Close,
}
pub enum Reply {
    Input(usize),
    Read(TerminalRead),
    Resize,
    Closed(TerminalClosedBody),
}
struct Request {
    command: Command,
    response: oneshot::Sender<Result<Reply, DomainError>>,
}
fn uncertain() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "terminal actor response unconfirmed; do not replay input",
    )
}
fn inactive() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "terminal ended or its active lease expired",
    )
}
pub struct ActorHandle {
    id: RequestId,
    requests: mpsc::Sender<Request>,
    stop: watch::Sender<bool>,
    outcome: watch::Receiver<Option<TerminalClosedBody>>,
}
impl ActorHandle {
    #[allow(clippy::too_many_arguments)]
    pub fn launch(
        id: RequestId,
        mut pty: InteractivePty,
        mut revoke: watch::Receiver<bool>,
        expires: DateTime<Utc>,
        audit: Arc<dyn AuditSink>,
        peer: DeviceId,
        session: SessionId,
    ) -> Self {
        let (requests, mut rx) = mpsc::channel::<Request>(8);
        let (stop, mut stop_rx) = watch::channel(false);
        let (outcome_tx, outcome) = watch::channel(None);
        tokio::spawn(async move {
            let now = || tokio::time::Instant::now().into_std();
            let mut lease =
                IdleLease::new(now(), Duration::from_secs(u64::from(IDLE_LEASE_SECONDS)));
            let mut tick = tokio::time::interval(Duration::from_millis(25));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut close_response = None;
            let mut io_unknown = false;
            let reason = loop {
                if *revoke.borrow() || revoke.has_changed().is_err() {
                    break TerminalCloseReason::SessionRevoked;
                }
                if *stop_rx.borrow() || stop_rx.has_changed().is_err() {
                    break TerminalCloseReason::OwnerStopped;
                }
                if Utc::now() >= expires {
                    break TerminalCloseReason::SessionExpired;
                }
                if !lease.as_ref().is_some_and(|l| l.is_live(now())) {
                    break TerminalCloseReason::IdleLeaseExpired;
                }
                tokio::select! {
                    biased;
                    _=revoke.changed()=>{if *revoke.borrow()||revoke.has_changed().is_err(){break TerminalCloseReason::SessionRevoked;}}
                    _=stop_rx.changed()=>{if *stop_rx.borrow()||stop_rx.has_changed().is_err(){break TerminalCloseReason::OwnerStopped;}}
                    _=tick.tick()=>{
                        if pty.pump().is_err(){io_unknown=true;break TerminalCloseReason::IoUnconfirmed;}
                    }
                    request=rx.recv()=>{
                        let Some(request)=request else{break TerminalCloseReason::SessionDropped;};
                        if matches!(request.command,Command::Close){close_response=Some(request.response);break TerminalCloseReason::ExplicitClose;}
                        // A command enqueued before local revocation must not be
                        // admitted afterward, even if the parent host loop stalls.
                        if *revoke.borrow()||revoke.has_changed().is_err()||*stop_rx.borrow()||Utc::now()>=expires||!lease.as_ref().is_some_and(|l| l.is_live(now())){
                            let _=request.response.send(Err(inactive()));break TerminalCloseReason::AuthorizationEnded;
                        }
                        let result=match request.command{
                            Command::Input(bytes)=>pty.enqueue(&bytes).map(Reply::Input),
                            Command::EndInput=>pty.end_input().map(|()| Reply::Input(0)),
                            Command::Read(cursor,limit)=>pty.read(cursor,limit).map(Reply::Read),
                            Command::Resize(cols,rows)=>pty.resize(cols,rows).map(|()|Reply::Resize),
                            Command::Close=>Err(inactive()),
                        };
                        // A successful operation finishing after the deadline cannot
                        // restart the lease. Preserve its receipt (never replay input).
                        let expired = result.is_ok() && !lease.as_mut().is_some_and(|l| l.renew(now()));
                        if result.as_ref().is_err_and(|e|e.code()==ErrorCode::StateUnknown){io_unknown=true;}
                        let _=request.response.send(result);
                        if io_unknown{break TerminalCloseReason::IoUnconfirmed;}
                        if expired{break TerminalCloseReason::IdleLeaseExpired;}
                    }
                }
            };
            let mut state = pty.close();
            if io_unknown {
                state = TerminalState::CleanupUnknown;
            }
            let result = TerminalClosedBody {
                reason: Some(reason),
                terminal_id: id,
                state,
                exit_code: pty.exit_code(),
            };
            let recorded = audit.record(AuditEvent {
                event_id: MessageId::new().as_uuid(),
                actor: "local-owner".into(),
                action: "terminal.close".into(),
                decision: if state == TerminalState::Closed {
                    "confirmed"
                } else {
                    "unconfirmed"
                }
                .into(),
                result: format!(
                    "terminal={id} session={session} peer={peer} {}",
                    reason.description()
                ),
                at: Utc::now(),
            });
            let result = if recorded.is_err() {
                TerminalClosedBody {
                    state: TerminalState::CleanupUnknown,
                    ..result
                }
            } else {
                result
            };
            outcome_tx.send_replace(Some(result.clone()));
            if let Some(response) = close_response {
                let _ = response.send(Ok(Reply::Closed(result)));
            }
        });
        Self {
            id,
            requests,
            stop,
            outcome,
        }
    }
    pub fn closed(&self) -> Option<TerminalClosedBody> {
        self.outcome.borrow().clone()
    }
    pub async fn request(&self, command: Command) -> Result<Reply, DomainError> {
        if self.closed().is_some() {
            return Err(inactive());
        }
        let (reply, rx) = oneshot::channel();
        match tokio::time::timeout(REQUEST_TIMEOUT, async {
            self.requests
                .send(Request {
                    command,
                    response: reply,
                })
                .await
                .map_err(|_| inactive())?;
            rx.await.map_err(|_| uncertain())?
        })
        .await
        {
            Ok(result) => result,
            Err(_) => {
                self.stop.send_replace(true);
                Err(uncertain())
            }
        }
    }
    pub async fn close(&mut self) -> TerminalClosedBody {
        if let Some(result) = self.closed() {
            return result;
        }
        if let Ok(Reply::Closed(result)) = self.request(Command::Close).await {
            return result;
        }
        self.stop.send_replace(true);
        if let Ok(Ok(())) = tokio::time::timeout(REQUEST_TIMEOUT, async {
            while self.outcome.borrow_and_update().is_none() {
                self.outcome.changed().await?;
            }
            Ok::<(), watch::error::RecvError>(())
        })
        .await
        {
            if let Some(result) = self.closed() {
                return result;
            }
        }
        TerminalClosedBody {
            terminal_id: self.id,
            reason: None,
            state: TerminalState::CleanupUnknown,
            exit_code: None,
        }
    }
}
impl Drop for ActorHandle {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}
