//! 中继 HTTP 控制面客户端与网络策略定义。

use agentlink_domain::{DeviceId, DomainError, ErrorCode, RequestId, RouteId};
use agentlink_protocol::{
    RelayProbeResponse, RelayProbeTransport, PROTOCOL_VERSION_V1, RELAY_SERVICE_ID,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

/// 网络策略模式（对应产品计划第 5.1 节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkPolicy {
    /// 优先 WSS，仅在技术性断连或不支持升级时降级为允许的 HTTPS。
    Auto,
    /// 个人网络显式选择：文件数据可走已认证的同网段直连。
    LanDirect,
    /// 个人网络显式选择：LAN 优先，再尝试公网 TCP、双栈 ICE 与中继回退。
    P2pDirect,
    /// 企业策略：遇认证/策略/证书错误立即停止，禁止擅自绕行。
    Enterprise,
    /// 仅中继，禁止直连与局域网发现。
    RelayOnly,
    /// 离线模式，禁止新建连接。
    Offline,
}

impl NetworkPolicy {
    pub fn allows_lan_direct(self) -> bool {
        matches!(self, Self::LanDirect | Self::P2pDirect)
    }

    pub fn allows_p2p_direct(self) -> bool {
        self == Self::P2pDirect
    }
    pub fn allows_remote_tools(self) -> bool {
        matches!(self, Self::Auto | Self::LanDirect | Self::P2pDirect)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportPreference {
    Auto,
    WssOnly,
    HttpsOnly,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreatedInviteResponse {
    #[serde(default)]
    pub pairing_auth_v1: bool,
    pub mailbox_credential: crate::MailboxCredential,
    #[serde(default)]
    pub network_lane_credential: Option<crate::network_lane::NetworkLaneCredential>,
    pub invite_id: Uuid,
    pub route_id: RouteId,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClaimedInviteResponse {
    #[serde(default)]
    pub pairing_auth_v1: bool,
    pub mailbox_credential: crate::MailboxCredential,
    #[serde(default)]
    pub network_lane_credential: Option<crate::network_lane::NetworkLaneCredential>,
    pub invite_id: Uuid,
    pub route_id: RouteId,
    pub target_device_id: DeviceId,
    #[serde(default)]
    pub pairing_metadata_v1: bool,
    #[serde(default)]
    pub target_public_address: Option<u32>,
    #[serde(default)]
    pub controller_public_address: Option<u32>,
}

/// Conservative interval in which the relay/proxy HTTP Date may differ from
/// the local wall clock. HTTP Date is second-resolution and never trusted for
/// authorizing a request or adjusting protocol deadlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RelayClockOffset {
    pub lower_ms: i64,
    pub upper_ms: i64,
}
impl RelayClockOffset {
    pub(crate) fn confirmed_skew(self) -> bool {
        self.lower_ms > 10_000 || self.upper_ms < -10_000
    }
    pub(crate) fn reconcile(self, other: Self) -> Option<Self> {
        let lower_ms = self.lower_ms.max(other.lower_ms);
        let upper_ms = self.upper_ms.min(other.upper_ms);
        (lower_ms <= upper_ms).then_some(Self { lower_ms, upper_ms })
    }
}
fn estimate_relay_clock(
    date: &str,
    sent: DateTime<Utc>,
    received: DateTime<Utc>,
    monotonic_elapsed: Duration,
) -> Option<RelayClockOffset> {
    let wall_elapsed = (received - sent).to_std().ok()?;
    // A clock adjustment during the request makes this sample unreliable.
    if wall_elapsed.abs_diff(monotonic_elapsed) > Duration::from_secs(1) {
        return None;
    }
    let relay = DateTime::parse_from_rfc2822(date).ok()?.with_timezone(&Utc);
    let relay_latest = relay.checked_add_signed(chrono::Duration::seconds(1))?;
    Some(RelayClockOffset {
        lower_ms: (relay - received).num_milliseconds(),
        upper_ms: (relay_latest - sent).num_milliseconds(),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RelayHealth {
    status: String,
    service: Option<String>,
    protocol_version: Option<u16>,
    #[serde(default)]
    stun_port: Option<u16>,
    #[serde(skip)]
    pub(crate) clock: Option<RelayClockOffset>,
}
impl RelayHealth {
    pub(crate) fn legacy(&self) -> bool {
        self.service.is_none() && self.protocol_version.is_none()
    }
    pub(crate) fn compatible(&self) -> bool {
        self.service.as_deref() == Some(RELAY_SERVICE_ID)
            && self.protocol_version == Some(PROTOCOL_VERSION_V1)
    }
    pub(crate) fn version(&self) -> Option<u16> {
        self.protocol_version
    }
}
fn summary_error() -> DomainError {
    DomainError::new(
        ErrorCode::NetworkFailure,
        "relay probe unavailable or invalid response",
    )
}
use crate::stun_endpoint::ConfiguredStun;
pub use crate::stun_endpoint::{
    parse_stun_endpoint, parse_stun_literal_endpoint, parse_turn_endpoint, StunEndpoint,
    TurnEndpoint,
};

/// Local, owner-supplied TURN credentials. Serialized only over authenticated
/// same-user IPC; never part of a peer message, preferences, diagnostic or log.
#[derive(Clone, Serialize, Deserialize)]
pub struct TurnConfig {
    endpoint: TurnEndpoint,
    username: String,
    password: String,
    #[cfg(feature = "rtc")]
    #[serde(skip)]
    pinned: std::sync::Arc<tokio::sync::OnceCell<Vec<std::net::SocketAddr>>>,
}
impl std::fmt::Debug for TurnConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnConfig")
            .field("endpoint", &"[owner-configured]")
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}
impl TurnConfig {
    pub fn new(endpoint: &str, username: String, password: String) -> Result<Self, DomainError> {
        let endpoint = parse_turn_endpoint(endpoint)?
            .ok_or_else(|| DomainError::invalid_argument("请输入 TURN 地址"))?;
        let value = Self {
            endpoint,
            username,
            password,
            #[cfg(feature = "rtc")]
            pinned: Default::default(),
        };
        value.validate()?;
        Ok(value)
    }
    pub fn validate(&self) -> Result<(), DomainError> {
        parse_turn_endpoint(&self.endpoint.to_string())?;
        if self.username.is_empty()
            || self.username.len() > 256
            || self.password.is_empty()
            || self.password.len() > 512
            || self.username.chars().any(char::is_control)
            || self.password.chars().any(char::is_control)
        {
            return Err(DomainError::invalid_argument("TURN 用户名或密码无效"));
        }
        Ok(())
    }
    pub fn endpoint(&self) -> &TurnEndpoint {
        &self.endpoint
    }
    #[cfg(feature = "rtc")]
    pub(crate) async fn ice_server(
        &self,
    ) -> Result<webrtc::ice_transport::ice_server::RTCIceServer, DomainError> {
        // Pin only bounded, entirely public DNS results. ICE receives numeric
        // URIs, so a subsequent DNS answer cannot change the destination.
        let addresses = self
            .pinned
            .get_or_try_init(|| self.endpoint.resolve_public())
            .await?;
        Ok(webrtc::ice_transport::ice_server::RTCIceServer {
            urls: addresses
                .iter()
                .map(|addr| format!("turn:{addr}?transport=udp"))
                .collect(),
            username: self.username.clone(),
            credential: self.password.clone(),
        })
    }
}
/// 面向中继控制面（健康检查、设备注册、邀请创建与核销）的 HTTP 客户端。
/// 默认遵循系统/环境变量代理设置（`HTTPS_PROXY` / `HTTP_PROXY` / `NO_PROXY`）。
#[derive(Clone)]
pub struct RelayHttpClient {
    base_url: String,
    http: reqwest::Client,
    network_control: Option<crate::network_lane::NetworkLaneCredential>,
    mailbox: Option<crate::MailboxCredential>,
    stun_endpoint: Option<ConfiguredStun>,
    turn: Option<TurnConfig>,
    pairing_metadata: bool,
}

impl RelayHttpClient {
    pub fn new(base_url: impl Into<String>) -> Result<Self, DomainError> {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let http = reqwest::Client::builder()
            // No relay operation may follow a redirected login, downgrade, or
            // different destination. Both WebSocket and polling use this client.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| {
                DomainError::new(
                    ErrorCode::NetworkFailure,
                    "failed to initialize HTTP client",
                )
            })?;
        Ok(Self {
            base_url,
            http,
            network_control: None,
            mailbox: None,
            stun_endpoint: None,
            turn: None,
            pairing_metadata: false,
        })
    }

    /// Offer the tagged metadata handshake only when a capable host owns this invite.
    pub fn with_pairing_metadata(mut self) -> Self {
        self.pairing_metadata = true;
        self
    }

    /// Capture a validated endpoint for this local session; never transmitted in an invite.
    pub fn with_stun_endpoint(
        mut self,
        endpoint: Option<StunEndpoint>,
    ) -> Result<Self, DomainError> {
        self.stun_endpoint = endpoint.map(ConfiguredStun::new);
        Ok(self)
    }

    pub fn with_turn(mut self, turn: Option<TurnConfig>) -> Result<Self, DomainError> {
        if let Some(config) = &turn {
            config.validate()?;
        }
        self.turn = turn;
        Ok(self)
    }
    pub fn turn_config(&self) -> Option<&TurnConfig> {
        self.turn.as_ref()
    }

    /// Explicitly attach the receipt for this actual control session. The
    /// invitation's placeholder ingress does not use this credential.
    pub fn with_network_lane_credential(
        mut self,
        credential: Option<&crate::network_lane::NetworkLaneCredential>,
    ) -> Self {
        self.network_control = credential.cloned();
        self
    }

    pub(crate) fn network_control_headers(
        &self,
        route: RouteId,
        local: DeviceId,
    ) -> Result<reqwest::header::HeaderMap, DomainError> {
        self.network_control.as_ref().map_or_else(
            || Ok(reqwest::header::HeaderMap::new()),
            |c| c.control_headers(self, route, local),
        )
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    #[must_use]
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Attach the role receipt issued to this local endpoint on one route.
    pub fn with_mailbox(mut self, credential: crate::MailboxCredential) -> Self {
        self.mailbox = Some(credential);
        self
    }
    pub(crate) fn ensure_mailbox_transport(&self) -> Result<(), DomainError> {
        self.ensure_remembered_transport().map_err(|_| {
            DomainError::new(
                ErrorCode::PermissionDenied,
                "中继身份验证需要 HTTPS 或本机回环地址",
            )
        })
    }
    pub(crate) fn mailbox_headers(
        &self,
        route: RouteId,
        local: DeviceId,
    ) -> Result<reqwest::header::HeaderMap, DomainError> {
        self.mailbox
            .as_ref()
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::Unauthenticated,
                    "需要重新创建会话以取得中继路由凭据",
                )
            })?
            .headers(self, route, local)
    }

    /// 将 HTTP(S) 中继地址转换为对应的 WS(S) 地址。
    pub fn ws_url(&self, route_id: RouteId, device_id: DeviceId) -> Result<String, DomainError> {
        let ws_base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            return Err(DomainError::invalid_argument(
                "relay URL must start with https:// or http://",
            ));
        };
        Ok(format!(
            "{ws_base}/v1/ws?route_id={route_id}&device_id={device_id}"
        ))
    }

