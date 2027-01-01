//! AgentLink 传输抽象、故障注入内存通道、WSS 实时通道、HTTPS 长轮询通道与 doctor 诊断。

pub mod direct_frames;
pub mod doctor;
pub mod https;
mod mailbox;
mod stun_endpoint;
pub use mailbox::MailboxCredential;
#[cfg(feature = "local-interfaces")]
pub mod interfaces;
pub mod network_lane;
pub mod queue_metrics;
pub use queue_metrics::{relay_ws_queue_snapshot, RelayWsQueueSnapshot};
pub mod relay_client;
#[cfg(feature = "rtc")]
pub mod rtc;
mod ws_upgrade;
pub mod wss;

use agentlink_domain::{DeviceId, DomainError, ErrorCode, MessageId, RouteId};
use agentlink_protocol::Envelope;
use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

pub use doctor::{run_doctor, DoctorReport, ProxyInfo};
pub use https::HttpsPollingTransport;
pub use relay_client::{
    ClaimedInviteResponse, CreatedInviteResponse, NetworkPolicy, RelayHttpClient,
    TransportPreference,
};
pub use wss::WssTransport;

/// 建立受策略约束的连接：Auto 模式下优先 WSS，仅在升级/技术性失败时降级 HTTPS。
pub async fn connect_with_policy(
    client: &RelayHttpClient,
    policy: NetworkPolicy,
    preference: TransportPreference,
    route_id: RouteId,
    local_device_id: DeviceId,
    peer_device_id: DeviceId,
) -> Result<(Box<dyn Transport>, Option<String>), DomainError> {
    if policy == NetworkPolicy::Offline {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "network policy is offline; new connections are blocked",
        ));
    }

    match preference {
        TransportPreference::WssOnly => {
            let ws =
                WssTransport::connect(client, route_id, local_device_id, peer_device_id).await?;
            Ok((Box::new(ws), None))
        }
        TransportPreference::HttpsOnly => {
            client.healthz().await?;
            let https = HttpsPollingTransport::new(
                client.clone(),
                route_id,
                local_device_id,
                peer_device_id,
            );
            Ok((
                Box::new(https),
                Some("explicitly configured for HTTPS polling".to_owned()),
            ))
        }
        TransportPreference::Auto => {
            match WssTransport::connect(client, route_id, local_device_id, peer_device_id).await {
                Ok(ws) => Ok((Box::new(ws), None)),
                Err(error) if ws_upgrade::allows_polling_fallback(&error, policy) => {
                    // This is the same verified endpoint, proxy and trust
                    // policy, never a direct or insecure alternative connector.
                    client.healthz().await?;
                    let https = HttpsPollingTransport::new(
                        client.clone(),
                        route_id,
                        local_device_id,
                        peer_device_id,
                    );
                    Ok((
                        Box::new(https),
                        Some(
                            "WSS upgrade unavailable; fell back to allowed HTTPS polling"
                                .to_owned(),
                        ),
                    ))
                }
                Err(error) => Err(error),
            }
        }
    }
}

/// 传输通道能力集。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportCapabilities {
    pub supports_pty: bool,
    pub supports_realtime_push: bool,
    pub mode: TransportMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    InMemory,
    Wss,
    HttpsPolling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectFileKind {
    Lan,
    P2p,
    TurnRelay,
    PublicTcp,
    RoutedPrivateTcp,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FileSendReport {
    pub relay_payload_bytes: u64,
    pub direct_ciphertext_bytes: u64,
    pub direct_kind: Option<DirectFileKind>,
}

/// Authenticated window cursor. The transport never infers a continuation
/// from an unauthenticated marker or from bytes merely queued for delivery.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FileBurstPart {
    pub session: agentlink_domain::SessionId,
    pub request: agentlink_domain::RequestId,
    pub seq: u64,
    pub remaining: u8,
    /// Upload transfer identity. Pull frames are correlated by their read request.
    pub upload: Option<agentlink_domain::RequestId>,
}

