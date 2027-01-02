//! Optional reliable ordered, data-only RTC adapter for the existing direct lane.
//! No TURN unless both peers explicitly opt in; no arbitrary media. Production scope is restricted
//! to public addresses; loopback scopes are opt-in test fixtures only. This
//! returns bounded frames, not an authenticated AgentLink file/network grant.
#[cfg(feature = "rtc-local-fixtures")]
#[doc(hidden)]
pub mod loopback_switch;
mod recovery;
use self::recovery::{PathGate, PathReadiness};
use crate::direct_frames::{
    balanced_candidates, invalid, network, public_ip, public_ipv4, public_ipv6, FrameIo,
    MAX_CANDIDATES, MAX_FRAME,
};
use agentlink_domain::DomainError;
use async_trait::async_trait;
use bytes::Bytes;
use std::{
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{oneshot, Notify};
use tokio::time::timeout;
use webrtc::{
    api::{setting_engine::SettingEngine, APIBuilder},
    data::data_channel::DataChannel,
    data_channel::data_channel_init::RTCDataChannelInit,
    ice::{mdns::MulticastDnsMode, network_type::NetworkType},
    ice_transport::{ice_candidate_pair::RTCIceCandidatePair, ice_server::RTCIceServer},
    peer_connection::{
        configuration::RTCConfiguration, sdp::session_description::RTCSessionDescription,
        RTCPeerConnection,
    },
};

const MAX_SDP: usize = 16 * 1024;
const GATHER_TIMEOUT: Duration = Duration::from_secs(4);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Copy)]
pub enum Candidates {
    Public,
    PublicV4,
    PublicTurn,
    #[cfg(feature = "rtc-local-fixtures")]
    TurnRelayFixture,
    #[cfg(feature = "rtc-local-fixtures")]
    LocalFixture,
    #[cfg(feature = "rtc-local-fixtures")]
    LocalV6Fixture,
    #[cfg(feature = "rtc-local-fixtures")]
    NoPublicFixture,
}
impl Candidates {
    fn allows(self, ip: IpAddr) -> bool {
        match self {
            Self::Public | Self::PublicTurn => public_ip(ip),
            Self::PublicV4 => matches!(ip, IpAddr::V4(ip) if public_ipv4(ip)),
            #[cfg(feature = "rtc-local-fixtures")]
            Self::TurnRelayFixture => public_ip(ip),
            #[cfg(feature = "rtc-local-fixtures")]
            Self::LocalFixture => ip.is_ipv4() && ip.is_loopback(),
            #[cfg(feature = "rtc-local-fixtures")]
            Self::LocalV6Fixture => ip.is_ipv6() && ip.is_loopback(),
            #[cfg(feature = "rtc-local-fixtures")]
            Self::NoPublicFixture => public_ip(ip),
        }
    }
    pub fn allows_turn(self) -> bool {
        match self {
            Self::PublicTurn => true,
            #[cfg(feature = "rtc-local-fixtures")]
            Self::TurnRelayFixture => true,
            _ => false,
        }
    }
    fn force_turn(self) -> bool {
        #[cfg(feature = "rtc-local-fixtures")]
        if matches!(self, Self::TurnRelayFixture) {
            return true;
        }
        false
    }
    pub fn permits_ipv6(self) -> bool {
        match self {
            Self::Public | Self::PublicTurn => true,
            #[cfg(feature = "rtc-local-fixtures")]
            Self::TurnRelayFixture => true,
            Self::PublicV4 => false,
            #[cfg(feature = "rtc-local-fixtures")]
            Self::LocalV6Fixture => true,
            #[cfg(feature = "rtc-local-fixtures")]
            Self::LocalFixture | Self::NoPublicFixture => false,
        }
    }
}

