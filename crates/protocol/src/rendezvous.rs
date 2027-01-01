//! Remembered codes locate a fresh invitation. They never grant a session.
//! A reader cannot replace the target's route: publishing requires another
//! random capability, held by the target and presented only to its relay.
use agentlink_domain::{DeviceId, DomainError, Redacted};
use sha2::{Digest, Sha256};
pub const PREFIX: &str = "r1:";
pub fn reader_code(device: DeviceId, publisher: &str) -> Result<Redacted<String>, DomainError> {
    let mut bytes = [0u8; 32];
    hex::decode_to_slice(publisher, &mut bytes)
        .map_err(|_| DomainError::invalid_argument("invalid rendezvous publisher"))?;
    let mut hash = Sha256::new();
    // Stable v1 rendezvous derivation shared with published peers.
    hash.update(b"devbridge/remembered-reader/v1\0");
    hash.update(device.to_string().as_bytes());
    hash.update(bytes);
    let text = hex::encode_upper(&hash.finalize()[..16]);
    Ok(Redacted::new(format!("DB1-{text}")))
}
/// Saved/received custom codes up to 48 characters remain readable for compatibility.
pub fn normalize(code: &str) -> Option<String> {
    let text = code.trim();
    if let Some(body) = text.strip_prefix("DB2-") {
        return ((6..=48).contains(&body.len())
            && body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && body.bytes().any(|b| b.is_ascii_alphabetic())
            && body.bytes().any(|b| b.is_ascii_digit()))
        .then(|| text.to_owned());
    }
    if text.len() != 36 || !text.is_ascii() {
        return None;
    }
    let text = text.to_ascii_uppercase();
    (text.starts_with("DB1-") && text[4..].bytes().all(|c| c.is_ascii_hexdigit())).then_some(text)
}
/// New custom codes must use the updated 6–32 range. Legacy longer
/// stored readers still work, but cannot be newly configured or truncated.
pub fn normalize_new_custom(code: &str) -> Option<String> {
    normalize(code).filter(|c| c.starts_with("DB2-") && c.len() <= 36)
}
pub fn lookup(code: &str) -> Option<String> {
    normalize(code).map(|c| {
        let prefix = if c.starts_with("DB2-") { "r2:" } else { PREFIX };
        format!("{prefix}{}", hex::encode(Sha256::digest(c.as_bytes())))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn custom_code_creation_and_legacy_reading() {
        for value in ["DB2-A1_bcD", "DB2-A1234567890123456789012345678901"] {
            assert_eq!(normalize_new_custom(value).as_deref(), Some(value));
        }
        assert!(normalize_new_custom("DB2-A1234").is_none());
        assert!(normalize_new_custom("DB2-ABCDEF").is_none());
        let legacy = format!("DB2-A{}", "1".repeat(32));
        assert!(normalize_new_custom(&legacy).is_none());
        assert_eq!(normalize(&legacy).as_deref(), Some(legacy.as_str()));
        assert_ne!(lookup("DB2-Abc123"), lookup("DB2-abc123"));
    }
}
