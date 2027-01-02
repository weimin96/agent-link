//! Single native owner of shared-daemon discovery and change observation.
//!
//! The renderer never runs its own daemon retry or watch loops. While no local
//! IPC endpoint exists, this task only performs bounded `endpoint_present`
//! checks and sleeps (or waits for an explicit user wake). While a daemon is
//! healthy, idle keepalive batches are consumed here and never wake the WebView.
use agentlink_domain::DomainError;
use agentlink_session_core::{
    events::{ChangeBatch, EventCursor},
    shared_daemon::SharedDaemonClient,
};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use tauri::{Emitter, Manager, State};
use tokio::sync::{watch, Notify};
use tokio::time::Instant;

pub(crate) const SHARED_DAEMON_EVENT: &str = "shared-daemon-changed";

static DISCOVERY_PROBES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WATCH_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DISCOVERY_INTERVAL_SUM_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static DISCOVERY_INTERVAL_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
// Reason tags count *actual endpoint checks*, not incoming focus events.
// Explicit operations outrank redundant native/renderer foreground wakes.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeReason {
    Initial,
    Periodic,
    HealthyWatch,
    FailureRetry,
    FailureRecheck,
    Foreground,
    Explicit,
}
const REASON_NAMES: [&str; 7] = [
    "initial",
    "periodic_discovery",
    "healthy_watch",
    "failure_retry_discovery",
    "failure_recheck",
    "window_focus_discovery",
    "explicit_connect_discovery",
];
static PROBE_REASONS: [std::sync::atomic::AtomicU64; 7] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 7];
fn record_probe(reason: ProbeReason) {
    use std::sync::atomic::Ordering::Relaxed;
    DISCOVERY_PROBES.fetch_add(1, Relaxed);
    PROBE_REASONS[reason as usize].fetch_add(1, Relaxed);
}
pub(crate) fn probe_reason_counts() -> std::collections::BTreeMap<&'static str, u64> {
    use std::sync::atomic::Ordering::Relaxed;
    REASON_NAMES
        .into_iter()
        .zip(PROBE_REASONS.iter().map(|counter| counter.load(Relaxed)))
        .collect()
}

pub(crate) fn observation_counters() -> (u64, u64) {
    (
        DISCOVERY_PROBES.load(std::sync::atomic::Ordering::Relaxed),
        WATCH_CALLS.load(std::sync::atomic::Ordering::Relaxed),
    )
}
pub(crate) fn probe_interval_stats() -> (u64, u64) {
    (
        DISCOVERY_INTERVAL_SUM_MS.load(std::sync::atomic::Ordering::Relaxed),
        DISCOVERY_INTERVAL_COUNT.load(std::sync::atomic::Ordering::Relaxed),
    )
}

#[derive(Clone, Copy)]
struct ObserverConfig {
    discovery_foreground: Duration,
    discovery_background: Duration,
    watch_wait_ms: u64,
    min_watch_interval: Duration,
    retry_base: Duration,
    retry_max_foreground: Duration,
    retry_max_background: Duration,
}

