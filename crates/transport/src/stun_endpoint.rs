//! Owner-only custom STUN destination. Configuration stores the canonical input,
//! never DNS output. The transport pins a bounded, validated answer set in memory.
use agentlink_domain::{DomainError, ErrorCode};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    fmt,
    future::Future,
    net::{SocketAddr, ToSocketAddrs},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{OnceCell, Semaphore};

const MAX_DNS_ANSWERS: usize = 16;
const DNS_TIMEOUT: Duration = Duration::from_millis(650);
// A timed-out OS resolver can continue blocking. Its owned work retains this
// permit until it actually finishes, rather than admitting unbounded requests.
static RESOLVERS: Semaphore = Semaphore::const_new(4);

#[derive(Clone, PartialEq, Eq)]
enum Address {
    Literal(SocketAddr),
    Host { host: String, port: u16 },
}

/// Validated local STUN specification, serialized as the legacy address string.
#[derive(Clone, PartialEq, Eq)]
pub struct StunEndpoint(Address);

impl fmt::Debug for StunEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StunEndpoint([owner-configured])")
    }
}
impl fmt::Display for StunEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Address::Literal(addr) => write!(f, "{addr}"),
            Address::Host { host, port } => write!(f, "{host}:{port}"),
        }
    }
}
impl Serialize for StunEndpoint {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}
impl<'de> Deserialize<'de> for StunEndpoint {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = String::deserialize(d)?;
        parse_stun_endpoint(&value)
            .map_err(serde::de::Error::custom)?
            .ok_or_else(|| serde::de::Error::custom("empty STUN endpoint"))
    }
}

fn invalid() -> DomainError {
    DomainError::invalid_argument("STUN 地址须为公网 IP 或域名:端口（IPv6 使用方括号）")
}
fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::NetworkFailure, "STUN 域名未解析出可用的公网地址")
}
fn valid_literal(addr: SocketAddr) -> bool {
    crate::direct_frames::public_ip(addr.ip())
        && addr.port() >= 1024
        && !matches!(addr, SocketAddr::V6(v6) if v6.scope_id()!=0 || v6.flowinfo()!=0)
}
fn hostname(host: &str) -> Option<String> {
    // Explicit FQDN only. Avoid URL parser numeric-host normalization and local
    // search suffixes. Punycode is supported without implicit Unicode rewrites.
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    if host.len() > 253 || !host.is_ascii() || !host.contains('.') {
        return None;
    }
    let mut labels = host.split('.');
    if !labels.clone().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.as_bytes()[0].is_ascii_alphanumeric()
            && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) {
        return None;
    }
    let tld = labels.next_back()?;
    // All-numeric endings could otherwise be alternate IP literal syntax;
    // local/mDNS and privacy-network names are not public STUN FQDNs.
    if !tld.bytes().any(|b| b.is_ascii_alphabetic())
        || matches!(tld, "local" | "localhost" | "localdomain" | "onion")
        || host == "home.arpa"
        || host.ends_with(".home.arpa")
    {
        return None;
    }
    Some(host)
}

/// Syntax-only validation. Saving or deserializing does not resolve DNS or send
/// any packet. Only explicit P2P operation/diagnostics may use the endpoint.
pub fn parse_stun_endpoint(raw: &str) -> Result<Option<StunEndpoint>, DomainError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let raw = raw.strip_prefix("stun:").unwrap_or(raw);
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        if !valid_literal(addr) {
            return Err(invalid());
        }
        return Ok(Some(StunEndpoint(Address::Literal(addr))));
    }
    let (host, port) = raw.rsplit_once(':').ok_or_else(invalid)?;
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let port = port.parse::<u16>().map_err(|_| invalid())?;
    if port < 1024 {
        return Err(invalid());
    }
    let host = hostname(host).ok_or_else(invalid)?;
    Ok(Some(StunEndpoint(Address::Host { host, port })))
}

