//! Target-owned resource lifetimes. A monotonic idle lease only narrows access;
//! the verified session, capability and owner revocation remain authoritative.
use agentlink_domain::{Capability, DeviceId, RequestId, SessionId};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct IdleLease {
    last_activity: Instant,
    deadline: Instant,
    idle_timeout: Duration,
    retired: bool,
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
            retired: false,
        })
    }
    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }
    pub(crate) fn is_live(&self, now: Instant) -> bool {
        !self.retired && self.last_activity <= now && now < self.deadline()
    }
    /// Only successful authorized activity may renew; never revive an expired lease.
    pub(crate) fn renew(&mut self, now: Instant) -> bool {
        if !self.is_live(now) {
            self.retired = true;
            return false;
        }
        let Some(next) = Self::new(now, self.idle_timeout) else {
            self.retired = true;
            return false;
        };
        *self = next;
        true
    }
}

/// Assigned by the verified host, never selected by a resource RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResourceScope {
    pub(crate) session: SessionId,
    pub(crate) peer: DeviceId,
    pub(crate) kind: Capability,
}

/// No global lookup: handles and receipts belong to this single verified scope.
/// IDs are never evicted to make space for replays during the same grant.
pub(crate) struct ResourceRegistry<H, R> {
    scope: ResourceScope,
    slots: BTreeMap<RequestId, Slot<H, R>>,
    max_live: usize,
    max_ids: usize,
}
enum Slot<H, R> {
    Reserved,
    Creating,
    Owned { handle: H, closing: bool },
    NoResource,
    Closed(R),
    CleanupUnknown(Option<R>),
}
impl<H, R> Slot<H, R> {
    fn from_receipt(receipt: R, confirmed: bool) -> Self {
        if confirmed {
            Self::Closed(receipt)
        } else {
            Self::CleanupUnknown(Some(receipt))
        }
    }
    fn occupies_capacity(&self) -> bool {
        !matches!(self, Self::NoResource | Self::Closed(_))
    }
}
impl<H, R> ResourceRegistry<H, R> {
    pub(crate) fn new(scope: ResourceScope, max_live: usize, max_ids: usize) -> Self {
        Self {
            scope,
            slots: BTreeMap::new(),
            max_live,
            max_ids,
        }
    }
    pub(crate) fn scope(&self) -> ResourceScope {
        self.scope
    }

    pub(crate) fn reserve(&mut self, id: RequestId) -> Option<Reservation<'_, H, R>> {
        if self.slots.len() >= self.max_ids
            || self
                .slots
                .values()
                .filter(|s| s.occupies_capacity())
                .count()
                >= self.max_live
        {
            return None;
        }
        match self.slots.entry(id) {
            std::collections::btree_map::Entry::Vacant(e) => {
                Some(Reservation(e.insert(Slot::Reserved)))
            }
            std::collections::btree_map::Entry::Occupied(_) => None,
        }
    }
    pub(crate) fn active(&self, id: RequestId) -> Option<&H> {
        match self.slots.get(&id)? {
            Slot::Owned {
                handle,
                closing: false,
            } => Some(handle),
            _ => None,
        }
    }
    pub(crate) fn handles(&self) -> impl Iterator<Item = (RequestId, &H)> {
        self.slots.iter().filter_map(|(id, entry)| match entry {
            Slot::Owned { handle, .. } => Some((*id, handle)),
            _ => None,
        })
    }
    /// Keep the handle in the registry across the await. Cancellation must
    /// not reopen the slot, lose the actor, or make it usable for operations.
    pub(crate) fn begin_close(&mut self, id: RequestId) -> Option<&mut H> {
        match self.slots.get_mut(&id)? {
            Slot::Owned { handle, closing } => {
                *closing = true;
                Some(handle)
            }
            _ => None,
        }
    }
    pub(crate) fn finish_close(&mut self, id: RequestId, receipt: R, confirmed: bool) -> bool {
        let Some(slot @ Slot::Owned { .. }) = self.slots.get_mut(&id) else {
            return false;
        };
        *slot = Slot::from_receipt(receipt, confirmed);
        true
    }
    pub(crate) fn receipt(&self, id: RequestId) -> Option<&R> {
        match self.slots.get(&id)? {
            Slot::Closed(r) | Slot::CleanupUnknown(Some(r)) => Some(r),
            _ => None,
        }
    }
    pub(crate) fn unconfirmed(&self, id: RequestId) -> bool {
        matches!(self.slots.get(&id), Some(Slot::CleanupUnknown(_)))
    }
    pub(crate) fn has_unconfirmed(&self) -> bool {
        self.slots
            .values()
            .any(|e| matches!(e, Slot::CleanupUnknown(_)))
    }
}

