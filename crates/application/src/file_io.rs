//! File workers have a separate, bounded admission budget. Holding the permit
//! inside the worker (not its awaiting future) also bounds abandoned jobs.
use agentlink_domain::{DomainError, ErrorCode};
use tokio::sync::Semaphore;

const MAX_DISK_WORKERS: usize = 4;
static DISK_WORKERS: Semaphore = Semaphore::const_new(MAX_DISK_WORKERS);

pub(super) fn active_workers() -> usize {
    MAX_DISK_WORKERS.saturating_sub(DISK_WORKERS.available_permits())
}

pub(super) async fn run<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, DomainError> + Send + 'static,
) -> Result<T, DomainError> {
    let permit = DISK_WORKERS.try_acquire().map_err(|_| {
        DomainError::new(ErrorCode::RateLimited, "file I/O worker budget exhausted")
    })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job()
    })
    .await
    .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "file worker outcome unconfirmed"))?
}

/// Mandatory cleanup must run off the control executor even if ordinary disk
/// admission is exhausted. Do not claim success until the worker's result is
/// received; cancelling the awaiting task does not abandon its owned cleanup.
pub(super) async fn cleanup<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, DomainError> + Send + 'static,
) -> Result<T, DomainError> {
    tokio::task::spawn_blocking(job).await.map_err(|_| {
        DomainError::new(ErrorCode::StateUnknown, "file cleanup outcome unconfirmed")
    })?
}

/// Drop is an emergency ownership fallback, not a cleanup receipt. If an
/// async runtime exists, do not run synchronous filesystem work in its Drop
/// path. Outside a runtime (e.g. owner CLI), perform the same exact cleanup.
pub(super) fn defer_cleanup(job: impl FnOnce() + Send + 'static) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(job);
    } else {
        job();
    }
}

/// Until the session records its admission, a late or dropped worker result
/// owns cleanup of exactly the staging it created, not another transfer.
pub(super) struct PreparedOffer {
    manager: std::sync::Arc<agentlink_files::TransferManager>,
    offer: agentlink_files::TransferOffer,
    pub(super) preview: agentlink_files::OverwritePreview,
    adopted: bool,
}
impl PreparedOffer {
    pub(super) async fn new(
        manager: std::sync::Arc<agentlink_files::TransferManager>,
        offer: agentlink_files::TransferOffer,
        revoke: tokio::sync::watch::Receiver<bool>,
    ) -> Result<Self, DomainError> {
        Self::new_kind(manager, offer, revoke, false).await
    }
    pub(super) async fn new_kind(
        manager: std::sync::Arc<agentlink_files::TransferManager>,
        offer: agentlink_files::TransferOffer,
        revoke: tokio::sync::watch::Receiver<bool>,
        directory: bool,
    ) -> Result<Self, DomainError> {
        run(move || {
            let active = || {
                if *revoke.borrow() || revoke.has_changed().is_err() {
                    Err(DomainError::new(
                        ErrorCode::SessionRevoked,
                        "transfer stopped preparing staging",
                    ))
                } else {
                    Ok(())
                }
            };
            active()?;
            let preview = if directory {
                manager.offer_directory(offer.clone())?
            } else {
                manager.offer(offer.clone())?
            };
            let staging = Self {
                manager,
                offer,
                preview,
                adopted: false,
            };
            active()?;
            Ok(staging)
        })
        .await
    }
    pub(super) fn adopt(mut self) {
        self.adopted = true;
    }
    pub(super) async fn discard(mut self) -> Result<(), DomainError> {
        self.adopted = true;
        let manager = self.manager.clone();
        let offer = self.offer.clone();
        let existing = self.preview.existing_sha256.clone();
        cleanup(move || manager.abort_bound(&offer, existing.as_deref())).await
    }
}
impl Drop for PreparedOffer {
    fn drop(&mut self) {
        if !self.adopted {
            let manager = self.manager.clone();
            let offer = self.offer.clone();
            let existing = self.preview.existing_sha256.clone();
            defer_cleanup(move || {
                let _ = manager.abort_bound(&offer, existing.as_deref());
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(flavor = "current_thread")]
    async fn blocked_disk_does_not_block_control_executor() -> Result<(), Box<dyn std::error::Error>>
    {
        let (started, ready) = tokio::sync::oneshot::channel();
        let (resume, waiting) = std::sync::mpsc::sync_channel(1);
        let disk = tokio::spawn(run(move || {
            let _ = started.send(());
            waiting
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|_| DomainError::new(ErrorCode::Timeout, "control could not run"))
        }));
        ready.await?;
        // The same single-thread reactor must be able to dispatch the stop even
        // while the worker is inside a synchronous syscall.
        resume.send(())?;
        disk.await??;
        Ok(())
    }
    #[tokio::test(flavor = "current_thread")]
    async fn mandatory_cleanup_does_not_block_control_executor(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (started, ready) = tokio::sync::oneshot::channel();
        let (resume, waiting) = std::sync::mpsc::sync_channel(1);
        let disk = tokio::spawn(cleanup(move || {
            let _ = started.send(());
            waiting
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|_| DomainError::new(ErrorCode::Timeout, "control could not run"))
        }));
        ready.await?;
        resume.send(())?;
        disk.await??;
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn deferred_cleanup_does_not_block_control_executor(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (started, ready) = tokio::sync::oneshot::channel();
        let (resume, waiting) = std::sync::mpsc::sync_channel(1);
        let (finished, receipt) = tokio::sync::oneshot::channel();
        defer_cleanup(move || {
            let _ = started.send(());
            let _ = finished.send(waiting.recv_timeout(std::time::Duration::from_secs(5)));
        });
        ready.await?;
        resume.send(())?;
        receipt.await??;
        Ok(())
    }
}