/// Owner-configured UDP TURN endpoint. Bare host:port serialization preserves
/// existing credential account keys and numeric-only daemon interoperability.
#[derive(Clone, PartialEq, Eq)]
pub struct TurnEndpoint(StunEndpoint);
impl fmt::Debug for TurnEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TurnEndpoint([owner-configured])")
    }
}
impl fmt::Display for TurnEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
impl Serialize for TurnEndpoint {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}
impl<'de> Deserialize<'de> for TurnEndpoint {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        parse_turn_endpoint(&raw)
            .map_err(serde::de::Error::custom)?
            .ok_or_else(|| serde::de::Error::custom("empty TURN endpoint"))
    }
}
impl TurnEndpoint {
    pub fn is_hostname(&self) -> bool {
        self.0.is_hostname()
    }
    pub fn uri(&self) -> String {
        format!("turn:{}?transport=udp", self)
    }
    #[cfg(feature = "rtc")]
    pub(crate) async fn resolve_public(&self) -> Result<Vec<SocketAddr>, DomainError> {
        self.0.resolve_with(system_dns).await.map_err(|_| {
            DomainError::new(ErrorCode::NetworkFailure, "TURN 域名未解析出可用的公网地址")
        })
    }
}
/// RFC 7065 UDP subset. TCP/TLS, credentials in URI, other queries, local
/// destinations and ambiguous host spellings are rejected, not downgraded.
pub fn parse_turn_endpoint(raw: &str) -> Result<Option<TurnEndpoint>, DomainError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let invalid = || {
        DomainError::invalid_argument(
            "请输入公网 TURN UDP 地址，如 turn:example.com:3478?transport=udp",
        )
    };
    let explicit = raw.starts_with("turn:");
    let raw = raw.strip_prefix("turn:").unwrap_or(raw);
    let authority = raw.strip_suffix("?transport=udp").unwrap_or(raw);
    if authority.is_empty()
        || authority.contains(['?', '#', '@', '/', '\\'])
        || authority.starts_with("stun:")
        || authority.starts_with("turn:")
        || authority.starts_with("turns:")
    {
        return Err(invalid());
    }
    let with_port;
    let authority = if explicit
        && (!authority.contains(':') || (authority.starts_with('[') && authority.ends_with(']')))
    {
        with_port = format!("{authority}:3478");
        &with_port
    } else {
        authority
    };
    parse_stun_endpoint(authority)
        .map_err(|_| invalid())?
        .map(TurnEndpoint)
        .map(Some)
        .ok_or_else(invalid)
}

/// Separate strict literal-only compatibility parser.
pub fn parse_stun_literal_endpoint(raw: &str) -> Result<Option<SocketAddr>, DomainError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let endpoint = raw.strip_prefix("stun:").unwrap_or(raw);
    let addr = endpoint.parse::<SocketAddr>().map_err(|_| {
        DomainError::invalid_argument("STUN 地址须为公网 IP:端口（IPv6 使用方括号）")
    })?;
    if !valid_literal(addr) {
        return Err(DomainError::invalid_argument(
            "STUN 地址须为公网 IP 和有效高端口",
        ));
    }
    Ok(Some(addr))
}

impl StunEndpoint {
    pub fn is_hostname(&self) -> bool {
        matches!(&self.0, Address::Host { .. })
    }

    async fn resolve_with<F, Fut>(&self, resolve: F) -> Result<Vec<SocketAddr>, DomainError>
    where
        F: FnOnce(String, u16) -> Fut,
        Fut: Future<Output = Option<Vec<SocketAddr>>>,
    {
        match &self.0 {
            Address::Literal(addr) => Ok(vec![*addr]),
            Address::Host { host, port } => {
                let answers = tokio::time::timeout(DNS_TIMEOUT, resolve(host.clone(), *port))
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(unavailable)?;
                // Reject the whole result on ambiguity or a private/special-use
                // answer; do not probe even the good addresses in a mixed set.
                if answers.is_empty()
                    || answers.len() > MAX_DNS_ANSWERS
                    || answers
                        .iter()
                        .any(|a| a.port() != *port || !valid_literal(*a))
                {
                    return Err(unavailable());
                }
                let mut distinct = Vec::with_capacity(answers.len());
                for addr in answers {
                    if !distinct.contains(&addr) {
                        distinct.push(addr);
                    }
                }
                // Limit actual transport candidates while retaining both
                // families. Every answer was checked before selecting a subset.
                let ips: Vec<_> = distinct.iter().map(SocketAddr::ip).collect();
                Ok(crate::direct_frames::balanced_candidates(&ips)
                    .into_iter()
                    .map(|i| distinct[i])
                    .collect())
            }
        }
    }
}

