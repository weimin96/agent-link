//! Aggregate in-flight file transfer memory and queue gauges, built from
//! ownership-following RAII guards and semaphore/channel state. Reading costs
//! relaxed atomic loads only; nothing spawns a worker or timer.
use std::sync::atomic::{AtomicIsize, Ordering};

static RECV_LIVE_BYTES: AtomicIsize = AtomicIsize::new(0);
static SEND_WINDOW_BYTES: AtomicIsize = AtomicIsize::new(0);
static SEND_WINDOW_PARTS: AtomicIsize = AtomicIsize::new(0);

/// Tracks actual plaintext bytes owned by a receive window/disk worker. Moves
/// with the buffer and releases its count on drop (cancel/error safe).
pub(crate) struct RecvLiveGuard {
    bytes: usize,
}
impl RecvLiveGuard {
    pub(crate) fn new(bytes: usize) -> Self {
        let bytes = bytes.min(isize::MAX as usize);
        RECV_LIVE_BYTES.fetch_add(bytes as isize, Ordering::Relaxed);
        Self { bytes }
    }
    pub(crate) fn set(&mut self, bytes: usize) {
        let next = bytes.min(isize::MAX as usize);
        RECV_LIVE_BYTES.fetch_add((next as isize) - (self.bytes as isize), Ordering::Relaxed);
        self.bytes = next;
    }
}
impl Drop for RecvLiveGuard {
    fn drop(&mut self) {
        RECV_LIVE_BYTES.fetch_sub(self.bytes as isize, Ordering::Relaxed);
    }
}

