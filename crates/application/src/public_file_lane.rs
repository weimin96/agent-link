//! Explicit public and locally scoped routed-private TCP candidates. Both peers
//! opt in and the applicable capability is granted on the authenticated relay.
//! Each listener is exact-address,
//! short lived, and receives a one-time nonce before revealing Noise identity.
//! No port mapping requests, DNS, wildcard listeners or general-purpose proxy.
use crate::direct_file_lane::{
    self, balanced_candidates, invalid, network, public_ip, public_ipv4, public_ipv6, DirectStream,
    Negotiation,
};
use agentlink_domain::{DomainError, RequestId};
use agentlink_protocol::{FileLaneReadyBody, MessageBody, PublicFileCandidates};
use agentlink_transport::interfaces::LocalInterfaces;
use agentlink_transport::DirectFileKind;
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};

use crate::direct_file_lane::MAX_CANDIDATES;
const ATTEMPT: Duration = Duration::from_secs(5);
const CONNECT: Duration = Duration::from_millis(900);
const PRIVATE_PREFACE_ATTEMPTS: usize = 8;
const PRIVATE_PREFACE_WAIT: Duration = Duration::from_millis(500);

// These four optional local overrides already existed in shipped clients.
// Prefer the new name; only fall back when it is entirely absent.
fn local_override(primary: &str, legacy: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(primary).or_else(|| std::env::var_os(legacy))
}
fn local_override_text(primary: &str, legacy: &str) -> Result<String, std::env::VarError> {
    local_override(primary, legacy)
        .ok_or(std::env::VarError::NotPresent)?
        .into_string()
        .map_err(std::env::VarError::NotUnicode)
}

// Routed private addresses are not inferred from a peer message. A local user
// separately selects the exact remote IPs allowed to receive transport probes,
// and/or opts into advertising an actual local private interface. The original
// transport permission does not grant general-purpose private network access.
#[derive(Clone)]
pub(crate) struct RoutedPrivateConfig {
    peers: Vec<IpAddr>,
    listen: Option<PrivateListen>,
}
#[derive(Clone, Copy)]
enum PrivateListen {
    Auto,
    Exact(SocketAddr),
}
fn routed_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() && !matches!(v.octets()[3], 0 | 255),
        IpAddr::V6(v) => {
            v.is_unique_local()
                && v.segments() != [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254]
                && v.segments() != [0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254]
        }
    }
}
fn unscoped(addr: SocketAddr) -> bool {
    !matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0 || v6.flowinfo() != 0)
}
impl RoutedPrivateConfig {
    pub(crate) fn from_policy(policy: agentlink_transport::NetworkPolicy) -> Option<Self> {
        if !policy.allows_p2p_direct() {
            return None;
        }
        let peers = local_override(
            "AGENTLINK_ROUTED_PRIVATE_PEERS",
            "DEVBRIDGE_ROUTED_PRIVATE_PEERS",
        );
        let listen = local_override(
            "AGENTLINK_ROUTED_PRIVATE_LISTEN",
            "DEVBRIDGE_ROUTED_PRIVATE_LISTEN",
        );
        let peers = match peers.as_ref() {
            Some(v) => Some(v.to_str()?),
            None => None,
        };
        let listen = match listen.as_ref() {
            Some(v) => Some(v.to_str()?),
            None => None,
        };
        Self::parse(peers, listen)
    }
    fn parse(peers: Option<&str>, listen: Option<&str>) -> Option<Self> {
        let mut approved = Vec::new();
        if let Some(peers) = peers {
            for peer in peers.split(',') {
                let ip: IpAddr = peer.trim().parse().ok()?;
                if approved.len() >= MAX_CANDIDATES
                    || !routed_private_ip(ip)
                    || approved.contains(&ip)
                {
                    return None;
                }
                approved.push(ip);
            }
        }
        let listen = match listen {
            None | Some("0") => None,
            Some("1") => Some(PrivateListen::Auto),
            Some(addr) => {
                let addr: SocketAddr = addr.parse().ok()?;
                if !routed_private_ip(addr.ip())
                    || !unscoped(addr)
                    || (addr.port() != 0 && addr.port() < 1024)
                {
                    return None;
                }
                Some(PrivateListen::Exact(addr))
            }
        };
        (!approved.is_empty() || listen.is_some()).then_some(Self {
            peers: approved,
            listen,
        })
    }
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    Public,
    WithPrivate(&'a RoutedPrivateConfig),
    #[cfg(test)]
    Fixture,
    #[cfg(test)]
    RoutedFixture,
}
impl Scope<'_> {
    fn allows(self, addr: SocketAddr) -> bool {
        if addr.port() < 1024 || !unscoped(addr) {
            return false;
        }
        match self {
            Self::Public => public_ip(addr.ip()),
            Self::WithPrivate(_) => public_ip(addr.ip()) || routed_private_ip(addr.ip()),
            #[cfg(test)]
            Self::Fixture | Self::RoutedFixture => addr.ip().is_loopback(),
        }
    }
    fn allows_dial(self, addr: SocketAddr) -> bool {
        self.allows(addr)
            && match self {
                Self::WithPrivate(config) if routed_private_ip(addr.ip()) => {
                    config.peers.contains(&addr.ip())
                }
                _ => true,
            }
    }
    fn kind(self, addr: SocketAddr) -> DirectFileKind {
        #[cfg(test)]
        if matches!(self, Self::RoutedFixture) {
            return DirectFileKind::RoutedPrivateTcp;
        }
        if matches!(self, Self::WithPrivate(_)) && routed_private_ip(addr.ip()) {
            DirectFileKind::RoutedPrivateTcp
        } else {
            DirectFileKind::PublicTcp
        }
    }
}