async fn system_dns(host: String, port: u16) -> Option<Vec<SocketAddr>> {
    let permit = RESOLVERS.try_acquire().ok()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        // Stop OS search-domain rewriting; only query the configured FQDN.
        let fqdn = format!("{host}.");
        (fqdn.as_str(), port)
            .to_socket_addrs()
            .ok()
            .map(|answers| answers.take(MAX_DNS_ANSWERS + 1).collect())
    })
    .await
    .ok()
    .flatten()
}

/// All clones of the same session client share a positive answer set. No
/// credentials, relay protocol fields or persistent preferences contain these
/// resolved addresses, and a later failed lookup cannot replace a valid pin.
#[derive(Clone)]
pub(crate) struct ConfiguredStun {
    endpoint: StunEndpoint,
    pinned: Arc<OnceCell<Vec<SocketAddr>>>,
}
impl ConfiguredStun {
    pub(crate) fn new(endpoint: StunEndpoint) -> Self {
        Self {
            endpoint,
            pinned: Arc::new(OnceCell::new()),
        }
    }

    async fn resolve_with<F, Fut>(&self, resolve: F) -> Result<&[SocketAddr], DomainError>
    where
        F: FnOnce(String, u16) -> Fut,
        Fut: Future<Output = Option<Vec<SocketAddr>>>,
    {
        self.pinned
            .get_or_try_init(|| self.endpoint.resolve_with(resolve))
            .await
            .map(Vec::as_slice)
    }

