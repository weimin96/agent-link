//! Optional, explicitly negotiated Noise XX handshake display metadata.
//! Relay feature/address observations never authenticate identity or grant access.
use agentlink_domain::{device_name, DeviceId, DomainError, ErrorCode};
use serde::{Deserialize, Serialize};

// Stable v1 marker used by already released clients.
const MARKER: &[u8] = b"devbridge-pairing-metadata-v1:";
const MAX_PAYLOAD: usize = 512;

/// Local display metadata from the current authenticated Noise peer and the
/// exact relay address mapping, if available. Neither field is a trust pin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingPeerMetadata {
    pub alias: Option<String>,
    pub public_address: Option<u32>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WireMetadata {
    device_id: DeviceId,
    alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    public_address: Option<u32>,
}

fn malformed() -> DomainError {
    DomainError::new(ErrorCode::ProtocolViolation, "invalid pairing metadata")
}

pub(crate) fn first_message(id: DeviceId, negotiated: bool) -> Vec<u8> {
    let mut value = if negotiated {
        MARKER.to_vec()
    } else {
        Vec::new()
    };
    value.extend_from_slice(id.to_string().as_bytes());
    value
}

/// Marker is explicit, not inferred from alternate spellings of a UUID.
pub(crate) fn parse_first_message(raw: &[u8]) -> Result<(DeviceId, bool), DomainError> {
    let (raw, negotiated) = match raw.strip_prefix(MARKER) {
        Some(id) => (id, true),
        None => (raw, false),
    };
    let text = std::str::from_utf8(raw).map_err(|_| malformed())?;
    Ok((DeviceId::parse(text).map_err(|_| malformed())?, negotiated))
}

pub(crate) fn encode(
    id: DeviceId,
    alias: &str,
    address: Option<u32>,
) -> Result<Vec<u8>, DomainError> {
    let value = WireMetadata {
        device_id: id,
        alias: device_name(alias)?,
        public_address: address,
    };
    let bytes = serde_json::to_vec(&value).map_err(|_| malformed())?;
    let mut result = MARKER.to_vec();
    result.extend(bytes);
    if result.len() > MAX_PAYLOAD {
        return Err(malformed());
    }
    Ok(result)
}

pub(crate) fn decode(raw: &[u8], expected: DeviceId) -> Result<PairingPeerMetadata, DomainError> {
    if raw.len() > MAX_PAYLOAD {
        return Err(malformed());
    }
    let wire: WireMetadata =
        serde_json::from_slice(raw.strip_prefix(MARKER).ok_or_else(malformed)?)
            .map_err(|_| malformed())?;
    if wire.device_id != expected {
        return Err(DomainError::new(
            ErrorCode::IdentityChanged,
            "对端设备 ID 与指定目标不一致，连接已停止。",
        ));
    }
    Ok(PairingPeerMetadata {
        alias: Some(device_name(&wire.alias).map_err(|_| malformed())?),
        public_address: wire
            .public_address
            .filter(|v| (100_000_000..=999_999_999).contains(v)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_negotiation_and_exact_uuid() -> Result<(), DomainError> {
        let id = DeviceId::new();
        assert_eq!(parse_first_message(&first_message(id, false))?, (id, false));
        assert_eq!(parse_first_message(&first_message(id, true))?, (id, true));
        let value = encode(id, "对端设备", Some(123_456_789))?;
        assert_eq!(
            decode(&value, id)?,
            PairingPeerMetadata {
                alias: Some("对端设备".into()),
                public_address: Some(123_456_789)
            }
        );
        assert_eq!(
            decode(&value, DeviceId::new()).err().map(|e| e.code()),
            Some(ErrorCode::IdentityChanged)
        );
        assert!(decode(id.to_string().as_bytes(), id).is_err());
        assert!(encode(id, "名称\n伪造", None).is_err());
        assert!(decode(&vec![0; MAX_PAYLOAD + 1], id).is_err());
        Ok(())
    }
}