// Only one reliable data-only m-line; no ICE trickle, remote redirection,
// TURN candidates unless mutually enabled, multicast DNS or arbitrary media. Sanitize local generated
// candidates; reject untrusted remote candidates rather than silently probe.
fn candidate_address(value: &str, candidates: Candidates) -> Option<IpAddr> {
    let fields: Vec<_> = value.split_ascii_whitespace().collect();
    if fields.len() < 8
        || fields[1] != "1"
        || !fields[2].eq_ignore_ascii_case("udp")
        || !fields[5].parse::<u16>().is_ok_and(|p| p >= 1024)
        || fields[6] != "typ"
        || !(matches!(fields[7], "host" | "srflx")
            || candidates.allows_turn() && fields[7] == "relay")
    {
        return None;
    }
    fields[4]
        .parse::<IpAddr>()
        .ok()
        .filter(|ip| candidates.allows(*ip))
}
fn bounded_sdp(sdp: &str, candidates: Candidates, local: bool) -> Result<String, DomainError> {
    if sdp.len() > MAX_SDP || sdp.contains('\0') {
        return Err(invalid());
    }
    // Local gather order is library/OS dependent. A busy IPv4 interface must
    // not consume all four slots before an available IPv6 candidate appears.
    let selected = if local {
        let valid: Vec<_> = sdp
            .lines()
            .enumerate()
            .filter_map(|(i, line)| {
                let value = line.strip_prefix("a=candidate:")?;
                if candidates.force_turn() && value.split_ascii_whitespace().nth(7) != Some("relay")
                {
                    return None;
                }
                candidate_address(value, candidates).map(|ip| (i, ip))
            })
            .collect();
        let ips: Vec<_> = valid.iter().map(|(_, ip)| *ip).collect();
        let mut indexes = balanced_candidates(&ips)
            .into_iter()
            .map(|i| valid[i].0)
            .collect::<Vec<_>>();
        if candidates.allows_turn() {
            let relayed = valid.iter().find(|(i, _)| {
                sdp.lines()
                    .nth(*i)
                    .is_some_and(|line| line.split_ascii_whitespace().nth(7) == Some("relay"))
            });
            if let Some((i, _)) = relayed {
                if !indexes.contains(i) {
                    if indexes.len() >= MAX_CANDIDATES {
                        indexes.pop();
                    }
                    indexes.push(*i);
                }
            }
        }
        indexes
    } else {
        Vec::new()
    };
    let mut output = String::new();
    let mut count = 0;
    let mut media = 0;
    for (index, line) in sdp.lines().enumerate() {
        if line.len() > 2048 {
            return Err(invalid());
        }
        if line.starts_with("m=") {
            media += 1;
            if line != "m=application 9 UDP/DTLS/SCTP webrtc-datachannel" {
                return Err(invalid());
            }
        }
        if line.starts_with("a=remote-candidates:") {
            return Err(invalid());
        }
        if line.starts_with("c=")
            && line != "c=IN IP4 0.0.0.0"
            && !(candidates.permits_ipv6() && line == "c=IN IP6 ::")
        {
            return Err(invalid());
        }
        if let Some(value) = line.strip_prefix("a=candidate:") {
            if local && !selected.contains(&index) {
                continue;
            }
            if candidate_address(value, candidates).is_none() || count >= MAX_CANDIDATES {
                return Err(invalid());
            }
            count += 1;
        }
        output.push_str(line);
        output.push_str("\r\n");
    }
    if media != 1 || count == 0 || output.len() > MAX_SDP {
        return Err(invalid());
    }
    Ok(output)
}

struct PeerGuard {
    pc: Arc<RTCPeerConnection>,
    closed: AtomicBool,
    path: PathGate,
}
impl PeerGuard {
    async fn close(&self) {
        self.path.close();
        if !self.closed.swap(true, Ordering::AcqRel) {
            let pc = self.pc.clone();
            // A caller may time out while closing; the spawned close continues.
            let _ = tokio::spawn(async move {
                let _ = pc.close().await;
            })
            .await;
        }
    }
}
impl Drop for PeerGuard {
    fn drop(&mut self) {
        self.path.close();
        if !self.closed.swap(true, Ordering::AcqRel) {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let pc = self.pc.clone();
                handle.spawn(async move {
                    let _ = pc.close().await;
                });
            }
        }
    }
}