/// Reject current interface network/broadcast addresses even when an operator
/// mistypes an exact IP; never derive or enumerate hosts from a subnet.
fn local_network_edges() -> Option<Vec<IpAddr>> {
    Some(LocalInterfaces::read().ok()?.ipv4_network_edges())
}

fn candidate_binding(
    ctx: &Negotiation<'_>,
    nonce: RequestId,
    endpoint: SocketAddr,
    listener_controller: bool,
    kind: DirectFileKind,
) -> Vec<u8> {
    if kind == DirectFileKind::RoutedPrivateTcp {
        let role = if listener_controller {
            "controller"
        } else {
            "target"
        };
        format!(
            "devbridge-routed-private-tcp-v1:{}:{}:{nonce}:{role}:{endpoint}",
            ctx.session, ctx.route
        )
        .into_bytes()
    } else {
        direct_file_lane::binding(ctx.session, ctx.route, nonce)
    }
}

fn local_ips() -> Vec<IpAddr> {
    LocalInterfaces::read()
        .map(|snapshot| snapshot.bindable_ips().collect())
        .unwrap_or_default()
}

// An explicitly configured existing NAT/port-forward may advertise a public
// address different from the actual bind address. Both must be literal,
// same-family, non-wildcard addresses; the bind must be on this host.
fn configured_pair(
    bind: &str,
    advertise: Option<&str>,
    ips: &[IpAddr],
) -> Option<(SocketAddr, SocketAddr)> {
    let bind: SocketAddr = bind.parse().ok()?;
    let advertised: SocketAddr = match advertise {
        Some(s) => s.parse().ok()?,
        None => bind,
    };
    let local = match bind.ip() {
        IpAddr::V4(ip) => ip.is_private() || public_ipv4(ip),
        IpAddr::V6(ip) => ip.is_unique_local() || public_ipv6(ip),
    };
    (local
        && bind.port() >= 1024
        && ips.contains(&bind.ip())
        && bind.is_ipv4() == advertised.is_ipv4()
        && !matches!(bind, SocketAddr::V6(v6) if v6.flowinfo() != 0 || v6.scope_id() != 0)
        && Scope::Public.allows(advertised))
    .then_some((bind, advertised))
}

