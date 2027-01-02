//! End-to-end assistance-code authentication is separate from target-owner permission.
use super::*;
use agentlink_identity::pairing::{channel_context, PendingController, Registration};
use chrono::DateTime;
use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard},
    time::Duration as StdDuration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PairingKind {
    Short,
    Long,
}
impl PairingKind {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Short => "pake1-short",
            Self::Long => "pake1-long",
        }
    }
    fn byte(self) -> u8 {
        match self {
            Self::Short => 1,
            Self::Long => 2,
        }
    }
    fn from_byte(value: u8) -> Result<Self, DomainError> {
        match value {
            1 => Ok(Self::Short),
            2 => Ok(Self::Long),
            _ => Err(invalid()),
        }
    }
    fn index(self) -> usize {
        usize::from(self.byte() - 1)
    }
    pub fn parse(code: &str) -> Result<(Self, Redacted<String>), DomainError> {
        let code = code.trim();
        if code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) {
            Ok((Self::Short, Redacted::new(code.to_owned())))
        } else if let Some(code) = agentlink_protocol::rendezvous::normalize(code) {
            Ok((Self::Long, Redacted::new(code)))
        } else {
            Err(DomainError::invalid_argument("协助码格式无效"))
        }
    }
}
fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::Unauthenticated,
        "协助码认证失败，请确认协助码仍有效。",
    )
}
fn worker_failed() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "本机认证服务不可用")
}
struct Entry {
    record: Registration,
    expires: DateTime<Utc>,
    monotonic_deadline: Option<Instant>,
    consumed: std::sync::atomic::AtomicBool,
}
impl Entry {
    fn live(&self) -> bool {
        self.expires > Utc::now()
            && self
                .monotonic_deadline
                .is_none_or(|end| Instant::now() < end)
    }
    fn available(&self) -> bool {
        self.live() && !self.consumed.load(Ordering::Acquire)
    }
}
#[derive(Default)]
struct Slots {
    entries: [Option<Arc<Entry>>; 2],
    revisions: [u64; 2],
    attempts: VecDeque<Instant>,
    revoked: bool,
}
/// Owner-scoped; reuse on replacement relay mailboxes so an untrusted relay cannot reset the budget.
pub struct PairingCredentials {
    target: DeviceId,
    inner: Mutex<Slots>,
}
impl PairingCredentials {
    pub fn new(target: DeviceId) -> Self {
        Self {
            target,
            inner: Mutex::new(Slots::default()),
        }
    }
    fn lock(&self) -> Result<MutexGuard<'_, Slots>, DomainError> {
        self.inner.lock().map_err(|_| worker_failed())
    }
    pub async fn set(
        &self,
        kind: PairingKind,
        code: &str,
        expires: DateTime<Utc>,
    ) -> Result<(), DomainError> {
        let (actual, code) = PairingKind::parse(code)?;
        let lifetime = (expires - Utc::now()).to_std().map_err(|_| invalid())?;
        let monotonic_deadline = Instant::now().checked_add(lifetime);
        if actual != kind || expires <= Utc::now() {
            return Err(invalid());
        }
        // Don't let an enrollment completing after disable/revoke resurrect the old slot.
        let revision = {
            let mut slots = self.lock()?;
            if slots.revoked {
                return Err(invalid());
            }
            slots.revisions[kind.index()] += 1;
            slots.entries[kind.index()] = None;
            slots.revisions[kind.index()]
        };
        let target = self.target;
        let record = tokio::task::spawn_blocking(move || {
            Registration::new(target, code.expose().as_bytes())
        })
        .await
        .map_err(|_| worker_failed())??;
        let mut slots = self.lock()?;
        if slots.revoked || slots.revisions[kind.index()] != revision || expires <= Utc::now() {
            return Err(invalid());
        }
        slots.entries[kind.index()] = Some(Arc::new(Entry {
            record,
            expires,
            monotonic_deadline,
            consumed: Default::default(),
        }));
        Ok(())
    }
    pub fn disable(&self, kind: PairingKind) -> Result<(), DomainError> {
        let mut slots = self.lock()?;
        slots.revisions[kind.index()] += 1;
        slots.entries[kind.index()] = None;
        Ok(())
    }
    /// Local policy for bounded re-arming; never extends a code or resets failed attempts.
    pub fn can_retry(&self) -> bool {
        self.lock().is_ok_and(|s| {
            let now = Instant::now();
            !s.revoked
                && s.entries.iter().flatten().any(|e| e.available())
                && s.attempts
                    .iter()
                    .filter(|a| now.duration_since(**a) < StdDuration::from_secs(300))
                    .count()
                    < 6
        })
    }
    pub fn revoke(&self) -> Result<(), DomainError> {
        let mut slots = self.lock()?;
        slots.revoked = true;
        slots.entries = [None, None];
        Ok(())
    }
    fn attempt(&self, kind: PairingKind) -> Result<LiveProof, DomainError> {
        let mut slots = self.lock()?;
        let now = Instant::now();
        while slots
            .attempts
            .front()
            .is_some_and(|start| now.duration_since(*start) >= StdDuration::from_secs(300))
        {
            slots.attempts.pop_front();
        }
        if slots.attempts.len() >= 6 {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "协助码尝试次数过多，请稍后再试。",
            ));
        }
        slots.attempts.push_back(now);
        slots.entries[kind.index()]
            .clone()
            .filter(|entry| entry.available())
            .map(|entry| LiveProof {
                kind,
                entry,
                started: now,
            })
            .ok_or_else(invalid)
    }
    fn completed(&self, proof: &LiveProof) -> Result<(), DomainError> {
        let mut state = self.lock()?;
        if let Some(at) = state.attempts.iter().position(|t| *t == proof.started) {
            state.attempts.remove(at);
        }
        Ok(())
    }
    fn current(&self, proof: &LiveProof) -> Result<(), DomainError> {
        let slots = self.lock()?;
        if !slots.revoked
            && proof.entry.live()
            && slots.entries[proof.kind.index()]
                .as_ref()
                .is_some_and(|e| Arc::ptr_eq(e, &proof.entry))
        {
            Ok(())
        } else {
            Err(invalid())
        }
    }
}
pub(super) struct LiveProof {
    started: Instant,
    kind: PairingKind,
    entry: Arc<Entry>,
}
impl LiveProof {
    pub(super) fn kind(&self) -> PairingKind {
        self.kind
    }
    pub(super) fn claim(&self, credentials: &PairingCredentials) -> Result<(), DomainError> {
        self.validate(credentials)?;
        if self.kind == PairingKind::Short && self.entry.consumed.swap(true, Ordering::AcqRel) {
            return Err(invalid());
        }
        Ok(())
    }
    pub(super) fn validate(&self, credentials: &PairingCredentials) -> Result<(), DomainError> {
        credentials.current(self)
    }
}
const MAGIC: &[u8; 4] = b"ALP1";
const MAX_FRAME: usize = 2048;
async fn send(
    t: &dyn Transport,
    n: &NoiseChannel,
    r: RouteId,
    kind: PairingKind,
    step: u8,
    body: &[u8],
) -> Result<(), DomainError> {
    let data = [MAGIC.as_slice(), &[step, kind.byte()], body].concat();
    t.send(wrap_envelope(r, &n.encrypt(&data)?)).await
}
async fn recv(
    t: &dyn Transport,
    n: &NoiseChannel,
    r: RouteId,
    step: u8,
) -> Result<(PairingKind, Vec<u8>), DomainError> {
    let env = recv_next(t).await?;
    if env.route_id != r || env.payload.len() > MAX_FRAME {
        return Err(invalid());
    }
    let data = n.decrypt(&decode_payload(&env)?)?;
    if data.len() < 7 || &data[..4] != MAGIC || data[4] != step {
        return Err(invalid());
    }
    Ok((PairingKind::from_byte(data[5])?, data[6..].to_vec()))
}
/// Public display metadata is exchanged only after both proofs; a public routing tag is not a right to read a device name.
#[allow(clippy::too_many_arguments)]
pub(super) async fn metadata(
    t: &dyn Transport,
    n: &NoiseChannel,
    r: RouteId,
    kind: PairingKind,
    controller: bool,
    local: DeviceId,
    peer: DeviceId,
    alias: &str,
    address: Option<u32>,
) -> Result<PairingPeerMetadata, DomainError> {
    let (outgoing, incoming) = if controller { (5, 6) } else { (6, 5) };
    let data = pairing_metadata::encode(local, alias, address)?;
    send(t, n, r, kind, outgoing, &data).await?;
    let (slot, metadata) = recv(t, n, r, incoming).await?;
    if slot != kind {
        return Err(invalid());
    }
    pairing_metadata::decode(&metadata, peer)
}

