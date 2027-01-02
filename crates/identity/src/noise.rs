//! Noise_XX_25519_ChaChaPoly_BLAKE2s 认证端到端加密通道封装。
//! 双方通过 3 步 XX 握手相互交换并验证静态 X25519 公钥，建立前向安全 AEAD 通道。

use crate::{public_key_fingerprint, DeviceIdentity};
use agentlink_domain::{DomainError, ErrorCode};
use sha2::{Digest, Sha256};
use std::sync::Mutex;

/// 经维护的标准 Noise 套件参数（见 ADR-0003）。
pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const MAX_NOISE_MSG: usize = 65535;

/// 发起方（主控端）握手状态机。
pub struct NoiseInitiator {
    state: snow::HandshakeState,
}

impl NoiseInitiator {
    pub fn new(local_identity: &DeviceIdentity) -> Result<Self, DomainError> {
        let params: snow::params::NoiseParams = NOISE_PARAMS
            .parse()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "invalid Noise parameters"))?;
        let state = snow::Builder::new(params)
            .local_private_key(local_identity.private_key_bytes())
            .build_initiator()
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "failed to build Noise initiator")
            })?;
        Ok(Self { state })
    }

    /// 第 1 步：`-> e`
    pub fn write_msg1(&mut self, payload: &[u8]) -> Result<Vec<u8>, DomainError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let len = self
            .state
            .write_message(payload, &mut buf)
            .map_err(|_| DomainError::new(ErrorCode::Unauthenticated, "Noise msg1 write failed"))?;
        buf.truncate(len);
        Ok(buf)
    }

    /// 第 2 步：`<- e, ee, s, es`
    pub fn read_msg2(&mut self, msg: &[u8]) -> Result<Vec<u8>, DomainError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let len = self.state.read_message(msg, &mut buf).map_err(|_| {
            DomainError::new(ErrorCode::Unauthenticated, "Noise msg2 verification failed")
        })?;
        buf.truncate(len);
        Ok(buf)
    }

    /// 第 3 步：`-> s, se`，完成后转为传输态 `NoiseChannel`。
    pub fn write_msg3_and_finish(
        mut self,
        payload: &[u8],
    ) -> Result<(Vec<u8>, NoiseChannel), DomainError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let len = self
            .state
            .write_message(payload, &mut buf)
            .map_err(|_| DomainError::new(ErrorCode::Unauthenticated, "Noise msg3 write failed"))?;
        buf.truncate(len);
        let channel = into_channel(self.state)?;
        Ok((buf, channel))
    }
}

/// 响应方（目标端）握手状态机。
pub struct NoiseResponder {
    state: snow::HandshakeState,
}

impl NoiseResponder {
    pub fn new(local_identity: &DeviceIdentity) -> Result<Self, DomainError> {
        let params: snow::params::NoiseParams = NOISE_PARAMS
            .parse()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "invalid Noise parameters"))?;
        let state = snow::Builder::new(params)
            .local_private_key(local_identity.private_key_bytes())
            .build_responder()
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "failed to build Noise responder")
            })?;
        Ok(Self { state })
    }

    /// 第 1 步：`<- e`
    pub fn read_msg1(&mut self, msg: &[u8]) -> Result<Vec<u8>, DomainError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let len = self
            .state
            .read_message(msg, &mut buf)
            .map_err(|_| DomainError::new(ErrorCode::Unauthenticated, "Noise msg1 read failed"))?;
        buf.truncate(len);
        Ok(buf)
    }

    /// 第 2 步：`-> e, ee, s, es`
    pub fn write_msg2(&mut self, payload: &[u8]) -> Result<Vec<u8>, DomainError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let len = self
            .state
            .write_message(payload, &mut buf)
            .map_err(|_| DomainError::new(ErrorCode::Unauthenticated, "Noise msg2 write failed"))?;
        buf.truncate(len);
        Ok(buf)
    }

    /// 第 3 步：`<- s, se`，完成后转为传输态 `NoiseChannel`。
    pub fn read_msg3_and_finish(
        mut self,
        msg: &[u8],
    ) -> Result<(Vec<u8>, NoiseChannel), DomainError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let len = self.state.read_message(msg, &mut buf).map_err(|_| {
            DomainError::new(ErrorCode::Unauthenticated, "Noise msg3 verification failed")
        })?;
        buf.truncate(len);
        let channel = into_channel(self.state)?;
        Ok((buf, channel))
    }
}

