//! Live per-grant data channel. The caller owns target authorization, Noise
//! authentication, encryption and immediate teardown. This module has no API to
//! resolve destinations, open services, or issue local permissions.
use crate::{NetworkPolicy, RelayHttpClient};
use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId, RouteId, SessionId};
use futures_util::{
    stream::{SplitSink, SplitStream},
    SinkExt, StreamExt,
};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use serde::{Deserialize, Deserializer};
use std::{fmt, time::Duration};
use tokio_tungstenite::{
    tungstenite::{protocol::WebSocketConfig, Message},
    WebSocketStream,
};
use uuid::Uuid;

pub const MAX_LANE_FRAME: usize = 65_535;
type Link = WebSocketStream<reqwest::Upgraded>;

/// Returned once to this side of a freshly created/claimed route. Not serializable.
#[derive(Clone)]
pub struct NetworkLaneCredential {
    value: Uuid,
    bound: Option<(String, RouteId, DeviceId)>,
}
impl<'de> Deserialize<'de> for NetworkLaneCredential {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self {
            value: Uuid::deserialize(d)?,
            bound: None,
        })
    }
}
impl fmt::Debug for NetworkLaneCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[PRIVATE LANE CREDENTIAL]")
    }
}
impl NetworkLaneCredential {
    pub(crate) fn bind(&mut self, client: &RelayHttpClient, route: RouteId, device: DeviceId) {
        self.bound = Some((client.base_url().to_owned(), route, device));
    }
    pub(crate) fn control_headers(
        &self,
        client: &RelayHttpClient,
        route: RouteId,
        local: DeviceId,
    ) -> Result<HeaderMap, DomainError> {
        client.ensure_remembered_transport()?;
        if !self
            .bound
            .as_ref()
            .is_some_and(|(origin, r, d)| origin == client.base_url() && *r == route && *d == local)
        {
            return Err(denied());
        }
        let mut h = HeaderMap::new();
        let mut v = HeaderValue::from_str(&self.value.to_string()).map_err(|_| invalid())?;
        v.set_sensitive(true);
        // Stable v1 header understood by deployed relays.
        h.insert("x-agentlink-network-control", v);
        Ok(h)
    }
}
pub struct NetworkLane(Link);
pub struct NetworkLaneReader(SplitStream<Link>);
pub struct NetworkLaneWriter(SplitSink<Link, Message>);
fn invalid() -> DomainError {
    DomainError::new(ErrorCode::ProtocolViolation, "Invalid network lane frame")
}
fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::NetworkFailure, "Network lane disconnected")
}
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "Network forwarding not authorized for this connection",
    )
}
impl NetworkLane {
    /// Returns only when both independently credentialed peers join the same grant.
    #[allow(clippy::too_many_arguments)]
    pub async fn connect(
        client: &RelayHttpClient,
        policy: NetworkPolicy,
        route: RouteId,
        session: SessionId,
        local: DeviceId,
        peer: DeviceId,
        grant: RequestId,
        credential: &NetworkLaneCredential,
    ) -> Result<Self, DomainError> {
        client.ensure_remembered_transport()?;
        if !policy.allows_remote_tools()
            || local == peer
            || !credential.bound.as_ref().is_some_and(|(origin, r, d)| {
                origin == client.base_url() && *r == route && *d == local
            })
        {
            return Err(denied());
        }
        let mut url = reqwest::Url::parse(client.base_url()).map_err(|_| invalid())?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid());
        }
        let ws = match url.scheme() {
            "http" => "ws",
            "https" => "wss",
            _ => return Err(denied()),
        };
        url.set_scheme(ws).map_err(|_| invalid())?;
        url.set_path(&format!(
            "{}/v1/network-lane",
            url.path().trim_end_matches('/')
        ));
        let mut extra = HeaderMap::new();
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", credential.value))
            .map_err(|_| invalid())?;
        auth.set_sensitive(true);
        extra.insert(AUTHORIZATION, auth);
        let mut ids = HeaderValue::from_str(&format!("{route}/{session}/{local}/{peer}/{grant}"))
            .map_err(|_| invalid())?;
        ids.set_sensitive(true);
        extra.insert("x-agentlink-lane-binding", ids);
        let cfg = WebSocketConfig::default()
            .read_buffer_size(8192)
            .write_buffer_size(8192)
            .max_write_buffer_size(MAX_LANE_FRAME * 2)
            .max_message_size(Some(MAX_LANE_FRAME))
            .max_frame_size(Some(MAX_LANE_FRAME));
        let mut link =
            crate::ws_upgrade::connect_with_headers(client, url.as_str(), cfg, extra).await?;
        match tokio::time::timeout(Duration::from_secs(12), link.next()).await {
            Ok(Some(Ok(Message::Text(ready)))) if ready.as_str() == "ready-v1" => Ok(Self(link)),
            Err(_) => Err(DomainError::new(
                ErrorCode::Timeout,
                "Peer did not join authorized network lane",
            )),
            _ => Err(unavailable()),
        }
    }
    pub fn split(self) -> (NetworkLaneWriter, NetworkLaneReader) {
        let (w, r) = self.0.split();
        (NetworkLaneWriter(w), NetworkLaneReader(r))
    }
}
impl NetworkLaneWriter {
    pub async fn send(&mut self, bytes: &[u8]) -> Result<(), DomainError> {
        if bytes.is_empty() || bytes.len() > MAX_LANE_FRAME {
            return Err(invalid());
        }
        tokio::time::timeout(
            Duration::from_secs(10),
            self.0.send(Message::Binary(bytes.to_owned().into())),
        )
        .await
        .map_err(|_| DomainError::new(ErrorCode::Timeout, "Network lane write timed out"))?
        .map_err(|_| unavailable())
    }
}
impl NetworkLaneReader {
    pub async fn recv(&mut self) -> Result<Vec<u8>, DomainError> {
        match self.0.next().await {
            Some(Ok(Message::Binary(data))) if !data.is_empty() && data.len() <= MAX_LANE_FRAME => {
                Ok(data.to_vec())
            }
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => Err(unavailable()),
            _ => Err(invalid()),
        }
    }
}