pub(super) async fn controller(
    t: &dyn Transport,
    n: &NoiseChannel,
    r: RouteId,
    controller: DeviceId,
    target: DeviceId,
    kind: PairingKind,
    code: Redacted<String>,
) -> Result<(), DomainError> {
    let context = channel_context(r, controller, target, kind.byte(), n.handshake_hash());
    let (state, request) = PendingController::start(code.expose().as_bytes())?;
    send(t, n, r, kind, 1, &request).await?;
    let (slot, response) = recv(t, n, r, 2).await?;
    if slot != kind {
        return Err(invalid());
    }
    let result = tokio::task::spawn_blocking(move || {
        state.finish(code.expose().as_bytes(), &response, &context)
    })
    .await
    .map_err(|_| worker_failed())?;
    let (confirm, msg) = match result {
        Ok(proof) => proof,
        Err(error) => {
            // End this particular exchange promptly even if the transport has no disconnect signal.
            let _ = send(t, n, r, kind, 0, &[0]).await;
            return Err(error);
        }
    };
    send(t, n, r, kind, 3, &msg).await?;
    let (slot, ack) = recv(t, n, r, 4).await?;
    if slot != kind {
        return Err(invalid());
    }
    confirm.verify(&ack)
}
pub(super) async fn owner(
    t: &dyn Transport,
    n: &NoiseChannel,
    r: RouteId,
    controller: DeviceId,
    target: DeviceId,
    credentials: &PairingCredentials,
) -> Result<LiveProof, DomainError> {
    if credentials.target != target {
        return Err(invalid());
    }
    let (kind, msg) = recv(t, n, r, 1).await?;
    let result = async {
        let proof = credentials.attempt(kind)?;
        let context = channel_context(r, controller, target, kind.byte(), n.handshake_hash());
        let (state, response) = proof.entry.record.respond(&msg, &context)?;
        send(t, n, r, kind, 2, &response).await?;
        let (slot, msg) = recv(t, n, r, 3).await?;
        if slot != kind {
            return Err(invalid());
        }
        let ack = state.finish(&msg, &context)?;
        credentials.current(&proof)?;
        credentials.completed(&proof)?;
        send(t, n, r, kind, 4, &ack).await?;
        Ok(proof)
    }
    .await;
    if result.is_err() {
        // A generic failure leaks neither slot state nor whether the supplied code was close.
        let _ = send(t, n, r, kind, 0, &[0]).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn disabled_expired_rotated_and_revoked_entries_cannot_finish() -> Result<(), DomainError>
    {
        let c = PairingCredentials::new(DeviceId::new());
        assert!(!c.can_retry());
        assert!(c
            .set(
                PairingKind::Short,
                "123456",
                Utc::now() - Duration::seconds(1)
            )
            .await
            .is_err());
        let expires = Utc::now() + Duration::minutes(2);
        c.set(PairingKind::Short, "123456", expires).await?;
        let p = c.attempt(PairingKind::Short)?;
        c.current(&p)?;
        c.set(PairingKind::Short, "654321", expires).await?;
        assert!(c.current(&p).is_err());
        c.disable(PairingKind::Short)?;
        assert!(c.attempt(PairingKind::Short).is_err());
        c.set(PairingKind::Long, "DB2-Long123", expires).await?;
        let p = c.attempt(PairingKind::Long)?;
        c.revoke()?;
        assert!(c.current(&p).is_err());
        assert!(!c.can_retry());
        assert!(c.set(PairingKind::Short, "123456", expires).await.is_err());
        Ok(())
    }
    #[tokio::test]
    async fn failed_attempts_share_target_budget_across_both_code_slots() -> Result<(), DomainError>
    {
        let c = PairingCredentials::new(DeviceId::new());
        c.set(
            PairingKind::Short,
            "123456",
            Utc::now() + Duration::minutes(1),
        )
        .await?;
        for _ in 0..6 {
            assert!(c.attempt(PairingKind::Long).is_err());
        }
        assert!(!c.can_retry());
        assert!(matches!(c.attempt(PairingKind::Short),Err(e) if e.code()==ErrorCode::RateLimited));
        Ok(())
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    async fn login(
        reg: &PairingCredentials,
        entered: &str,
    ) -> Result<(Result<(), DomainError>, Result<LiveProof, DomainError>), DomainError> {
        let initiator = DeviceIdentity::generate()?;
        let mut target = DeviceIdentity::generate()?;
        target.device_id = reg.target;
        let mut a = NoiseInitiator::new(&initiator)?;
        let mut b = NoiseResponder::new(&target)?;
        b.read_msg1(&a.write_msg1(b"")?)?;
        a.read_msg2(&b.write_msg2(b"")?)?;
        let (m3, an) = a.write_msg3_and_finish(b"")?;
        let (_, bn) = b.read_msg3_and_finish(&m3)?;
        assert_eq!(an.handshake_hash(), bn.handshake_hash());
        let r = RouteId::new();
        let (left, right) =
            agentlink_transport::InMemoryTransport::pair(8, Default::default(), Default::default());
        let (kind, pwd) = PairingKind::parse(entered)?;
        let both = async {
            tokio::join!(
                controller(&left, &an, r, initiator.device_id, reg.target, kind, pwd),
                owner(&right, &bn, r, initiator.device_id, reg.target, reg)
            )
        };
        tokio::time::timeout(StdDuration::from_secs(5), both)
            .await
            .map_err(|_| DomainError::new(ErrorCode::Timeout, "bounded fixture timed out"))
    }
    #[tokio::test]
    async fn wrong_code_does_not_consume_correct_code_and_no_session_grant_is_created(
    ) -> Result<(), DomainError> {
        let reg = PairingCredentials::new(DeviceId::new());
        reg.set(
            PairingKind::Short,
            "036972",
            Utc::now() + Duration::minutes(1),
        )
        .await?;
        let (c, h) = login(&reg, "036971").await?;
        assert!(c.is_err() && h.is_err() && reg.can_retry());
        let (c, h) = login(&reg, "036972").await?;
        c?;
        let proof = h?;
        proof.claim(&reg)?;
        proof.validate(&reg)?;
        assert!(!reg.can_retry());
        assert!(proof.claim(&reg).is_err());
        let (c, h) = login(&reg, "036972").await?;
        assert!(c.is_err() && h.is_err());
        Ok(())
    }
    #[tokio::test]
    async fn long_code_authenticates_fresh_channels_until_disabled() -> Result<(), DomainError> {
        let reg = PairingCredentials::new(DeviceId::new());
        reg.set(
            PairingKind::Long,
            "DB2-Test4242",
            Utc::now() + Duration::minutes(1),
        )
        .await?;
        for _ in 0..7 {
            let (c, h) = login(&reg, "DB2-Test4242").await?;
            c?;
            h?.claim(&reg)?;
        }
        reg.disable(PairingKind::Long)?;
        let (c, h) = login(&reg, "DB2-Test4242").await?;
        assert!(c.is_err() && h.is_err());
        Ok(())
    }
}
