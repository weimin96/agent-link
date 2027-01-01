//! Owner-initiated bounded diagnostics. This schema is the export allowlist:
//! no interface names, addresses, SDP, URLs, errors, tokens or peer identifiers.
use super::run_doctor;
use crate::NetworkPolicy;
use serde::Serialize;
use std::time::Duration;
use tokio::sync::Semaphore;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    NotRun,
    PolicyBlocked,
    NotAvailable,
    Busy,
}
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Probe {
    pub status: Status,
    pub elapsed_ms: Option<u64>,
}
impl Probe {
    fn new(status: Status) -> Self {
        Self {
            status,
            elapsed_ms: None,
        }
    }
    fn transport(ok: Option<bool>, elapsed_ms: Option<u64>) -> Self {
        Self {
            status: match ok {
                Some(true) => Status::Passed,
                Some(false) => Status::Failed,
                None => Status::NotRun,
            },
            elapsed_ms,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Interfaces {
    pub private_ipv4: bool,
    pub public_ipv4: bool,
    pub public_ipv6: bool,
}
#[derive(Debug, Serialize)]
pub struct LocalReport {
    pub interfaces: Option<Interfaces>,
    pub wss: Probe,
    pub https_poll: Probe,
    pub relay_tls_verified: Option<bool>,
    pub relay_stun: Probe,
    pub ice_gather: Probe,
    pub turn_gather: Probe,
}
fn empty(status: Status) -> LocalReport {
    let p = Probe::new(status);
    LocalReport {
        interfaces: None,
        wss: p,
        https_poll: p,
        relay_tls_verified: None,
        relay_stun: p,
        ice_gather: p,
        turn_gather: p,
    }
}
#[cfg(feature = "local-interfaces")]
async fn interfaces() -> Option<Interfaces> {
    tokio::task::spawn_blocking(|| {
        let interfaces = crate::interfaces::LocalInterfaces::read().ok()?;
        let mut reported = Interfaces::default();
        for ip in interfaces.bindable_ips() {
            match ip {
                std::net::IpAddr::V4(ip) => {
                    reported.private_ipv4 |= ip.is_private();
                    reported.public_ipv4 |= crate::direct_frames::public_ipv4(ip);
                }
                std::net::IpAddr::V6(ip) => {
                    reported.public_ipv6 |= crate::direct_frames::public_ipv6(ip);
                }
            }
        }
        Some(reported)
    })
    .await
    .ok()
    .flatten()
}
#[cfg(not(feature = "local-interfaces"))]
async fn interfaces() -> Option<Interfaces> {
    None
}

static CHECKS: Semaphore = Semaphore::const_new(1);
pub async fn check_local(relay: Option<&str>, policy: NetworkPolicy) -> LocalReport {
    check_local_with_stun(relay, policy, None).await
}

pub async fn check_local_with_stun(
    relay: Option<&str>,
    policy: NetworkPolicy,
    stun_endpoint: Option<crate::relay_client::StunEndpoint>,
) -> LocalReport {
    check_local_with_ice(relay, policy, stun_endpoint, None).await
}
pub async fn check_local_with_ice(
    relay: Option<&str>,
    policy: NetworkPolicy,
    stun_endpoint: Option<crate::relay_client::StunEndpoint>,
    turn: Option<&crate::relay_client::TurnConfig>,
) -> LocalReport {
    let Ok(_slot) = CHECKS.try_acquire() else {
        return empty(Status::Busy);
    };
    let mut result = empty(if policy == NetworkPolicy::Offline {
        Status::PolicyBlocked
    } else {
        Status::NotRun
    });
    result.interfaces = interfaces().await;
    if policy == NetworkPolicy::Offline {
        return result;
    }
    if !policy.allows_p2p_direct() {
        result.relay_stun = Probe::new(Status::PolicyBlocked);
        result.ice_gather = Probe::new(Status::PolicyBlocked);
        result.turn_gather = Probe::new(Status::PolicyBlocked);
    }
    let Some(url) = relay else { return result };
    // This API accepts a configured service base only, never a bearer-bearing link.
    if url.len() > 2048
        || !reqwest::Url::parse(url).is_ok_and(|parsed| {
            matches!(parsed.scheme(), "http" | "https")
                && parsed.has_host()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
        })
    {
        result.wss = Probe::new(Status::NotAvailable);
        result.https_poll = Probe::new(Status::NotAvailable);
        return result;
    }
    // Reuse HTTPS trust, enterprise proxy and verified challenge behavior. Do not export doctor notes/URL.
    let Ok(r) = tokio::time::timeout(Duration::from_secs(30), run_doctor(Some(url), policy)).await
    else {
        result.wss = Probe::new(Status::NotAvailable);
        result.https_poll = Probe::new(Status::NotAvailable);
        return result;
    };
    result.wss = Probe::transport(r.wss_upgrade_ok, r.wss_elapsed_ms);
    result.https_poll = Probe::transport(r.https_polling_ok, r.poll_elapsed_ms);
    result.relay_tls_verified = r.tls_verified;
    if policy.allows_p2p_direct() && r.ready() {
        (result.relay_stun, result.ice_gather) = direct_probes(url, stun_endpoint).await;
        result.turn_gather = if let Some(turn) = turn {
            turn_probe(turn).await
        } else {
            Probe::new(Status::NotAvailable)
        };
    }
    result
}
#[cfg(not(feature = "rtc"))]
async fn turn_probe(_: &crate::relay_client::TurnConfig) -> Probe {
    Probe::new(Status::NotAvailable)
}
#[cfg(feature = "rtc")]
async fn turn_probe(turn: &crate::relay_client::TurnConfig) -> Probe {
    measure(Duration::from_secs(7), async {
        let peer = crate::rtc::RtcPeer::create_with_turn(
            None,
            crate::rtc::Candidates::PublicTurn,
            Some(turn),
        )
        .await
        .ok()?;
        let sdp = peer.offer().await.ok()?;
        sdp.lines()
            .any(|line| {
                line.starts_with("a=candidate:")
                    && line.split_ascii_whitespace().nth(7) == Some("relay")
            })
            .then_some(())
    })
    .await
}
#[cfg(not(feature = "rtc"))]
async fn direct_probes(_: &str, _: Option<crate::relay_client::StunEndpoint>) -> (Probe, Probe) {
    (
        Probe::new(Status::NotAvailable),
        Probe::new(Status::NotAvailable),
    )
}
#[cfg(feature = "rtc")]
async fn direct_probes(
    url: &str,
    stun_endpoint: Option<crate::relay_client::StunEndpoint>,
) -> (Probe, Probe) {
    use crate::{
        rtc::{Candidates, RtcPeer},
        RelayHttpClient,
    };
    let absent = Probe::new(Status::NotAvailable);
    let Ok(client) =
        RelayHttpClient::new(url).and_then(|client| client.with_stun_endpoint(stun_endpoint))
    else {
        return (absent, absent);
    };
    // Local settings only; no peer can select the STUN destination.
    let stun = client.stun_uri().await;
    let binding = if let Some(uri) = stun.as_deref() {
        measure(Duration::from_secs(2), binding(uri)).await
    } else {
        absent
    };
    // Gathering a local offer never installs a remote description or dials a peer.
    // Without an advertised STUN endpoint, only local public candidates may qualify.
    let gather = measure(Duration::from_secs(7), async {
        let peer = RtcPeer::create(stun.as_deref(), Candidates::Public)
            .await
            .ok()?;
        let sdp = peer.offer().await.ok()?;
        sdp.lines()
            .any(|line| line.starts_with("a=candidate:"))
            .then_some(())
    })
    .await;
    (binding, gather)
}
#[cfg(feature = "rtc")]
async fn measure(duration: Duration, op: impl std::future::Future<Output = Option<()>>) -> Probe {
    let start = std::time::Instant::now();
    let ok = matches!(tokio::time::timeout(duration, op).await, Ok(Some(())));
    Probe::transport(
        Some(ok),
        Some(start.elapsed().as_millis().min(u64::MAX as u128) as u64),
    )
}
#[cfg(feature = "rtc")]
pub(crate) async fn binding(uri: &str) -> Option<()> {
    let endpoint = uri.strip_prefix("stun:")?;
    let addr = match endpoint.parse::<std::net::SocketAddr>() {
        Ok(addr) => addr,
        Err(_) => tokio::net::lookup_host(endpoint).await.ok()?.next()?,
    };
    binding_addr(addr).await
}

#[cfg(feature = "rtc")]
pub(crate) async fn binding_addr(addr: std::net::SocketAddr) -> Option<()> {
    use webrtc::stun::{
        agent::TransactionId,
        message::{Getter, Message, BINDING_REQUEST, BINDING_SUCCESS},
        xoraddr::XorMappedAddress,
    };
    let socket = tokio::net::UdpSocket::bind(if addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await
    .ok()?;
    socket.connect(addr).await.ok()?;
    let nonce = TransactionId::new();
    let mut req = Message {
        transaction_id: nonce,
        ..Default::default()
    };
    req.build(&[Box::new(BINDING_REQUEST)]).ok()?;
    socket.send(&req.raw).await.ok()?;
    let mut buf = [0u8; 513];
    let n = socket.recv(&mut buf).await.ok()?;
    if !(20..=512).contains(&n) || buf[4..8] != [0x21, 0x12, 0xa4, 0x42] {
        return None;
    }
    let mut response = Message {
        raw: buf[..n].to_vec(),
        ..Default::default()
    };
    response.decode().ok()?;
    if response.transaction_id != nonce
        || response.typ != BINDING_SUCCESS
        || response.length as usize + 20 != n
    {
        return None;
    }
    let mut mapped = XorMappedAddress::default();
    mapped.get_from(&response).ok()?;
    (mapped.port != 0 && !mapped.ip.is_unspecified() && !mapped.ip.is_multicast()).then_some(())
}