#[async_trait]
pub trait Transport: Send + Sync {
    async fn send(&self, envelope: Envelope) -> Result<(), DomainError>;
    /// File data only. Ordinary transports relay it unchanged; an authenticated
    /// LAN data lane may carry the ciphertext separately from relay control.
    async fn send_file(&self, envelope: Envelope) -> Result<FileSendReport, DomainError> {
        let relay_payload_bytes = envelope.payload.len() as u64;
        self.send(envelope).await?;
        Ok(FileSendReport {
            relay_payload_bytes,
            direct_ciphertext_bytes: 0,
            direct_kind: None,
        })
    }
    /// Legacy or relay transports keep sending one ordinary envelope per frame.
    async fn send_file_part(
        &self,
        envelope: Envelope,
        _part: Option<FileBurstPart>,
    ) -> Result<FileSendReport, DomainError> {
        self.send_file(envelope).await
    }
    /// Only called after Noise authentication, protocol validation and the direct file-only gate.
    fn validate_file_part(
        &self,
        _id: MessageId,
        _part: Option<FileBurstPart>,
    ) -> Result<(), DomainError> {
        Ok(())
    }
    async fn recv(&self) -> Result<Option<Envelope>, DomainError>;
    async fn ack(&self, message_id: MessageId) -> Result<(), DomainError>;
    /// Exact last received envelope arrived via an authenticated direct file
    /// lane; application must reject non-file messages from that lane.
    fn direct_file_kind(&self) -> Option<DirectFileKind> {
        None
    }
    fn has_direct_file_lane(&self) -> bool {
        self.direct_file_kind().is_some()
    }
    /// Current local readiness is distinct from the negotiated lane kind
    /// (which still identifies already received direct frames and policy scope).
    fn direct_file_lane_available(&self) -> bool {
        self.has_direct_file_lane()
    }
    /// Maximum negotiated data frames; relay and legacy peers always use four.
    fn file_window_cap(&self) -> u8 {
        agentlink_protocol::MAX_UPLOAD_WINDOW_PARTS
    }
    /// Authenticated file frame was actually delivered by the relay, not a
    /// direct reference. A fallback cannot grow a new wide data window.
    fn note_relay_file_frame(&self, remaining: u8) -> Result<(), DomainError> {
        if remaining >= agentlink_protocol::MAX_UPLOAD_WINDOW_PARTS {
            return Err(DomainError::new(
                agentlink_domain::ErrorCode::ProtocolViolation,
                "file window exceeds relay budget",
            ));
        }
        Ok(())
    }
    fn direct_received_bytes(&self) -> u64 {
        0
    }
    fn is_direct_file_frame(&self, _message_id: MessageId) -> bool {
        false
    }
    async fn close(&self) -> Result<(), DomainError>;
    fn capabilities(&self) -> TransportCapabilities;
    /// Terminal failure of this exact local transport, not evidence that the remote peer is alive.
    fn loss_signal(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        None
    }
}

/// 内存通道故障注入配置（用于测试乱序、重复与断线）。
#[derive(Debug, Clone, Default)]
pub struct FaultProfile {
    /// 每条发送的消息是否额外复制一份。
    pub duplicate_every: Option<usize>,
    /// 攒满两帧后交换顺序再投递。
    pub reorder_pairs: bool,
    /// 发送第 N 条后强制模拟断线。
    pub disconnect_after_sends: Option<usize>,
}

struct SharedState {
    closed: AtomicBool,
    acked: Mutex<Vec<MessageId>>,
    send_count: Mutex<usize>,
    pending_reorder: Mutex<VecDeque<Envelope>>,
    faults: FaultProfile,
}

/// 双向有界内存通道，可注入重复、乱序、断线故障。
pub struct InMemoryTransport {
    tx: mpsc::Sender<Envelope>,
    rx: Mutex<mpsc::Receiver<Envelope>>,
    state: Arc<SharedState>,
    peer_closed: Arc<AtomicBool>,
}

impl InMemoryTransport {
    /// 创建一对互联的有界内存通道（遵循禁止无界通道规范）。
    #[must_use]
    pub fn pair(
        capacity: usize,
        faults_a_to_b: FaultProfile,
        faults_b_to_a: FaultProfile,
    ) -> (Self, Self) {
        let cap = capacity.max(1);
        let (tx_a, rx_b) = mpsc::channel(cap);
        let (tx_b, rx_a) = mpsc::channel(cap);

        let closed_a = Arc::new(AtomicBool::new(false));
        let closed_b = Arc::new(AtomicBool::new(false));

        let a = Self {
            tx: tx_a,
            rx: Mutex::new(rx_a),
            state: Arc::new(SharedState {
                closed: AtomicBool::new(false),
                acked: Mutex::new(Vec::new()),
                send_count: Mutex::new(0),
                pending_reorder: Mutex::new(VecDeque::new()),
                faults: faults_a_to_b,
            }),
            peer_closed: Arc::clone(&closed_b),
        };

        let b = Self {
            tx: tx_b,
            rx: Mutex::new(rx_b),
            state: Arc::new(SharedState {
                closed: AtomicBool::new(false),
                acked: Mutex::new(Vec::new()),
                send_count: Mutex::new(0),
                pending_reorder: Mutex::new(VecDeque::new()),
                faults: faults_b_to_a,
            }),
            peer_closed: Arc::clone(&closed_a),
        };

        (a, b)
    }