pub struct RtcPeer {
    guard: Arc<PeerGuard>,
    opened: oneshot::Receiver<Option<Arc<DataChannel>>>,
    candidates: Candidates,
}
// Callers derive this from the configured relay's verified health response.
// Even misuse of the low-level adapter must not turn on TURN or TCP relaying.
fn valid_stun_uri(value: &str) -> bool {
    let Some(server) = value.strip_prefix("stun:") else {
        return false;
    };
    if server.is_empty()
        || server.len() > 260
        || server.contains(['/', '?', '#', '@', '%', '\\'])
        || !server.is_ascii()
        || server
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return false;
    }
    // Parse the authority with the same URL rules that the configured relay
    // uses (including bracketed IPv6, IDNA and fully-qualified host names).
    reqwest::Url::parse(&format!("http://{server}/")).is_ok_and(|url| {
        url.has_host()
            && url.port().is_some_and(|port| port >= 1024)
            && url.username().is_empty()
            && url.password().is_none()
    })
}
impl RtcPeer {
    pub async fn create(stun: Option<&str>, candidates: Candidates) -> Result<Self, DomainError> {
        Self::create_with_turn(stun, candidates, None).await
    }
    pub async fn create_with_turn(
        stun: Option<&str>,
        candidates: Candidates,
        turn: Option<&crate::relay_client::TurnConfig>,
    ) -> Result<Self, DomainError> {
        if candidates.allows_turn() != turn.is_some() {
            return Err(invalid());
        }
        if let Some(config) = turn {
            config.validate()?;
        }

        if stun.is_some_and(|uri| !valid_stun_uri(uri)) {
            return Err(invalid());
        }
        let mut settings = SettingEngine::default();
        settings.detach_data_channels();
        let mut types = vec![NetworkType::Udp4];
        if candidates.permits_ipv6() {
            types.push(NetworkType::Udp6);
        }
        settings.set_network_types(types);
        settings.set_ice_multicast_dns_mode(MulticastDnsMode::Disabled);
        settings.set_ice_timeouts(
            Some(Duration::from_secs(4)),
            Some(Duration::from_secs(4)),
            Some(Duration::from_secs(2)),
        );
        settings.set_ip_filter(Box::new(move |ip| match ip {
            IpAddr::V4(ip) => match candidates {
                Candidates::Public | Candidates::PublicV4 | Candidates::PublicTurn => {
                    ip.is_private() || public_ipv4(ip)
                }
                #[cfg(feature = "rtc-local-fixtures")]
                Candidates::TurnRelayFixture => ip.is_private() || public_ipv4(ip),
                #[cfg(feature = "rtc-local-fixtures")]
                Candidates::LocalFixture | Candidates::NoPublicFixture => ip.is_loopback(),
                #[cfg(feature = "rtc-local-fixtures")]
                Candidates::LocalV6Fixture => false,
            },
            IpAddr::V6(ip) => match candidates {
                Candidates::Public | Candidates::PublicTurn => public_ipv6(ip),
                #[cfg(feature = "rtc-local-fixtures")]
                Candidates::TurnRelayFixture => public_ipv6(ip),
                #[cfg(feature = "rtc-local-fixtures")]
                Candidates::LocalV6Fixture => ip.is_loopback(),
                _ => false,
            },
        }));
        #[cfg(feature = "rtc-local-fixtures")]
        if matches!(
            candidates,
            Candidates::LocalFixture | Candidates::LocalV6Fixture | Candidates::NoPublicFixture
        ) {
            settings.set_include_loopback_candidate(true);
        }
        let api = APIBuilder::new().with_setting_engine(settings).build();
        let mut ice_servers: Vec<_> = stun
            .map(|url| RTCIceServer {
                urls: vec![url.to_owned()],
                ..Default::default()
            })
            .into_iter()
            .collect();
        if let Some(config) = turn {
            ice_servers.push(config.ice_server().await?);
        }
        let pc = Arc::new(
            api.new_peer_connection(RTCConfiguration {
                ice_servers,
                ice_transport_policy:if candidates.force_turn(){webrtc::peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy::Relay}else{webrtc::peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy::All},
                ..Default::default()
            })
            .await
            .map_err(|_| network())?,
        );
        let path = PathGate::new();
        let observer = path.clone();
        pc.on_ice_connection_state_change(Box::new(move |state| {
            observer.observe(state);
            Box::pin(async {})
        }));
        let guard = Arc::new(PeerGuard {
            path,
            pc,
            closed: AtomicBool::new(false),
        });
        guard.pc.on_data_channel(Box::new(|channel| {
            Box::pin(async move {
                // This application creates one out-of-band channel; unsolicited
                // in-band channels are never admitted.
                let _ = channel.close().await;
            })
        }));
        // Out-of-band negotiated single channel: no extra DCEP channels are
        // required. Both sides independently create exactly stream 0.
        let channel = guard
            .pc
            .create_data_channel(
                "devbridge-file-v1",
                Some(RTCDataChannelInit {
                    ordered: Some(true),
                    negotiated: Some(0),
                    protocol: Some("devbridge-file-v1".into()),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|_| network())?;
        let (tx, opened) = oneshot::channel();
        let weak = Arc::downgrade(&channel);
        channel.on_open(Box::new(move || {
            Box::pin(async move {
                let result = if let Some(channel) = weak.upgrade() {
                    channel.detach().await.ok()
                } else {
                    None
                };
                let _ = tx.send(result);
            })
        }));
        Ok(Self {
            guard,
            opened,
            candidates,
        })
    }

    async fn local(&self, description: RTCSessionDescription) -> Result<String, DomainError> {
        let mut complete = self.guard.pc.gathering_complete_promise().await;
        self.guard
            .pc
            .set_local_description(description)
            .await
            .map_err(|_| network())?;
        let _ = timeout(GATHER_TIMEOUT, complete.recv()).await;
        let desc = self
            .guard
            .pc
            .local_description()
            .await
            .ok_or_else(network)?;
        bounded_sdp(&desc.sdp, self.candidates, true)
    }
    pub async fn offer(&self) -> Result<String, DomainError> {
        let offer = self
            .guard
            .pc
            .create_offer(None)
            .await
            .map_err(|_| network())?;
        self.local(offer).await
    }
    pub async fn answer(&self, sdp: &str) -> Result<String, DomainError> {
        let offer = RTCSessionDescription::offer(bounded_sdp(sdp, self.candidates, false)?)
            .map_err(|_| invalid())?;
        self.guard
            .pc
            .set_remote_description(offer)
            .await
            .map_err(|_| network())?;
        let answer = self
            .guard
            .pc
            .create_answer(None)
            .await
            .map_err(|_| network())?;
        self.local(answer).await
    }
    pub async fn accept_answer(&self, sdp: &str) -> Result<(), DomainError> {
        let answer = RTCSessionDescription::answer(bounded_sdp(sdp, self.candidates, false)?)
            .map_err(|_| invalid())?;
        self.guard
            .pc
            .set_remote_description(answer)
            .await
            .map_err(|_| network())
    }
    pub async fn into_frames(self) -> Result<Arc<dyn FrameIo>, DomainError> {
        Ok(self.into_frames_with_kind().await?.0)
    }
    pub async fn into_frames_with_kind(
        self,
    ) -> Result<(Arc<dyn FrameIo>, crate::DirectFileKind), DomainError> {
        let channel = timeout(CONNECT_TIMEOUT, self.opened)
            .await
            .map_err(|_| network())?
            .ok()
            .flatten()
            .ok_or_else(network)?;
        // The nominated pair must actually be UDP; relay endpoints require explicit TURN scope. Remote
        // peer-reflexive addresses must obey the same target policy as SDP.
        let mut readiness = self.guard.path.subscribe();
        let epoch = timeout(CONNECT_TIMEOUT, readiness.ready())
            .await
            .map_err(|_| network())??;
        let ice = self.guard.pc.sctp().transport();
        let selected = ice
            .ice_transport()
            .get_selected_candidate_pair()
            .await
            .ok_or_else(network)?;
        // ICE can renominate without a disconnected callback. Never accept a new
        // tuple on this authenticated lane; a new lane goes through negotiation.
        let pinned = selected.clone();
        let path = self.guard.path.clone();
        ice.ice_transport()
            .on_selected_candidate_pair_change(Box::new(move |pair| {
                if pair != pinned {
                    path.close();
                }
                Box::pin(async {})
            }));
        let stats = self.guard.pc.get_stats().await;
        let kind = nominated_kind(&stats, self.candidates).ok_or_else(invalid)?;
        if !readiness.still_ready(epoch)
            || ice
                .ice_transport()
                .get_selected_candidate_pair()
                .await
                .as_ref()
                != Some(&selected)
        {
            return Err(invalid());
        }
        let notify = Arc::new(Notify::new());
        let low = Arc::clone(&notify);
        channel.set_buffered_amount_low_threshold(2 * MAX_FRAME);
        channel.on_buffered_amount_low(Box::new(move || {
            let low = low.clone();
            Box::pin(async move {
                low.notify_one();
            })
        }));
        Ok((
            Arc::new(RtcFrameIo {
                guard: self.guard,
                selected,
                verified_epoch: AtomicU64::new(epoch),
                channel,
                notify,
            }),
            kind,
        ))
    }
}
// The SDK hides the selected pair's fields. Check *all* nominated pairs
// (and require at least one); an unrelated allowed pair is not sufficient.
fn nominated_kind(
    stats: &webrtc::stats::StatsReport,
    scope: Candidates,
) -> Option<crate::DirectFileKind> {
    use webrtc::ice::candidate::{CandidatePairState, CandidateType};
    use webrtc::stats::StatsReportType;
    let mut found = false;
    let mut turn = false;
    for report in stats.reports.values() {
        let StatsReportType::CandidatePair(pair) = report else {
            continue;
        };
        if !pair.nominated || pair.state != CandidatePairState::Succeeded {
            continue;
        }
        let Some(StatsReportType::LocalCandidate(local)) =
            stats.reports.get(&pair.local_candidate_id)
        else {
            return None;
        };
        let Some(StatsReportType::RemoteCandidate(remote)) =
            stats.reports.get(&pair.remote_candidate_id)
        else {
            return None;
        };
        let relayed = local.candidate_type == CandidateType::Relay
            || remote.candidate_type == CandidateType::Relay;
        if (relayed && !scope.allows_turn())
            || (local.candidate_type == CandidateType::Relay
                && !local.ip.parse::<IpAddr>().is_ok_and(|ip| scope.allows(ip)))
            || local.network_type != remote.network_type
            || !(remote.network_type == NetworkType::Udp4
                || (scope.permits_ipv6() && remote.network_type == NetworkType::Udp6))
            || !remote.ip.parse::<IpAddr>().is_ok_and(|ip| scope.allows(ip))
        {
            return None;
        }
        found = true;
        turn |= relayed;
    }
    found.then_some(if turn {
        crate::DirectFileKind::TurnRelay
    } else {
        crate::DirectFileKind::P2p
    })
}

struct RtcFrameIo {
    guard: Arc<PeerGuard>,
    selected: RTCIceCandidatePair,
    verified_epoch: AtomicU64,
    channel: Arc<DataChannel>,
    notify: Arc<Notify>,
}
impl RtcFrameIo {
    // Each guard belongs to just this negotiated peer/channel. No new ICE
    // credentials, file references or remote actions are issued by recovery.
    async fn ready(&self, state: &mut PathReadiness) -> Result<(), DomainError> {
        loop {
            let epoch = state.ready().await?;
            if self.verified_epoch.load(Ordering::Acquire) == epoch {
                return Ok(());
            }
            let selected = self
                .guard
                .pc
                .sctp()
                .transport()
                .ice_transport()
                .get_selected_candidate_pair()
                .await;
            if !state.still_ready(epoch) {
                continue;
            }
            if selected.as_ref() != Some(&self.selected) {
                self.guard.path.close();
                return Err(network());
            }
            self.verified_epoch.store(epoch, Ordering::Release);
            return Ok(());
        }
    }
}

#[async_trait]
impl FrameIo for RtcFrameIo {
    async fn send_frame(&self, data: &[u8]) -> Result<(), DomainError> {
        if data.is_empty() || data.len() > MAX_FRAME {
            return Err(invalid());
        }
        // Bound outstanding SCTP send buffering in addition to the common
        // two-frame receive queue and end-to-end durable ACK window.
        let mut state = self.guard.path.subscribe();
        loop {
            self.ready(&mut state).await?;
            let signal = self.notify.notified();
            tokio::pin!(signal);
            signal.as_mut().enable();
            if self.channel.buffered_amount() <= 2 * MAX_FRAME {
                break;
            }
            tokio::select! {
                () = &mut signal => (),
                changed = state.changed() => changed?,
            }
        }
        let n = self
            .channel
            .write_data_channel(&Bytes::copy_from_slice(data), false)
            .await
            .map_err(|_| network())?;
        if n != data.len() {
            return Err(network());
        }
        // No reference has been published yet. Wait without sending the
        // buffer a second time if ICE reported a cut during this SDK write.
        self.ready(&mut state).await
    }
    async fn recv_frame(&self) -> Result<Vec<u8>, DomainError> {
        let mut data = vec![0; MAX_FRAME + 1];
        let mut state = self.guard.path.subscribe();
        let (n, is_string) = {
            // Retain this one read across short outages, but allow close or a
            // permanent outage to wake a reader even when no datagram arrives.
            let read = self.channel.read_data_channel(&mut data);
            tokio::pin!(read);
            loop {
                self.ready(&mut state).await?;
                tokio::select! {
                    biased;
                    changed = state.changed() => changed?,
                    frame = &mut read => break frame.map_err(|_| network())?,
                };
            }
        };
        if n == 0 {
            return Err(network());
        }
        if is_string || n > MAX_FRAME {
            return Err(invalid());
        }
        self.ready(&mut state).await?;
        data.truncate(n);
        Ok(data)
    }
    async fn close(&self) {
        self.guard.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    #[test]
    fn rtc_uses_only_routed_stun_uri_or_none() {
        for url in [
            "stun:relay.example:3478",
            "stun:relay.example.:3478",
            "stun:127.0.0.1:3478",
            "stun:[::1]:3478",
        ] {
            assert!(valid_stun_uri(url));
        }
        for url in [
            "turn:relay.example:3478",
            "stun:relay.example:3478?transport=tcp",
            "stun:user@relay.example:3478",
            "stun:relay.example:0",
            "stun:relay.example:3478/path",
        ] {
            assert!(!valid_stun_uri(url));
        }
    }
    #[test]
    fn candidate_filter_rejects_private_and_special_use() {
        for ip in [
            "127.0.0.1",
            "169.254.1.2",
            "10.0.0.4",
            "224.0.0.1",
            "100.64.0.2",
            "192.0.2.1",
            "198.18.1.1",
            "0.0.0.0",
        ] {
            assert!(!ip.parse::<Ipv4Addr>().is_ok_and(public_ipv4), "{ip}");
        }
        assert!(public_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
    }
    #[test]
    fn dual_stack_sdp_preserves_ipv6_when_ipv4_gathered_first(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut sdp = "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n".to_owned();
        for i in 1..=5 {
            sdp.push_str(&format!(
                "a=candidate:{i} 1 udp 100 8.8.8.{i} 12345 typ host\r\n"
            ));
        }
        sdp.push_str("a=candidate:6 1 udp 100 2606:4700::1 12345 typ host\r\n");
        let selected = bounded_sdp(&sdp, Candidates::Public, true)?;
        assert_eq!(selected.matches("a=candidate:").count(), 4);
        assert!(selected.contains("2606:4700::1"));
        assert!(bounded_sdp(&selected, Candidates::Public, false).is_ok());
        assert!(bounded_sdp(&selected, Candidates::PublicV4, false).is_err());
        Ok(())
    }
}

#[cfg(all(test, feature = "rtc-local-fixtures"))]
mod recovery_tests;

#[cfg(test)]
mod turn_candidates {
    use super::*;
    #[test]
    fn relay_candidates_require_explicit_turn_scope() {
        let relay = "1 1 udp 123 1.2.3.4 50000 typ relay raddr 0.0.0.0 rport 0";
        assert!(candidate_address(relay, Candidates::Public).is_none());
        assert!(candidate_address(relay, Candidates::PublicTurn).is_some());
        assert!(candidate_address(
            "1 1 udp 123 10.0.0.1 50000 typ relay",
            Candidates::PublicTurn
        )
        .is_none());
        assert!(candidate_address(
            "1 1 tcp 123 1.2.3.4 50000 typ relay",
            Candidates::PublicTurn
        )
        .is_none());
    }
}
