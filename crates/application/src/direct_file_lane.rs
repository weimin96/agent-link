//! Opt-in LAN file data lane. The relay stays the authoritative ordered
//! control transport. Only authenticated Noise ciphertext for file chunks
//! travels directly; a small relay reference preserves the RPC order. No
//! port forwarding, NAT punching, discovery broadcasts or public listeners.
use agentlink_domain::{DomainError, ErrorCode, MessageId, RequestId, RouteId, SessionId};
use agentlink_identity::{DeviceIdentity, NoiseChannel, NoiseInitiator, NoiseResponder};
use agentlink_protocol::{Envelope, InnerMessage, LanFileOffer, MessageBody};
use agentlink_transport::interfaces::LocalInterfaces;
use agentlink_transport::{DirectFileKind, FileSendReport, Transport, TransportCapabilities};
use async_trait::async_trait;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{
        tcp::{OwnedReadHalf, OwnedWriteHalf},
        TcpListener, TcpSocket, TcpStream,
    },
    sync::{mpsc, watch, Mutex},
    task::{JoinHandle, JoinSet},
    time::{timeout, Instant},
};

pub(super) use agentlink_transport::direct_frames::{
    balanced_candidates, invalid, network, public_ip, public_ipv4, public_ipv6, FrameIo,
    MAX_CANDIDATES, MAX_FRAME,
};
const LANE_TIMEOUT: Duration = Duration::from_secs(4);
const IO_TIMEOUT: Duration = Duration::from_secs(4);
// Stable v1 on-wire reference and direct-lane authentication namespaces.
const REF_MAGIC: &[u8] = b"agentlink-file-reference-v1\0";
const REF_LEN: usize = REF_MAGIC.len() + 4 + 32;

/// A single monotonic budget shared by LAN, public TCP (either direction),
/// STUN discovery and WebRTC. Exhausting the data-path budget declines the
/// optional lane, but does not discard correlated control receipts. Missing
/// receipts by the hard control deadline are a session error, not a safe
/// fallback, because a late response could otherwise be consumed by an RPC.
#[derive(Clone, Copy)]
pub(super) struct DirectBudget {
    started: Instant,
    attempt_until: Instant,
    control_until: Instant,
}
impl DirectBudget {
    pub(super) fn new() -> Self {
        let started = Instant::now();
        Self {
            started,
            attempt_until: started + Duration::from_secs(12),
            control_until: started + Duration::from_secs(20),
        }
    }
    pub(super) async fn attempt<T>(
        &self,
        cap: Duration,
        future: impl std::future::Future<Output = T>,
    ) -> Option<T> {
        let remaining = self
            .attempt_until
            .saturating_duration_since(Instant::now())
            .min(cap);
        if remaining.is_zero() {
            return None;
        }
        timeout(remaining, future).await.ok()
    }
    pub(super) async fn signal<T>(
        &self,
        future: impl std::future::Future<Output = Result<T, DomainError>>,
    ) -> Result<T, DomainError> {
        let remaining = self.control_until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(DomainError::new(
                ErrorCode::Timeout,
                "direct file signaling budget exhausted",
            ));
        }
        timeout(remaining, future).await.map_err(|_| {
            DomainError::new(ErrorCode::Timeout, "direct file signaling budget exhausted")
        })?
    }
    pub(super) fn report(
        &self,
        stages: Vec<DirectFileKind>,
        stream: Option<&DirectStream>,
    ) -> Option<crate::DirectNegotiationSummary> {
        if stages.is_empty() {
            return None;
        }
        Some(crate::DirectNegotiationSummary {
            stages,
            initial_path: stream.map(|s| s.kind),
            budget_exhausted: Instant::now() >= self.attempt_until,
            elapsed_ms: self.started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        })
    }
    #[cfg(test)]
    pub(super) fn expired_attempts() -> Self {
        let mut budget = Self::new();
        budget.attempt_until = budget.started;
        budget
    }
}

/// A dialer may already know there is no reachable candidate. Authenticate
/// its control receipt concurrently with the local listener so a negative
/// receipt closes the tentative listener immediately instead of wasting a
/// full accept timeout. A positive receipt still requires local Noise proof.
pub(super) async fn accept_while_ready(
    accept: impl std::future::Future<Output = Option<DirectStream>>,
    ready: impl std::future::Future<Output = Result<Option<InnerMessage>, DomainError>>,
) -> Result<(Option<DirectStream>, Option<InnerMessage>), DomainError> {
    tokio::pin!(accept, ready);
    tokio::select! {
        receipt=&mut ready => {
            let receipt=receipt?;
            let positive=receipt.as_ref().is_some_and(|m|matches!(&m.body,MessageBody::FileLaneReady(r) if r.ready) || matches!(&m.body,MessageBody::NetworkReady(r) if r.ready));
            Ok((if positive {accept.await}else{None},receipt))
        }
        stream=&mut accept => Ok((stream,ready.await?)),
    }
}