/// Before native work starts a cancelled reservation burns its ID but releases
/// capacity. Once armed, cancellation/lost worker receipt fences the slot.
pub(crate) struct Reservation<'a, H, R>(&'a mut Slot<H, R>);
impl<H, R> Reservation<'_, H, R> {
    pub(crate) fn starting(&mut self) {
        *self.0 = Slot::Creating;
    }
    pub(crate) fn no_resource(self) {
        *self.0 = Slot::NoResource;
    }
    pub(crate) fn install(self, handle: H) {
        *self.0 = Slot::Owned {
            handle,
            closing: false,
        };
    }
    pub(crate) fn closed(self, receipt: R, confirmed: bool) {
        *self.0 = Slot::from_receipt(receipt, confirmed);
    }
}
impl<H, R> Drop for Reservation<'_, H, R> {
    fn drop(&mut self) {
        match self.0 {
            Slot::Reserved => *self.0 = Slot::NoResource,
            Slot::Creating => *self.0 = Slot::CleanupUnknown(None),
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_deadline_is_not_renewable() -> Result<(), &'static str> {
        let start = Instant::now();
        let timeout = Duration::from_secs(12);
        let mut lease = IdleLease::new(start, timeout).ok_or("bounded lease")?;
        assert!(lease.renew(start + Duration::from_secs(5)));
        let end = start + Duration::from_secs(17);
        assert_eq!(lease.deadline(), end);
        assert!(lease.is_live(end - Duration::from_nanos(1)));
        assert!(!lease.is_live(end));
        assert!(!lease.renew(end));
        assert!(!lease.renew(end + timeout));
        assert!(!lease.renew(end - Duration::from_nanos(1)));
        assert_eq!(lease.deadline(), end);
        Ok(())
    }

    #[test]
    fn zero_overflow_and_clock_regression_fail_closed() -> Result<(), &'static str> {
        let start = Instant::now();
        let timeout = Duration::from_secs(2);
        assert!(IdleLease::new(start, Duration::ZERO).is_none());
        assert!(IdleLease::new(start, Duration::MAX).is_none());
        let mut lease = IdleLease::new(start, timeout).ok_or("bounded lease")?;
        assert!(lease.renew(start + Duration::from_secs(1)));
        let end = lease.deadline();
        assert!(!lease.is_live(start));
        assert!(!lease.renew(start));
        assert_eq!(lease.deadline(), end);
        Ok(())
    }

    fn registry(max_live: usize, max_ids: usize) -> ResourceRegistry<u8, u8> {
        ResourceRegistry::new(
            ResourceScope {
                session: SessionId::new(),
                peer: DeviceId::new(),
                kind: Capability::FullTerminal,
            },
            max_live,
            max_ids,
        )
    }

    #[test]
    fn pending_launch_loss_fences_only_its_scope_and_denial_burns_id() -> Result<(), &'static str> {
        let id = RequestId::new();
        let mut a = registry(1, 32);
        let mut b = registry(1, 32);
        assert_ne!(a.scope(), b.scope());
        drop(a.reserve(id).ok_or("reserve")?); // no side effect yet
        assert!(a.reserve(id).is_none());
        let next = RequestId::new();
        let mut lost = a.reserve(next).ok_or("next id")?;
        lost.starting();
        drop(lost);
        assert!(a.unconfirmed(next));
        assert!(a.has_unconfirmed());
        assert_eq!(a.handles().count(), 0);
        assert!(a.reserve(RequestId::new()).is_none());
        assert!(!a.finish_close(next, 42, true)); // no owned handle: a stale completion cannot heal uncertainty
        assert!(b.active(next).is_none());
        b.reserve(next).ok_or("independent grant")?.no_resource();
        Ok(())
    }

    #[test]
    fn handles_and_receipts_are_exact_bounded_and_not_replayable() -> Result<(), &'static str> {
        let ids = [
            RequestId::new(),
            RequestId::new(),
            RequestId::new(),
            RequestId::new(),
        ];
        let mut r = registry(1, 3);
        r.reserve(ids[0]).ok_or("one")?.no_resource();
        r.reserve(ids[1]).ok_or("two")?.install(7);
        assert_eq!(r.active(ids[1]), Some(&7));
        assert_eq!(r.handles().next(), Some((ids[1], &7)));
        assert!(r.begin_close(ids[2]).is_none());
        assert_eq!(r.begin_close(ids[1]).as_deref(), Some(&7));
        assert!(r.active(ids[1]).is_none());
        assert!(r.reserve(ids[2]).is_none()); // attempted open does not consume another ID
        assert!(r.finish_close(ids[1], 8, true));
        assert_eq!(r.receipt(ids[1]), Some(&8));
        assert!(!r.finish_close(ids[1], 9, true));
        assert!(r.reserve(ids[1]).is_none());
        r.reserve(ids[2]).ok_or("three")?.closed(99, false);
        assert_eq!(r.receipt(ids[2]), Some(&99));
        assert!(r.reserve(ids[3]).is_none());
        let mut history = registry(1, 32);
        for _ in 0..32 {
            history
                .reserve(RequestId::new())
                .ok_or("id within budget")?
                .no_resource();
        }
        assert!(history.reserve(RequestId::new()).is_none());
        Ok(())
    }
}

#[cfg(test)]
#[path = "resource_lifecycle_properties.rs"]
mod properties;
