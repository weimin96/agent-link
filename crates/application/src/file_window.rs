//! Bound the time a bulk transfer can occupy the wire when control is queued,
//! or a slow target is syncing. No speculative ACKs or extra in-flight window.
use super::TransferDataPath;

const CONTROL_BUDGET_US: u64 = 200_000;

pub(super) struct FileWindow {
    cap: u8,
    next: u8,
    good: u8,
    last_path: Option<TransferDataPath>,
}
impl FileWindow {
    pub(super) fn new(cap: u8) -> Self {
        Self {
            cap,
            next: cap.min(agentlink_protocol::MAX_UPLOAD_WINDOW_PARTS),
            good: 0,
            last_path: None,
        }
    }
    /// Losing the direct lane is permanent for this transport; the active
    /// window may finish, but the next one is back to the relay bound.
    pub(super) fn constrain(&mut self, live_cap: u8) {
        self.cap = self.cap.min(live_cap);
        self.next = self.next.min(self.cap);
    }
    pub(super) fn next(&self) -> u8 {
        self.next
    }
    pub(super) fn observe(
        &mut self,
        bytes: u64,
        frame_bytes: usize,
        wire_us: u64,
        disk_us: u64,
        control_waiting: bool,
        path: Option<TransferDataPath>,
    ) {
        if bytes == 0 {
            return;
        }
        let changed = self.last_path.is_some() && path != self.last_path;
        self.last_path = path;
        let direct = matches!(
            path,
            Some(
                TransferDataPath::LanDirect
                    | TransferDataPath::PublicTcpDirect
                    | TransferDataPath::RoutedPrivateTcpDirect
                    | TransferDataPath::P2pDirect
            )
        );
        if !direct {
            self.constrain(agentlink_protocol::MAX_UPLOAD_WINDOW_PARTS);
        }
        if control_waiting || disk_us > CONTROL_BUDGET_US || changed {
            let frames = bytes.saturating_mul(CONTROL_BUDGET_US)
                / wire_us.max(disk_us).max(1)
                / frame_bytes as u64;
            self.next = self.next.min(frames.clamp(1, u64::from(self.cap)) as u8);
            if changed || control_waiting {
                self.next = self.next.min(self.cap.div_ceil(2)).max(1);
            }
            self.good = 0;
        } else if self.next > 4 && (wire_us > 1_200_000 || disk_us > 100_000) {
            // On a slow transfer, do not keep extending time-to-control.
            self.next = 4;
            self.good = 0;
        } else if self.next < self.cap {
            // Only grow beyond four when a real direct-path ACK shows that
            // round-trip/queue cost is material, yet the disk and measured
            // end-to-end effective throughput can carry a bounded larger group.
            let rate = bytes.saturating_mul(1_000_000) / wire_us.max(1);
            let fast_burst = self.cap > agentlink_protocol::LEGACY_DIRECT_FILE_WINDOW_PARTS
                && rate >= 4 * 1024 * 1024;
            let eligible = self.next < 4
                || (direct
                    && bytes >= u64::from(self.next) * frame_bytes as u64
                    && wire_us <= 1_200_000
                    && (wire_us >= 50_000 || fast_burst)
                    && disk_us <= 100_000
                    && rate >= 512 * 1024);
            if eligible {
                self.good += 1;
                if self.good >= 2 {
                    let step = if self.cap > agentlink_protocol::LEGACY_DIRECT_FILE_WINDOW_PARTS
                        && self.next >= 4
                    {
                        self.next / 2
                    } else if self.next >= 4 {
                        2
                    } else {
                        1
                    };
                    self.next = (self.next + step).min(self.cap);
                    self.good = 0;
                }
            } else {
                self.good = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_v1_fast_direct_reaches_sixteen_and_relay_stays_at_four() {
        let mut w = FileWindow::new(16);
        for _ in 0..12 {
            w.observe(
                u64::from(w.next()) * 32768,
                32768,
                10_000,
                2_000,
                false,
                Some(TransferDataPath::LanDirect),
            );
        }
        assert_eq!(w.next(), 16);
        w.observe(
            16 * 32768,
            32768,
            30_000,
            1_000,
            false,
            Some(TransferDataPath::Relay),
        );
        assert!(w.next() <= 4);
    }
    #[test]
    fn only_healthy_negotiated_direct_grows_and_fallback_is_immediately_bounded() {
        let mut w = FileWindow::new(8);
        let path = Some(TransferDataPath::LanDirect);
        assert_eq!(w.next(), 4);
        for _ in 0..4 {
            w.observe(
                u64::from(w.next()) * 32768,
                32768,
                200_000,
                4_000,
                false,
                path,
            );
        }
        assert_eq!(w.next(), 8);
        w.observe(8 * 32768, 32768, 1_400_000, 4_000, false, path);
        assert_eq!(w.next(), 4);
        for _ in 0..4 {
            w.observe(
                u64::from(w.next()) * 32768,
                32768,
                900_000,
                4_000,
                false,
                path,
            );
        }
        assert_eq!(w.next(), 4);
        for _ in 0..4 {
            w.observe(
                u64::from(w.next()) * 32768,
                32768,
                200_000,
                4_000,
                false,
                path,
            );
        }
        assert_eq!(w.next(), 8);
        w.observe(8 * 32768, 32768, 250_000, 4_000, true, path);
        assert!(w.next() <= 4);
        w.constrain(4);
        assert_eq!(w.next(), 4);
        for _ in 0..4 {
            w.observe(4 * 32768, 32768, 200_000, 4_000, false, path);
        }
        assert_eq!(w.next(), 4);
    }
    #[test]
    fn high_rtt_alone_keeps_capacity_but_slow_disk_controls_and_route_changes_bound_it() {
        let mut w = FileWindow::new(4);
        let relay = Some(TransferDataPath::Relay);
        w.observe(128 * 1024, 32768, 700_000, 500, false, relay);
        assert_eq!(w.next(), 4);
        w.observe(128 * 1024, 32768, 700_000, 500, true, relay);
        assert_eq!(w.next(), 1);
        for _ in 0..6 {
            w.observe(32 * 1024, 32768, 100_000, 500, false, relay);
        }
        assert_eq!(w.next(), 4);
        w.observe(128 * 1024, 32768, 400_000, 400_000, false, relay);
        assert_eq!(w.next(), 2);
        w.observe(
            64 * 1024,
            32768,
            900_000,
            500,
            false,
            Some(TransferDataPath::PublicTcpDirect),
        );
        assert_eq!(w.next(), 1);
        let mut legacy = FileWindow::new(1);
        for _ in 0..12 {
            legacy.observe(32768, 32768, 15_000, 100, false, relay);
        }
        assert_eq!(legacy.next(), 1);
    }
}
