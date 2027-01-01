//! Shared bounded binary-frame contract and public candidate policy for existing
//! direct lanes. These are not grants; session binding is checked by the caller.
use agentlink_domain::{DomainError, ErrorCode};
use async_trait::async_trait;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
pub const MAX_CANDIDATES: usize = 4;
pub const MAX_FRAME: usize = u16::MAX as usize;
pub fn network() -> DomainError {
    DomainError::new(ErrorCode::NetworkFailure, "direct file lane interrupted")
}
pub fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolViolation,
        "invalid direct file lane reference",
    )
}
pub fn public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_multicast()
        && a != 0
        && a < 224
        && !(a == 100 && (64..=127).contains(&b))
        && !(a == 192 && b == 0 && (c == 0 || c == 2))
        && !(a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        && !(a == 203 && b == 0 && c == 113)
        && !(a == 192 && b == 88 && c == 99)
}
pub fn public_ipv6(ip: Ipv6Addr) -> bool {
    let [a, b, ..] = ip.segments();
    // Conservative globally routed unicast only. Exclude protocol assignments,
    // documentation, 6to4, mapped IPv4, ULA, link-local and scoped addresses.
    (a & 0xe000) == 0x2000
        && !(a == 0x2001 && (b < 0x0200 || b == 0x0db8))
        && a != 0x2002
        && !(a == 0x3fff && b < 0x1000)
}
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_ipv4(ip),
        IpAddr::V6(ip) => public_ipv6(ip),
    }
}

/// Reserve both address families when available, preferring IPv6 first.
/// Indices are bounded and preserve ordering within each address family.
pub fn balanced_candidates(ips: &[IpAddr]) -> Vec<usize> {
    let mut v6 = ips
        .iter()
        .enumerate()
        .filter(|(_, ip)| ip.is_ipv6())
        .map(|(i, _)| i);
    let mut v4 = ips
        .iter()
        .enumerate()
        .filter(|(_, ip)| ip.is_ipv4())
        .map(|(i, _)| i);
    let mut selected = Vec::with_capacity(MAX_CANDIDATES);
    while selected.len() < MAX_CANDIDATES {
        let a = v6.next();
        let b = v4.next();
        if a.is_none() && b.is_none() {
            break;
        }
        for i in [a, b].into_iter().flatten() {
            if selected.len() < MAX_CANDIDATES {
                selected.push(i);
            }
        }
    }
    selected
}

/// A reliable, ordered bounded message channel. Both native TCP and
/// authenticated WebRTC/SCTP use the same Noise binding and reference layer.
#[async_trait]
pub trait FrameIo: Send + Sync {
    async fn send_frame(&self, data: &[u8]) -> Result<(), DomainError>;
    async fn recv_frame(&self) -> Result<Vec<u8>, DomainError>;
    async fn close(&self);
}
