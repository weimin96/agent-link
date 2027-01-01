//! Target-local admission control independent of lifetime and capabilities.
//! Pause denies new requests and invalidates outstanding approval tickets;
//! already accepted work may finish and can be queried/cancelled.
use devbridge_domain::{DomainError, ErrorCode};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

#[derive(Debug, Default, Clone)]
pub struct HostOperationGate(Arc<AtomicU64>);

/// A handle to this particular gate and admission generation, not transferable
/// to another target gate. Expiry, identity and capability checks remain separate.
#[derive(Clone)]
pub struct PendingAdmission {
    gate: HostOperationGate,
    generation: u64,
}
impl PendingAdmission {
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.gate.still_admitted(self.generation)
    }
}
impl HostOperationGate {
    #[must_use]
    pub fn request_admission(&self) -> Option<PendingAdmission> {
        self.admit().map(|generation| PendingAdmission {
            gate: self.clone(),
            generation,
        })
    }
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.0.load(Ordering::Acquire) & 1 != 0
    }
    pub fn set_paused(&self, paused: bool) -> Result<(), DomainError> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
                if (v & 1 != 0) == paused {
                    Some(v)
                } else {
                    v.checked_add(1)
                }
            })
            .map(|_| ())
            .map_err(|_| {
                DomainError::new(
                    ErrorCode::InternalError,
                    "host admission generation exhausted",
                )
            })
    }
    pub(crate) fn admit(&self) -> Option<u64> {
        let generation = self.0.load(Ordering::Acquire);
        (generation & 1 == 0).then_some(generation)
    }
    pub(crate) fn still_admitted(&self, ticket: u64) -> bool {
        ticket & 1 == 0 && self.0.load(Ordering::Acquire) == ticket
    }
}
/// One controller connection only. A stale report must not leave a finite-lease
/// client permanently paused, nor claim an old open gate is still open.
#[derive(Default)]
#[cfg(any(test, feature = "native-adapters"))]
pub(crate) struct PeerAdmission(std::sync::Mutex<Option<(std::time::Instant, bool)>>);
#[cfg(any(test, feature = "native-adapters"))]
impl PeerAdmission {
    pub(crate) fn observe(&self, value: Option<bool>) {
        if let Ok(mut sample) = self.0.lock() {
            *sample = value.map(|v| (std::time::Instant::now(), v));
        }
    }
    pub(crate) fn state(&self) -> devbridge_domain::readiness::Admission {
        const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(35);
        self.0
            .lock()
            .ok()
            .and_then(|sample| *sample)
            .filter(|(time, _)| time.elapsed() <= MAX_AGE)
            .map_or(devbridge_domain::readiness::Admission::Unknown, |(_, v)| {
                v.into()
            })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_and_stale_peer_observations_never_imply_open_or_stuck_paused() {
        use devbridge_domain::readiness::Admission::*;
        let fact = PeerAdmission::default();
        assert_eq!(fact.state(), Unknown);
        fact.observe(Some(false));
        assert_eq!(fact.state(), Open);
        fact.observe(Some(true));
        assert_eq!(fact.state(), Paused);
        fact.observe(None);
        assert_eq!(fact.state(), Unknown);
        let old = std::time::Instant::now() - std::time::Duration::from_secs(36);
        let fact = PeerAdmission(std::sync::Mutex::new(Some((old, true))));
        assert_eq!(fact.state(), Unknown);
    }
    #[test]
    fn pause_resume_never_resurrects_old_pending_approval() -> Result<(), DomainError> {
        let gate = HostOperationGate::default();
        let portable_ticket = gate
            .request_admission()
            .ok_or_else(|| DomainError::invalid_argument("initial request paused"))?;
        assert!(portable_ticket.is_current());
        let ticket = gate
            .admit()
            .ok_or_else(|| DomainError::invalid_argument("initial admission denied"))?;
        assert!(gate.still_admitted(ticket));
        gate.set_paused(true)?;
        assert!(gate.is_paused() && gate.admit().is_none() && !gate.still_admitted(ticket));
        assert!(!portable_ticket.is_current());
        gate.set_paused(false)?;
        assert!(!gate.is_paused() && !gate.still_admitted(ticket));
        let next = gate
            .admit()
            .ok_or_else(|| DomainError::invalid_argument("resume denied"))?;
        assert!(gate.still_admitted(next));
        gate.set_paused(false)?;
        assert!(gate.still_admitted(next));
        Ok(())
    }
}
