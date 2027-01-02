//! Explicit, owner-approved network services. Bounded RFC1918 IPv4 CIDRs are
//! allowed only for authenticated SOCKS5 with a single explicit TCP port per rule.
//! No wildcards, route scanning, reverse listeners or whole-network tunnels.
use crate::LanFileOffer;
use agentlink_domain::{DomainError, RequestId};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt, io,
    net::{IpAddr, Ipv4Addr},
};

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

/// A canonical owner-reviewed private IPv4 subnet, at most 256 addresses.
/// It is a rule, not a possible socket destination. No enumeration or DNS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkSubnet {
    network: Ipv4Addr,
    prefix: u8,
}
impl NetworkSubnet {
    pub fn parse(value: &str) -> io::Result<Option<Self>> {
        let Some((raw, prefix)) = value.split_once('/') else {
            return Ok(None);
        };
        let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
        let network: Ipv4Addr = raw.parse().map_err(|_| invalid())?;
        let prefix: u8 = prefix.parse().map_err(|_| invalid())?;
        if !(24..=32).contains(&prefix)
            || format!("{network}/{prefix}") != value
            || !network.is_private()
        {
            return Err(invalid());
        }
        let mask = u32::MAX << (32 - prefix);
        if u32::from(network) & mask != u32::from(network) {
            return Err(invalid());
        }
        Ok(Some(Self { network, prefix }))
    }
    pub fn contains(self, ip: Ipv4Addr) -> bool {
        let addr = u32::from(ip);
        let network = u32::from(self.network);
        let mask = u32::MAX << (32 - self.prefix);
        // Do not dial standard subnet network/broadcast addresses. /31 and
        // /32 are explicit point-to-point/host routes, with no broadcast.
        ip.is_private()
            && usable_network_ip(IpAddr::V4(ip))
            && addr & mask == network
            && (self.prefix >= 31 || (addr != network && addr != (network | !mask)))
    }
}
impl fmt::Display for NetworkSubnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network, self.prefix)
    }
}
/// Rule-only canonicalization. Never use this for actual stream destinations.
pub fn canonical_network_scope_host(host: &str) -> io::Result<String> {
    match NetworkSubnet::parse(host)? {
        Some(subnet) => Ok(subnet.to_string()),
        None => canonical_network_host(host),
    }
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
            if target.host.contains('/') && self.mode != NetworkMode::Socks5 {
                return Err(DomainError::invalid_argument(
                    "subnet requires authenticated SOCKS5",
                ));
            }
            let host = canonical_network_scope_host(&target.host)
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
                        .map(|t| canonical_network_scope_host(&t.host).ok())
                        .collect::<Option<Vec<_>>>()
                });
            assert_eq!(hosts, case.canonical_hosts, "{}", case.name);
        }
        Ok(())
    }

    #[test]
    fn subnet_is_only_an_authenticated_bounded_rule_never_an_actual_host() {
        let mut request = NetworkOpenBody {
            mode: NetworkMode::Socks5,
            targets: vec![NetworkTarget {
                host: "192.168.1.0/24".into(),
                port: 443,
            }],
            allow_lan: false,
            allow_public: false,
        };
        assert!(request.validate().is_ok());
        assert!(canonical_network_host(&request.targets[0].host).is_err());
        request.mode = NetworkMode::BrowserSocks5;
        assert!(request.validate().is_err());
        request.mode = NetworkMode::Tcp;
        assert!(request.validate().is_err());
        request.mode = NetworkMode::Socks5;
        for invalid in [
            "0.0.0.0/0",
            "192.168.0.0/16",
            "127.0.0.0/24",
            "8.8.8.0/24",
            "192.168.1.9/24",
            "192.168.1.0/024",
            "fd00::/120",
        ] {
            request.targets[0].host = invalid.into();
            assert!(request.validate().is_err());
        }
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