fn unauthorized() -> DomainError {
    DomainError::new(
        ErrorCode::Unauthenticated,
        "direct file lane identity or session mismatch",
    )
}

/// Signaling is confined to the already approved, encrypted control session.
pub(super) struct Negotiation<'a> {
    pub transport: &'a dyn Transport,
    pub noise: &'a NoiseChannel,
    pub route: RouteId,
    pub session: SessionId,
    pub identity: &'a DeviceIdentity,
    pub budget: DirectBudget,
}
impl Negotiation<'_> {
    pub(super) async fn send(
        &self,
        request_id: RequestId,
        seq: u64,
        body: MessageBody,
    ) -> Result<(), DomainError> {
        let msg = InnerMessage {
            session_id: self.session,
            request_id,
            seq,
            deadline: chrono::Utc::now() + chrono::Duration::seconds(30),
            body,
        };
        self.budget
            .signal(crate::send_encrypted(
                self.transport,
                self.noise,
                self.route,
                &msg,
            ))
            .await
    }
    pub(super) async fn recv(
        &self,
        request: Option<RequestId>,
    ) -> Result<InnerMessage, DomainError> {
        let message = self
            .budget
            .signal(crate::recv_encrypted(self.transport, self.noise))
            .await?;
        if message.session_id != self.session || request.is_some_and(|r| r != message.request_id) {
            return Err(invalid());
        }
        if matches!(message.body, MessageBody::SessionRevoke(_)) {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session revoked during file lane negotiation",
            ));
        }
        Ok(message)
    }
}

#[derive(Clone, Copy)]
struct LocalNetwork {
    ip: Ipv4Addr,
    mask: Ipv4Addr,
}
impl LocalNetwork {
    fn allows(self, ip: Ipv4Addr) -> bool {
        let mask = u32::from(self.mask);
        let prefix = mask.leading_ones();
        if !(8..=30).contains(&prefix) || mask != u32::MAX << (32 - prefix) {
            return false;
        }
        let base = u32::from(self.ip) & mask;
        let value = u32::from(ip);
        self.ip.is_private()
            && ip.is_private()
            && value & mask == base
            && value != base
            && value != (base | !mask)
    }
}

async fn networks() -> Vec<LocalNetwork> {
    // Enumeration is local, no DNS or probing. Limit listeners to actual up,
    // non-point-to-point, RFC1918 IPv4 interfaces.
    tokio::task::spawn_blocking(|| {
        let mut result = Vec::new();
        let Ok(snapshot) = LocalInterfaces::read() else {
            return result;
        };
        for (ip, mask) in snapshot.lan_ipv4() {
            let net = LocalNetwork { ip, mask };
            if net.allows(net.ip) && !result.iter().any(|n: &LocalNetwork| n.ip == net.ip) {
                result.push(net);
            }
            if result.len() >= MAX_CANDIDATES {
                break;
            }
        }
        result
    })
    .await
    .unwrap_or_default()
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    data: &[u8],
) -> Result<(), DomainError> {
    if data.is_empty() || data.len() > MAX_FRAME {
        return Err(invalid());
    }
    writer
        .write_u32(data.len() as u32)
        .await
        .map_err(|_| network())?;
    writer.write_all(data).await.map_err(|_| network())
}
async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>, DomainError> {
    let len = reader.read_u32().await.map_err(|_| network())? as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(invalid());
    }
    let mut data = vec![0; len];
    reader.read_exact(&mut data).await.map_err(|_| network())?;
    Ok(data)
}
pub(super) struct DirectStream {
    pub io: Arc<dyn FrameIo>,
    pub kind: DirectFileKind,
}
impl DirectStream {
    fn tcp(stream: TcpStream) -> Self {
        Self::tcp_kind(stream, DirectFileKind::Lan)
    }
    pub(super) fn tcp_kind(stream: TcpStream, kind: DirectFileKind) -> Self {
        let (reader, writer) = stream.into_split();
        Self {
            io: Arc::new(TcpFrameIo {
                reader: Mutex::new(reader),
                writer: Mutex::new(Some(writer)),
            }),
            kind,
        }
    }
}
struct TcpFrameIo {
    reader: Mutex<OwnedReadHalf>,
    writer: Mutex<Option<OwnedWriteHalf>>,
}
#[async_trait]
impl FrameIo for TcpFrameIo {
    async fn send_frame(&self, data: &[u8]) -> Result<(), DomainError> {
        let mut writer = self.writer.lock().await;
        let stream = writer.as_mut().ok_or_else(network)?;
        write_frame(stream, data).await
    }
    async fn recv_frame(&self) -> Result<Vec<u8>, DomainError> {
        let mut reader = self.reader.lock().await;
        read_frame(&mut *reader).await
    }
    async fn close(&self) {
        if let Some(mut writer) = self.writer.lock().await.take() {
            let _ = timeout(IO_TIMEOUT, writer.shutdown()).await;
        }
    }
}
pub(super) fn binding(session: SessionId, route: RouteId, nonce: RequestId) -> Vec<u8> {
    // Retain the originally negotiated binding domain; distinct nonces for the
    // LAN and P2P attempts prevent cross-lane reuse.
    format!("agentlink-lan-file-v1:{session}:{route}:{nonce}").into_bytes()
}