    /// Explicit P2P mode uses the locally configured custom STUN when present,
    /// otherwise the verified relay's own advertised port. Remote peers cannot set it.
    pub async fn stun_uri(&self) -> Option<String> {
        // The owner's custom hostname is resolved once per transport client;
        // the actual numeric destination used for the probe is also used for ICE.
        #[cfg(feature = "rtc")]
        let custom_start = tokio::time::Instant::now();
        let addresses = match self.stun_endpoint.as_ref() {
            Some(endpoint) => endpoint.resolve().await.ok(),
            None => None,
        };
        let custom = addresses
            .and_then(|a| a.first())
            .map(|a| format!("stun:{a}"));
        if let Some(addresses) = addresses {
            #[cfg(feature = "rtc")]
            {
                use futures_util::StreamExt;
                // One bounded trial window, irrespective of DNS answer count.
                // Keep time within the application's three-second direct budget,
                // leaving the original verified relay fallback available.
                let budget = Duration::from_millis(900)
                    .saturating_sub(custom_start.elapsed())
                    .min(Duration::from_millis(650));
                let reachable = tokio::time::timeout(budget, async {
                    let mut probes = futures_util::stream::FuturesUnordered::new();
                    for addr in addresses.iter().copied() {
                        probes.push(async move {
                            crate::doctor::connectivity::binding_addr(addr)
                                .await
                                .map(|()| addr)
                        });
                    }
                    while let Some(result) = probes.next().await {
                        if result.is_some() {
                            return result;
                        }
                    }
                    None
                })
                .await
                .ok()
                .flatten();
                if let Some(addr) = reachable {
                    return Some(format!("stun:{addr}"));
                }
            }
            #[cfg(not(feature = "rtc"))]
            {
                let _ = addresses;
                return custom;
            }
        }
        let health =
            tokio::time::timeout(Duration::from_secs(2), self.health_info("healthz", "ok"))
                .await
                .ok()?
                .ok()?;
        if !health.compatible() {
            return None;
        }
        let url = reqwest::Url::parse(&self.base_url).ok()?;
        let host = url.host_str()?;
        if !url.username().is_empty()
            || url.password().is_some()
            || !(url.scheme() == "https" || (url.scheme() == "http" && host == "127.0.0.1"))
        {
            return None;
        }
        health
            .stun_port
            .filter(|p| *p >= 1024)
            .map(|port| format!("stun:{host}:{port}"))
            .or(custom)
    }

