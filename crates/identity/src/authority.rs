//! 一次性邀请原子核销、对端公钥固定（防身份替换）、会话授权与本地即时撤销、脱敏审计。

use crate::Clock;
use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, Redacted, SessionId, SessionState,
};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// 默认一次性邀请有效期：10 分钟（产品计划第 4.1 节）。
pub const DEFAULT_INVITE_TTL_SECONDS: i64 = 600;
/// 默认临时会话有效期：30 分钟。
pub const DEFAULT_SESSION_TTL_SECONDS: i64 = 1800;
/// 默认临时会话空闲超时：10 分钟。
pub const DEFAULT_IDLE_TIMEOUT_SECONDS: i64 = 600;
/// Each target-authorized connection is only as live as its last authenticated round trip.
pub const CONNECTED_LEASE_SECONDS: i64 = 150;

/// 脱敏审计事件（不含命令正文、文件正文、邀请码明文或私钥）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    pub event_id: Uuid,
    pub actor: String,
    pub action: String,
    pub decision: String,
    pub result: String,
    pub at: DateTime<Utc>,
}

/// A target-originated, redacted receipt; never a controller-side event.
/// Device name is the validated name bound to the authenticated session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncomingAction {
    Diagnostics,
    FileList,
    FileSend,
    FileReceive,
    TaskStart,
    TaskCancel,
    TerminalOpen,
    TerminalInput,
    TerminalClose,
    NetworkForward,
    BrowserRead,
    BrowserOperate,
    ComputerObserve,
    ComputerOperate,
    ProjectRead,
    ChangePrepare,
    ChangeApply,
    ChangeRestore,
    ChangeDiscard,
    ChangeValidate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncomingOutcome {
    Confirmed,
    Accepted,
    Dispatched,
    Cancelled,
    Rejected,
    Failed,
    Unconfirmed,
}

/// Bounded, owner-local display evidence. Never contains command text or contents.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IncomingDetail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_entries: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IncomingOperation {
    pub event_id: Uuid,
    /// Target-generated identity for this grant, independent of peer-chosen IDs.
    pub host_connection_id: SessionId,
    pub session_id: SessionId,
    pub request_id: agentlink_domain::RequestId,
    pub peer_device_id: DeviceId,
    pub peer_name: String,
    pub action: IncomingAction,
    pub outcome: IncomingOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<IncomingDetail>,
    pub at: DateTime<Utc>,
}

pub trait AuditSink: Send + Sync {
    fn record(&self, event: AuditEvent) -> Result<(), DomainError>;
    /// Optional owner-local product history. The independent security audit
    /// contract remains unchanged for CLI/headless sinks.
    fn record_incoming_operation(&self, _receipt: IncomingOperation) -> Result<(), DomainError> {
        Ok(())
    }
    fn record_request(
        &self,
        event: AuditEvent,
        _session: SessionId,
        _request: agentlink_domain::RequestId,
    ) -> Result<(), DomainError> {
        self.record(event)
    }
}

#[derive(Debug, Default)]
pub struct InMemoryAuditSink {
    events: Mutex<Vec<AuditEvent>>,
    incoming: Mutex<std::collections::VecDeque<IncomingOperation>>,
}

impl InMemoryAuditSink {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn incoming_snapshot(&self) -> Vec<IncomingOperation> {
        self.incoming
            .lock()
            .map(|rows| rows.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn snapshot(&self) -> Vec<AuditEvent> {
        self.events
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl AuditSink for InMemoryAuditSink {
    fn record_incoming_operation(&self, receipt: IncomingOperation) -> Result<(), DomainError> {
        let mut guard = self
            .incoming
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "history lock poisoned"))?;
        if guard.len() == 512 {
            guard.pop_front();
        }
        guard.push_back(receipt);
        Ok(())
    }
    fn record(&self, event: AuditEvent) -> Result<(), DomainError> {
        let mut guard = self
            .events
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "audit sink lock poisoned"))?;
        guard.push(event);
        Ok(())
    }
}

struct InviteRecord {
    salt: [u8; 16],
    code_hash: [u8; 32],
    expires_at: DateTime<Utc>,
    consumed_at: Option<DateTime<Utc>>,
}

/// 一次性邀请管理器：仅存储加盐 SHA-256 哈希，不存储短码明文；支持并发原子核销。
pub struct InviteManager {
    clock: Arc<dyn Clock>,
    invites: Mutex<HashMap<Uuid, InviteRecord>>,
}