pub(super) async fn authenticate_controller(
    stream: DirectStream,
    identity: &DeviceIdentity,
    peer: [u8; 32],
    binding: &[u8],
) -> Result<DirectStream, DomainError> {
    let mut init = NoiseInitiator::new(identity)?;
    stream
        .io
        .send_frame(&init.write_msg1(b"agentlink-lan-file-v1")?)
        .await?;
    let hello = stream.io.recv_frame().await?;
    if init.read_msg2(&hello)? != binding {
        return Err(unauthorized());
    }
    let (msg, channel) = init.write_msg3_and_finish(binding)?;
    if channel.remote_public_key() != peer {
        return Err(unauthorized());
    }
    stream.io.send_frame(&msg).await?;
    let proof = stream.io.recv_frame().await?;
    if channel.decrypt(&proof)? != binding {
        return Err(unauthorized());
    }
    Ok(stream)
}
pub(super) async fn authenticate_target(
    stream: DirectStream,
    identity: DeviceIdentity,
    peer: [u8; 32],
    binding: Vec<u8>,
) -> Result<DirectStream, DomainError> {
    let mut resp = NoiseResponder::new(&identity)?;
    if resp.read_msg1(&stream.io.recv_frame().await?)? != b"agentlink-lan-file-v1" {
        return Err(unauthorized());
    }
    stream.io.send_frame(&resp.write_msg2(&binding)?).await?;
    let (confirmed, channel) = resp.read_msg3_and_finish(&stream.io.recv_frame().await?)?;
    if confirmed != binding || channel.remote_public_key() != peer {
        return Err(unauthorized());
    }
    stream.io.send_frame(&channel.encrypt(&binding)?).await?;
    Ok(stream)
}

/// Each candidate is a short-lived listener on one real private interface,
/// only created following target-local approval. Dropping this closes all of them.
pub(super) struct OfferedLane {
    listeners: Vec<(TcpListener, LocalNetwork)>,
    pub offer: LanFileOffer,
}
impl OfferedLane {
    pub async fn prepare() -> Option<Self> {
        let mut listeners = Vec::new();
        let mut endpoints = Vec::new();
        for net in networks().await {
            if let Ok(listener) = TcpListener::bind(SocketAddrV4::new(net.ip, 0)).await {
                if let Ok(SocketAddr::V4(address)) = listener.local_addr() {
                    endpoints.push(address);
                    listeners.push((listener, net));
                }
            }
        }
        if listeners.is_empty() {
            return None;
        }
        Some(Self {
            listeners,
            offer: LanFileOffer {
                endpoints,
                nonce: RequestId::new(),
            },
        })
    }