    pub(crate) async fn resolve(&self) -> Result<&[SocketAddr], DomainError> {
        self.resolve_with(system_dns).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_udp_uri_roundtrip_and_rejects_other_transports(
    ) -> Result<(), Box<dyn std::error::Error>> {
        for (input, canonical) in [
            (
                "turn:Example.com:3478?transport=udp",
                "turn:example.com:3478?transport=udp",
            ),
            ("turn:example.com", "turn:example.com:3478?transport=udp"),
            ("1.2.3.4:3478", "turn:1.2.3.4:3478?transport=udp"),
            (
                "turn:[2600:abcd::1]:3478?transport=udp",
                "turn:[2600:abcd::1]:3478?transport=udp",
            ),
        ] {
            let endpoint = parse_turn_endpoint(input)?.ok_or("missing endpoint")?;
            assert_eq!(endpoint.uri(), canonical);
            assert_eq!(
                serde_json::from_str::<TurnEndpoint>(&serde_json::to_string(&endpoint)?)?,
                endpoint
            );
        }
        let old: TurnEndpoint = serde_json::from_str("\"1.2.3.4:3478\"")?;
        assert_eq!(old.to_string(), "1.2.3.4:3478");
        for input in [
            "turns:example.com:5349",
            "turn:example.com:3478?transport=tcp",
            "turn:example.com:3478?transport=udp&extra=x",
            "turn:user:pw@example.com:3478",
            "turn:localhost:3478",
            "turn:127.0.0.1:3478?transport=udp",
            "turn:10.0.0.1:3478",
            "http://example.com:3478",
            "stun:example.com:3478",
            "turn:example.com:80",
        ] {
            assert!(
                parse_turn_endpoint(input).is_err(),
                "unexpected TURN input {input}"
            );
        }
        Ok(())
    }
    #[tokio::test]
    async fn turn_domain_uses_the_same_strict_public_dns_validation(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let endpoint = parse_turn_endpoint("turn:example.com:3478?transport=udp")?
            .ok_or("missing endpoint")?;
        let good: std::net::SocketAddr = "8.8.8.8:3478".parse()?;
        let private: std::net::SocketAddr = "127.0.0.1:3478".parse()?;
        let result = endpoint
            .0
            .resolve_with(|host, port| async move {
                assert_eq!(host, "example.com");
                assert_eq!(port, 3478);
                Some(vec![good, private])
            })
            .await;
        assert!(result.is_err());
        assert_eq!(
            endpoint
                .0
                .resolve_with(|_, _| async { Some(vec![good]) })
                .await?,
            vec![good]
        );
        Ok(())
    }
    #[test]
    fn address_roundtrip_and_strict_public_input() -> Result<(), Box<dyn std::error::Error>> {
        for (raw, expected) in [
            ("  STUN.Example.COM.:3478 ", "stun.example.com:3478"),
            ("stun:8.8.8.8:3478", "8.8.8.8:3478"),
            ("[2600:abcd::1]:3478", "[2600:abcd::1]:3478"),
            ("xn--fiqs8s.example.com:3478", "xn--fiqs8s.example.com:3478"),
        ] {
            let endpoint = parse_stun_endpoint(raw)?.ok_or("missing")?;
            assert_eq!(endpoint.to_string(), expected);
            assert_eq!(serde_json::to_string(&endpoint)?, format!("\"{expected}\""));
            assert_eq!(
                serde_json::from_str::<StunEndpoint>(&format!("\"{expected}\""))?,
                endpoint
            );
        }
        for bad in [
            "127.0.0.1:3478",
            "10.1.2.3:3478",
            "[::ffff:192.168.0.1]:3478",
            "[fe80::1%1]:3478",
            "0.0.0.0:3478",
            "224.0.0.1:3478",
            "127.1:3478",
            "0177.0.0.1:3478",
            "0x7f000001:3478",
            "localhost:3478",
            "host.local:3478",
            "stun.example.com.:53",
            "stun.example.com:65536",
            "stun.example.com:+3478",
            "https://stun.example.com:3478",
            "stun:stun.example.com:3478?transport=tcp",
            "user@stun.example.com:3478",
            "a..b.com:3478",
            "-bad.example.com:3478",
            "bad-.example.com:3478",
            "home.arpa:3478",
            "stun.example.com/path:3478",
        ] {
            assert!(parse_stun_endpoint(bad).is_err(), "{bad}");
        }
        assert!(parse_stun_endpoint(" ")?.is_none());
        assert!(parse_stun_literal_endpoint("stun.example.com:3478").is_err());
        Ok(())
    }

    #[tokio::test]
    async fn all_dns_answers_validated_and_pinned_across_clones(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cfg =
            ConfiguredStun::new(parse_stun_endpoint("STUN.Example.COM.:3478")?.ok_or("missing")?);
        let first: SocketAddr = "8.8.4.4:3478".parse()?;
        let second: SocketAddr = "[2600:abcd::1]:3478".parse()?;
        for bad in [
            "127.0.0.1:3478",
            "10.1.2.3:3478",
            "169.254.1.1:3478",
            "[::ffff:10.0.0.1]:3478",
            "[fc00::1]:3478",
            "[ff02::1]:3478",
            "224.0.0.1:3478",
            "8.8.4.4:53",
        ] {
            let forbidden: SocketAddr = bad.parse()?;
            assert!(cfg
                .resolve_with(|host, port| async move {
                    assert_eq!((host.as_str(), port), ("stun.example.com", 3478));
                    Some(vec![first, forbidden])
                })
                .await
                .is_err());
        }
        assert!(cfg
            .resolve_with(|_, _| async { Some(vec![first; MAX_DNS_ANSWERS + 1]) })
            .await
            .is_err());
        assert!(cfg.resolve_with(|_, _| async { None }).await.is_err());
        let pinned = cfg
            .resolve_with(|_, _| async { Some(vec![first, first, second]) })
            .await?;
        assert_eq!(pinned, &[second, first]);
        let clone = cfg.clone();
        let called = std::sync::atomic::AtomicBool::new(false);
        let retained = clone
            .resolve_with(|_, _| async {
                called.store(true, std::sync::atomic::Ordering::SeqCst);
                None
            })
            .await?;
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(retained, pinned);
        Ok(())
    }
    #[tokio::test]
    async fn literal_uses_no_dns_and_unavailable_dns_is_bounded(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let ip = ConfiguredStun::new(parse_stun_endpoint("8.8.4.4:3478")?.ok_or("missing")?);
        let called = std::sync::atomic::AtomicBool::new(false);
        let value = ip
            .resolve_with(|_, _| async {
                called.store(true, std::sync::atomic::Ordering::SeqCst);
                None
            })
            .await?;
        assert_eq!(value, &["8.8.4.4:3478".parse::<SocketAddr>()?]);
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        let domain =
            ConfiguredStun::new(parse_stun_endpoint("stun.example.com:3478")?.ok_or("missing")?);
        assert!(tokio::time::timeout(
            Duration::from_secs(2),
            domain.resolve_with(|_, _| std::future::pending())
        )
        .await?
        .is_err());
        Ok(())
    }
}
