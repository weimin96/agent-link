//! AgentLink 身份、加密 SQLite 凭据存储、Noise XX 端到端加密通道、一次性邀请与本地撤销。

pub mod authority;
pub mod credentials;
pub mod local_paths;
pub mod noise;
pub mod pairing;
mod sqlite_vault;
#[cfg(windows)]
mod windows_acl;

use agentlink_domain::{DeviceId, DomainError, ErrorCode, Redacted};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::sync::Mutex;

pub use authority::{
    AuditEvent, AuditSink, InMemoryAuditSink, IncomingAction, IncomingDetail, IncomingOperation,
    IncomingOutcome, InviteManager, LocalSessionAuthority, PeerRegistry, SessionGrant,
};
pub use credentials::{CredentialStore, MemoryCredentialStore, SqliteCredentialStore};
pub use noise::{NoiseChannel, NoiseInitiator, NoiseResponder, NOISE_PARAMS};

/// 设备长期身份：X25519 静态密钥对与设备 ID。
/// 私钥以 `Redacted` 包装，Debug 输出不泄露任何密钥材料。
#[derive(Debug, Clone)]
pub struct DeviceIdentity {
    pub device_id: DeviceId,
    pub public_key: [u8; 32],
    private_key: Redacted<[u8; 32]>,
}

impl DeviceIdentity {
    /// 生成新的 X25519 设备静态身份（使用 snow 内置 CSPRNG 生成器）。
    pub fn generate() -> Result<Self, DomainError> {
        let params: snow::params::NoiseParams = NOISE_PARAMS
            .parse()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "invalid Noise parameters"))?;
        let builder = snow::Builder::new(params);
        let keypair = builder.generate_keypair().map_err(|_| {
            DomainError::new(
                ErrorCode::InternalError,
                "failed to generate X25519 keypair",
            )
        })?;
        let public_key: [u8; 32] = keypair.public.as_slice().try_into().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "unexpected public key length")
        })?;
        let private_key: [u8; 32] = keypair.private.as_slice().try_into().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "unexpected private key length")
        })?;
        Ok(Self {
            device_id: DeviceId::new(),
            public_key,
            private_key: Redacted::new(private_key),
        })
    }

    pub fn from_parts(device_id: DeviceId, public_key: [u8; 32], private_key: [u8; 32]) -> Self {
        Self {
            device_id,
            public_key,
            private_key: Redacted::new(private_key),
        }
    }

    #[must_use]
    pub const fn private_key_bytes(&self) -> &[u8; 32] {
        self.private_key.expose()
    }

    /// 计算用于双端人工核对的可读设备指纹（XXXX-XXXX-XXXX-XXXX）。
    #[must_use]
    pub fn fingerprint(&self) -> String {
        public_key_fingerprint(&self.public_key)
    }
}

/// 根据 32 字节 X25519 公钥生成 16 位十六进制分段核验指纹。
#[must_use]
pub fn public_key_fingerprint(public_key: &[u8; 32]) -> String {
    let digest = Sha256::digest(public_key);
    let hex_str = hex::encode_upper(&digest[..8]);
    format!(
        "{}-{}-{}-{}",
        &hex_str[0..4],
        &hex_str[4..8],
        &hex_str[8..12],
        &hex_str[12..16]
    )
}

/// 时钟抽象，支持在测试中注入假时钟验证超时与过期，避免固定 sleep。
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// 可手动推进的确定性测试时钟。
#[derive(Debug)]
pub struct FakeClock {
    current: Mutex<DateTime<Utc>>,
}

impl FakeClock {
    #[must_use]
    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            current: Mutex::new(start),
        }
    }

    pub fn advance(&self, delta: chrono::Duration) {
        if let Ok(mut guard) = self.current.lock() {
            *guard += delta;
        }
    }
}

impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        self.current
            .lock()
            .map(|guard| *guard)
            .unwrap_or_else(|poisoned| *poisoned.into_inner())
    }
}

pub use credentials::{CLI_VAULT_SERVICE_ID, DESKTOP_VAULT_SERVICE_ID};
