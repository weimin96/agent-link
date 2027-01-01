//! Exact relay WebSocket channel queue depth and byte gauges. Counters are
//! updated before enqueue (compensated on failure) and on receive, so items can
//! never be dequeued before they are counted and totals never drift.
use std::sync::atomic::{AtomicIsize, Ordering};

static OUT_MESSAGES: AtomicIsize = AtomicIsize::new(0);
static OUT_BYTES: AtomicIsize = AtomicIsize::new(0);
static IN_MESSAGES: AtomicIsize = AtomicIsize::new(0);
static IN_BYTES: AtomicIsize = AtomicIsize::new(0);

pub(crate) fn out_add(bytes: usize) {
    OUT_MESSAGES.fetch_add(1, Ordering::Relaxed);
    OUT_BYTES.fetch_add(bytes.min(isize::MAX as usize) as isize, Ordering::Relaxed);
}
pub(crate) fn out_sub(bytes: usize) {
    OUT_MESSAGES.fetch_sub(1, Ordering::Relaxed);
    OUT_BYTES.fetch_sub(bytes.min(isize::MAX as usize) as isize, Ordering::Relaxed);
}
pub(crate) fn in_add(bytes: usize) {
    IN_MESSAGES.fetch_add(1, Ordering::Relaxed);
    IN_BYTES.fetch_add(bytes.min(isize::MAX as usize) as isize, Ordering::Relaxed);
}
pub(crate) fn in_sub(bytes: usize) {
    IN_MESSAGES.fetch_sub(1, Ordering::Relaxed);
    IN_BYTES.fetch_sub(bytes.min(isize::MAX as usize) as isize, Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RelayWsQueueSnapshot {
    pub out_messages: u64,
    pub out_bytes: u64,
    pub in_messages: u64,
    pub in_bytes: u64,
}

fn non_negative(value: isize) -> u64 {
    u64::try_from(value.max(0)).unwrap_or(0)
}

pub fn relay_ws_queue_snapshot() -> RelayWsQueueSnapshot {
    RelayWsQueueSnapshot {
        out_messages: non_negative(OUT_MESSAGES.load(Ordering::Relaxed)),
        out_bytes: non_negative(OUT_BYTES.load(Ordering::Relaxed)),
        in_messages: non_negative(IN_MESSAGES.load(Ordering::Relaxed)),
        in_bytes: non_negative(IN_BYTES.load(Ordering::Relaxed)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_add_sub_returns_to_zero_even_interleaved() {
        out_add(100);
        in_add(40);
        out_add(50);
        out_sub(100);
        assert_eq!(relay_ws_queue_snapshot().out_bytes, 50);
        assert_eq!(relay_ws_queue_snapshot().out_messages, 1);
        in_sub(40);
        out_sub(50);
        assert_eq!(relay_ws_queue_snapshot(), RelayWsQueueSnapshot::default());
    }
}
