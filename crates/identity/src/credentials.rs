//! 本机自动解锁的加密 SQLite 凭据库；测试使用隔离内存存储。

use crate::DeviceIdentity;
use agentlink_domain::{DeviceId, DomainError, ErrorCode};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

use zeroize::{Zeroize, Zeroizing};

#[derive(Serialize, Deserialize)]
struct StoredIdentityRecord {
    device_id: DeviceId,
    public_key_b64: String,
    private_key_b64: String,
}

impl Drop for StoredIdentityRecord {
    fn drop(&mut self) {
        self.private_key_b64.zeroize();
    }
}

impl StoredIdentityRecord {
    fn from_identity(id: &DeviceIdentity) -> Self {
        Self {
            device_id: id.device_id,
            public_key_b64: base64::engine::general_purpose::STANDARD.encode(id.public_key),
            private_key_b64: base64::engine::general_purpose::STANDARD
                .encode(id.private_key_bytes()),
        }
    }

    fn into_identity(self) -> Result<DeviceIdentity, DomainError> {
        let pub_vec = base64::engine::general_purpose::STANDARD
            .decode(&self.public_key_b64)
            .map_err(|_| {
                DomainError::new(ErrorCode::Unauthenticated, "corrupted stored public key")
            })?;
        let priv_vec = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(&self.private_key_b64)
                .map_err(|_| {
                    DomainError::new(ErrorCode::Unauthenticated, "corrupted stored private key")
                })?,
        );
        let pub_arr: [u8; 32] = pub_vec.as_slice().try_into().map_err(|_| {
            DomainError::new(ErrorCode::Unauthenticated, "invalid stored public key size")
        })?;
        let priv_arr: [u8; 32] = priv_vec.as_slice().try_into().map_err(|_| {
            DomainError::new(
                ErrorCode::Unauthenticated,
                "invalid stored private key size",
            )
        })?;
        Ok(DeviceIdentity::from_parts(
            self.device_id,
            pub_arr,
            priv_arr,
        ))
    }
}

/// 凭据存储端口 trait。
pub trait CredentialStore: Send + Sync {
    fn load_identity(&self, profile: &str) -> Result<Option<DeviceIdentity>, DomainError>;
    fn save_identity(&self, profile: &str, identity: &DeviceIdentity) -> Result<(), DomainError>;
    fn delete_identity(&self, profile: &str) -> Result<(), DomainError>;

    /// 加载或首次生成并持久化设备身份。
    fn load_or_create(&self, profile: &str) -> Result<DeviceIdentity, DomainError> {
        if let Some(existing) = self.load_identity(profile)? {
            return Ok(existing);
        }
        let fresh = DeviceIdentity::generate()?;
        self.save_identity(profile, &fresh)?;
        Ok(fresh)
    }
}

// These service identifiers are persisted as keyed record indexes in existing
// encrypted vaults. Do not rename them when changing the product's branding.
pub const CLI_VAULT_SERVICE_ID: &str = "devbridge-cli";
pub const DESKTOP_VAULT_SERVICE_ID: &str = "devbridge-desktop";

