//! Mirror only the lifetime of a target-approved task grant into the private
//! output store. The async watcher also observes revocation during an inline
//! operation. Dropping the host future closes the stop sender.
use agentlink_domain::{DomainError, ErrorCode, SessionId};
use agentlink_storage::TargetStore;
use chrono::{DateTime, Utc};
use std::sync::Arc;
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};

pub(super) struct OutputGrant {
    epoch: SessionId,
    until: DateTime<Utc>,
    store: Arc<TargetStore>,
    stop: oneshot::Sender<()>,
    worker: JoinHandle<Result<(), DomainError>>,
}

fn worker_error(_: tokio::task::JoinError) -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "task output retention worker unavailable",
    )
}

impl OutputGrant {
    pub(super) async fn begin(
        store: Arc<TargetStore>,
        epoch: SessionId,
        until: DateTime<Utc>,
        mut revoke: watch::Receiver<bool>,
    ) -> Result<Self, DomainError> {
        let (stop, stop_rx) = oneshot::channel();
        let (ready_tx, ready_rx) = oneshot::channel();
        let target = store.clone();
        let worker = tokio::spawn(async move {
            let db = target.clone();
            let result = tokio::task::spawn_blocking(move || db.begin_output_grant(epoch, until))
                .await
                .map_err(worker_error)?;
            let failed = result.is_err();
            let _ = ready_tx.send(result);
            if failed {
                return Ok(());
            }
            tokio::select! { _=stop_rx=>{}, _=crate::wait_for_revoke(&mut revoke)=>{} }
            // A locked DB or failed delete must not silently count as cleanup.
            // The storage janitor retries body deletion independently of this
            // bounded attempt to settle the session's durable revoke.
            for attempt in 1..=3 {
                let db = target.clone();
                let result = tokio::task::spawn_blocking(move || db.end_output_grant(epoch))
                    .await
                    .map_err(worker_error)?;
                if result.is_ok() || attempt == 3 {
                    return result;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100 * attempt)).await;
            }
            Ok(())
        });
        ready_rx.await.map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "task output grant not established")
        })??;
        Ok(Self {
            epoch,
            until,
            store,
            stop,
            worker,
        })
    }

    pub(super) async fn refresh(&mut self, until: DateTime<Utc>) -> Result<(), DomainError> {
        if until >= self.until && until.timestamp_millis() - self.until.timestamp_millis() < 1000 {
            return Ok(());
        }
        let db = self.store.clone();
        let epoch = self.epoch;
        tokio::task::spawn_blocking(move || db.refresh_output_grant(epoch, until))
            .await
            .map_err(worker_error)??;
        self.until = until;
        Ok(())
    }

    pub(super) async fn close(self) -> Result<(), DomainError> {
        let _ = self.stop.send(());
        self.worker.await.map_err(worker_error)?
    }
}