impl InviteManager {
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            invites: Mutex::new(HashMap::new()),
        }
    }

    /// 创建一次性邀请，返回 `(invite_id, Redacted<code_string>, expires_at)`。
    pub fn create_invite(
        &self,
        ttl_seconds: Option<i64>,
    ) -> Result<(Uuid, Redacted<String>, DateTime<Utc>), DomainError> {
        let mut raw = [0u8; 6];
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        rand::rngs::OsRng.fill_bytes(&mut salt);

        let hex_code = hex::encode_upper(raw);
        let code = format!(
            "{}-{}-{}",
            &hex_code[0..4],
            &hex_code[4..8],
            &hex_code[8..12]
        );
        let code_hash = hash_invite(&salt, &code);
        let now = self.clock.now();
        let ttl = ttl_seconds.unwrap_or(DEFAULT_INVITE_TTL_SECONDS).max(1);
        let expires_at = now + Duration::seconds(ttl);
        let invite_id = Uuid::new_v4();

        let mut guard = self.invites.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "invite manager lock poisoned")
        })?;
        guard.insert(
            invite_id,
            InviteRecord {
                salt,
                code_hash,
                expires_at,
                consumed_at: None,
            },
        );
        Ok((invite_id, Redacted::new(code), expires_at))
    }

    /// 原子核销邀请码：过期、错误或重复核销均返回 `InviteInvalid`。
    pub fn consume_invite(&self, code: &str) -> Result<Uuid, DomainError> {
        let normalized = code.trim().to_ascii_uppercase();
        let now = self.clock.now();
        let mut guard = self.invites.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "invite manager lock poisoned")
        })?;

        for (id, record) in guard.iter_mut() {
            let expected = hash_invite(&record.salt, &normalized);
            if constant_time_eq(&expected, &record.code_hash) {
                if record.consumed_at.is_some() {
                    return Err(DomainError::new(
                        ErrorCode::InviteInvalid,
                        "invite has already been consumed",
                    ));
                }
                if now >= record.expires_at {
                    return Err(DomainError::new(
                        ErrorCode::InviteInvalid,
                        "invite has expired",
                    ));
                }
                record.consumed_at = Some(now);
                return Ok(*id);
            }
        }
        Err(DomainError::new(
            ErrorCode::InviteInvalid,
            "invite code is invalid",
        ))
    }
}

fn hash_invite(salt: &[u8; 16], code: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(code.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 已核验对端公钥注册表：检测设备身份变化并拒绝静默信任。
#[derive(Debug, Default)]
pub struct PeerRegistry {
    pinned: Mutex<HashMap<DeviceId, [u8; 32]>>,
}

impl PeerRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录经人工核对指纹后的对端静态公钥。
    pub fn pin_verified_peer(
        &self,
        device_id: DeviceId,
        public_key: [u8; 32],
    ) -> Result<(), DomainError> {
        let mut guard = self.pinned.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "peer registry lock poisoned")
        })?;
        if guard
            .get(&device_id)
            .is_some_and(|existing| !constant_time_eq(existing, &public_key))
        {
            return Err(DomainError::new(
                ErrorCode::IdentityChanged,
                "peer identity changed during concurrent verification",
            ));
        }
        guard.insert(device_id, public_key);
        Ok(())
    }

    /// Explicit removal of a local pin; callers must first stop the matching
    /// live sessions, and a future connection still needs fresh approval.
    pub fn forget_verified_peer(&self, device_id: DeviceId) -> Result<(), DomainError> {
        self.pinned
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "peer registry lock poisoned"))?
            .remove(&device_id);
        Ok(())
    }

    /// 核验对端静态公钥：若已存在记录且公钥不同，返回 `IdentityChanged`。
    pub fn verify_peer_key(
        &self,
        device_id: DeviceId,
        presented_public_key: &[u8; 32],
    ) -> Result<bool, DomainError> {
        let guard = self.pinned.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "peer registry lock poisoned")
        })?;
        match guard.get(&device_id) {
            Some(expected) if constant_time_eq(expected, presented_public_key) => Ok(true),
            Some(_) => Err(DomainError::new(
                ErrorCode::IdentityChanged,
                "peer static identity key changed; out-of-band re-verification required",
            )),
            None => Ok(false),
        }
    }
}