/// 所有平台共用加密 SQLite；无系统钥匙串、无明文或旧库回退。
#[derive(Debug, Clone)]
pub struct SqliteCredentialStore {
    service_name: String,
}
impl SqliteCredentialStore {
    #[must_use]
    pub fn new(service_name: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
        }
    }
    pub fn load_secret(
        &self,
        account: &str,
    ) -> Result<Option<agentlink_domain::Redacted<String>>, DomainError> {
        Ok(crate::sqlite_vault::default_vault()?
            .read(&self.service_name, account, "secret")?
            .map(|v| agentlink_domain::Redacted::new(v.to_string())))
    }
    pub fn save_secret(&self, account: &str, value: &str) -> Result<(), DomainError> {
        crate::sqlite_vault::default_vault()?.write(&self.service_name, account, "secret", value)
    }
    pub fn forget_secret(&self, account: &str) -> Result<(), DomainError> {
        crate::sqlite_vault::default_vault()?.delete(&self.service_name, account, "secret")
    }
    pub fn account_for_rendezvous(
        device: DeviceId,
        relay: &str,
        peer: Option<(DeviceId, &str)>,
    ) -> String {
        use sha2::{Digest, Sha256};
        let relay = hex::encode(Sha256::digest(relay.trim_end_matches('/').as_bytes()));
        match peer {
            None => format!("host/{device}/{relay}"),
            Some((id, pin)) => format!("peer/{device}/{relay}/{id}/{pin}"),
        }
    }
    pub fn generate_publisher() -> Result<agentlink_domain::Redacted<String>, DomainError> {
        use rand::RngCore;
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "系统随机数不可用"))?;
        Ok(agentlink_domain::Redacted::new(hex::encode(bytes)))
    }
}
fn decode_stored_identity(raw: &str) -> Result<DeviceIdentity, DomainError> {
    let record: StoredIdentityRecord = serde_json::from_str(raw).map_err(|_| {
        DomainError::new(
            ErrorCode::Unauthenticated,
            "invalid encrypted identity record",
        )
    })?;
    record.into_identity()
}
fn encode_stored_identity(identity: &DeviceIdentity) -> Result<Zeroizing<String>, DomainError> {
    serde_json::to_string(&StoredIdentityRecord::from_identity(identity))
        .map(Zeroizing::new)
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed to encode identity record"))
}
impl CredentialStore for SqliteCredentialStore {
    fn load_identity(&self, profile: &str) -> Result<Option<DeviceIdentity>, DomainError> {
        crate::sqlite_vault::default_vault()?
            .read(&self.service_name, profile, "identity")?
            .map(|raw| decode_stored_identity(&raw))
            .transpose()
    }
    fn save_identity(&self, profile: &str, identity: &DeviceIdentity) -> Result<(), DomainError> {
        let raw = encode_stored_identity(identity)?;
        crate::sqlite_vault::default_vault()?.write(&self.service_name, profile, "identity", &raw)
    }
    fn load_or_create(&self, profile: &str) -> Result<DeviceIdentity, DomainError> {
        let raw = crate::sqlite_vault::default_vault()?.read_or_create(
            &self.service_name,
            profile,
            "identity",
            || encode_stored_identity(&DeviceIdentity::generate()?),
        )?;
        decode_stored_identity(&raw)
    }
    fn delete_identity(&self, profile: &str) -> Result<(), DomainError> {
        crate::sqlite_vault::default_vault()?.delete(&self.service_name, profile, "identity")
    }
}

/// 隔离内存凭据存储，用于单元测试与本地回环集成测试。
#[derive(Default)]
pub struct MemoryCredentialStore {
    records: Mutex<HashMap<String, Zeroizing<String>>>,
    unavailable: bool,
}

// Neither profiles nor serialized identities belong in diagnostics, even for test storage.
impl std::fmt::Debug for MemoryCredentialStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryCredentialStore")
            .finish_non_exhaustive()
    }
}

impl MemoryCredentialStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 模拟系统凭据库不可用（验证必须失败而非降级明文）。
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            records: Mutex::new(HashMap::new()),
            unavailable: true,
        }
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn load_identity(&self, profile: &str) -> Result<Option<DeviceIdentity>, DomainError> {
        if self.unavailable {
            return Err(DomainError::new(
                ErrorCode::Unauthenticated,
                "credential store unavailable",
            ));
        }
        let guard = self.records.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "credential store lock poisoned")
        })?;
        match guard.get(profile) {
            Some(raw) => {
                let record: StoredIdentityRecord = serde_json::from_str(raw).map_err(|_| {
                    DomainError::new(ErrorCode::Unauthenticated, "corrupted memory identity")
                })?;
                Ok(Some(record.into_identity()?))
            }
            None => Ok(None),
        }
    }

    fn save_identity(&self, profile: &str, identity: &DeviceIdentity) -> Result<(), DomainError> {
        if self.unavailable {
            return Err(DomainError::new(
                ErrorCode::Unauthenticated,
                "credential store unavailable",
            ));
        }
        let raw = encode_stored_identity(identity)?;
        let mut guard = self.records.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "credential store lock poisoned")
        })?;
        guard.insert(profile.to_owned(), raw);
        Ok(())
    }

    fn delete_identity(&self, profile: &str) -> Result<(), DomainError> {
        if self.unavailable {
            return Err(DomainError::new(
                ErrorCode::Unauthenticated,
                "credential store unavailable",
            ));
        }
        let mut guard = self.records.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "credential store lock poisoned")
        })?;
        guard.remove(profile);
        Ok(())
    }
}
