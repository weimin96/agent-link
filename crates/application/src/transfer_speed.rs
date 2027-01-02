//! Per-attempt monotonic confirmed-byte measurement, independent of UI polling.
use crate::{TransferPhase, TransferProgress};
use std::time::Instant;

#[derive(Default)]
pub struct TransferRateMeter {
    start: Option<(Instant, u64)>,
    last: Option<u64>,
    total: Option<u64>,
    measured: Option<u64>,
}
impl TransferRateMeter {
    /// Average rate over actual streaming time through the last durable ACK.
    /// Resume offsets and locally queued bytes never contribute. Verification
    /// time and terminal status transitions cannot dilute the last measurement.
    pub fn observe(&mut self, progress: TransferProgress) -> Option<u64> {
        self.observe_at(progress, Instant::now())
    }
    fn observe_at(&mut self, p: TransferProgress, now: Instant) -> Option<u64> {
        if matches!(
            p.phase,
            TransferPhase::Preparing | TransferPhase::AwaitingApproval
        ) {
            *self = Self::default();
            return None;
        }
        if matches!(
            p.phase,
            TransferPhase::Suspended | TransferPhase::Paused | TransferPhase::Cancelled
        ) {
            *self = Self::default();
            return None;
        }
        if p.phase != TransferPhase::Streaming {
            return self.measured.filter(|_| {
                self.last == Some(p.transferred_bytes)
                    && (self.total.is_none()
                        || p.total_bytes.is_none()
                        || self.total == p.total_bytes)
            });
        }
        if self.start.is_none()
            || self.last.is_some_and(|last| p.transferred_bytes < last)
            || (self.total.is_some() && p.total_bytes.is_some() && self.total != p.total_bytes)
        {
            self.start = Some((now, p.transferred_bytes));
            self.last = Some(p.transferred_bytes);
            self.total = p.total_bytes;
            self.measured = None;
            return None;
        }
        if self.last.is_some_and(|last| p.transferred_bytes > last) {
            if let Some((start, baseline)) = self.start {
                let elapsed = now
                    .checked_duration_since(start)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                if elapsed > 0.0 {
                    let rate = ((p.transferred_bytes - baseline) as f64 / elapsed).round();
                    self.measured =
                        (rate.is_finite() && rate >= 1.0 && rate <= 9_007_199_254_740_991.0)
                            .then_some(rate as u64);
                }
            }
            self.last = Some(p.transferred_bytes);
        }
        self.total = p.total_bytes.or(self.total);
        self.measured
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn sub_ui_tick_confirmed_transfer_retains_native_rate_through_commit() {
        let now = Instant::now();
        let mut meter = TransferRateMeter::default();
        let p = |phase, bytes| TransferProgress::new(phase, bytes, Some(3763));
        assert_eq!(meter.observe_at(p(TransferPhase::Streaming, 0), now), None);
        let mut sent = p(TransferPhase::Streaming, 0);
        sent.sent_bytes = Some(3763);
        assert_eq!(meter.observe_at(sent, now + Duration::from_millis(5)), None);
        assert_eq!(
            meter.observe_at(
                p(TransferPhase::Streaming, 3763),
                now + Duration::from_millis(20)
            ),
            Some(188150)
        );
        assert_eq!(
            meter.observe_at(
                p(TransferPhase::Verifying, 3763),
                now + Duration::from_secs(2)
            ),
            Some(188150)
        );
        assert_eq!(
            meter.observe_at(
                p(TransferPhase::Verified, 3763),
                now + Duration::from_secs(5)
            ),
            Some(188150)
        );
    }
    #[test]
    fn resume_and_unknown_attempt_cannot_invent_speed() {
        let now = Instant::now();
        let mut meter = TransferRateMeter::default();
        let p = |phase, bytes| TransferProgress::new(phase, bytes, Some(1000));
        assert_eq!(
            meter.observe_at(p(TransferPhase::Verified, 1000), now),
            None
        );
        assert_eq!(
            meter.observe_at(p(TransferPhase::Streaming, 950), now),
            None
        );
        assert_eq!(
            meter.observe_at(
                p(TransferPhase::Streaming, 1000),
                now + Duration::from_millis(100)
            ),
            Some(500)
        );
        assert_eq!(
            meter.observe_at(
                p(TransferPhase::Paused, 1000),
                now + Duration::from_millis(200)
            ),
            None
        );
        assert_eq!(
            meter.observe_at(
                p(TransferPhase::Verified, 1000),
                now + Duration::from_millis(300)
            ),
            None
        );
    }
}
