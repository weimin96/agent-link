//! Ephemeral target-side grant ownership. No handle or approval crosses a session.
use super::{
    cleanup_unconfirmed, control::MAX_RULES, local_rules::ProxyBinding, unauthorized, DeviceId,
    DomainError, SessionId, NETWORK_SETTLE_BUDGET,
};
use std::{collections::HashMap, future::Future, time::Duration};
use tokio::{
    sync::watch,
    task::{AbortHandle, JoinError, JoinSet},
    time::timeout,
};

pub(crate) struct HostNetworkJobs {
    owner: Option<(SessionId, DeviceId)>,
    grants: HashMap<ProxyBinding, AbortHandle>,
    workers: JoinSet<ProxyBinding>,
    stopping: watch::Sender<bool>,
    cleanup_unknown: bool,
}

impl Default for HostNetworkJobs {
    fn default() -> Self {
        Self {
            owner: None,
            grants: HashMap::new(),
            workers: JoinSet::new(),
            stopping: watch::channel(false).0,
            cleanup_unknown: false,
        }
    }
}

impl HostNetworkJobs {
    fn record_join(&mut self, result: Result<ProxyBinding, JoinError>) {
        if let Ok(key) = result {
            self.grants.remove(&key);
        } else {
            // A forcibly dropped parent can no longer attest to child/lane cleanup.
            // Do not recycle its slot or serve more grants from this owner.
            self.cleanup_unknown = true;
            self.stop_all();
        }
    }

    pub(crate) fn available(&mut self) -> bool {
        while let Some(result) = self.workers.try_join_next() {
            self.record_join(result);
        }
        !*self.stopping.borrow() && self.grants.len() < MAX_RULES
    }

    pub(super) fn admits(&mut self, session: SessionId, peer: DeviceId) -> bool {
        self.available() && self.owner.is_none_or(|owner| owner == (session, peer))
    }

    pub(super) fn shutdown_signal(&self) -> watch::Sender<bool> {
        self.stopping.clone()
    }

    pub(super) fn spawn(
        &mut self,
        key: ProxyBinding,
        peer: DeviceId,
        work: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), DomainError> {
        if !self.admits(key.session, peer) || self.grants.contains_key(&key) {
            return Err(unauthorized());
        }
        self.owner = Some((key.session, peer));
        let worker = self.workers.spawn(async move {
            work.await;
            key
        });
        self.grants.insert(key, worker);
        Ok(())
    }

    /// Synchronous admission/data fence; callers can signal all resource types
    /// before waiting for any of them. Sending is not proof of termination.
    pub(crate) fn stop_all(&mut self) {
        self.stopping.send_replace(true);
    }

    pub(crate) async fn settle(&mut self) -> Result<(), DomainError> {
        self.settle_within(NETWORK_SETTLE_BUDGET).await
    }

    async fn settle_within(&mut self, budget: Duration) -> Result<(), DomainError> {
        self.stop_all();
        if timeout(budget, async {
            while let Some(result) = self.workers.join_next().await {
                self.record_join(result);
            }
        })
        .await
        .is_err()
        {
            for grant in self.grants.values() {
                grant.abort();
            }
            self.cleanup_unknown = true;
        }
        if self.cleanup_unknown || !self.grants.is_empty() {
            Err(cleanup_unconfirmed())
        } else {
            Ok(())
        }
    }
}

impl Drop for HostNetworkJobs {
    fn drop(&mut self) {
        self.stop_all();
        // JoinSet also aborts on drop. Cancellation here is best effort, never a receipt.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait_for_revoke;
    use agentlink_domain::{ErrorCode, RequestId};
    use std::future::pending;
    use tokio::sync::oneshot;

    fn key(session: SessionId) -> ProxyBinding {
        ProxyBinding {
            session,
            grant: RequestId::new(),
        }
    }

    #[tokio::test]
    async fn exact_owner_capacity_and_duplicate_grant_admission() -> Result<(), DomainError> {
        let mut jobs = HostNetworkJobs::default();
        let session = SessionId::new();
        let peer = DeviceId::new();
        let first = key(session);
        let mut stop = jobs.shutdown_signal().subscribe();
        jobs.spawn(first, peer, async move { wait_for_revoke(&mut stop).await })?;
        assert!(jobs.spawn(first, peer, pending()).is_err());
        assert!(jobs
            .spawn(key(session), DeviceId::new(), pending())
            .is_err());
        assert!(jobs.spawn(key(SessionId::new()), peer, pending()).is_err());
        for _ in 1..MAX_RULES {
            let mut stop = jobs.shutdown_signal().subscribe();
            jobs.spawn(key(session), peer, async move {
                wait_for_revoke(&mut stop).await
            })?;
        }
        assert!(!jobs.available());
        assert!(jobs.spawn(key(session), peer, pending()).is_err());
        jobs.stop_all();
        jobs.settle().await?;
        assert!(jobs.grants.is_empty());
        assert!(!jobs.available()); // stopping is irreversible even after joins
        assert!(jobs.settle().await.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn stop_is_instant_but_receipt_waits_for_cleanup(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut jobs = HostNetworkJobs::default();
        let (observed, observed_rx) = oneshot::channel();
        let (unblock, gate) = oneshot::channel();
        let mut stop = jobs.shutdown_signal().subscribe();
        jobs.spawn(key(SessionId::new()), DeviceId::new(), async move {
            wait_for_revoke(&mut stop).await;
            let _ = observed.send(());
            let _ = gate.await;
        })?;
        jobs.stop_all();
        assert!(!jobs.available());
        observed_rx.await?;
        {
            let join = jobs.settle();
            tokio::pin!(join);
            assert!(timeout(Duration::from_millis(15), &mut join).await.is_err());
            let _ = unblock.send(());
            join.await?;
        }
        assert!(jobs.grants.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn hung_and_aborted_grants_never_claim_confirmed_cleanup() -> Result<(), DomainError> {
        for inject_abort in [false, true] {
            let mut jobs = HostNetworkJobs::default();
            let k = key(SessionId::new());
            jobs.spawn(k, DeviceId::new(), pending())?;
            if inject_abort {
                jobs.grants[&k].abort();
                tokio::task::yield_now().await;
            }
            assert_eq!(
                jobs.settle_within(Duration::from_millis(20))
                    .await
                    .unwrap_err()
                    .code(),
                ErrorCode::StateUnknown
            );
            assert!(!jobs.available());
            assert!(jobs.grants.contains_key(&k));
            assert_eq!(
                jobs.settle().await.unwrap_err().code(),
                ErrorCode::StateUnknown
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn normally_ended_grants_free_only_their_own_slot() -> Result<(), DomainError> {
        let mut jobs = HostNetworkJobs::default();
        let session = SessionId::new();
        let peer = DeviceId::new();
        let done = key(session);
        jobs.spawn(done, peer, async {})?;
        let active = key(session);
        let mut stop = jobs.shutdown_signal().subscribe();
        jobs.spawn(
            active,
            peer,
            async move { wait_for_revoke(&mut stop).await },
        )?;
        tokio::task::yield_now().await;
        assert!(jobs.available());
        assert!(!jobs.grants.contains_key(&done));
        assert!(jobs.grants.contains_key(&active));
        jobs.settle().await
    }
}
