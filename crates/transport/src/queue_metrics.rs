//! Exact relay WebSocket channel queue depth and byte gauges. Counters are
//! owned by each admitted queue element. Waiting for an MPSC permit does not
//! count as queued data; aborting or dropping a queue releases all its gauges.
use std::sync::atomic::{AtomicIsize, Ordering};

static OUT_MESSAGES: AtomicIsize = AtomicIsize::new(0);
static OUT_BYTES: AtomicIsize = AtomicIsize::new(0);
static IN_MESSAGES: AtomicIsize = AtomicIsize::new(0);
static IN_BYTES: AtomicIsize = AtomicIsize::new(0);

struct QueueGauge {
    messages: &'static AtomicIsize,
    total_bytes: &'static AtomicIsize,
    bytes: isize,
}
impl QueueGauge {
    fn new(
        messages: &'static AtomicIsize,
        total_bytes: &'static AtomicIsize,
        bytes: usize,
    ) -> Self {
        let bytes = bytes.min(isize::MAX as usize) as isize;
        messages.fetch_add(1, Ordering::Relaxed);
        total_bytes.fetch_add(bytes, Ordering::Relaxed);
        Self {
            messages,
            total_bytes,
            bytes,
        }
    }
}
impl Drop for QueueGauge {
    fn drop(&mut self) {
        self.messages.fetch_sub(1, Ordering::Relaxed);
        self.total_bytes.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Construct only after acquiring a bounded send permit. Separate ownership of
/// the gauge permits moving the payload out without duplicating or forgetting
/// the accounting on the receive path.
pub(crate) struct Queued<T> {
    item: T,
    _gauge: QueueGauge,
}
impl<T> Queued<T> {
    pub(crate) fn outbound(item: T, bytes: usize) -> Self {
        Self {
            item,
            _gauge: QueueGauge::new(&OUT_MESSAGES, &OUT_BYTES, bytes),
        }
    }
    pub(crate) fn inbound(item: T, bytes: usize) -> Self {
        Self {
            item,
            _gauge: QueueGauge::new(&IN_MESSAGES, &IN_BYTES, bytes),
        }
    }
    pub(crate) fn into_inner(self) -> T {
        self.item
    }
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