struct Offered {
    listeners: Vec<TcpListener>,
    candidates: PublicFileCandidates,
}
impl Offered {
    fn empty() -> Self {
        Self {
            listeners: vec![],
            candidates: PublicFileCandidates {
                endpoints: vec![],
                nonce: RequestId::new(),
            },
        }
    }
    async fn prepare(scope: Scope<'_>) -> Self {
        let mut result = Self::empty();
        let ips = timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(local_ips),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
        let mut public_binds =
            match local_override_text("AGENTLINK_PUBLIC_FILE_BIND", "DEVBRIDGE_PUBLIC_FILE_BIND") {
                Ok(bind) => {
                    let advertised = local_override_text(
                        "AGENTLINK_PUBLIC_FILE_ADVERTISE",
                        "DEVBRIDGE_PUBLIC_FILE_ADVERTISE",
                    )
                    .ok();
                    configured_pair(&bind, advertised.as_deref(), &ips)
                        .map(|(bind, advertise)| vec![(bind, Some(advertise))])
                        .unwrap_or_default()
                }
                Err(_)
                    if local_override(
                        "AGENTLINK_PUBLIC_FILE_ADVERTISE",
                        "DEVBRIDGE_PUBLIC_FILE_ADVERTISE",
                    )
                    .is_some() =>
                {
                    vec![]
                }
                Err(_) => {
                    let mut ips: Vec<_> = ips.iter().copied().filter(|ip| public_ip(*ip)).collect();
                    ips.sort_by_key(|ip| (ip.is_ipv4(), *ip));
                    ips.dedup();
                    balanced_candidates(&ips)
                        .into_iter()
                        .map(|index| (SocketAddr::new(ips[index], 0), None))
                        .collect()
                }
            };
        let mut private_binds = match scope {
            Scope::WithPrivate(config) => match config.listen {
                Some(PrivateListen::Exact(addr)) if ips.contains(&addr.ip()) => vec![(addr, None)],
                Some(PrivateListen::Auto) => {
                    let mut ips: Vec<_> = ips
                        .iter()
                        .copied()
                        .filter(|ip| routed_private_ip(*ip))
                        .collect();
                    ips.sort_by_key(|ip| (ip.is_ipv4(), *ip));
                    ips.dedup();
                    balanced_candidates(&ips)
                        .into_iter()
                        .map(|i| (SocketAddr::new(ips[i], 0), None))
                        .collect()
                }
                _ => vec![],
            },
            _ => vec![],
        };
        // Reserve a public slot where possible; private candidates are useful
        // first when specifically configured, without impairing public fallback.
        if !public_binds.is_empty() && private_binds.len() >= MAX_CANDIDATES {
            private_binds.truncate(MAX_CANDIDATES - 1);
        }
        public_binds.truncate(MAX_CANDIDATES.saturating_sub(private_binds.len()));
        private_binds.extend(public_binds);
        for (bind, advertise) in private_binds {
            if let Ok(listener) = TcpListener::bind(bind).await {
                if let Ok(addr) = listener.local_addr() {
                    let endpoint = advertise.unwrap_or(addr);
                    if scope.allows(endpoint)
                        && !result
                            .candidates
                            .endpoints
                            .iter()
                            .any(|v| v.ip() == endpoint.ip())
                    {
                        result.candidates.endpoints.push(endpoint);
                        result.listeners.push(listener);
                    }
                }
            }
        }
        result
    }
    async fn accept(
        self,
        ctx: &Negotiation<'_>,
        controller: bool,
        scope: Scope<'_>,
    ) -> Option<DirectStream> {
        ctx.budget
            .attempt(ATTEMPT, async {
                let mut tasks = JoinSet::new();
                for (listener, endpoint) in self
                    .listeners
                    .into_iter()
                    .zip(self.candidates.endpoints.iter().copied())
                {
                    let identity = ctx.identity.clone();
                    let peer = ctx.noise.remote_public_key();
                    let kind = scope.kind(endpoint);
                    let binding =
                        candidate_binding(ctx, self.candidates.nonce, endpoint, controller, kind);
                    let nonce = self.candidates.nonce.to_string().into_bytes();
                    tasks.spawn(async move {
                        let private = kind == DirectFileKind::RoutedPrivateTcp;
                        let attempts = if private { PRIVATE_PREFACE_ATTEMPTS } else { 1 };
                        let mut verified = None;
                        for _ in 0..attempts {
                            let (socket, _) = listener.accept().await.map_err(|_| network())?;
                            let _ = socket.set_nodelay(true);
                            let stream = DirectStream::tcp_kind(socket, kind);
                            // A bounded number of incidental private-network
                            // probes may be discarded, without identity or
                            // binding disclosure or a fresh negotiation budget.
                            let proof_ok = if private {
                                matches!(timeout(PRIVATE_PREFACE_WAIT,stream.io.recv_frame()).await, Ok(Ok(ref proof)) if proof==&nonce)
                            } else { stream.io.recv_frame().await? == nonce };
                            if proof_ok { verified=Some(stream); break; }
                        }
                        let stream = verified.ok_or_else(invalid)?;
                        if controller {
                            direct_file_lane::authenticate_controller(
                                stream, &identity, peer, &binding,
                            )
                            .await
                        } else {
                            direct_file_lane::authenticate_target(stream, identity, peer, binding)
                                .await
                        }
                    });
                }
                while let Some(r) = tasks.join_next().await {
                    if let Ok(Ok(stream)) = r {
                        return Some(stream);
                    }
                }
                None
            })
            .await
            .flatten()
    }
}