/// Tracks unacknowledged upload window parts/bytes until cumulative durable ACK
/// or early return. `reset()` clears the window after confirmed ACK.
pub(crate) struct WindowInflightGuard {
    bytes: usize,
    parts: usize,
}
impl WindowInflightGuard {
    pub(crate) fn new() -> Self {
        Self { bytes: 0, parts: 0 }
    }
    pub(crate) fn add(&mut self, bytes: usize) {
        let bytes = bytes.min(isize::MAX as usize);
        SEND_WINDOW_BYTES.fetch_add(bytes as isize, Ordering::Relaxed);
        SEND_WINDOW_PARTS.fetch_add(1, Ordering::Relaxed);
        self.bytes += bytes;
        self.parts += 1;
    }
    pub(crate) fn reset(&mut self) {
        SEND_WINDOW_BYTES.fetch_sub(self.bytes as isize, Ordering::Relaxed);
        SEND_WINDOW_PARTS.fetch_sub(self.parts as isize, Ordering::Relaxed);
        self.bytes = 0;
        self.parts = 0;
    }
}
impl Drop for WindowInflightGuard {
    fn drop(&mut self) {
        self.reset();
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TransferMemorySnapshot {
    /// Reserved receive window budget in use (16 MiB controller pool).
    pub recv_controller_reserved_bytes: u64,
    /// Reserved receive window budget in use (8 MiB target pool).
    pub recv_target_reserved_bytes: u64,
    /// Actual assembled receive-window bytes currently live (including disk holds).
    pub recv_window_live_bytes: u64,
    /// Upload bytes sent to transport but not yet covered by durable cumulative ACK.
    pub send_window_inflight_bytes: u64,
    pub send_window_inflight_parts: u64,
    pub digest_active_operations: u64,
    pub digest_active_helpers: u64,
    pub digest_queued_block_bytes: u64,
    pub digest_block_bytes: u64,
    pub file_disk_active_workers: u64,
    pub relay_ws_out_messages: u64,
    pub relay_ws_out_bytes: u64,
    pub relay_ws_in_messages: u64,
    pub relay_ws_in_bytes: u64,
}

fn count(value: isize) -> u64 {
    u64::try_from(value.max(0)).unwrap_or(0)
}

/// Opt-in JSONL observation stream for external performance scripts. Started
/// only when the caller explicitly passes a path from an env var; no task or
/// timer exists in normal runs. Each line is flushed before sleeping 1s.
pub async fn perf_metrics_file_future<F>(path: std::path::PathBuf, extra: F)
where
    F: Fn() -> serde_json::Value + Send + 'static,
{
    use tokio::io::AsyncWriteExt;
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await;
    let Ok(mut file) = file else {
        eprintln!("AGENTLINK_PERF stage=METRICS_FILE_OPEN_FAILED");
        return;
    };
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let started = std::time::Instant::now();
    loop {
        interval.tick().await;
        let unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let line = serde_json::json!({
            "ts_unix_ms": unix_ms,
            "elapsed_ms": started.elapsed().as_millis() as u64,
            "transfer_memory": transfer_memory_snapshot(),
            "desktop": extra(),
        })
        .to_string()
            + "\n";
        if file.write_all(line.as_bytes()).await.is_err() {
            eprintln!("AGENTLINK_PERF stage=METRICS_FILE_WRITE_FAILED");
            return;
        }
        let _ = file.flush().await;
    }
}

pub fn transfer_memory_snapshot() -> TransferMemorySnapshot {
    let (controller_reserved, target_reserved) = crate::file_window_memory::reserved_bytes();
    let digest = agentlink_files::digest_pipeline_stats();
    let ws = agentlink_transport::relay_ws_queue_snapshot();
    TransferMemorySnapshot {
        recv_controller_reserved_bytes: controller_reserved as u64,
        recv_target_reserved_bytes: target_reserved as u64,
        recv_window_live_bytes: count(RECV_LIVE_BYTES.load(Ordering::Relaxed)),
        send_window_inflight_bytes: count(SEND_WINDOW_BYTES.load(Ordering::Relaxed)),
        send_window_inflight_parts: count(SEND_WINDOW_PARTS.load(Ordering::Relaxed)),
        digest_active_operations: digest.active_operations as u64,
        digest_active_helpers: digest.active_helpers as u64,
        digest_queued_block_bytes: digest.queued_block_bytes as u64,
        digest_block_bytes: digest.block_bytes as u64,
        file_disk_active_workers: crate::file_io::active_workers() as u64,
        relay_ws_out_messages: ws.out_messages,
        relay_ws_out_bytes: ws.out_bytes,
        relay_ws_in_messages: ws.in_messages,
        relay_ws_in_bytes: ws.in_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raii_guards_release_exact_counts_on_early_drop_and_overlap() {
        let base = transfer_memory_snapshot();
        {
            let mut a = RecvLiveGuard::new(100);
            let mut b = RecvLiveGuard::new(50);
            a.set(140);
            b.set(30);
            assert_eq!(
                transfer_memory_snapshot().recv_window_live_bytes - base.recv_window_live_bytes,
                170
            );
            drop(a);
            assert_eq!(
                transfer_memory_snapshot().recv_window_live_bytes - base.recv_window_live_bytes,
                30
            );
            drop(b);
            let mut w1 = WindowInflightGuard::new();
            w1.add(8192);
            w1.add(8192);
            {
                let mut w2 = WindowInflightGuard::new();
                w2.add(4096);
                assert_eq!(
                    transfer_memory_snapshot().send_window_inflight_parts
                        - base.send_window_inflight_parts,
                    3
                );
            } // w2 dropped without reset (simulated cancel)
            assert_eq!(
                transfer_memory_snapshot().send_window_inflight_bytes
                    - base.send_window_inflight_bytes,
                16384
            );
            w1.reset();
        }
        assert_eq!(
            transfer_memory_snapshot().recv_window_live_bytes,
            base.recv_window_live_bytes
        );
        assert_eq!(
            transfer_memory_snapshot().send_window_inflight_bytes,
            base.send_window_inflight_bytes
        );
        assert_eq!(
            transfer_memory_snapshot().send_window_inflight_parts,
            base.send_window_inflight_parts
        );
    }
}
