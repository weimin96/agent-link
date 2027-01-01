// Route the two actual ICE/DTLS/SCTP peers through a loopback UDP switch.
// Disconnect is detected by the SDK itself, not injected as a state transition.
use super::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tokio::net::UdpSocket;
use webrtc::ice_transport::ice_connection_state::RTCIceConnectionState;

type FixtureResult<T> = Result<T, Box<dyn std::error::Error>>;

fn through_switch(sdp: &str, port: u16) -> Result<(String, SocketAddr), &'static str> {
    let mut endpoint = None;
    let mut lines = Vec::new();
    let new_port = port.to_string();
    for line in sdp.lines() {
        if line.starts_with("a=candidate:") {
            let mut fields: Vec<_> = line.split_ascii_whitespace().collect();
            if fields.get(4) != Some(&"127.0.0.1") || endpoint.is_some() {
                return Err("expected one loopback candidate");
            }
            let original = fields
                .get(5)
                .ok_or("candidate port")?
                .parse::<u16>()
                .map_err(|_| "port")?;
            endpoint = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), original));
            fields[5] = &new_port;
            lines.push(fields.join(" "));
        } else {
            lines.push(line.to_owned());
        }
    }
    Ok((
        format!("{}\r\n", lines.join("\r\n")),
        endpoint.ok_or("no candidate")?,
    ))
}

async fn until_disconnected(pc: &RTCPeerConnection) -> FixtureResult<()> {
    timeout(Duration::from_secs(12), async {
        let mut tick = tokio::time::interval(Duration::from_millis(15));
        loop {
            if pc.ice_connection_state() == RTCIceConnectionState::Disconnected {
                break;
            }
            tick.tick().await;
        }
    })
    .await?;
    Ok(())
}

/// Isolated fixture for both the transport and the application's real auth entry point.
/// A loss toggles packet delivery only; the SDK detects disconnection naturally.
pub struct LoopbackCut {
    cut: Arc<AtomicBool>,
    pc: Arc<RTCPeerConnection>,
    runner: tokio::task::JoinHandle<()>,
}
impl Drop for LoopbackCut {
    fn drop(&mut self) {
        self.runner.abort();
    }
}
impl LoopbackCut {
    pub async fn disconnect(&self) -> FixtureResult<()> {
        self.cut.store(true, Ordering::Release);
        until_disconnected(&self.pc).await
    }
    pub fn resume(&self) {
        self.cut.store(false, Ordering::Release);
    }
}
type Pair = (Arc<dyn FrameIo>, Arc<dyn FrameIo>, LoopbackCut);
pub async fn pair() -> FixtureResult<Pair> {
    let a = RtcPeer::create(None, Candidates::LocalFixture).await?;
    let b = RtcPeer::create(None, Candidates::LocalFixture).await?;
    let pc = Arc::clone(&a.guard.pc);
    let switch = UdpSocket::bind("127.0.0.1:0").await?;
    let port = switch.local_addr()?.port();
    let (offer, left) = through_switch(&a.offer().await?, port)?;
    let (answer, right) = through_switch(&b.answer(&offer).await?, port)?;
    let cut = Arc::new(AtomicBool::new(false));
    let dropped = cut.clone();
    let switch = tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok((n, src)) = switch.recv_from(&mut buf).await {
            if dropped.load(Ordering::Acquire) {
                continue;
            }
            let dst = if src == left {
                right
            } else if src == right {
                left
            } else {
                break;
            };
            if switch.send_to(&buf[..n], dst).await.is_err() {
                break;
            }
        }
    });
    let run = LoopbackCut {
        cut,
        pc,
        runner: switch,
    };
    a.accept_answer(&answer).await?;
    let (a, b) = tokio::try_join!(a.into_frames(), b.into_frames())?;
    Ok((a, b, run))
}