fn valid_offer(candidates: &PublicFileCandidates, scope: Scope<'_>) -> bool {
    !candidates.endpoints.is_empty()
        && candidates.endpoints.len() <= MAX_CANDIDATES
        && candidates.endpoints.iter().all(|a| scope.allows(*a))
        && !candidates
            .endpoints
            .iter()
            .enumerate()
            .any(|(i, a)| candidates.endpoints[..i].iter().any(|b| b.ip() == a.ip()))
}

async fn connect(
    ctx: &Negotiation<'_>,
    candidates: &PublicFileCandidates,
    controller: bool,
    scope: Scope<'_>,
) -> Option<DirectStream> {
    if !valid_offer(candidates, scope) {
        return None;
    }
    ctx.budget
        .attempt(ATTEMPT, async {
            let edges = if candidates
                .endpoints
                .iter()
                .any(|a| scope.kind(*a) == DirectFileKind::RoutedPrivateTcp)
            {
                timeout(
                    Duration::from_millis(500),
                    tokio::task::spawn_blocking(local_network_edges),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
            } else {
                Some(Vec::new())
            };
            for addr in &candidates.endpoints {
                if !scope.allows_dial(*addr) {
                    continue;
                }
                let kind = scope.kind(*addr);
                if kind == DirectFileKind::RoutedPrivateTcp
                    && edges.as_ref().is_none_or(|v| v.contains(&addr.ip()))
                {
                    continue;
                }
                let binding = candidate_binding(ctx, candidates.nonce, *addr, !controller, kind);
                let Ok(Ok(socket)) = timeout(CONNECT, TcpStream::connect(*addr)).await else {
                    continue;
                };
                let _ = socket.set_nodelay(true);
                let stream = DirectStream::tcp_kind(socket, kind);
                // Only the authenticated control peer knows this fresh preface.
                stream
                    .io
                    .send_frame(candidates.nonce.to_string().as_bytes())
                    .await
                    .ok()?;
                let peer = ctx.noise.remote_public_key();
                return if controller {
                    direct_file_lane::authenticate_controller(stream, ctx.identity, peer, &binding)
                        .await
                        .ok()
                } else {
                    direct_file_lane::authenticate_target(
                        stream,
                        ctx.identity.clone(),
                        peer,
                        binding,
                    )
                    .await
                    .ok()
                };
            }
            None
        })
        .await
        .flatten()
}

async fn host_ready(
    ctx: &Negotiation<'_>,
    seq: &mut u64,
    stream: Option<DirectStream>,
) -> Result<Option<DirectStream>, DomainError> {
    let ready = ctx.recv(None).await?;
    host_confirm(ctx, seq, stream, ready).await
}
async fn host_confirm(
    ctx: &Negotiation<'_>,
    seq: &mut u64,
    stream: Option<DirectStream>,
    ready: agentlink_protocol::InnerMessage,
) -> Result<Option<DirectStream>, DomainError> {
    let MessageBody::FileLaneReady(peer) = ready.body else {
        return Err(invalid());
    };
    let stream = if peer.ready { stream } else { None };
    *seq += 1;
    ctx.send(
        ready.request_id,
        *seq,
        MessageBody::FileLaneReady(FileLaneReadyBody {
            ready: stream.is_some(),
        }),
    )
    .await?;
    Ok(stream)
}
async fn controller_ready(
    ctx: &Negotiation<'_>,
    seq: &mut u64,
    stream: Option<DirectStream>,
) -> Result<Option<DirectStream>, DomainError> {
    let id = RequestId::new();
    ctx.send(
        id,
        *seq,
        MessageBody::FileLaneReady(FileLaneReadyBody {
            ready: stream.is_some(),
        }),
    )
    .await?;
    *seq += 1;
    match ctx.recv(Some(id)).await?.body {
        MessageBody::FileLaneReady(FileLaneReadyBody { ready: true }) if stream.is_some() => {
            Ok(stream)
        }
        MessageBody::FileLaneReady(FileLaneReadyBody { ready: false }) => Ok(None),
        _ => Err(invalid()),
    }
}

pub(super) async fn host(
    ctx: &Negotiation<'_>,
    seq: &mut u64,
    routed: Option<&RoutedPrivateConfig>,
) -> Result<Option<DirectStream>, DomainError> {
    let scope = routed.map_or(Scope::Public, Scope::WithPrivate);
    host_with(
        ctx,
        seq,
        ctx.budget
            .attempt(Duration::from_secs(2), Offered::prepare(scope))
            .await
            .unwrap_or_else(Offered::empty),
        scope,
    )
    .await
}
async fn host_with(
    ctx: &Negotiation<'_>,
    seq: &mut u64,
    local: Offered,
    scope: Scope<'_>,
) -> Result<Option<DirectStream>, DomainError> {
    let id = RequestId::new();
    *seq += 1;
    ctx.send(
        id,
        *seq,
        MessageBody::PublicFileOffer(local.candidates.clone()),
    )
    .await?;
    let answer = ctx.recv(Some(id)).await?;
    let MessageBody::PublicFileAnswer(peer) = answer.body else {
        return Err(invalid());
    };
    if !local.candidates.endpoints.is_empty() {
        let (stream, ready) =
            direct_file_lane::accept_while_ready(local.accept(ctx, false, scope), async {
                ctx.recv(None).await.map(Some)
            })
            .await?;
        let stream = host_confirm(ctx, seq, stream, ready.ok_or_else(invalid)?).await?;
        if stream.is_some() {
            return Ok(stream);
        }
    }
    // If the target cannot accept, the controller may be the reachable side.
    if !peer.endpoints.is_empty() {
        let stream = connect(ctx, &peer, false, scope).await;
        return host_ready(ctx, seq, stream).await;
    }
    Ok(None)
}

pub(super) async fn controller(
    ctx: &Negotiation<'_>,
    seq: &mut u64,
    routed: Option<&RoutedPrivateConfig>,
) -> Result<Option<DirectStream>, DomainError> {
    let scope = routed.map_or(Scope::Public, Scope::WithPrivate);
    controller_with(
        ctx,
        seq,
        ctx.budget
            .attempt(Duration::from_secs(2), Offered::prepare(scope))
            .await
            .unwrap_or_else(Offered::empty),
        scope,
    )
    .await
}
async fn controller_with(
    ctx: &Negotiation<'_>,
    seq: &mut u64,
    local: Offered,
    scope: Scope<'_>,
) -> Result<Option<DirectStream>, DomainError> {
    let offer = ctx.recv(None).await?;
    let MessageBody::PublicFileOffer(peer) = offer.body else {
        return Err(invalid());
    };
    ctx.send(
        offer.request_id,
        *seq,
        MessageBody::PublicFileAnswer(local.candidates.clone()),
    )
    .await?;
    *seq += 1;
    if !peer.endpoints.is_empty() {
        let stream = connect(ctx, &peer, true, scope).await;
        let stream = controller_ready(ctx, seq, stream).await?;
        if stream.is_some() {
            return Ok(stream);
        }
    }
    if !local.candidates.endpoints.is_empty() {
        let stream = local.accept(ctx, true, scope).await;
        return controller_ready(ctx, seq, stream).await;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentlink_domain::{RouteId, SessionId};
    use agentlink_identity::{DeviceIdentity, NoiseInitiator, NoiseResponder};
    use agentlink_transport::NetworkPolicy;

    #[test]
    fn routed_private_requires_exact_local_peer_and_explicit_listen(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dial = RoutedPrivateConfig::parse(Some("192.168.4.2,fd12::123"), None).ok_or("dial")?;
        assert!(dial.listen.is_none());
        let scope = Scope::WithPrivate(&dial);
        assert!(scope.allows_dial("192.168.4.2:34900".parse()?));
        assert!(!scope.allows_dial("192.168.4.3:34900".parse()?));
        assert!(scope.allows_dial("[fd12::123]:34900".parse()?));
        assert!(!scope.allows_dial("192.168.4.2:22".parse()?));
        assert!(!Scope::Public.allows("192.168.4.2:34900".parse()?));
        for h in [
            "192.168.4.0/24",
            "host.example",
            "127.0.0.1",
            "169.254.169.254",
            "192.168.4.255",
            "100.64.0.1",
            "::1",
            "::ffff:192.168.4.2",
            "fe80::1",
            "fd00:ec2::254",
            "224.1.1.1",
        ] {
            assert!(RoutedPrivateConfig::parse(Some(h), None).is_none(), "{h}");
        }
        assert!(RoutedPrivateConfig::parse(None, Some("1")).is_some());
        assert!(RoutedPrivateConfig::parse(None, Some("192.168.4.2:0")).is_some());
        assert!(RoutedPrivateConfig::parse(None, Some("0.0.0.0:34900")).is_none());
        assert!(RoutedPrivateConfig::parse(None, None).is_none());
        for policy in [
            NetworkPolicy::Auto,
            NetworkPolicy::LanDirect,
            NetworkPolicy::RelayOnly,
            NetworkPolicy::Enterprise,
            NetworkPolicy::Offline,
        ] {
            assert!(RoutedPrivateConfig::from_policy(policy).is_none());
        }
        let offer = |endpoints: Vec<SocketAddr>| PublicFileCandidates {
            endpoints,
            nonce: RequestId::new(),
        };
        assert!(valid_offer(
            &offer(vec!["192.168.4.2:34900".parse()?]),
            scope
        ));
        assert!(!valid_offer(
            &offer(vec!["192.168.4.2:34900".parse()?]),
            Scope::Public
        ));
        assert!(!valid_offer(
            &offer(vec![
                "192.168.4.2:34900".parse()?,
                "192.168.4.2:34901".parse()?
            ]),
            scope
        ));
        assert!(!valid_offer(
            &offer(vec!["192.168.4.255:34900".parse()?]),
            scope
        ));
        assert!(!valid_offer(
            &offer(vec!["[fd12::123%2]:34900".parse()?]),
            scope
        ));
        Ok(())
    }

    #[test]
    fn public_ip_filters_and_explicit_binding_are_fail_closed(
    ) -> Result<(), Box<dyn std::error::Error>> {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "100.64.1.1",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "::",
            "::1",
            "::ffff:8.8.8.8",
            "fe80::1",
            "fc00::1",
            "ff02::1",
            "2001:db8::1",
            "2001::1",
            "2002::1",
            "3fff::1",
        ] {
            assert!(!public_ip(ip.parse()?), "{ip}");
        }
        for ip in ["8.8.8.8", "2606:4700::1", "2400:3200::1"] {
            assert!(public_ip(ip.parse()?), "{ip}");
        }
        let ips = ["192.168.1.5".parse()?, "2606:4700::1".parse()?];
        assert!(configured_pair("192.168.1.5:34900", Some("8.8.8.8:34900"), &ips).is_some());
        assert!(configured_pair("[2606:4700::1]:34900", None, &ips).is_some());
        for (bind, advertise) in [
            ("0.0.0.0:34900", Some("8.8.8.8:34900")),
            ("192.168.1.6:34900", Some("8.8.8.8:34900")),
            ("192.168.1.5:22", Some("8.8.8.8:34900")),
            ("192.168.1.5:34900", Some("127.0.0.1:34900")),
            ("192.168.1.5:34900", Some("[2606:4700::1]:34900")),
            ("192.168.1.5:34900", None),
            ("localhost:34900", Some("8.8.8.8:34900")),
        ] {
            assert!(configured_pair(bind, advertise, &ips).is_none(), "{bind}");
        }
        Ok(())
    }

    async fn fixture(address: &str) -> Result<Offered, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind(address).await?;
        let mut offer = Offered::empty();
        offer.candidates.endpoints.push(listener.local_addr()?);
        offer.listeners.push(listener);
        Ok(offer)
    }

    #[tokio::test]
    async fn routed_listener_discards_incidental_probe_then_accepts_authenticated_reverse(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use agentlink_transport::{FaultProfile, InMemoryTransport};
        let a = DeviceIdentity::generate()?;
        let b = DeviceIdentity::generate()?;
        let mut init = NoiseInitiator::new(&a)?;
        let mut resp = NoiseResponder::new(&b)?;
        resp.read_msg1(&init.write_msg1(b"fixture")?)?;
        init.read_msg2(&resp.write_msg2(b"fixture")?)?;
        let (msg, an) = init.write_msg3_and_finish(b"fixture")?;
        let (_, bn) = resp.read_msg3_and_finish(&msg)?;
        let (at, bt) = InMemoryTransport::pair(8, FaultProfile::default(), FaultProfile::default());
        let route = RouteId::new();
        let session = SessionId::new();
        let ac = Negotiation {
            transport: &at,
            noise: &an,
            route,
            session,
            identity: &a,
            budget: crate::direct_file_lane::DirectBudget::new(),
        };
        let bc = Negotiation {
            transport: &bt,
            noise: &bn,
            route,
            session,
            identity: &b,
            budget: crate::direct_file_lane::DirectBudget::new(),
        };
        let offered = fixture("127.0.0.1:0").await?;
        let candidates = offered.candidates.clone();
        let endpoint = candidates.endpoints[0];
        let bind = candidate_binding(
            &ac,
            candidates.nonce,
            endpoint,
            true,
            DirectFileKind::RoutedPrivateTcp,
        );
        assert_ne!(
            bind,
            candidate_binding(
                &ac,
                candidates.nonce,
                endpoint,
                false,
                DirectFileKind::RoutedPrivateTcp
            )
        );
        assert_ne!(
            bind,
            candidate_binding(
                &ac,
                RequestId::new(),
                endpoint,
                true,
                DirectFileKind::RoutedPrivateTcp
            )
        );
        assert_ne!(
            bind,
            candidate_binding(
                &ac,
                candidates.nonce,
                endpoint,
                true,
                DirectFileKind::PublicTcp
            )
        );
        let (accepted, dialed) =
            tokio::join!(offered.accept(&ac, true, Scope::RoutedFixture), async {
                let wrong = DirectStream::tcp_kind(
                    TcpStream::connect(endpoint).await?,
                    DirectFileKind::RoutedPrivateTcp,
                );
                wrong.io.send_frame(b"wrong preface").await?;
                assert!(timeout(Duration::from_secs(2), wrong.io.recv_frame())
                    .await?
                    .is_err());
                // Incidental client that connects but sends no bytes; no identity
                // disclosure, and the queued approved peer is still accepted.
                let idle = DirectStream::tcp_kind(
                    TcpStream::connect(endpoint).await?,
                    DirectFileKind::RoutedPrivateTcp,
                );
                let established = connect(&bc, &candidates, false, Scope::RoutedFixture).await;
                assert!(timeout(Duration::from_secs(2), idle.io.recv_frame())
                    .await?
                    .is_err());
                Ok::<_, Box<dyn std::error::Error>>(established)
            });
        assert_eq!(
            accepted.as_ref().map(|s| s.kind),
            Some(DirectFileKind::RoutedPrivateTcp)
        );
        assert_eq!(
            dialed?.as_ref().map(|s| s.kind),
            Some(DirectFileKind::RoutedPrivateTcp)
        );
        Ok(())
    }

    #[tokio::test]
    async fn production_scope_never_dials_loopback_and_listener_rejects_wrong_preface(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use agentlink_transport::{FaultProfile, InMemoryTransport};
        let a = DeviceIdentity::generate()?;
        let b = DeviceIdentity::generate()?;
        let mut init = NoiseInitiator::new(&a)?;
        let mut resp = NoiseResponder::new(&b)?;
        resp.read_msg1(&init.write_msg1(b"fixture")?)?;
        init.read_msg2(&resp.write_msg2(b"fixture")?)?;
        let (msg, an) = init.write_msg3_and_finish(b"fixture")?;
        let (_, bn) = resp.read_msg3_and_finish(&msg)?;
        let (at, bt) = InMemoryTransport::pair(8, FaultProfile::default(), FaultProfile::default());
        let route = RouteId::new();
        let session = SessionId::new();
        let ac = Negotiation {
            transport: &at,
            noise: &an,
            route,
            session,
            identity: &a,
            budget: crate::direct_file_lane::DirectBudget::new(),
        };
        let bc = Negotiation {
            transport: &bt,
            noise: &bn,
            route,
            session,
            identity: &b,
            budget: crate::direct_file_lane::DirectBudget::new(),
        };
        let offered = fixture("127.0.0.1:0").await?;
        assert!(connect(&ac, &offered.candidates, true, Scope::Public)
            .await
            .is_none());
        let addr = offered.candidates.endpoints[0];
        let (accepted, result) = tokio::join!(offered.accept(&bc, false, Scope::Fixture), async {
            let socket = TcpStream::connect(addr).await?;
            let wrong = DirectStream::tcp_kind(socket, DirectFileKind::PublicTcp);
            wrong.io.send_frame(b"wrong preface").await?;
            Ok::<_, Box<dyn std::error::Error>>(wrong.io.recv_frame().await.is_err())
        });
        assert!(accepted.is_none());
        assert!(result?);
        Ok(())
    }
}