impl Default for ObserverConfig {
    fn default() -> Self {
        Self {
            // Three periodic metadata checks/minute foreground leave a margin
            // for sampling boundaries; background stays <= 1/minute.
            // Window focus also wakes discovery immediately.
            discovery_foreground: Duration::from_secs(20),
            discovery_background: Duration::from_secs(60),
            watch_wait_ms: 5000,
            min_watch_interval: Duration::from_millis(150),
            retry_base: Duration::from_secs(1),
            retry_max_foreground: Duration::from_secs(15),
            retry_max_background: Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedDaemonSnapshot {
    pub seq: u64,
    pub endpoint_present: bool,
    pub watching: bool,
    pub cursor: Option<EventCursor>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedDaemonChange {
    pub seq: u64,
    pub endpoint_present: bool,
    pub watching: bool,
    pub cursor: Option<EventCursor>,
    pub batch: Option<ChangeBatch>,
}

#[async_trait::async_trait]
pub(crate) trait SharedWatchTransport: Send + Sync {
    fn endpoint_present(&self) -> Result<bool, DomainError>;
    async fn watch(
        &self,
        cursor: Option<EventCursor>,
        wait_ms: u64,
    ) -> Result<ChangeBatch, DomainError>;
}

#[async_trait::async_trait]
impl SharedWatchTransport for SharedDaemonClient {
    fn endpoint_present(&self) -> Result<bool, DomainError> {
        SharedDaemonClient::endpoint_present(self)
    }

    async fn watch(
        &self,
        cursor: Option<EventCursor>,
        wait_ms: u64,
    ) -> Result<ChangeBatch, DomainError> {
        self.changes(cursor, wait_ms).await
    }
}

struct ObserverInner {
    transport: Arc<dyn SharedWatchTransport>,
    config: ObserverConfig,
    wake: Notify,
    wake_reason: std::sync::atomic::AtomicU8,
    last_foreground_wake: std::sync::Mutex<Option<Instant>>,
    state: watch::Sender<SharedDaemonSnapshot>,
}

#[derive(Clone)]
pub(crate) struct SharedObserver {
    inner: Arc<ObserverInner>,
}

impl SharedObserver {
    pub(crate) fn new(client: SharedDaemonClient) -> Self {
        Self::with_transport(Arc::new(client), ObserverConfig::default())
    }

    fn with_transport(transport: Arc<dyn SharedWatchTransport>, config: ObserverConfig) -> Self {
        let (state, _) = watch::channel(SharedDaemonSnapshot {
            seq: 0,
            endpoint_present: false,
            watching: false,
            cursor: None,
        });
        Self {
            inner: Arc::new(ObserverInner {
                transport,
                config,
                wake: Notify::new(),
                wake_reason: std::sync::atomic::AtomicU8::new(0),
                last_foreground_wake: std::sync::Mutex::new(None),
                state,
            }),
        }
    }

    pub(crate) fn current(&self) -> SharedDaemonSnapshot {
        self.inner.state.borrow().clone()
    }

    fn wake_for(&self, reason: ProbeReason) {
        self.inner
            .wake_reason
            .fetch_max(reason as u8, std::sync::atomic::Ordering::AcqRel);
        self.inner.wake.notify_one();
    }

    pub(crate) fn wake(&self) {
        self.wake_for(ProbeReason::Explicit);
    }

    pub(crate) fn wake_foreground(&self) {
        // The native focus event and WebView visibility/focus notifications
        // describe the same return. Coalesce that burst only; explicit
        // connection and management wakes are never throttled.
        if let Ok(mut previous) = self.inner.last_foreground_wake.lock() {
            let now = Instant::now();
            if previous.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(1))
            {
                return;
            }
            *previous = Some(now);
        }
        self.wake_for(ProbeReason::Foreground);
    }

    pub(crate) fn spawn(&self, app: tauri::AppHandle) {
        let inner = self.inner.clone();
        tauri::async_runtime::spawn(async move {
            let foreground_app = app.clone();
            run_loop(
                inner,
                move || {
                    foreground_app
                        .get_webview_window("main")
                        .is_some_and(|window| {
                            window.is_visible().unwrap_or(true)
                                && !window.is_minimized().unwrap_or(false)
                        })
                },
                move |change| {
                    let _ = app.emit_to("main", SHARED_DAEMON_EVENT, change);
                },
            )
            .await;
        });
    }
}

#[tauri::command]
pub(crate) fn shared_daemon_snapshot(observer: State<'_, SharedObserver>) -> SharedDaemonSnapshot {
    crate::ui::record_shared_ipc();
    observer.current()
}

#[tauri::command]
pub(crate) fn shared_daemon_wake(observer: State<'_, SharedObserver>) {
    observer.wake_foreground();
}

fn retry_delay(failures: u32, foreground: bool, config: &ObserverConfig) -> Duration {
    let cap = if foreground {
        config.retry_max_foreground
    } else {
        config.retry_max_background
    };
    let shift = failures.saturating_sub(1).min(6);
    config.retry_base.saturating_mul(1u32 << shift).min(cap)
}

async fn sleep_or_wake(
    duration: Duration,
    inner: &ObserverInner,
    timer: ProbeReason,
) -> ProbeReason {
    tokio::select! { biased;
        _ = inner.wake.notified() => {
            let kind = inner.wake_reason.swap(0, std::sync::atomic::Ordering::AcqRel);
            if kind == ProbeReason::Explicit as u8 { ProbeReason::Explicit } else { ProbeReason::Foreground }
        }
        _ = tokio::time::sleep(duration) => timer,
    }
}

struct Bus {
    seq: u64,
    last_status: Option<(bool, bool)>,
    snapshot_cursor: Option<EventCursor>,
    tx: watch::Sender<SharedDaemonSnapshot>,
}

impl Bus {
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.saturating_add(1);
        self.seq
    }

    fn status<F: FnMut(SharedDaemonChange)>(
        &mut self,
        endpoint_present: bool,
        watching: bool,
        emit: &mut F,
    ) {
        let status = (endpoint_present, watching);
        if self.last_status == Some(status) {
            return;
        }
        self.last_status = Some(status);
        let seq = self.next_seq();
        self.tx.send_replace(SharedDaemonSnapshot {
            seq,
            endpoint_present,
            watching,
            cursor: self.snapshot_cursor,
        });
        emit(SharedDaemonChange {
            seq,
            endpoint_present,
            watching,
            cursor: self.snapshot_cursor,
            batch: None,
        });
    }

    fn connected<F: FnMut(SharedDaemonChange)>(
        &mut self,
        batch: &ChangeBatch,
        reset: bool,
        meaningful: bool,
        emit: &mut F,
    ) {
        let status_changed = self.last_status != Some((true, true));
        self.last_status = Some((true, true));
        self.snapshot_cursor = Some(batch.cursor);
        // Keepalives advance nothing visible: do not emit or wake the renderer.
        if !status_changed && !meaningful {
            return;
        }
        let seq = self.next_seq();
        self.tx.send_replace(SharedDaemonSnapshot {
            seq,
            endpoint_present: true,
            watching: true,
            cursor: Some(batch.cursor),
        });
        emit(SharedDaemonChange {
            seq,
            endpoint_present: true,
            watching: true,
            cursor: Some(batch.cursor),
            batch: Some(ChangeBatch {
                cursor: batch.cursor,
                reset,
                scopes: batch.scopes.clone(),
            }),
        });
    }
}

async fn run_loop<F, E>(inner: Arc<ObserverInner>, is_foreground: F, mut emit: E)
where
    F: Fn() -> bool,
    E: FnMut(SharedDaemonChange),
{
    let mut bus = Bus {
        seq: 0,
        last_status: None,
        snapshot_cursor: None,
        tx: inner.state.clone(),
    };
    let mut cursor: Option<EventCursor> = None;
    let mut failures: u32 = 0;
    let mut last_watch_start: Option<Instant> = None;
    let mut last_discovery_at: Option<Instant> = None;
    let mut reason = ProbeReason::Initial;

    loop {
        let discovery_now = Instant::now();
        if let Some(previous_at) = last_discovery_at {
            let delta_ms = u64::try_from(
                discovery_now
                    .saturating_duration_since(previous_at)
                    .as_millis(),
            )
            .unwrap_or(u64::MAX);
            DISCOVERY_INTERVAL_SUM_MS.fetch_add(delta_ms, std::sync::atomic::Ordering::Relaxed);
            DISCOVERY_INTERVAL_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        last_discovery_at = Some(discovery_now);
        record_probe(reason);
        if !inner.transport.endpoint_present().unwrap_or(false) {
            cursor = None;
            failures = 0;
            bus.status(false, false, &mut emit);
            let wait = if is_foreground() {
                inner.config.discovery_foreground
            } else {
                inner.config.discovery_background
            };
            reason = sleep_or_wake(wait, &inner, ProbeReason::Periodic).await;
            continue;
        }

        if let Some(started) = last_watch_start {
            let elapsed = started.elapsed();
            if elapsed < inner.config.min_watch_interval {
                tokio::time::sleep(inner.config.min_watch_interval - elapsed).await;
            }
        }
        last_watch_start = Some(Instant::now());
        WATCH_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match inner
            .transport
            .watch(cursor, inner.config.watch_wait_ms)
            .await
        {
            Ok(batch) => {
                let reset = batch.reset
                    || cursor.as_ref().is_none_or(|previous| {
                        previous.epoch != batch.cursor.epoch
                            || batch.cursor.revision < previous.revision
                    });
                let meaningful = !batch.scopes.is_empty() || reset;
                cursor = Some(batch.cursor);
                failures = 0;
                bus.connected(&batch, reset, meaningful, &mut emit);
                reason = ProbeReason::HealthyWatch;
            }
            Err(_) => {
                failures = failures.saturating_add(1);
                cursor = None;
                record_probe(ProbeReason::FailureRecheck);
                let still_present = inner.transport.endpoint_present().unwrap_or(false);
                bus.status(still_present, false, &mut emit);
                let wait = if still_present {
                    retry_delay(failures, is_foreground(), &inner.config)
                } else if is_foreground() {
                    inner.config.discovery_foreground
                } else {
                    inner.config.discovery_background
                };
                reason = sleep_or_wake(wait, &inner, ProbeReason::FailureRetry).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentlink_domain::{ErrorCode, RequestId, SessionId};
    use agentlink_session_core::events::{ChangeKind, ChangeScope};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    };

    fn batch(
        epoch: RequestId,
        revision: u64,
        reset: bool,
        scopes: Vec<ChangeScope>,
    ) -> ChangeBatch {
        ChangeBatch {
            cursor: EventCursor { epoch, revision },
            reset,
            scopes,
        }
    }

    struct MockTransport {
        present: AtomicBool,
        fail_watch: AtomicBool,
        watch_calls: AtomicUsize,
        scopes: Mutex<Vec<ChangeScope>>,
        epoch: RequestId,
        revision: AtomicUsize,
    }

    impl MockTransport {
        fn new(present: bool) -> Self {
            Self {
                present: AtomicBool::new(present),
                fail_watch: AtomicBool::new(false),
                watch_calls: AtomicUsize::new(0),
                scopes: Mutex::new(Vec::new()),
                epoch: RequestId::new(),
                revision: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait::async_trait]
    impl SharedWatchTransport for MockTransport {
        fn endpoint_present(&self) -> Result<bool, DomainError> {
            Ok(self.present.load(Ordering::Acquire))
        }

        async fn watch(
            &self,
            cursor: Option<EventCursor>,
            _wait_ms: u64,
        ) -> Result<ChangeBatch, DomainError> {
            self.watch_calls.fetch_add(1, Ordering::AcqRel);
            if self.fail_watch.load(Ordering::Acquire) {
                return Err(DomainError::new(
                    ErrorCode::NetworkFailure,
                    "synthetic watch failure",
                ));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            let scopes = match self.scopes.lock() {
                Ok(mut pending) => std::mem::take(&mut *pending),
                Err(_) => Vec::new(),
            };
            let revision = self.revision.fetch_add(1, Ordering::AcqRel) as u64 + 1;
            Ok(batch(self.epoch, revision, cursor.is_none(), scopes))
        }
    }

    fn test_config() -> ObserverConfig {
        ObserverConfig {
            discovery_foreground: Duration::from_millis(60),
            discovery_background: Duration::from_millis(180),
            watch_wait_ms: 20,
            min_watch_interval: Duration::from_millis(5),
            retry_base: Duration::from_millis(20),
            retry_max_foreground: Duration::from_millis(50),
            retry_max_background: Duration::from_millis(120),
        }
    }

    #[tokio::test]
    async fn duplicate_foreground_wakes_coalesce_but_explicit_connect_is_immediate() {
        let observer =
            SharedObserver::with_transport(Arc::new(MockTransport::new(false)), test_config());
        observer.wake_foreground();
        observer.wake_foreground();
        assert_eq!(
            sleep_or_wake(
                Duration::from_secs(2),
                &observer.inner,
                ProbeReason::Periodic
            )
            .await,
            ProbeReason::Foreground
        );
        observer.wake_foreground();
        assert_eq!(
            sleep_or_wake(
                Duration::from_millis(5),
                &observer.inner,
                ProbeReason::Periodic
            )
            .await,
            ProbeReason::Periodic
        );
        observer.wake();
        assert_eq!(
            sleep_or_wake(
                Duration::from_secs(2),
                &observer.inner,
                ProbeReason::Periodic
            )
            .await,
            ProbeReason::Explicit
        );
    }

    #[tokio::test]
    async fn absent_daemon_does_not_watch_and_interval_discovers_external_start() {
        let transport = Arc::new(MockTransport::new(false));
        let observer = SharedObserver::with_transport(transport.clone(), test_config());
        let task = tokio::spawn(run_loop(observer.inner.clone(), || true, |_| {}));

        tokio::time::sleep(Duration::from_millis(160)).await;
        assert_eq!(transport.watch_calls.load(Ordering::Acquire), 0);
        assert!(!observer.current().endpoint_present);
        assert!(!observer.current().watching);

        transport.present.store(true, Ordering::Release);
        let connected = tokio::time::timeout(Duration::from_millis(150), async {
            while !observer.current().watching {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            true
        })
        .await;
        assert_eq!(connected, Ok(true));
        task.abort();
    }

    #[tokio::test]
    async fn explicit_wake_discovers_before_long_discovery_deadline() {
        let mut config = test_config();
        config.discovery_foreground = Duration::from_secs(5);
        config.discovery_background = Duration::from_secs(5);
        let transport = Arc::new(MockTransport::new(false));
        let observer = SharedObserver::with_transport(transport.clone(), config);
        let task = tokio::spawn(run_loop(observer.inner.clone(), || true, |_| {}));
        tokio::time::sleep(Duration::from_millis(30)).await;

        transport.present.store(true, Ordering::Release);
        observer.wake();
        let connected = tokio::time::timeout(Duration::from_millis(200), async {
            while !observer.current().watching {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            true
        })
        .await;
        assert_eq!(connected, Ok(true));
        task.abort();
    }

    #[tokio::test]
    async fn healthy_keepalives_do_not_wake_frontend_and_reconnect_resets_cursor() {
        let transport = Arc::new(MockTransport::new(true));
        let observer = SharedObserver::with_transport(transport.clone(), test_config());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run_loop(
            observer.inner.clone(),
            || true,
            move |change| {
                let _ = tx.send(change);
            },
        ));

        let first = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
        assert!(
            matches!(first, Ok(Some(ref c)) if c.watching && c.batch.as_ref().is_some_and(|b| b.reset))
        );

        // Many local watch polls happen, but identical empty keepalives do not emit.
        tokio::time::sleep(Duration::from_millis(140)).await;
        assert!(transport.watch_calls.load(Ordering::Acquire) >= 4);
        assert!(
            rx.try_recv().is_err(),
            "keepalive must not emit to renderer"
        );

        if let Ok(mut scopes) = transport.scopes.lock() {
            scopes.push(ChangeScope {
                kind: ChangeKind::Transfers,
                session_id: Some(SessionId::new()),
            });
        }
        let changed = tokio::time::timeout(Duration::from_millis(120), rx.recv()).await;
        assert!(
            matches!(changed, Ok(Some(ref c)) if c.batch.as_ref().is_some_and(|b| !b.scopes.is_empty() && !b.reset))
        );

        // Daemon exit -> unavailable status; restart -> reset batch without user action.
        transport.present.store(false, Ordering::Release);
        let lost = tokio::time::timeout(Duration::from_millis(200), async {
            while let Some(change) = rx.recv().await {
                if !change.watching {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(lost, Ok(true));

        transport.present.store(true, Ordering::Release);
        observer.wake();
        let restored = tokio::time::timeout(Duration::from_millis(200), async {
            while let Some(change) = rx.recv().await {
                if change.watching {
                    return change.batch.is_some_and(|b| b.reset);
                }
            }
            false
        })
        .await;
        assert_eq!(restored, Ok(true));
        task.abort();
    }

    #[test]
    fn retry_delay_is_bounded_and_scales_with_failures() {
        let config = test_config();
        assert_eq!(retry_delay(1, true, &config), Duration::from_millis(20));
        assert_eq!(retry_delay(2, true, &config), Duration::from_millis(40));
        assert_eq!(retry_delay(3, true, &config), Duration::from_millis(50));
        assert_eq!(retry_delay(30, true, &config), Duration::from_millis(50));
        assert_eq!(retry_delay(30, false, &config), Duration::from_millis(120));
    }
}
