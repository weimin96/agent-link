//! Target-local cancellation independent of a stalled RPC or an open owner dialog.
use super::{wait_for_revoke, DomainError, ErrorCode, LocalSessionAuthority, SessionId};
use chrono::{DateTime, Utc};
use std::sync::Arc;
use tokio::{sync::watch, task::JoinHandle, time::Instant};

pub(super) struct ConnectionWatch {
    deadline: watch::Sender<Instant>,
    loss: watch::Receiver<Option<ErrorCode>>,
    task: JoinHandle<()>,
}
fn deadline(utc: DateTime<Utc>) -> Instant {
    Instant::now()
        + (utc - Utc::now())
            .to_std()
            .unwrap_or_default()
            .min(std::time::Duration::from_secs(
                agentlink_identity::authority::CONNECTED_LEASE_SECONDS as u64,
            ))
}
impl ConnectionWatch {
    pub(super) fn start(
        mut owner: watch::Receiver<bool>,
        mut wire: watch::Receiver<bool>,
        until: DateTime<Utc>,
        auth: Arc<LocalSessionAuthority>,
        session: SessionId,
    ) -> (Self, watch::Receiver<bool>) {
        let (deadlines, mut rx) = watch::channel(deadline(until));
        let (cause, loss) = watch::channel(None);
        let (stop, cancel) = watch::channel(false);
        let task = tokio::spawn(async move {
            let (reason, code) = loop {
                let end = *rx.borrow_and_update();
                tokio::select! {biased;
                    _=wait_for_revoke(&mut owner)=>break ("local_owner_stop",None),
                    _=wait_for_revoke(&mut wire)=>break ("local_transport_lost",Some(ErrorCode::NetworkFailure)),
                    _=tokio::time::sleep_until(end)=>break ("peer_presence_expired",Some(ErrorCode::SessionExpired)),
                    changed=rx.changed()=>if changed.is_err(){return;},
                }
            };
            cause.send_replace(code);
            let _ = auth.revoke_session(session, reason);
            stop.send_replace(true);
        });
        (
            Self {
                deadline: deadlines,
                loss,
                task,
            },
            cancel,
        )
    }
    pub(super) fn proved(&self, until: DateTime<Utc>) {
        self.deadline.send_replace(deadline(until));
    }
    pub(super) fn before_deadline(&self) -> bool {
        *self.deadline.borrow() > Instant::now()
    }
    pub(super) fn failure(&self) -> Option<DomainError> {
        (*self.loss.borrow()).map(|code| {
            DomainError::new(
                code,
                match code {
                    ErrorCode::SessionExpired => "peer presence expired; new approval required",
                    _ => "local transport lost; new approval required",
                },
            )
        })
    }
}
impl Drop for ConnectionWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentlink_domain::{Capability, DeviceId};
    use agentlink_identity::{InMemoryAuditSink, SystemClock};
    #[tokio::test]
    async fn socket_loss_reaches_pending_operations_without_another_rpc(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let session = SessionId::new();
        let peer = DeviceId::new();
        let auth = Arc::new(LocalSessionAuthority::new(
            Arc::new(SystemClock),
            Arc::new(InMemoryAuditSink::new()),
        ));
        let grant = auth.approve_connected_session(
            session,
            peer,
            [1; 32],
            [Capability::Diagnostics].into_iter().collect(),
        )?;
        let (_owner, owner) = watch::channel(false);
        let (network, wire) = watch::channel(false);
        let (watcher, mut closed) =
            ConnectionWatch::start(owner, wire, grant.expires_at, auth.clone(), session);
        network.send_replace(true);
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            wait_for_revoke(&mut closed),
        )
        .await?;
        assert!(auth
            .authorize(session, peer, Capability::Diagnostics)
            .is_err());
        assert_eq!(
            watcher.failure().map(|e| e.code()),
            Some(ErrorCode::NetworkFailure)
        );
        Ok(())
    }
}
