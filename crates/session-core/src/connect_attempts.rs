//! Exact same-user connection attempts. Cancellation and publication share
//! one lock, so a delayed owner approval cannot resurrect a stopped attempt.
use agentlink_application::{ControllerRegistry, ControllerSession};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const MAX_ATTEMPTS: usize = 256;
const TOMBSTONE_TTL: Duration = Duration::from_secs(600);

enum State {
    Pending(watch::Sender<bool>),
    Cancelled,
    Finished,
    Published(SessionId),
}
struct Attempt {
    state: State,
    touched: Instant,
}
#[derive(Default)]
pub(crate) struct ConnectAttempts {
    attempts: HashMap<RequestId, Attempt>,
    in_progress: HashSet<RequestId>,
}
impl ConnectAttempts {
    fn prune(&mut self, registry: &ControllerRegistry) {
        self.attempts.retain(|_, attempt| match attempt.state {
            State::Pending(_) => true,
            State::Published(session_id) => {
                registry.lookup(session_id).ok().flatten().is_some()
                    || attempt.touched.elapsed() < TOMBSTONE_TTL
            }
            State::Cancelled | State::Finished => attempt.touched.elapsed() < TOMBSTONE_TTL,
        });
    }
    fn ensure_room(&self) -> Result<(), DomainError> {
        if self.attempts.len() >= MAX_ATTEMPTS {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "too many connection attempts",
            ));
        }
        Ok(())
    }
    pub(crate) fn begin(
        &mut self,
        registry: &ControllerRegistry,
        id: RequestId,
    ) -> Result<watch::Receiver<bool>, DomainError> {
        registry.check_capacity()?;
        self.prune(registry);
        if let Some(attempt) = self.attempts.get(&id) {
            let code = if matches!(attempt.state, State::Cancelled) {
                ErrorCode::SessionRevoked
            } else {
                ErrorCode::RequestConflict
            };
            return Err(DomainError::new(
                code,
                "connection attempt already used or cancelled",
            ));
        }
        self.ensure_room()?;
        let (tx, rx) = watch::channel(false);
        self.attempts.insert(
            id,
            Attempt {
                state: State::Pending(tx),
                touched: Instant::now(),
            },
        );
        self.in_progress.insert(id);
        Ok(rx)
    }
    pub(crate) fn shutdown_if_idle(
        &self,
        registry: &ControllerRegistry,
    ) -> Result<(), DomainError> {
        if !self.in_progress.is_empty() {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "connection or cancellation still in progress",
            ));
        }
        registry.begin_shutdown_if_idle()
    }
    pub(crate) fn publish(
        &mut self,
        registry: &ControllerRegistry,
        id: RequestId,
        session: Arc<ControllerSession>,
    ) -> Result<(), DomainError> {
        let attempt = self.attempts.get_mut(&id).ok_or_else(|| {
            DomainError::new(ErrorCode::SessionRevoked, "connection attempt unavailable")
        })?;
        if !matches!(&attempt.state,State::Pending(tx) if !*tx.borrow()) {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "connection attempt cancelled",
            ));
        }
        registry.publish(session.clone())?;
        attempt.state = State::Published(session.session_id);
        attempt.touched = Instant::now();
        self.in_progress.remove(&id);
        Ok(())
    }
    pub(crate) fn finish_failed(&mut self, id: RequestId) {
        self.in_progress.remove(&id);
        if let Some(attempt) = self.attempts.get_mut(&id) {
            if matches!(attempt.state, State::Pending(_)) {
                attempt.state = State::Finished;
                attempt.touched = Instant::now();
            }
        }
    }
    /// Returns a locally stopped session (if one had already been published)
    /// for best-effort notification outside the attempt lock.
    pub(crate) fn cancel(
        &mut self,
        registry: &ControllerRegistry,
        id: RequestId,
    ) -> Result<Option<Arc<ControllerSession>>, DomainError> {
        self.prune(registry);
        if !self.attempts.contains_key(&id) {
            self.ensure_room()?;
            self.attempts.insert(
                id,
                Attempt {
                    state: State::Cancelled,
                    touched: Instant::now(),
                },
            );
            return Ok(None);
        }
        let entry = self.attempts.get_mut(&id).ok_or_else(|| {
            DomainError::new(ErrorCode::StateUnknown, "connection attempt unavailable")
        })?;
        let mut stopped = None;
        match &entry.state {
            State::Pending(tx) => {
                tx.send_replace(true);
            }
            State::Published(session_id) => {
                if let Some(session) = registry.lookup(*session_id)? {
                    session.request_local_stop();
                    registry.remove(*session_id)?;
                    stopped = Some(session);
                }
            }
            State::Cancelled | State::Finished => {}
        }
        entry.state = State::Cancelled;
        entry.touched = Instant::now();
        Ok(stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upgrade_shutdown_refuses_pending_even_after_cancel_and_fences_new_connections(
    ) -> Result<(), DomainError> {
        let mut attempts = ConnectAttempts::default();
        let registry = ControllerRegistry::new(1);
        let id = RequestId::new();
        let receiver = attempts.begin(&registry, id)?;
        assert!(attempts.shutdown_if_idle(&registry).is_err());
        attempts.cancel(&registry, id)?;
        assert!(*receiver.borrow());
        assert!(attempts.shutdown_if_idle(&registry).is_err());
        attempts.finish_failed(id);
        attempts.shutdown_if_idle(&registry)?;
        assert!(attempts.begin(&registry, RequestId::new()).is_err());
        Ok(())
    }
    #[test]
    fn cancellation_before_registration_is_a_tombstone_and_pending_cancel_signals(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut attempts = ConnectAttempts::default();
        let registry = ControllerRegistry::new(1);
        let first = RequestId::new();
        assert!(attempts.cancel(&registry, first)?.is_none());
        assert_eq!(
            attempts
                .begin(&registry, first)
                .err()
                .ok_or("late start accepted")?
                .code(),
            ErrorCode::SessionRevoked
        );
        let second = RequestId::new();
        let receiver = attempts.begin(&registry, second)?;
        assert!(!*receiver.borrow());
        assert!(attempts.cancel(&registry, second)?.is_none());
        assert!(*receiver.borrow());
        assert!(attempts.cancel(&registry, second)?.is_none());
        assert!(attempts.begin(&registry, second).is_err());
        Ok(())
    }
}