fn into_channel(state: snow::HandshakeState) -> Result<NoiseChannel, DomainError> {
    let remote_slice = state.get_remote_static().ok_or_else(|| {
        DomainError::new(
            ErrorCode::Unauthenticated,
            "missing remote static public key after handshake",
        )
    })?;
    let remote_static: [u8; 32] = remote_slice.try_into().map_err(|_| {
        DomainError::new(ErrorCode::Unauthenticated, "invalid remote static key size")
    })?;
    // Do not derive this value from static IDs or the invitation lookup code.
    // Noise binds the complete transcript (including fresh ephemeral keys)
    // before entering transport mode. This is a local display value, never
    // sent to or accepted from the remote peer as an authorization token.
    let mut digest = Sha256::new();
    // Stable verification transcript domain shared by existing clients.
    digest.update(b"DevBridge/Noise-XX/pairing-verification/v1\0");
    digest.update(state.get_handshake_hash());
    let digest = digest.finalize();
    let mut verification = [0u8; 8];
    verification.copy_from_slice(&digest[..8]);
    let transcript = state.get_handshake_hash().try_into().map_err(|_| {
        DomainError::new(
            ErrorCode::InternalError,
            "unexpected Noise handshake hash size",
        )
    })?;
    let transport = state.into_transport_mode().map_err(|_| {
        DomainError::new(
            ErrorCode::Unauthenticated,
            "failed to enter Noise transport mode",
        )
    })?;
    Ok(NoiseChannel {
        transport: Mutex::new(transport),
        remote_static,
        transcript,
        verification,
    })
}

/// 已完成握手的端到端 AEAD 加密通道。
pub struct NoiseChannel {
    transport: Mutex<snow::TransportState>,
    remote_static: [u8; 32],
    transcript: [u8; 32],
    verification: [u8; 8],
}

impl NoiseChannel {
    /// Full Noise channel binding, distinct from the abbreviated human-readable code.
    pub const fn handshake_hash(&self) -> &[u8; 32] {
        &self.transcript
    }

    #[must_use]
    pub const fn remote_public_key(&self) -> [u8; 32] {
        self.remote_static
    }

    #[must_use]
    pub fn remote_fingerprint(&self) -> String {
        public_key_fingerprint(&self.remote_static)
    }

    /// Local human-comparison code, 64 transcript-derived bits in 13 Crockford
    /// Base32 characters (leading symbol uses four bits), grouped for reading.
    #[must_use]
    pub fn verification_code(&self) -> String {
        const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
        let value = u64::from_be_bytes(self.verification);
        let mut text = String::with_capacity(15);
        for index in 0..13 {
            if index == 4 || index == 8 {
                text.push('-');
            }
            let shift = (12 - index) * 5;
            text.push(char::from(ALPHABET[((value >> shift) & 31) as usize]));
        }
        text
    }

    /// 加密明文（单帧上限 65535 - 16 字节，覆盖 64 KiB 控制消息）。
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, DomainError> {
        if plaintext.len() > MAX_NOISE_MSG - 32 {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "plaintext exceeds Noise frame limit",
            ));
        }
        let mut out = vec![0u8; plaintext.len() + 32];
        let mut guard = self.transport.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "Noise transport lock poisoned")
        })?;
        let len = guard
            .write_message(plaintext, &mut out)
            .map_err(|_| DomainError::new(ErrorCode::Unauthenticated, "Noise encryption failed"))?;
        out.truncate(len);
        Ok(out)
    }

    /// 解密并校验 AEAD 认证标签；密文被篡改或重放时立即拒绝。
    pub fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, DomainError> {
        if ciphertext.len() > MAX_NOISE_MSG {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "ciphertext exceeds Noise frame limit",
            ));
        }
        let mut out = vec![0u8; ciphertext.len()];
        let mut guard = self.transport.lock().map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "Noise transport lock poisoned")
        })?;
        let len = guard.read_message(ciphertext, &mut out).map_err(|_| {
            DomainError::new(
                ErrorCode::Unauthenticated,
                "Noise decryption or authentication failed",
            )
        })?;
        out.truncate(len);
        Ok(out)
    }
}