    pub async fn healthz(&self) -> Result<(), DomainError> {
        self.check_status("healthz", "ok").await
    }
    pub async fn readyz(&self) -> Result<(), DomainError> {
        self.check_status("readyz", "ready").await
    }
    async fn check_status(&self, endpoint: &str, expected: &str) -> Result<(), DomainError> {
        let identity = self.health_info(endpoint, expected).await?;
        if identity.compatible() || identity.legacy() {
            Ok(())
        } else {
            Err(DomainError::new(
                ErrorCode::UnsupportedVersion,
                "relay protocol identity incompatible",
            ))
        }
    }
    pub(crate) async fn health_info(
        &self,
        endpoint: &str,
        expected: &str,
    ) -> Result<RelayHealth, DomainError> {
        let req = self
            .http
            .get(format!("{}/{endpoint}", self.base_url))
            .build()
            .map_err(|_| summary_error())?;
        let (mut value, clock): (RelayHealth, _) = self.request_probe_json_with_clock(req).await?;
        value.clock = clock;
        if value.status != expected {
            return Err(summary_error());
        }
        Ok(value)
    }
    pub(crate) async fn poll_probe(&self, nonce: RequestId) -> Result<(), DomainError> {
        let req = self
            .http
            .get(format!("{}/v1/envelopes", self.base_url))
            .query(&[
                ("probe_nonce", nonce.to_string()),
                ("protocol_version", PROTOCOL_VERSION_V1.to_string()),
            ])
            .build()
            .map_err(|_| summary_error())?;
        let response: RelayProbeResponse = self.request_probe_json(req).await?;
        if !response.confirms(nonce, RelayProbeTransport::HttpsPolling) {
            return Err(summary_error());
        }
        Ok(())
    }
    pub(crate) fn probe_ws_url(&self, nonce: RequestId) -> Result<String, DomainError> {
        let base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            return Err(DomainError::invalid_argument("relay requires HTTP(S)"));
        };
        Ok(format!(
            "{base}/v1/ws?probe_nonce={nonce}&protocol_version={PROTOCOL_VERSION_V1}"
        ))
    }
    async fn request_probe_json<T: serde::de::DeserializeOwned>(
        &self,
        req: reqwest::Request,
    ) -> Result<T, DomainError> {
        self.request_probe_json_with_clock(req)
            .await
            .map(|(value, _)| value)
    }
    async fn request_probe_json_with_clock<T: serde::de::DeserializeOwned>(
        &self,
        req: reqwest::Request,
    ) -> Result<(T, Option<RelayClockOffset>), DomainError> {
        let expected = req.url().clone();
        let sent = Utc::now();
        let started = std::time::Instant::now();
        let mut resp = self.http.execute(req).await.map_err(|_| summary_error())?;
        let received = Utc::now();
        let elapsed = started.elapsed();
        // A redirected login or downgraded scheme cannot prove the chosen endpoint.
        if !resp.status().is_success() || resp.url() != &expected {
            return Err(summary_error());
        }
        // Only authenticated HTTPS or local loopback test samples are useful.
        // A cached response is not a sample of the current relay clock.
        let local_loopback = expected.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
        let fresh = resp
            .headers()
            .get(reqwest::header::AGE)
            .is_none_or(|age| age.as_bytes() == b"0");
        let clock = if (expected.scheme() == "https" || local_loopback) && fresh {
            resp.headers()
                .get(reqwest::header::DATE)
                .and_then(|header| header.to_str().ok())
                .and_then(|date| estimate_relay_clock(date, sent, received, elapsed))
        } else {
            None
        };
        const MAX_PROBE_BYTES: usize = 4096;
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| summary_error())? {
            if chunk.len() > MAX_PROBE_BYTES.saturating_sub(bytes.len()) {
                return Err(summary_error());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes)
            .map(|value| (value, clock))
            .map_err(|_| summary_error())
    }

    pub async fn register_device(&self, device_id: DeviceId) -> Result<(), DomainError> {
        let resp = self
            .http
            .post(format!("{}/v1/devices/register", self.base_url))
            .json(&serde_json::json!({ "device_id": device_id }))
            .send()
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::NetworkFailure, "failed to reach relay register")
            })?;
        map_status_error(resp.status())?;
        Ok(())
    }

    /// Assign/re-read the relay's public numeric label. A pre-v5 relay may
    /// return no label; that never changes the authenticated local DeviceId.
    pub async fn public_device_address(
        &self,
        device: DeviceId,
    ) -> Result<Option<u32>, DomainError> {
        self.ensure_mailbox_transport()?;
        let response = self
            .http
            .post(format!("{}/v1/devices/register", self.base_url))
            .json(&serde_json::json!({"device_id":device,"numeric_address":true}))
            .send()
            .await
            .map_err(|_| DomainError::new(ErrorCode::NetworkFailure, "无法获取设备 ID"))?;
        map_status_error(response.status())?;
        #[derive(serde::Deserialize)]
        struct Receipt {
            public_address: Option<u32>,
        }
        let result: Receipt = response.json().await.map_err(|_| {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid public device address receipt",
            )
        })?;
        if result
            .public_address
            .is_some_and(|v| !(100_000_000..=999_999_999).contains(&v))
        {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid public device address",
            ));
        }
        Ok(result.public_address)
    }
    /// Accept a full UUID directly, or resolve a nine-digit relay-local label.
    /// The result is only a rendezvous selector: callers still authenticate
    /// the exact UUID through Noise and enforce the normal owner approval.
    pub async fn resolve_device_address(&self, input: &str) -> Result<DeviceId, DomainError> {
        let input = input.trim();
        if let Ok(id) = DeviceId::parse(input) {
            return Ok(id);
        }
        let address = numeric_device_address(input)
            .ok_or_else(|| DomainError::invalid_argument("请输入 9 位设备 ID 或完整 UUID"))?;
        self.ensure_mailbox_transport()?;
        let response = self
            .http
            .post(format!("{}/v1/devices/resolve-address", self.base_url))
            .json(&serde_json::json!({"address":address}))
            .send()
            .await
            .map_err(|_| DomainError::new(ErrorCode::NetworkFailure, "无法查询设备 ID"))?;
        map_required_invite_status(response.status())?;
        #[derive(serde::Deserialize)]
        struct Receipt {
            device_id: DeviceId,
        }
        let receipt: Receipt = response.json().await.map_err(|_| {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid resolved device address",
            )
        })?;
        Ok(receipt.device_id)
    }

    pub fn ensure_remembered_transport(&self) -> Result<(), DomainError> {
        let url = reqwest::Url::parse(&self.base_url)
            .map_err(|_| DomainError::invalid_argument("invalid relay URL"))?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(DomainError::invalid_argument("invalid relay URL"));
        }
        let local_test = url.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
        if url.scheme() != "https" && !(url.scheme() == "http" && local_test) {
            return Err(DomainError::invalid_argument("长期协助码需要 HTTPS 中继"));
        }
        Ok(())
    }
    pub async fn set_invite_alias(
        &self,
        device: DeviceId,
        route: RouteId,
        route_publisher: &str,
        long: bool,
        lookup: Option<&str>,
        long_publisher: Option<&str>,
    ) -> Result<(), DomainError> {
        self.ensure_remembered_transport()?;
        let resp=self.http.post(format!("{}/v1/invite-alias",self.base_url))
          .json(&serde_json::json!({"target_device_id":device,"route_id":route,"route_publisher":route_publisher,"long":long,"lookup":lookup,"long_publisher":long_publisher}))
          .send().await.map_err(|_|DomainError::new(ErrorCode::NetworkFailure,"中继未确认协助码设置"))?;
        map_required_invite_status(resp.status())
    }

    pub async fn disarm_remembered_invite(
        &self,
        device: DeviceId,
        publisher: &str,
        route: RouteId,
    ) -> Result<(), DomainError> {
        self.ensure_remembered_transport()?;
        let resp=self.http.post(format!("{}/v1/remembered-invites/stop",self.base_url))
          .json(&serde_json::json!({"target_device_id":device,"publisher":publisher,"route_id":route}))
          .send().await.map_err(|_|DomainError::new(ErrorCode::NetworkFailure,"中继未确认清理长期邀请"))?;
        map_required_invite_status(resp.status())
    }
    pub async fn arm_remembered_invite(
        &self,
        device: DeviceId,
        publisher: &str,
        ttl: Option<i64>,
    ) -> Result<CreatedInviteResponse, DomainError> {
        self.arm_invite_mode(device, publisher, ttl, false).await
    }

    /// Public route only: the relay receives no assistance code or password verifier.
    pub async fn arm_pake_invite(
        &self,
        device: DeviceId,
        publisher: &str,
        ttl: Option<i64>,
    ) -> Result<CreatedInviteResponse, DomainError> {
        let receipt = self.arm_invite_mode(device, publisher, ttl, true).await?;
        if !receipt.pairing_auth_v1 {
            // Old relay may have created a non-PAKE route; retire exact receipt.
            let _ = self
                .disarm_remembered_invite(device, publisher, receipt.route_id)
                .await;
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "中继不支持端到端协助码认证，请升级中继",
            ));
        }
        Ok(receipt)
    }

    async fn arm_invite_mode(
        &self,
        device: DeviceId,
        publisher: &str,
        ttl: Option<i64>,
        pairing_auth_v1: bool,
    ) -> Result<CreatedInviteResponse, DomainError> {
        self.ensure_remembered_transport()?;
        let response=self.http.post(format!("{}/v1/mailbox/remembered-invites",self.base_url)).header("x-devbridge-mailbox-version","1").header("x-devbridge-network-lane", "1").header("x-devbridge-pairing-metadata", if self.pairing_metadata {"1"} else {"0"})
            .json(&serde_json::json!({"target_device_id":device,"publisher":publisher,"ttl_seconds":ttl,"pairing_auth_v1":pairing_auth_v1}));
        let resp = response
            .send()
            .await
            .map_err(|_| DomainError::new(ErrorCode::NetworkFailure, "无法发布长期协助邀请"))?;
        map_required_invite_status(resp.status())?;
        let mut receipt: CreatedInviteResponse = resp.json().await.map_err(|_| {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid remembered invite receipt",
            )
        })?;
        receipt
            .mailbox_credential
            .bind(self, receipt.route_id, device);
        if let Some(c) = &mut receipt.network_lane_credential {
            c.bind(self, receipt.route_id, device);
        }
        Ok(receipt)
    }

    fn lane_feature(&self) -> &'static str {
        if self.ensure_remembered_transport().is_ok() {
            "1"
        } else {
            "0"
        }
    }
    pub async fn create_invite(
        &self,
        target_device_id: DeviceId,
        code_hash: &str,
        ttl_seconds: Option<i64>,
    ) -> Result<CreatedInviteResponse, DomainError> {
        self.ensure_mailbox_transport()?;
        let resp = self
            .http
            .post(format!("{}/v1/mailbox/invites", self.base_url))
            .header("x-devbridge-mailbox-version", "1")
            .header("x-devbridge-network-lane", self.lane_feature())
            .header(
                "x-devbridge-pairing-metadata",
                if self.pairing_metadata { "1" } else { "0" },
            )
            .json(&serde_json::json!({
                "target_device_id": target_device_id,
                "code_hash": code_hash,
                "ttl_seconds": ttl_seconds,
            }))
            .send()
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::NetworkFailure, "failed to reach relay invites")
            })?;
        map_required_invite_status(resp.status())?;
        let mut receipt: CreatedInviteResponse = resp.json().await.map_err(|_| {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid create_invite response",
            )
        })?;
        receipt
            .mailbox_credential
            .bind(self, receipt.route_id, target_device_id);
        if let Some(c) = &mut receipt.network_lane_credential {
            c.bind(self, receipt.route_id, target_device_id);
        }
        Ok(receipt)
    }

    /// Never transmit a low-entropy code or its hash, and never fall back.
    pub async fn claim_pake_invite(
        &self,
        controller: DeviceId,
        target: DeviceId,
        tag: &str,
    ) -> Result<ClaimedInviteResponse, DomainError> {
        self.ensure_remembered_transport()?;
        if !matches!(tag, "pake1-short" | "pake1-long") {
            return Err(DomainError::invalid_argument(
                "invalid public pairing alias",
            ));
        }
        // This public alias contains no password or reader hash. A rejected
        // route claim therefore cannot establish that the entered code is wrong.
        let receipt = self
            .claim_invite(controller, target, tag)
            .await
            .map_err(|error| {
                if error.code() == ErrorCode::InviteInvalid {
                    DomainError::new(
                        ErrorCode::CapabilityUnavailable,
                        "assistance_receive_unavailable",
                    )
                } else {
                    error
                }
            })?;
        if !receipt.pairing_auth_v1 {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "中继不支持端到端协助码认证，请升级中继",
            ));
        }
        Ok(receipt)
    }

    pub async fn claim_invite(
        &self,
        controller_device_id: DeviceId,
        target_device_id: DeviceId,
        code_hash: &str,
    ) -> Result<ClaimedInviteResponse, DomainError> {
        if code_hash.starts_with(agentlink_protocol::rendezvous::PREFIX)
            || code_hash.starts_with("r2:")
        {
            self.ensure_remembered_transport()?;
        }
        self.ensure_mailbox_transport()?;
        let resp = self
            .http
            .post(format!("{}/v1/mailbox/claim-target", self.base_url))
            .header("x-devbridge-mailbox-version", "1")
            .header("x-devbridge-network-lane", self.lane_feature())
            .json(&serde_json::json!({
                "controller_device_id": controller_device_id,
                "target_device_id": target_device_id,
                "code_hash": code_hash,
            }))
            .send()
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::NetworkFailure, "failed to reach relay claim")
            })?;
        map_required_invite_status(resp.status())?;
        let mut claimed: ClaimedInviteResponse = resp.json().await.map_err(|_| {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid claim_invite response",
            )
        })?;
        if claimed.target_device_id != target_device_id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "中继返回的设备 ID 不匹配，已停止连接。",
            ));
        }
        // Optional presentation labels, never an identity or grant. Ignore an
        // invalid number from an old/malformed relay rather than displaying it.
        claimed.target_public_address = claimed
            .target_public_address
            .filter(|v| (100_000_000..=999_999_999).contains(v));
        claimed.controller_public_address = claimed
            .controller_public_address
            .filter(|v| (100_000_000..=999_999_999).contains(v));
        claimed
            .mailbox_credential
            .bind(self, claimed.route_id, controller_device_id);
        if let Some(c) = &mut claimed.network_lane_credential {
            c.bind(self, claimed.route_id, controller_device_id);
        }
        Ok(claimed)
    }

    pub async fn ack_envelope(
        &self,
        route_id: RouteId,
        device_id: DeviceId,
        message_id: agentlink_domain::MessageId,
    ) -> Result<(), DomainError> {
        let resp = self
            .http
            .post(format!("{}/v1/envelopes/ack", self.base_url))
            .headers(self.mailbox_headers(route_id, device_id)?)
            .json(&serde_json::json!({
                "route_id": route_id,
                "device_id": device_id,
                "message_id": message_id,
            }))
            .send()
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::NetworkFailure, "failed to ack envelope via HTTP")
            })?;
        map_mailbox_status(resp.status())
    }
}

