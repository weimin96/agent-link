//! Explicit, owner-approved network services. No subnet/wildcard or reverse
//! listeners. The stream protocol is separate from the durable control queue.
use crate::LanFileOffer;
use devbridge_domain::{DomainError, RequestId};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io, net::IpAddr};

/// Address policy is shared by wire validation and target-side DNS pinning.
pub fn usable_network_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, d] = v.octets();
            a != 0 && a < 224 && !(a == 169 && b == 254)
                && [a,b,c,d] != [100,100,100,200] // cloud instance metadata (Alibaba)
                && [a,b,c,d] != [168,63,129,16] // Azure platform virtual IP
        }
        IpAddr::V6(v) => {
            let s = v.segments();
            !v.is_unspecified() && !v.is_multicast() && !v.is_unicast_link_local()
                && (v.is_loopback() || s[0] != 0) // no compatible, mapped or translated literals
                && s[0] & 0xffc0 != 0xfec0 // obsolete site-local
                && s[0] != 0x2002 // 6to4
                && s[..2] != [0x2001,0] // Teredo
                && s[..2] != [0x64,0xff9b] // NAT64
                && s != [0xfd00,0x0ec2,0,0,0,0,0,0x0254] // AWS metadata
                && s != [0xfd20,0x00ce,0,0,0,0,0,0x0254] // Google metadata
        }
    }
}

pub fn canonical_network_host(host: &str) -> io::Result<String> {
    if host.is_empty() || host.len() > 254 || !host.is_ascii() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let host = if let Ok(ip) = host.parse::<IpAddr>() {
        if !usable_network_ip(ip) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        ip.to_string()
    } else {
        let h = host.strip_suffix('.').unwrap_or(host);
        if h.is_empty() || h.len() > 253
                || h.split('.').any(|l| l.is_empty() || l.len() > 63 || l.starts_with('-')
                    || l.ends_with('-') || !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
                // Reject libc-dependent legacy numeric spellings such as 127.1, 0177.1, 0x7f000001.
                || h.split('.').all(|l| l.bytes().all(|b| b.is_ascii_digit())
                   || l.strip_prefix("0x").or_else(|| l.strip_prefix("0X"))
                       .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        h.to_ascii_lowercase()
    };
    Ok(host)
}

pub const NETWORK_TARGET_LIMIT: usize = 8;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    Tcp,
    Socks5,
    /// Explicit Chrome-compatible, local-only listener; every destination
    /// remains an exact target-owner-approved service. Never automatic.
    BrowserSocks5,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkTarget {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkOpenBody {
    pub mode: NetworkMode,
    pub targets: Vec<NetworkTarget>,
    pub allow_lan: bool,
    pub allow_public: bool,
}

impl NetworkOpenBody {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.targets.is_empty()
            || self.targets.len() > NETWORK_TARGET_LIMIT
            || self.mode == NetworkMode::Tcp && self.targets.len() != 1
            || self.allow_public && !self.allow_lan
        {
            return Err(DomainError::invalid_argument(
                "invalid bounded network service request",
            ));
        }
        let mut unique = BTreeSet::new();
        for target in &self.targets {
            let host = canonical_network_host(&target.host)
                .map_err(|_| DomainError::invalid_argument("invalid network service"))?;
            if target.port == 0 || !unique.insert((host, target.port)) {
                return Err(DomainError::invalid_argument(
                    "invalid or duplicate network service",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkOpenedBody {
    pub grant_id: RequestId,
    pub request: NetworkOpenBody,
    pub lan_offer: Option<LanFileOffer>,
    pub allow_public: bool,
}

impl NetworkOpenedBody {
    pub fn validate(&self) -> Result<(), DomainError> {
        self.request.validate()?;
        if self.allow_public && !self.request.allow_public
            || self.lan_offer.as_ref().is_some_and(|o| {
                !self.request.allow_lan || o.endpoints.is_empty() || o.endpoints.len() > 4
            })
        {
            return Err(DomainError::invalid_argument("invalid network path offer"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkReadyBody {
    pub grant_id: RequestId,
    pub ready: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_service_contract() -> Result<(), Box<dyn std::error::Error>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Case {
            name: String,
            mode: NetworkMode,
            targets: serde_json::Value,
            canonical_hosts: Option<Vec<String>>,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../fixtures/v1/network-services.contract.json"
        ))?;
        for case in cases {
            let hosts = serde_json::from_value::<Vec<NetworkTarget>>(case.targets)
                .ok()
                .and_then(|targets| {
                    let request = NetworkOpenBody {
                        mode: case.mode,
                        targets,
                        allow_lan: false,
                        allow_public: false,
                    };
                    request.validate().ok()?;
                    request
                        .targets
                        .iter()
                        .map(|t| canonical_network_host(&t.host).ok())
                        .collect::<Option<Vec<_>>>()
                });
            assert_eq!(hosts, case.canonical_hosts, "{}", case.name);
        }
        Ok(())
    }

    #[test]
    fn fixed_targets_only() {
        let mut request = NetworkOpenBody {
            mode: NetworkMode::Tcp,
            targets: vec![NetworkTarget {
                host: "localhost".into(),
                port: 8080,
            }],
            allow_lan: false,
            allow_public: false,
        };
        assert!(request.validate().is_ok());
        request.targets.push(NetworkTarget {
            host: "other.example".into(),
            port: 80,
        });
        assert!(request.validate().is_err());
        request.mode = NetworkMode::Socks5;
        assert!(request.validate().is_ok());
        request.targets[1].host = "10.0.0.0/8".into();
        assert!(request.validate().is_err());
    }
}