    pub async fn acked_messages(&self) -> Vec<MessageId> {
        self.state.acked.lock().await.clone()
    }

    async fn deliver(&self, env: Envelope) -> Result<(), DomainError> {
        self.tx.send(env).await.map_err(|_| {
            DomainError::new(ErrorCode::NetworkFailure, "peer transport channel closed")
        })
    }
}

#[async_trait]
impl Transport for InMemoryTransport {
    async fn send(&self, envelope: Envelope) -> Result<(), DomainError> {
        if self.state.closed.load(Ordering::Acquire) || self.peer_closed.load(Ordering::Acquire) {
            return Err(DomainError::new(
                ErrorCode::NetworkFailure,
                "transport is closed",
            ));
        }

        let current = {
            let mut guard = self.state.send_count.lock().await;
            *guard += 1;
            *guard
        };

        if let Some(limit) = self.state.faults.disconnect_after_sends {
            if current > limit {
                self.state.closed.store(true, Ordering::Release);
                return Err(DomainError::new(
                    ErrorCode::NetworkFailure,
                    "injected transport disconnect",
                ));
            }
        }

        if self.state.faults.reorder_pairs {
            let mut to_send = Vec::new();
            {
                let mut buf = self.state.pending_reorder.lock().await;
                buf.push_back(envelope);
                if buf.len() >= 2 {
                    if let (Some(first), Some(second)) = (buf.pop_front(), buf.pop_front()) {
                        to_send.push(second);
                        to_send.push(first);
                    }
                }
            }
            for item in to_send {
                self.deliver(item).await?;
            }
            return Ok(());
        }

        let should_dup = self
            .state
            .faults
            .duplicate_every
            .is_some_and(|n| n > 0 && current % n == 0);

        if should_dup {
            self.deliver(envelope.clone()).await?;
        }
        self.deliver(envelope).await
    }

    async fn recv(&self) -> Result<Option<Envelope>, DomainError> {
        if self.state.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut rx = self.rx.lock().await;
        Ok(rx.recv().await)
    }

    async fn ack(&self, message_id: MessageId) -> Result<(), DomainError> {
        self.state.acked.lock().await.push(message_id);
        Ok(())
    }

    async fn close(&self) -> Result<(), DomainError> {
        self.state.closed.store(true, Ordering::Release);
        self.peer_closed.store(true, Ordering::Release);
        Ok(())
    }

    fn capabilities(&self) -> TransportCapabilities {
        TransportCapabilities {
            supports_pty: true,
            supports_realtime_push: true,
            mode: TransportMode::InMemory,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentlink_domain::RouteId;
    use agentlink_protocol::PROTOCOL_VERSION_V1;
    use chrono::{Duration, Utc};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn sample_envelope(payload: &str) -> Envelope {
        Envelope {
            v: PROTOCOL_VERSION_V1,
            route_id: RouteId::new(),
            message_id: MessageId::new(),
            expires_at: Utc::now() + Duration::minutes(5),
            payload: payload.to_owned(),
        }
    }

    #[tokio::test]
    async fn supports_duplicate_delivery_fault() -> TestResult {
        let faults = FaultProfile {
            duplicate_every: Some(1),
            ..Default::default()
        };
        let (a, b) = InMemoryTransport::pair(8, faults, FaultProfile::default());
        let env = sample_envelope("Y2lwaGVy");
        a.send(env.clone()).await?;

        let first = b.recv().await?;
        let second = b.recv().await?;
        assert_eq!(first, Some(env.clone()));
        assert_eq!(second, Some(env));
        Ok(())
    }

    #[tokio::test]
    async fn supports_reordered_delivery_fault() -> TestResult {
        let faults = FaultProfile {
            reorder_pairs: true,
            ..Default::default()
        };
        let (a, b) = InMemoryTransport::pair(8, faults, FaultProfile::default());
        let env1 = sample_envelope("b25l");
        let env2 = sample_envelope("dHdv");
        a.send(env1.clone()).await?;
        a.send(env2.clone()).await?;

        let first = b.recv().await?;
        let second = b.recv().await?;
        assert_eq!(first, Some(env2));
        assert_eq!(second, Some(env1));
        Ok(())
    }

    #[tokio::test]
    async fn supports_disconnect_fault() -> TestResult {
        let faults = FaultProfile {
            disconnect_after_sends: Some(1),
            ..Default::default()
        };
        let (a, _b) = InMemoryTransport::pair(8, faults, FaultProfile::default());
        a.send(sample_envelope("b25l")).await?;
        let err = a.send(sample_envelope("dHdv")).await;
        assert_eq!(err.err().map(|e| e.code()), Some(ErrorCode::NetworkFailure));
        Ok(())
    }
}

pub mod update;
