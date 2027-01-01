//! Only a live, already negotiated ICE transport may recover, on the same
//! selected path. This gate owns no file, authorization, payload or retry.
use crate::direct_frames::network;
use agentlink_domain::DomainError;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{timeout_at, Instant};
use webrtc::ice_transport::ice_connection_state::RTCIceConnectionState as Ice;

// Inside the application's four-second frame I/O budget and ICE failure timer.
const GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Ready(u64),
    Interrupted { epoch: u64, until: Instant },
    Ended,
}

#[derive(Clone)]
pub(super) struct PathGate(watch::Sender<Phase>);

impl PathGate {
    pub(super) fn new() -> Self {
        Self(watch::channel(Phase::Starting).0)
    }
    pub(super) fn observe(&self, ice: Ice) {
        self.update(ice, Instant::now());
    }
    fn update(&self, ice: Ice, now: Instant) {
        self.0.send_if_modified(|state| {
            let next = match (*state, ice) {
                (Phase::Ended, _) | (_, Ice::Closed | Ice::Failed) => Phase::Ended,
                (Phase::Interrupted { until, .. }, _) if now >= until => Phase::Ended,
                (Phase::Starting, Ice::Connected | Ice::Completed) => Phase::Ready(0),
                (Phase::Ready(epoch), Ice::Disconnected | Ice::Checking) => Phase::Interrupted {
                    epoch,
                    until: now + GRACE,
                },
                (Phase::Interrupted { epoch, .. }, Ice::Connected | Ice::Completed) => epoch
                    .checked_add(1)
                    .map(Phase::Ready)
                    .unwrap_or(Phase::Ended),
                (other, _) => other,
            };
            let modified = *state != next;
            *state = next;
            modified
        });
    }
    pub(super) fn close(&self) {
        self.observe(Ice::Closed);
    }
    pub(super) fn subscribe(&self) -> PathReadiness {
        PathReadiness {
            gate: self.clone(),
            rx: self.0.subscribe(),
        }
    }
}

pub(super) struct PathReadiness {
    gate: PathGate,
    rx: watch::Receiver<Phase>,
}
impl PathReadiness {
    pub(super) async fn ready(&mut self) -> Result<u64, DomainError> {
        loop {
            let state = *self.rx.borrow_and_update();
            match state {
                Phase::Ready(epoch) => return Ok(epoch),
                Phase::Ended => return Err(network()),
                Phase::Starting => self.changed().await?,
                Phase::Interrupted { until, .. } => {
                    match timeout_at(until, self.changed()).await {
                        Ok(result) => result?,
                        Err(_) => {
                            // Do not permanently close a *newer* state in a timeout/connected race.
                            self.gate.0.send_if_modified(|s| {
                                if *s == state {
                                    *s = Phase::Ended;
                                    true
                                } else {
                                    false
                                }
                            });
                        }
                    }
                }
            }
        }
    }
    pub(super) fn still_ready(&self, epoch: u64) -> bool {
        *self.rx.borrow() == Phase::Ready(epoch)
    }
    pub(super) async fn changed(&mut self) -> Result<(), DomainError> {
        self.rx.changed().await.map_err(|_| network())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn duplicate_events_do_not_renew_grace_and_late_callbacks_cannot_revive() {
        let gate = PathGate::new();
        let start = Instant::now();
        gate.update(Ice::Connected, start);
        gate.update(Ice::Disconnected, start);
        gate.update(Ice::Disconnected, start + GRACE / 2);
        gate.update(Ice::Connected, start + GRACE);
        assert!(gate.subscribe().ready().await.is_err());
    }

    #[tokio::test]
    async fn close_preempts_wait_and_old_readiness_is_invalid_after_short_cut(
    ) -> Result<(), DomainError> {
        let gate = PathGate::new();
        let mut r = gate.subscribe();
        gate.observe(Ice::Connected);
        let previous = r.ready().await?;
        gate.observe(Ice::Disconnected);
        assert!(!r.still_ready(previous));
        gate.observe(Ice::Connected);
        assert_ne!(previous, r.ready().await?);
        gate.observe(Ice::Disconnected);
        let wait = r.ready();
        tokio::pin!(wait);
        assert!(futures_util::poll!(&mut wait).is_pending());
        gate.close();
        gate.observe(Ice::Connected);
        assert!(wait.await.is_err());
        Ok(())
    }
}