/// Parse a public display label without resolving or assigning any identity.
pub fn numeric_device_address(input: &str) -> Option<u32> {
    let input = input.trim();
    let compact = if input.len() == 11 && input.as_bytes()[3] == b' ' && input.as_bytes()[7] == b' '
    {
        input.replace(' ', "")
    } else {
        input.to_owned()
    };
    compact.parse::<u32>().ok().filter(|v| {
        compact.len() == 9
            && compact.bytes().all(|b| b.is_ascii_digit())
            && (100_000_000..=999_999_999).contains(v)
    })
}

/// Only the required invitation endpoints use this compatibility boundary.
/// The relay's application-level missing/denied invitation remains HTTP 403;
/// an absent endpoint (404) or explicit upgrade (426) cannot be repaired by
/// retrying a legacy code-only claim. Never interpret untrusted response text.
fn map_required_invite_status(status: reqwest::StatusCode) -> Result<(), DomainError> {
    match status {
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::UPGRADE_REQUIRED => {
            Err(DomainError::new(
                ErrorCode::UnsupportedVersion,
                "RELAY_ASSISTANCE_UPGRADE_REQUIRED",
            ))
        }
        reqwest::StatusCode::UNAUTHORIZED => Err(DomainError::new(
            ErrorCode::Unauthenticated,
            "relay authentication required",
        )),
        _ => map_status_error(status),
    }
}

