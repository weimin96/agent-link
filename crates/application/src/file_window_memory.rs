//! Aggregate budget for plaintext file receive-window assembly. Includes
//! windows whose blocking disk worker has outlived its awaiting future.
//! Codec, wire queues and digest workers retain their existing separate bounds.
use agentlink_domain::{DomainError, ErrorCode};
use std::sync::Arc;
use tokio::sync::{Semaphore, SemaphorePermit};

// Reserve independent capacity for a target accepting an authorized upload
// even when the same process is busy receiving controller downloads. Sixteen
// MiB covers 32 fully grown 16 x 32 KiB controller windows; eight MiB covers
// eleven 16 x 44 KiB incoming windows. Ordinary 1–4 transfers are unaffected.
const CONTROLLER_BYTES: usize = 16 * 1024 * 1024;
const TARGET_BYTES: usize = 8 * 1024 * 1024;
static CONTROLLER: Semaphore = Semaphore::const_new(CONTROLLER_BYTES);
static TARGET: Semaphore = Semaphore::const_new(TARGET_BYTES);

fn exhausted() -> DomainError {
    DomainError::new(
        ErrorCode::RateLimited,
        "file receive window memory budget exhausted",
    )
}
fn reserve(semaphore: &Semaphore, bytes: usize) -> Result<SemaphorePermit<'_>, DomainError> {
    let amount = u32::try_from(bytes.max(1)).map_err(|_| exhausted())?;
    semaphore.try_acquire_many(amount).map_err(|_| exhausted())
}

/// Budget an entire controller receiving operation before offering a remote
/// read. Under shared pressure choose a smaller legal window, not a late
/// failure while a correlated remote window or grant is outstanding.
pub(super) struct ControllerWindowMemory {
    parts: u8,
    permit: Arc<SemaphorePermit<'static>>,
}
impl ControllerWindowMemory {
    pub(super) fn reserve(max_parts: u8, part_bytes: usize) -> Result<Self, DomainError> {
        let (parts, permit) = reserve_at_most(&CONTROLLER, max_parts, part_bytes)?;
        Ok(Self {
            parts,
            permit: Arc::new(permit),
        })
    }
    pub(super) fn parts(&self) -> u8 {
        self.parts
    }
    pub(super) fn hold_for_disk(&self) -> Arc<SemaphorePermit<'static>> {
        self.permit.clone()
    }
}
fn reserve_at_most(
    semaphore: &Semaphore,
    max_parts: u8,
    part_bytes: usize,
) -> Result<(u8, SemaphorePermit<'_>), DomainError> {
    for parts in (1..=max_parts.min(agentlink_protocol::MAX_DIRECT_FILE_WINDOW_PARTS)).rev() {
        if let Some(bytes) = usize::from(parts).checked_mul(part_bytes) {
            if let Ok(permit) = reserve(semaphore, bytes) {
                return Ok((parts, permit));
            }
        }
    }
    Err(exhausted())
}
pub(super) fn reserve_target(bytes: usize) -> Result<SemaphorePermit<'static>, DomainError> {
    reserve(&TARGET, bytes)
}
/// Exact semaphore-reserved plaintext window bytes (including detached disk owners).
pub(super) fn reserved_bytes() -> (usize, usize) {
    (
        CONTROLLER_BYTES.saturating_sub(CONTROLLER.available_permits()),
        TARGET_BYTES.saturating_sub(TARGET.available_permits()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_budget_scales_down_safely_and_releases_after_detached_disk_owner(
    ) -> Result<(), DomainError> {
        let pool = Semaphore::new(16 * 32 * 1024);
        let (count, first) = reserve_at_most(&pool, 12, 32 * 1024)?;
        assert_eq!(count, 12);
        let (count, next) = reserve_at_most(&pool, 16, 32 * 1024)?;
        assert_eq!(count, 4);
        let active = Arc::new(next);
        let disk = active.clone();
        drop(active);
        assert_eq!(pool.available_permits(), 0);
        assert!(reserve_at_most(&pool, 1, 32 * 1024).is_err());
        drop(disk);
        assert_eq!(pool.available_permits(), 4 * 32 * 1024);
        drop(first);
        assert_eq!(pool.available_permits(), 16 * 32 * 1024);
        Ok(())
    }
}
