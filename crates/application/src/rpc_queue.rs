//! Bounded scheduling on one ordered Noise response stream. A bulk transfer
//! holds the normal operation scope while yielding the wire between verified
//! chunks; urgent cancellation can use that wire without authorizing any new work.
use agentlink_domain::{DomainError, ErrorCode};
use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::Instant,
};
use tokio::sync::{watch, MutexGuard, Notify};

const MAX_NORMAL_WAITERS: usize = 32;
const MAX_CONTROL_WAITERS: usize = 8;

/// All requests still own the same wire until their matching receipt arrives.
/// The distinction is admission, not protocol multiplexing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RpcKind {
    Operation,
    Observation,
    TerminalActivity,
    TransferFrame,
    Control,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcQueueSnapshot {
    pub waiting: usize,
    pub active: usize,
    pub acquired: u64,
    pub cancelled_waiters: u64,
    pub max_waiting: usize,
    pub last_wait_us: u64,
    pub max_wait_us: u64,
    #[serde(default)]
    pub control_waiting: usize,
    #[serde(default)]
    pub bulk_active: usize,
}
#[derive(Default)]
pub(super) struct RpcQueueStats {
    waiting: AtomicUsize,
    normal_waiting: AtomicUsize,
    control_waiting: AtomicUsize,
    bulk_active: AtomicUsize,
    active: AtomicUsize,
    acquired: AtomicU64,
    cancelled_waiters: AtomicU64,
    max_waiting: AtomicUsize,
    last_wait_us: AtomicU64,
    max_wait_us: AtomicU64,
    control_changed: Notify,
    changed: watch::Sender<()>,
}
impl RpcQueueStats {
    pub(super) fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }
    // CLI/daemon sessions without a desktop observer do no publication work.
    fn notify(&self) {
        if self.changed.receiver_count() > 0 {
            self.changed.send_replace(());
        }
    }

    pub(super) fn snapshot(&self) -> RpcQueueSnapshot {
        RpcQueueSnapshot {
            waiting: self.waiting.load(Ordering::Relaxed),
            active: self.active.load(Ordering::Relaxed),
            acquired: self.acquired.load(Ordering::Relaxed),
            cancelled_waiters: self.cancelled_waiters.load(Ordering::Relaxed),
            max_waiting: self.max_waiting.load(Ordering::Relaxed),
            last_wait_us: self.last_wait_us.load(Ordering::Relaxed),
            max_wait_us: self.max_wait_us.load(Ordering::Relaxed),
            control_waiting: self.control_waiting.load(Ordering::Acquire),
            bulk_active: self.bulk_active.load(Ordering::Relaxed),
        }
    }
    pub(super) fn has_control_waiters(&self) -> bool {
        self.control_waiting.load(Ordering::Acquire) > 0
    }
    pub(super) async fn wait_for_controls(&self) {
        loop {
            let notified = self.control_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.has_control_waiters() {
                return;
            }
            notified.await;
        }
    }
    pub(super) fn wait(&self, kind: RpcKind) -> Result<QueueWait<'_>, DomainError> {
        let control = kind == RpcKind::Control;
        let (counter, limit) = if control {
            (&self.control_waiting, MAX_CONTROL_WAITERS)
        } else {
            (
                &self.normal_waiting,
                MAX_NORMAL_WAITERS + usize::from(kind == RpcKind::TransferFrame),
            )
        };
        counter
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < limit).then_some(n + 1)
            })
            .map_err(|_| DomainError::new(ErrorCode::RateLimited, "session request queue full"))?;
        let count = self.waiting.fetch_add(1, Ordering::Relaxed) + 1;
        self.max_waiting.fetch_max(count, Ordering::Relaxed);
        self.notify();
        Ok(QueueWait {
            stats: self,
            started: Instant::now(),
            acquired: false,
            control,
        })
    }
}