    pub async fn accept(
        self,
        identity: &DeviceIdentity,
        peer: [u8; 32],
        session: SessionId,
        route: RouteId,
    ) -> Option<DirectStream> {
        let mut tasks = JoinSet::new();
        for (listener, net) in self.listeners {
            let identity = identity.clone();
            let binding = binding(session, route, self.offer.nonce);
            tasks.spawn(async move {
                let (stream, address) = listener.accept().await.map_err(|_| network())?;
                if !matches!(address, SocketAddr::V4(addr) if net.allows(*addr.ip())) {
                    return Err(unauthorized());
                }
                let _ = stream.set_nodelay(true);
                authenticate_target(DirectStream::tcp(stream), identity, peer, binding).await
            });
        }
        timeout(LANE_TIMEOUT, async {
            while let Some(result) = tasks.join_next().await {
                if let Ok(Ok(stream)) = result {
                    return Some(stream);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
        // JoinSet drop aborts remaining accepts/handshakes.
    }
}

pub(super) async fn connect(
    offer: &LanFileOffer,
    identity: &DeviceIdentity,
    peer: [u8; 32],
    session: SessionId,
    route: RouteId,
) -> Option<DirectStream> {
    if offer.endpoints.is_empty() || offer.endpoints.len() > MAX_CANDIDATES {
        return None;
    }
    let networks = networks().await;
    let binding = binding(session, route, offer.nonce);
    timeout(LANE_TIMEOUT, async {
        for addr in &offer.endpoints {
            if addr.port() < 1024 {
                continue;
            }
            let Some(net) = networks.iter().find(|net| net.allows(*addr.ip())) else {
                continue;
            };
            let Ok(socket) = TcpSocket::new_v4() else {
                continue;
            };
            if socket.bind(SocketAddrV4::new(net.ip, 0).into()).is_err() {
                continue;
            }
            let Ok(Ok(stream)) =
                timeout(Duration::from_millis(800), socket.connect((*addr).into())).await
            else {
                continue;
            };
            let _ = stream.set_nodelay(true);
            // Never try alternate endpoints after an authentication failure.
            return authenticate_controller(DirectStream::tcp(stream), identity, peer, &binding)
                .await
                .ok();
        }
        None
    })
    .await
    .ok()
    .flatten()
}

struct Lane {
    io: Arc<dyn FrameIo>,
    kind: DirectFileKind,
    incoming: Mutex<mpsc::Receiver<Vec<u8>>>,
    reader: JoinHandle<()>,
    usable: Arc<AtomicBool>,
}
impl Lane {
    fn new(stream: DirectStream) -> Self {
        let (tx, incoming) = mpsc::channel(2);
        let usable = Arc::new(AtomicBool::new(true));
        let alive = Arc::clone(&usable);
        let io = Arc::clone(&stream.io);
        let reader = tokio::spawn(async move {
            while let Ok(bytes) = io.recv_frame().await {
                if tx.send(bytes).await.is_err() {
                    break;
                }
            }
            alive.store(false, Ordering::Release);
        });
        Self {
            io: stream.io,
            kind: stream.kind,
            incoming: Mutex::new(incoming),
            reader,
            usable,
        }
    }
    async fn try_send(&self, data: &[u8]) -> bool {
        if !self.usable.load(Ordering::Acquire) {
            return false;
        }
        if matches!(
            timeout(IO_TIMEOUT, self.io.send_frame(data)).await,
            Ok(Ok(()))
        ) {
            return true;
        }
        // No reference has been emitted for this failed frame.
        self.usable.store(false, Ordering::Release);
        let _ = timeout(IO_TIMEOUT, self.io.close()).await;
        false
    }
    async fn recv(&self) -> Result<Vec<u8>, DomainError> {
        timeout(IO_TIMEOUT, self.incoming.lock().await.recv())
            .await
            .map_err(|_| network())?
            .ok_or_else(network)
    }
    async fn close(&self) {
        self.usable.store(false, Ordering::Release);
        self.reader.abort();
        let _ = timeout(IO_TIMEOUT, self.io.close()).await;
    }
}
impl Drop for Lane {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn reference(bytes: &[u8]) -> String {
    let mut value = Vec::with_capacity(REF_LEN);
    value.extend_from_slice(REF_MAGIC);
    value.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    value.extend_from_slice(&Sha256::digest(bytes));
    base64::engine::general_purpose::STANDARD.encode(value)
}
fn parse_ref(payload: &str) -> Option<Vec<u8>> {
    if payload.len() != REF_LEN.div_ceil(3) * 4 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()?;
    (bytes.len() == REF_LEN && bytes.starts_with(REF_MAGIC)).then_some(bytes)
}

/// The relay's reference is only a transport hint. Restored ciphertext must
/// match its digest and the original Noise session still authenticates it,
/// including ordered nonce, session/request/durable offset checks. A relay
/// cannot gain file authorization by forging references.
struct DirectFileTransport {
    bursts: Option<std::sync::Mutex<crate::direct_file_burst::Burst>>,
    wide_windows: bool,
    relay: Box<dyn Transport>,
    lane: Lane,
    pending: Mutex<Option<(Envelope, bool)>>,
    received_direct: std::sync::Mutex<Option<MessageId>>,
    received_bytes: AtomicU64,
}

#[cfg(test)]
pub(super) fn wrap(
    relay: Box<dyn Transport>,
    stream: Option<DirectStream>,
    wide_windows: bool,
) -> Box<dyn Transport> {
    wrap_negotiated(relay, stream, wide_windows, false)
}

pub(super) fn wrap_negotiated(
    relay: Box<dyn Transport>,
    stream: Option<DirectStream>,
    wide_windows: bool,
    burst_v1: bool,
) -> Box<dyn Transport> {
    match stream {
        Some(stream) => Box::new(DirectFileTransport {
            bursts: (wide_windows && burst_v1).then(std::sync::Mutex::default),
            wide_windows,
            relay,
            lane: Lane::new(stream),
            pending: Mutex::new(None),
            received_direct: std::sync::Mutex::new(None),
            received_bytes: AtomicU64::new(0),
        }),
        None => relay,
    }
}

impl DirectFileTransport {
    async fn transmit(
        &self,
        mut envelope: Envelope,
        continuation: bool,
        strict: bool,
    ) -> Result<FileSendReport, DomainError> {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(&envelope.payload)
            .map_err(|_| invalid())?;
        if raw.len() <= MAX_FRAME && self.lane.try_send(&raw).await {
            let relay_payload_bytes = if continuation {
                0
            } else {
                envelope.payload = reference(&raw);
                let bytes = envelope.payload.len() as u64;
                self.relay.send(envelope).await?;
                bytes
            };
            return Ok(FileSendReport {
                relay_payload_bytes,
                direct_ciphertext_bytes: raw.len() as u64,
                direct_kind: Some(self.lane.kind),
            });
        }
        // A registered continuation is not a new boundary. Nor can a new
        // group above the relay budget be silently transferred to the relay.
        if strict || continuation {
            return Err(network());
        }
        self.relay.send_file(envelope).await
    }
}

#[async_trait]
impl Transport for DirectFileTransport {
    async fn send(&self, envelope: Envelope) -> Result<(), DomainError> {
        // A typed error/revocation may stop a read mid-group. Wake the remote
        // lane reader rather than silently dropping/reordering a Noise frame.
        if self
            .bursts
            .as_ref()
            .is_some_and(|b| b.lock().map_or(true, |s| s.sending()))
        {
            self.lane.close().await;
        }
        self.relay.send(envelope).await
    }
    async fn send_file(&self, envelope: Envelope) -> Result<FileSendReport, DomainError> {
        self.send_file_part(envelope, None).await
    }
    async fn send_file_part(
        &self,
        envelope: Envelope,
        part: Option<agentlink_transport::FileBurstPart>,
    ) -> Result<FileSendReport, DomainError> {
        let Some(burst) = &self.bursts else {
            return self.transmit(envelope, false, false).await;
        };
        let continuation = burst
            .lock()
            .map_err(|_| invalid())?
            .sending_continuation(part)?;
        let strict =
            part.is_some_and(|p| p.remaining >= agentlink_protocol::MAX_UPLOAD_WINDOW_PARTS);
        let sent = self.transmit(envelope, continuation, strict).await?;
        if sent.direct_kind.is_some() {
            burst.lock().map_err(|_| invalid())?.sent(part)?;
        }
        Ok(sent)
    }
    fn validate_file_part(
        &self,
        id: MessageId,
        part: Option<agentlink_transport::FileBurstPart>,
    ) -> Result<(), DomainError> {
        if let Some(burst) = &self.bursts {
            burst.lock().map_err(|_| invalid())?.validated(id, part)?;
        }
        Ok(())
    }
    async fn recv(&self) -> Result<Option<Envelope>, DomainError> {
        // A pending reference must survive cancellation of recv by a control
        // select; the dedicated reader owns partial TCP reads.
        let mut pending = self.pending.lock().await;
        if pending.is_none() {
            let continuation = match &self.bursts {
                Some(burst) => burst.lock().map_err(|_| invalid())?.synthetic()?,
                None => None,
            };
            *pending = match continuation {
                Some(env) => Some((env, true)),
                None => self.relay.recv().await?.map(|env| (env, false)),
            };
        }
        let Some((envelope, synthetic)) = pending.as_mut() else {
            return Ok(None);
        };
        let mut direct = None;
        let marker = parse_ref(&envelope.payload);
        if *synthetic || marker.is_some() {
            let raw = self.lane.recv().await?;
            if let Some(reference) = marker {
                let len = u32::from_be_bytes(
                    reference[REF_MAGIC.len()..REF_MAGIC.len() + 4]
                        .try_into()
                        .map_err(|_| invalid())?,
                ) as usize;
                if raw.len() != len
                    || Sha256::digest(&raw).as_slice() != &reference[REF_MAGIC.len() + 4..]
                {
                    return Err(invalid());
                }
            }
            if let Some(burst) = &self.bursts {
                burst
                    .lock()
                    .map_err(|_| invalid())?
                    .received(envelope, *synthetic);
            }
            envelope.payload = base64::engine::general_purpose::STANDARD.encode(&raw);
            direct = Some(envelope.message_id);
            self.received_bytes
                .fetch_add(raw.len() as u64, Ordering::Relaxed);
        }
        *self.received_direct.lock().map_err(|_| invalid())? = direct;
        Ok(pending.take().map(|(envelope, _)| envelope))
    }
    fn direct_file_kind(&self) -> Option<DirectFileKind> {
        Some(self.lane.kind)
    }
    fn direct_file_lane_available(&self) -> bool {
        self.lane.usable.load(Ordering::Acquire)
    }
    fn file_window_cap(&self) -> u8 {
        if self.wide_windows && self.lane.usable.load(Ordering::Acquire) {
            if self.bursts.is_some() {
                agentlink_protocol::MAX_DIRECT_FILE_WINDOW_PARTS
            } else {
                agentlink_protocol::LEGACY_DIRECT_FILE_WINDOW_PARTS
            }
        } else {
            agentlink_protocol::MAX_UPLOAD_WINDOW_PARTS
        }
    }
    fn note_relay_file_frame(&self, remaining: u8) -> Result<(), DomainError> {
        self.lane.usable.store(false, Ordering::Release);
        // Older direct peers may finish their already-in-flight group. A v1
        // wide group never starts on the relay, even if a grant cached the old cap.
        if self.bursts.is_some() && remaining >= agentlink_protocol::MAX_UPLOAD_WINDOW_PARTS {
            return Err(invalid());
        }
        Ok(())
    }
    fn direct_received_bytes(&self) -> u64 {
        self.received_bytes.load(Ordering::Relaxed)
    }
    fn is_direct_file_frame(&self, id: MessageId) -> bool {
        self.received_direct
            .lock()
            .is_ok_and(|last| *last == Some(id))
    }
    async fn ack(&self, id: MessageId) -> Result<(), DomainError> {
        if let Some(burst) = &self.bursts {
            if burst.lock().map_err(|_| invalid())?.synthetic_id(id) {
                return Ok(());
            }
        }
        self.relay.ack(id).await
    }
    async fn close(&self) -> Result<(), DomainError> {
        self.lane.close().await;
        self.relay.close().await
    }
    fn capabilities(&self) -> TransportCapabilities {
        self.relay.capabilities()
    }
    fn loss_signal(&self) -> Option<watch::Receiver<bool>> {
        self.relay.loss_signal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentlink_protocol::PROTOCOL_VERSION_V1;
    use agentlink_transport::{FaultProfile, InMemoryTransport};
    use chrono::Utc;

    type ResultTest = Result<(), Box<dyn std::error::Error>>;

    #[tokio::test]
    async fn exhausted_attempts_do_not_start_more_network_work_but_missing_control_is_fatal(
    ) -> ResultTest {
        let mut budget = DirectBudget::expired_attempts();
        let polled = AtomicBool::new(false);
        assert!(budget
            .attempt(Duration::from_secs(5), async {
                polled.store(true, Ordering::Release);
            })
            .await
            .is_none());
        assert!(!polled.load(Ordering::Acquire));
        assert_eq!(budget.signal(async { Ok(1) }).await?, 1);
        budget.control_until = budget.started;
        assert_eq!(
            budget
                .signal(async { Ok(()) })
                .await
                .err()
                .map(|e| e.code()),
            Some(ErrorCode::Timeout)
        );
        Ok(())
    }

    #[tokio::test]
    async fn negative_correlated_ready_does_not_wait_for_unreachable_listener() -> ResultTest {
        let receipt = InnerMessage {
            session_id: SessionId::new(),
            request_id: RequestId::new(),
            seq: 2,
            deadline: Utc::now() + chrono::Duration::seconds(30),
            body: MessageBody::FileLaneReady(agentlink_protocol::FileLaneReadyBody {
                ready: false,
            }),
        };
        let (stream, observed) = timeout(
            Duration::from_secs(1),
            accept_while_ready(std::future::pending::<Option<DirectStream>>(), async {
                Ok(Some(receipt.clone()))
            }),
        )
        .await??;
        assert!(stream.is_none());
        assert_eq!(observed, Some(receipt));
        Ok(())
    }

    async fn tcp_pair() -> Result<(TcpStream, TcpStream), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let (client, server) = tokio::join!(
            TcpStream::connect(listener.local_addr()?),
            listener.accept()
        );
        Ok((client?, server?.0))
    }

    fn envelope(data: &[u8]) -> Envelope {
        Envelope {
            v: PROTOCOL_VERSION_V1,
            route_id: RouteId::new(),
            message_id: MessageId::new(),
            expires_at: Utc::now() + chrono::Duration::seconds(30),
            payload: base64::engine::general_purpose::STANDARD.encode(data),
        }
    }

    #[test]
    fn same_subnet_and_policy_only() {
        let net = LocalNetwork {
            ip: Ipv4Addr::new(192, 168, 2, 1),
            mask: Ipv4Addr::new(255, 255, 255, 0),
        };
        assert!(net.allows(Ipv4Addr::new(192, 168, 2, 55)));
        for ip in [
            Ipv4Addr::new(192, 168, 3, 55),
            Ipv4Addr::new(192, 168, 2, 0),
            Ipv4Addr::new(192, 168, 2, 255),
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(8, 8, 8, 8),
        ] {
            assert!(!net.allows(ip));
        }
        use agentlink_transport::NetworkPolicy;
        for policy in [
            NetworkPolicy::Auto,
            NetworkPolicy::RelayOnly,
            NetworkPolicy::Enterprise,
            NetworkPolicy::Offline,
        ] {
            assert!(!policy.allows_lan_direct());
        }
        assert!(NetworkPolicy::LanDirect.allows_lan_direct());
    }

    #[tokio::test]
    async fn burst_references_once_and_legacy_references_every_frame() -> ResultTest {
        use agentlink_transport::FileBurstPart;
        for burst_v1 in [false, true] {
            let (a, b) = tcp_pair().await?;
            let (r1, r2) =
                InMemoryTransport::pair(8, FaultProfile::default(), FaultProfile::default());
            let left = wrap_negotiated(Box::new(r1), Some(DirectStream::tcp(a)), true, burst_v1);
            let right = wrap_negotiated(Box::new(r2), Some(DirectStream::tcp(b)), true, burst_v1);
            assert_eq!(left.file_window_cap(), if burst_v1 { 16 } else { 8 });
            let mut p = FileBurstPart {
                session: SessionId::new(),
                request: RequestId::new(),
                seq: 10,
                remaining: 2,
                upload: Some(RequestId::new()),
            };
            let mut markers = 0;
            for i in 0..3u8 {
                let sent = envelope(&[i; 256]);
                let report = left.send_file_part(sent.clone(), Some(p)).await?;
                markers += usize::from(report.relay_payload_bytes > 0);
                let env = right.recv().await?.ok_or("missing frame")?;
                assert_eq!(env.payload, sent.payload);
                assert!(right.is_direct_file_frame(env.message_id));
                right.ack(env.message_id).await?;
                right.validate_file_part(env.message_id, Some(p))?;
                p.seq += 1;
                p.remaining = p.remaining.saturating_sub(1);
            }
            assert_eq!(markers, if burst_v1 { 1 } else { 3 });
            let control = envelope(b"next ordered control");
            left.send(control.clone()).await?;
            assert_eq!(right.recv().await?, Some(control));
        }
        Ok(())
    }

    #[test]
    fn cursor_checks_identity_order_bounds_and_authentication_before_continuing() -> ResultTest {
        use crate::direct_file_burst::Burst;
        use agentlink_transport::FileBurstPart;
        let mut b = Burst::default();
        let p = FileBurstPart {
            session: SessionId::new(),
            request: RequestId::new(),
            seq: 7,
            remaining: 2,
            upload: Some(RequestId::new()),
        };
        let anchor = envelope(b"first");
        b.received(&anchor, false);
        assert!(b.synthetic()?.is_none());
        assert!(b.validated(MessageId::new(), Some(p)).is_err());
        b.validated(anchor.message_id, Some(p))?;
        b.sent(Some(p))?;
        let next = b.synthetic()?.ok_or("missing continuation")?;
        b.received(&next, true);
        let expected = FileBurstPart {
            seq: 8,
            remaining: 1,
            ..p
        };
        for wrong in [
            None,
            Some(p),
            Some(FileBurstPart {
                session: SessionId::new(),
                ..expected
            }),
            Some(FileBurstPart {
                request: RequestId::new(),
                ..expected
            }),
            Some(FileBurstPart {
                upload: None,
                ..expected
            }),
            Some(FileBurstPart {
                remaining: 0,
                ..expected
            }),
        ] {
            assert!(b.sending_continuation(wrong).is_err());
            assert!(b.validated(next.message_id, wrong).is_err());
        }
        assert!(b.sending_continuation(Some(expected))?);
        b.validated(next.message_id, Some(expected))?;
        let empty = Burst::default();
        assert!(empty
            .sending_continuation(Some(FileBurstPart { remaining: 16, ..p }))
            .is_err());
        assert!(empty
            .sending_continuation(Some(FileBurstPart { seq: u64::MAX, ..p }))
            .is_err());
        Ok(())
    }

    #[tokio::test]
    async fn interrupted_negotiated_group_does_not_replay_a_continuation_over_relay() -> ResultTest
    {
        use agentlink_transport::FileBurstPart;
        let (a, peer_socket) = tcp_pair().await?;
        let (r1, r2) = InMemoryTransport::pair(8, FaultProfile::default(), FaultProfile::default());
        let left = wrap_negotiated(Box::new(r1), Some(DirectStream::tcp(a)), true, true);
        let p = FileBurstPart {
            session: SessionId::new(),
            request: RequestId::new(),
            seq: 1,
            remaining: 15,
            upload: Some(RequestId::new()),
        };
        left.send_file_part(envelope(b"anchor"), Some(p)).await?;
        let marker = r2.recv().await?.ok_or("missing relay anchor")?;
        assert!(parse_ref(&marker.payload).is_some());
        r2.ack(marker.message_id).await?;
        drop(peer_socket);
        timeout(IO_TIMEOUT, async {
            while left.direct_file_lane_available() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert_eq!(left.file_window_cap(), 4);
        assert!(left.note_relay_file_frame(4).is_err());
        assert!(left.note_relay_file_frame(3).is_ok());
        assert!(left
            .send_file_part(
                envelope(b"unconfirmed"),
                Some(FileBurstPart {
                    seq: 2,
                    remaining: 14,
                    ..p
                })
            )
            .await
            .is_err());
        let stop = envelope(b"stop");
        left.send(stop.clone()).await?;
        assert_eq!(
            r2.recv().await?,
            Some(stop),
            "no failed continuation precedes stop"
        );
        Ok(())
    }

    #[tokio::test]
    async fn handshake_pins_both_keys_and_original_session() -> ResultTest {
        let a = DeviceIdentity::generate()?;
        let b = DeviceIdentity::generate()?;
        let other = DeviceIdentity::generate()?;
        let bind = binding(SessionId::new(), RouteId::new(), RequestId::new());
        for (peer_a, peer_b, client_binding, expected) in [
            (b.public_key, a.public_key, bind.clone(), true),
            (other.public_key, a.public_key, bind.clone(), false),
            (b.public_key, other.public_key, bind.clone(), false),
            (b.public_key, a.public_key, b"wrong session".to_vec(), false),
        ] {
            let (c, t) = tcp_pair().await?;
            let (left, right) = timeout(LANE_TIMEOUT, async {
                tokio::join!(
                    authenticate_controller(DirectStream::tcp(c), &a, peer_a, &client_binding),
                    authenticate_target(DirectStream::tcp(t), b.clone(), peer_b, bind.clone())
                )
            })
            .await?;
            assert_eq!(left.is_ok(), expected);
            assert_eq!(right.is_ok(), expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn direct_ciphertext_roundtrip_and_actual_socket_loss_fallback() -> ResultTest {
        let (a, b) = tcp_pair().await?;
        let (r1, r2) = InMemoryTransport::pair(8, FaultProfile::default(), FaultProfile::default());
        let left = DirectFileTransport {
            bursts: None,
            wide_windows: true,
            relay: Box::new(r1),
            lane: Lane::new(DirectStream::tcp(a)),
            pending: Mutex::new(None),
            received_direct: std::sync::Mutex::new(None),
            received_bytes: AtomicU64::new(0),
        };
        let right = DirectFileTransport {
            bursts: None,
            wide_windows: false,
            relay: Box::new(r2),
            lane: Lane::new(DirectStream::tcp(b)),
            pending: Mutex::new(None),
            received_direct: std::sync::Mutex::new(None),
            received_bytes: AtomicU64::new(0),
        };
        assert_eq!(left.file_window_cap(), 8);
        assert_eq!(right.file_window_cap(), 4);
        let env = envelope(&vec![6; 44 * 1024]);
        let sent = left.send_file(env.clone()).await?;
        assert_eq!(sent.direct_ciphertext_bytes, 44 * 1024);
        assert!(sent.relay_payload_bytes < 128);
        assert_eq!(right.recv().await?, Some(env.clone()));
        assert!(right.is_direct_file_frame(env.message_id));
        // Actual close of TCP (not relay). Receiver's read task sees EOF.
        right.lane.close().await;
        timeout(IO_TIMEOUT, async {
            while left.lane.usable.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert_eq!(left.file_window_cap(), 4);
        let env = envelope(b"next independently ordered frame");
        let sent = left.send_file(env.clone()).await?;
        assert_eq!(sent.direct_ciphertext_bytes, 0);
        assert_eq!(sent.relay_payload_bytes, env.payload.len() as u64);
        assert_eq!(right.recv().await?, Some(env.clone()));
        assert!(!right.is_direct_file_frame(env.message_id));
        assert!(!left.direct_file_lane_available());
        assert_eq!(left.direct_file_kind(), Some(DirectFileKind::Lan));
        left.close().await?;
        right.close().await?;
        Ok(())
    }

    #[tokio::test]
    async fn mismatched_reference_fails_closed_without_relay_replay() -> ResultTest {
        let (mut a, b) = tcp_pair().await?;
        let (r1, r2) = InMemoryTransport::pair(8, FaultProfile::default(), FaultProfile::default());
        let right = wrap(Box::new(r2), Some(DirectStream::tcp(b)), false);
        let mut env = envelope(b"expected");
        env.payload = reference(b"expected");
        write_frame(&mut a, b"tampered").await?;
        r1.send(env).await?;
        assert_eq!(
            right.recv().await.err().map(|e| e.code()),
            Some(ErrorCode::ProtocolViolation)
        );
        right.close().await?;
        Ok(())
    }
    #[tokio::test]
    async fn lane_loss_after_reference_cannot_replay_on_relay() -> ResultTest {
        let (a, b) = tcp_pair().await?;
        let (r1, r2) = InMemoryTransport::pair(8, FaultProfile::default(), FaultProfile::default());
        let right = wrap(Box::new(r2), Some(DirectStream::tcp(b)), false);
        let mut env = envelope(b"would have been the file ciphertext");
        env.payload = reference(b"would have been the file ciphertext");
        r1.send(env).await?;
        drop(a);
        assert_eq!(
            right.recv().await.err().map(|e| e.code()),
            Some(ErrorCode::NetworkFailure)
        );
        right.close().await?;
        Ok(())
    }
}