pub(crate) fn map_mailbox_status(status: reqwest::StatusCode) -> Result<(), DomainError> {
    if matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    ) {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "中继会话不可用，请重新连接",
        ));
    }
    map_status_error(status)
}

pub(crate) fn map_status_error(status: reqwest::StatusCode) -> Result<(), DomainError> {
    if status.is_success() {
        return Ok(());
    }
    let code = match status.as_u16() {
        400 => ErrorCode::ProtocolViolation,
        403 => ErrorCode::InviteInvalid,
        409 => ErrorCode::RequestConflict,
        413 => ErrorCode::MessageTooLarge,
        429 => ErrorCode::RateLimited,
        _ => ErrorCode::NetworkFailure,
    };
    Err(DomainError::new(
        code,
        format!("relay responded with HTTP {}", status.as_u16()),
    ))
}

#[cfg(test)]
mod clock_tests {
    use super::*;
    fn time(raw: &str) -> Result<DateTime<Utc>, chrono::ParseError> {
        Ok(DateTime::parse_from_rfc3339(raw)?.with_timezone(&Utc))
    }
    #[test]
    fn bounds_clock_offset_in_both_directions_and_rejects_discontinuous_wall_clock(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let sent = time("2026-12-29T13:07:50Z")?;
        let received = time("2026-12-29T13:07:51Z")?;
        let late_local = estimate_relay_clock(
            "Tue, 29 Dec 2026 13:07:13 GMT",
            sent,
            received,
            Duration::from_secs(1),
        )
        .ok_or("clock sample missing")?;
        assert_eq!(
            late_local,
            RelayClockOffset {
                lower_ms: -38_000,
                upper_ms: -36_000
            }
        );
        assert!(late_local.confirmed_skew());
        let early_local = estimate_relay_clock(
            "Tue, 29 Dec 2026 13:08:27 GMT",
            sent,
            received,
            Duration::from_secs(1),
        )
        .ok_or("clock sample missing")?;
        assert!(early_local.confirmed_skew());
        let aligned = estimate_relay_clock(
            "Tue, 29 Dec 2026 13:07:50 GMT",
            sent,
            received,
            Duration::from_secs(1),
        )
        .ok_or("clock sample missing")?;
        assert!(!aligned.confirmed_skew());
        assert!(late_local.reconcile(early_local).is_none());
        assert_eq!(
            late_local.reconcile(RelayClockOffset {
                lower_ms: -37_000,
                upper_ms: -35_000
            }),
            Some(RelayClockOffset {
                lower_ms: -37_000,
                upper_ms: -36_000
            })
        );
        assert!(estimate_relay_clock(
            "Tue, 29 Dec 2026 13:07:50 GMT",
            sent,
            received,
            Duration::from_secs(5)
        )
        .is_none());
        assert!(estimate_relay_clock("invalid", sent, received, Duration::from_secs(1)).is_none());
        Ok(())
    }
}