/// 单次已批准会话的授权快照。
#[derive(Debug, Clone)]
pub struct SessionGrant {
    pub session_id: SessionId,
    pub peer_device_id: DeviceId,
    pub peer_public_key: [u8; 32],
    pub capabilities: BTreeSet<Capability>,
    pub state: SessionState,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    pub idle_timeout_seconds: i64,
    connection_bound: bool,
}

/// 本地会话权限裁决器：实现身份、能力、有效期、空闲超时与本地撤销校验。
pub struct LocalSessionAuthority {
    clock: Arc<dyn Clock>,
    audit: Arc<dyn AuditSink>,
    sessions: Mutex<HashMap<SessionId, SessionGrant>>,
}

impl LocalSessionAuthority {
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, audit: Arc<dyn AuditSink>) -> Self {
        Self {
            clock,
            audit,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn approve_session(
        &self,
        session_id: SessionId,
        peer_device_id: DeviceId,
        peer_public_key: [u8; 32],
        capabilities: BTreeSet<Capability>,
        ttl_seconds: Option<i64>,
    ) -> Result<SessionGrant, DomainError> {
        self.create_grant(
            session_id,
            peer_device_id,
            peer_public_key,
            capabilities,
            ttl_seconds,
            false,
        )
    }
    /// Owner explicitly chose a connection-bound lifetime for this new channel.
    pub fn approve_connected_session(
        &self,
        session_id: SessionId,
        peer_device_id: DeviceId,
        peer_public_key: [u8; 32],
        capabilities: BTreeSet<Capability>,
    ) -> Result<SessionGrant, DomainError> {
        self.create_grant(
            session_id,
            peer_device_id,
            peer_public_key,
            capabilities,
            Some(CONNECTED_LEASE_SECONDS),
            true,
        )
    }
    fn create_grant(
        &self,
        session_id: SessionId,
        peer_device_id: DeviceId,
        peer_public_key: [u8; 32],
        capabilities: BTreeSet<Capability>,
        ttl_seconds: Option<i64>,
        connection_bound: bool,
    ) -> Result<SessionGrant, DomainError> {
        let now = self.clock.now();
        let ttl = ttl_seconds
            .unwrap_or(DEFAULT_SESSION_TTL_SECONDS)
            .clamp(1, DEFAULT_SESSION_TTL_SECONDS);
        let grant = SessionGrant {
            session_id,
            peer_device_id,
            peer_public_key,
            capabilities,
            state: SessionState::Active,
            created_at: now,
            expires_at: now + Duration::seconds(ttl),
            last_activity_at: now,
            idle_timeout_seconds: DEFAULT_IDLE_TIMEOUT_SECONDS,
            connection_bound,
        };
        let mut guard = self.sessions.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "session authority lock poisoned")
        })?;
        if guard.contains_key(&session_id) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "session decision already exists",
            ));
        }
        guard.insert(session_id, grant.clone());
        drop(guard);

        let _ = self.audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: peer_device_id.to_string(),
            action: "session.approve".to_owned(),
            decision: "approved".to_owned(),
            result: if connection_bound {
                "until_disconnect"
            } else {
                "fixed"
            }
            .to_owned(),
            at: now,
        });
        Ok(grant)
    }

    /// Caller must have just verified the current target-issued, one-use challenge
    /// on the same ordered authenticated channel. Normal RPCs cannot extend a lease.
    pub fn confirm_connected_peer(
        &self,
        session: SessionId,
        peer: DeviceId,
        key: [u8; 32],
    ) -> Result<DateTime<Utc>, DomainError> {
        let mut records = self
            .sessions
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "authority lock poisoned"))?;
        let grant = records
            .get_mut(&session)
            .ok_or_else(|| DomainError::new(ErrorCode::Unauthenticated, "unknown session"))?;
        if !grant.connection_bound
            || grant.state != SessionState::Active
            || grant.peer_device_id != peer
            || grant.peer_public_key != key
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "no matching live connection grant",
            ));
        }
        let now = self.clock.now();
        if now >= grant.expires_at {
            grant.state = SessionState::Expired;
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "connection proof expired",
            ));
        }
        grant.expires_at = now + Duration::seconds(CONNECTED_LEASE_SECONDS);
        Ok(grant.expires_at)
    }

    /// 每次执行请求前调用：校验撤销、到期、空闲超时、对端身份与能力。
    pub fn authorize(
        &self,
        session_id: SessionId,
        peer_device_id: DeviceId,
        required: Capability,
    ) -> Result<(), DomainError> {
        let now = self.clock.now();
        let mut guard = self.sessions.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "session authority lock poisoned")
        })?;
        let Some(grant) = guard.get_mut(&session_id) else {
            return Err(DomainError::new(
                ErrorCode::Unauthenticated,
                "unknown session",
            ));
        };

        if grant.state == SessionState::Revoked {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session has been revoked",
            ));
        }
        if grant.state == SessionState::Paused {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "session is paused",
            ));
        }
        if grant.peer_device_id != peer_device_id {
            return Err(DomainError::new(
                ErrorCode::Unauthenticated,
                "session peer mismatch",
            ));
        }
        if grant.state == SessionState::Expired
            || now >= grant.expires_at
            || (!grant.connection_bound
                && now >= grant.last_activity_at + Duration::seconds(grant.idle_timeout_seconds))
        {
            grant.state = SessionState::Expired;
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "session has expired",
            ));
        }
        if !grant.capabilities.contains(&required) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "requested capability is not granted for this session",
            ));
        }
        grant.last_activity_at = now;
        Ok(())
    }

    /// Verify only that the same authenticated peer may ASK for a target-local
    /// exact-scope network review. This is not a capability grant, cannot
    /// renew a session, and cannot authorize a network effect by itself.
    pub fn verify_live_peer_for_network_review(
        &self,
        session: SessionId,
        peer: DeviceId,
        key: [u8; 32],
    ) -> Result<(), DomainError> {
        let now = self.clock.now();
        let guard = self.sessions.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "session authority lock poisoned")
        })?;
        let grant = guard
            .get(&session)
            .ok_or_else(|| DomainError::new(ErrorCode::Unauthenticated, "unknown session"))?;
        if grant.peer_device_id != peer || !constant_time_eq(&grant.peer_public_key, &key) {
            return Err(DomainError::new(
                ErrorCode::Unauthenticated,
                "session peer mismatch",
            ));
        }
        if grant.state == SessionState::Revoked {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session has been revoked",
            ));
        }
        if grant.state == SessionState::Expired
            || now >= grant.expires_at
            || (!grant.connection_bound
                && now >= grant.last_activity_at + Duration::seconds(grant.idle_timeout_seconds))
        {
            return Err(DomainError::new(
                ErrorCode::SessionExpired,
                "session has expired",
            ));
        }
        if grant.state != SessionState::Active {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "session is not active",
            ));
        }
        Ok(())
    }

    pub fn session_deadline(&self, session_id: SessionId) -> Result<DateTime<Utc>, DomainError> {
        let guard = self.sessions.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "session authority lock poisoned")
        })?;
        let grant = guard
            .get(&session_id)
            .ok_or_else(|| DomainError::new(ErrorCode::Unauthenticated, "unknown session"))?;
        if matches!(grant.state, SessionState::Revoked | SessionState::Expired) {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "session no longer active",
            ));
        }
        if grant.connection_bound {
            return Ok(grant.expires_at);
        }
        Ok(grant
            .expires_at
            .min(grant.last_activity_at + Duration::seconds(grant.idle_timeout_seconds)))
    }

    /// 本地立即撤销指定会话（断网可用，撤销优先于重连）。
    pub fn revoke_session(&self, session_id: SessionId, reason: &str) -> Result<(), DomainError> {
        let now = self.clock.now();
        let mut guard = self.sessions.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "session authority lock poisoned")
        })?;
        if let Some(grant) = guard.get_mut(&session_id) {
            grant.state = SessionState::Revoked;
        }
        drop(guard);

        let _ = self.audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "session.revoke".to_owned(),
            decision: "revoked".to_owned(),
            result: reason.to_owned(),
            at: now,
        });
        Ok(())
    }

    /// 本地立即撤销所有活跃会话（例如关闭临时客户端时）。
    pub fn revoke_all(&self) -> Result<(), DomainError> {
        let now = self.clock.now();
        let mut guard = self.sessions.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "session authority lock poisoned")
        })?;
        for grant in guard.values_mut() {
            grant.state = SessionState::Revoked;
        }
        drop(guard);

        let _ = self.audit.record(AuditEvent {
            event_id: Uuid::new_v4(),
            actor: "local-owner".to_owned(),
            action: "session.revoke_all".to_owned(),
            decision: "revoked".to_owned(),
            result: "ok".to_owned(),
            at: now,
        });
        Ok(())
    }
}
