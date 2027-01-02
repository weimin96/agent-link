//! Target-owned resource lifetimes. A monotonic idle lease only narrows access;
//! the verified session, capability and owner revocation remain authoritative.
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub(crate) struct IdleLease {
    last_activity: Instant,
    deadline: Instant,
    idle_timeout: Duration,
}
impl IdleLease {
    pub(crate) fn new(now: Instant, idle_timeout: Duration) -> Option<Self> {
        if idle_timeout.is_zero() {
            return None;
        }
        Some(Self {
            last_activity: now,
            deadline: now.checked_add(idle_timeout)?,
            idle_timeout,
        })
    }
    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }
    pub(crate) fn is_live(&self, now: Instant) -> bool {
        self.last_activity <= now && now < self.deadline()
    }
    /// Only successful authorized activity may renew; never revive an expired lease.
    pub(crate) fn renew(&mut self, now: Instant) -> bool {
        if !self.is_live(now) {
            return false;
        }
        let Some(next) = Self::new(now, self.idle_timeout) else {
            return false;
        };
        *self = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_deadline_is_not_renewable() {
        let start = Instant::now();
        let timeout = Duration::from_secs(12);
        let mut lease = IdleLease::new(start, timeout).unwrap();
        assert!(lease.renew(start + Duration::from_secs(5)));
        let end = start + Duration::from_secs(17);
        assert_eq!(lease.deadline(), end);
        assert!(lease.is_live(end - Duration::from_nanos(1)));
        assert!(!lease.is_live(end));
        assert!(!lease.renew(end));
        assert!(!lease.renew(end + timeout));
        assert_eq!(lease.deadline(), end);
    }

    #[test]
    fn zero_overflow_and_clock_regression_fail_closed() {
        let start = Instant::now();
        let timeout = Duration::from_secs(2);
        assert!(IdleLease::new(start, Duration::ZERO).is_none());
        assert!(IdleLease::new(start, Duration::MAX).is_none());
        let mut lease = IdleLease::new(start, timeout).unwrap();
        assert!(lease.renew(start + Duration::from_secs(1)));
        let end = lease.deadline();
        assert!(!lease.is_live(start));
        assert!(!lease.renew(start));
        assert_eq!(lease.deadline(), end);
    }
}