#[cfg(test)]
mod custom_stun_tests {
    use super::*;
    #[test]
    fn manually_configured_stun_accepts_only_public_literal_endpoints() -> Result<(), DomainError> {
        assert_eq!(parse_stun_literal_endpoint("")?, None);
        assert_eq!(
            parse_stun_literal_endpoint("stun:1.2.3.4:3478")?,
            parse_stun_literal_endpoint("1.2.3.4:3478")?
        );
        assert!(parse_stun_literal_endpoint("[2600:abcd::1]:3478")?.is_some());
        for invalid in [
            "127.0.0.1:3478",
            "10.0.0.1:3478",
            "100.64.1.1:3478",
            "0.0.0.0:3478",
            "1.2.3.4:80",
            "turn:1.2.3.4:3478",
            "1.2.3.4:3478?transport=tcp",
            "example.test:3478",
            "[fe80::1%1]:3478",
            "[::ffff:1.2.3.4]:3478",
        ] {
            assert!(parse_stun_literal_endpoint(invalid).is_err());
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "rtc"))]
mod turn_uri_tests {
    use super::*;
    #[tokio::test]
    async fn rtc_receives_only_pinned_numeric_turn_urls() -> Result<(), Box<dyn std::error::Error>>
    {
        let config = TurnConfig::new(
            "turn:example.com:3478?transport=udp",
            "synthetic-user".into(),
            "synthetic-pass".into(),
        )?;
        let addr: std::net::SocketAddr = "8.8.8.8:3478".parse()?;
        config
            .pinned
            .set(vec![addr])
            .map_err(|_| "pin unavailable")?;
        let ice = config.clone().ice_server().await?;
        assert_eq!(ice.urls, vec!["turn:8.8.8.8:3478?transport=udp"]);
        assert!(!format!("{config:?}").contains("synthetic-pass"));
        let old = serde_json::from_str::<TurnConfig>(
            r#"{"endpoint":"1.2.3.4:3478","username":"synthetic-user","password":"synthetic-pass"}"#,
        )?;
        assert_eq!(old.endpoint().uri(), "turn:1.2.3.4:3478?transport=udp");
        Ok(())
    }
}