pub(super) struct QueueWait<'a> {
    stats: &'a RpcQueueStats,
    started: Instant,
    acquired: bool,
    control: bool,
}
impl<'a> QueueWait<'a> {
    fn mark_acquired(&mut self) {
        self.acquired = true;
        self.stats.acquired.fetch_add(1, Ordering::Relaxed);
        let waited = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.stats.last_wait_us.store(waited, Ordering::Relaxed);
        self.stats.max_wait_us.fetch_max(waited, Ordering::Relaxed);
    }
    pub(super) fn acquire(
        mut self,
        wire: MutexGuard<'a, ()>,
        normal: Option<MutexGuard<'a, ()>>,
    ) -> RpcPermit<'a> {
        self.mark_acquired();
        self.stats.active.fetch_add(1, Ordering::Relaxed);
        RpcPermit {
            stats: self.stats,
            _wire: wire,
            _normal: normal,
        }
    }
    pub(super) fn acquire_bulk(mut self, normal: MutexGuard<'a, ()>) -> BulkPermit<'a> {
        self.mark_acquired();
        self.stats.bulk_active.fetch_add(1, Ordering::Relaxed);
        BulkPermit {
            stats: self.stats,
            _normal: normal,
        }
    }
}
impl Drop for QueueWait<'_> {
    fn drop(&mut self) {
        self.stats.waiting.fetch_sub(1, Ordering::Relaxed);
        if self.control {
            self.stats.control_waiting.fetch_sub(1, Ordering::AcqRel);
            self.stats.control_changed.notify_waiters();
        } else {
            self.stats.normal_waiting.fetch_sub(1, Ordering::AcqRel);
        }
        if !self.acquired {
            self.stats.cancelled_waiters.fetch_add(1, Ordering::Relaxed);
        }
        self.stats.notify();
    }
}
pub(super) struct RpcPermit<'a> {
    stats: &'a RpcQueueStats,
    _wire: MutexGuard<'a, ()>,
    _normal: Option<MutexGuard<'a, ()>>,
}
impl Drop for RpcPermit<'_> {
    fn drop(&mut self) {
        self.stats.active.fetch_sub(1, Ordering::Relaxed);
        self.stats.notify();
    }
}
pub(super) struct BulkPermit<'a> {
    stats: &'a RpcQueueStats,
    _normal: MutexGuard<'a, ()>,
}
impl Drop for BulkPermit<'_> {
    fn drop(&mut self) {
        self.stats.bulk_active.fetch_sub(1, Ordering::Relaxed);
        self.stats.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn urgent_capacity_reserved_and_waiters_released() -> Result<(), DomainError> {
        let stats = RpcQueueStats::default();
        // Even a flood of observations cannot consume the next transfer
        // frame's reserved slot or any of the urgent-control capacity.
        let normal = (0..MAX_NORMAL_WAITERS)
            .map(|i| {
                stats.wait(if i % 2 == 0 {
                    RpcKind::Observation
                } else {
                    RpcKind::TerminalActivity
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        assert!(stats.wait(RpcKind::Observation).is_err());
        assert!(stats.wait(RpcKind::TerminalActivity).is_err());
        assert!(stats.wait(RpcKind::Operation).is_err());
        let frame = stats.wait(RpcKind::TransferFrame)?;
        assert!(stats.wait(RpcKind::TransferFrame).is_err());
        drop(frame);
        let urgent = (0..MAX_CONTROL_WAITERS)
            .map(|_| stats.wait(RpcKind::Control))
            .collect::<Result<Vec<_>, _>>()?;
        assert!(stats.wait(RpcKind::Control).is_err());
        assert!(stats.has_control_waiters());
        drop(urgent);
        stats.wait_for_controls().await;
        drop(normal);
        assert_eq!(stats.snapshot().waiting, 0);
        assert_eq!(
            stats.snapshot().cancelled_waiters as usize,
            MAX_NORMAL_WAITERS + MAX_CONTROL_WAITERS + 1
        );
        Ok(())
    }
}
