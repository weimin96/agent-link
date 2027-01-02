//! Owner-scoped network forwarding, with a distinct ephemeral stream plane.
mod connection;
mod control;
mod host_jobs;
mod http_proxy;
pub mod local_rules;
mod mux;
pub(crate) mod review;
pub mod scope;
pub mod socks;

use agentlink_domain::{DeviceId, DomainError, ErrorCode, Redacted, RequestId, RouteId, SessionId};
pub use agentlink_protocol::{NetworkMode, NetworkTarget as NetworkRule};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc, OnceLock,
};
use tokio::sync::watch;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkRequest {
    pub mode: NetworkMode,
    pub targets: Vec<NetworkRule>,
    pub local_port: u16,
}
/// The reason observed locally; a vanished lane does not prove the owner revoked it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkStopReason {
    LocalStop,
    SessionEnded,
    AuthorizationExpired,
    TransportLost,
    StreamLimit,
    ChannelError,
    Unknown,
}

impl NetworkStopReason {
    fn from_worker(result: Result<(), DomainError>) -> Self {
        match result.map_err(|error| error.code()) {
            Ok(()) => Self::Unknown,
            Err(ErrorCode::RateLimited) => Self::StreamLimit,
            Err(ErrorCode::NetworkFailure | ErrorCode::Timeout) => Self::TransportLost,
            Err(_) => Self::ChannelError,
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct NetworkStatus {
    pub id: RequestId,
    pub mode: NetworkMode,
    pub targets: Vec<NetworkRule>,
    pub local_port: u16,
    pub path: String,
    pub active_connections: u32,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub state: String,
    pub stop_reason: Option<NetworkStopReason>,
    pub socks_username: Option<String>,
    #[serde(skip)]
    pub socks_password: Option<Redacted<String>>,
}

/// An approved local HTTP compatibility grant. The native system-settings
/// owner keeps this guard alive for the lifetime of its PAC lease. Dropping
/// it (including a failed configuration attempt) stops that exact grant.
/// Preparing it never changes operating-system proxy settings.
pub struct PreparedSystemProxy {
    status: NetworkStatus,
    binding: local_rules::ProxyBinding,
    scope: scope::Scope,
    rules: local_rules::LocalProxyRules,
    live: Arc<dyn Fn() -> bool + Send + Sync>,
    pac_url: String,
    stop: watch::Sender<bool>,
}
impl PreparedSystemProxy {
    pub fn status(&self) -> &NetworkStatus {
        &self.status
    }
    pub fn pac_url(&self) -> &str {
        &self.pac_url
    }
    pub fn binding(&self) -> local_rules::ProxyBinding {
        self.binding
    }
    pub fn rules(&self) -> local_rules::LocalProxyRules {
        self.rules.clone()
    }
    pub fn is_live(&self) -> bool {
        !*self.stop.borrow() && (self.live)()
    }
    fn permits(&self, destination: &scope::Destination) -> bool {
        self.is_live()
            && self.scope.allows(destination)
            && self.rules.selects_exact_proxy(self.binding, destination)
    }
    pub fn lifecycle(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }
}
impl Drop for PreparedSystemProxy {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}
#[derive(Debug, Clone)]
pub struct PendingNetworkApproval {
    pub session_id: SessionId,
    pub peer_device_id: DeviceId,
    /// True only for the negotiated, exact-scope, target-local review path.
    /// This is locally constructed, not a field supplied by the remote peer.
    pub scoped_review: bool,
    pub mode: NetworkMode,
    pub targets: Vec<NetworkRule>,
}
#[derive(Default)]
struct Metrics {
    active: AtomicU32,
    sent: AtomicU64,
    received: AtomicU64,
    ended: OnceLock<NetworkStopReason>,
}
const NETWORK_SETTLE_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

fn cleanup_unconfirmed() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "network forwarding cleanup outcome unconfirmed",
    )
}

struct Running {
    status: NetworkStatus,
    metrics: Arc<Metrics>,
    stop: watch::Sender<bool>,
    worker: tokio::task::AbortHandle,
    join: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    cleanup_unknown: AtomicBool,
}
impl Running {
    fn new(
        status: NetworkStatus,
        metrics: Arc<Metrics>,
        stop: watch::Sender<bool>,
        worker: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            status,
            metrics,
            stop,
            worker: worker.abort_handle(),
            join: tokio::sync::Mutex::new(Some(worker)),
            cleanup_unknown: AtomicBool::new(false),
        }
    }

    fn cleanup_unknown(&self) -> bool {
        self.cleanup_unknown.load(Ordering::Acquire)
            || (self.worker.is_finished() && self.metrics.ended.get().is_none())
    }

    async fn stop_and_join(
        &self,
        budget: std::time::Duration,
    ) -> Result<NetworkStopReason, DomainError> {
        self.stop.send_replace(true);
        // Keep the join handle in this rule even if the caller waiting for it
        // is cancelled. Other rules and unrelated approval RPCs stay unlocked.
        let join = async {
            let mut slot = self.join.lock().await;
            if let Some(worker) = slot.as_mut() {
                let joined = worker.await;
                slot.take();
                joined.map_err(|_| cleanup_unconfirmed())?;
            }
            if self.cleanup_unknown() {
                return Err(cleanup_unconfirmed());
            }
            self.metrics
                .ended
                .get()
                .copied()
                .ok_or_else(cleanup_unconfirmed)
        };
        match tokio::time::timeout(budget, join).await {
            Ok(result) => result,
            Err(_) => {
                self.cleanup_unknown.store(true, Ordering::Release);
                self.worker.abort();
                Err(cleanup_unconfirmed())
            }
        }
    }

    fn snapshot(&self) -> NetworkStatus {
        let mut s = self.status.clone();
        s.active_connections = self.metrics.active.load(Ordering::Acquire);
        s.bytes_sent = self.metrics.sent.load(Ordering::Relaxed);
        s.bytes_received = self.metrics.received.load(Ordering::Relaxed);
        if self.cleanup_unknown() {
            s.state = "cleanup_unknown".into();
            s.stop_reason = Some(NetworkStopReason::Unknown);
        } else if self.worker.is_finished() {
            s.stop_reason = self.metrics.ended.get().copied();
            s.state = "stopped".into();
            s.active_connections = 0;
        } else if *self.stop.borrow() {
            s.state = "stopping".into();
        }
        s.socks_password = None;
        s.socks_username = None;
        s
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        self.worker.abort();
    }
}
#[derive(Default)]
pub(crate) struct NetworkRegistry(
    tokio::sync::Mutex<std::collections::HashMap<RequestId, Arc<Running>>>,
);
fn invalid(message: &str) -> DomainError {
    DomainError::invalid_argument(message)
}
fn unauthorized() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "network destination or session unavailable",
    )
}
fn disconnected() -> DomainError {
    DomainError::new(
        ErrorCode::NetworkFailure,
        "network forwarding stream disconnected",
    )
}

pub(crate) struct NetworkContext {
    pub turn_relay: bool,
    pub client: agentlink_transport::RelayHttpClient,
    pub policy: agentlink_transport::NetworkPolicy,
    pub identity: agentlink_identity::DeviceIdentity,
    pub credential: agentlink_transport::network_lane::NetworkLaneCredential,
    pub async_review: bool,
    pub routed_private: Option<crate::public_file_lane::RoutedPrivateConfig>,
}
pub(crate) use control::{approve_scope, checked_scope, HostNetwork};
pub(crate) use host_jobs::HostNetworkJobs;
