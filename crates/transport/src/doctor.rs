//! Read-only service/transport probes. No device, route, invite, or encrypted
//! business envelope is created by doctor; a legacy relay remains unverified.
pub mod connectivity;
use crate::relay_client::{NetworkPolicy, RelayClockOffset, RelayHttpClient};
use devbridge_domain::{DomainError, ErrorCode, RequestId};
use devbridge_protocol::{RelayProbeResponse, RelayProbeTransport};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};

#[derive(Debug, Clone, Serialize)]
pub struct ProxyInfo {
    pub https_proxy_configured: bool,
    pub http_proxy_configured: bool,
    pub all_proxy_configured: bool,
    pub no_proxy_configured: bool,
}
#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub os: String,
    pub arch: String,
    pub policy: NetworkPolicy,
    pub proxy: ProxyInfo,
    pub relay_url: Option<String>,
    pub http_health_ok: Option<bool>,
    pub db_ready_ok: Option<bool>,
    pub wss_upgrade_ok: Option<bool>,
    pub https_polling_ok: Option<bool>,
    pub wss_elapsed_ms: Option<u64>,
    pub poll_elapsed_ms: Option<u64>,
    pub tls_verified: Option<bool>,
    pub protocol_status: String,
    pub relay_protocol_version: Option<u16>,
    /// Independently measured health/ready HTTP Date intervals must agree.
    pub relay_clock_offset: Option<RelayClockOffset>,
    pub recommended_mode: String,
    pub notes: Vec<String>,
}
impl DoctorReport {
    #[must_use]
    pub fn ready(&self) -> bool {
        self.protocol_status == "compatible"
            && self.http_health_ok == Some(true)
            && self.db_ready_ok == Some(true)
            && !self
                .relay_clock_offset
                .is_some_and(RelayClockOffset::confirmed_skew)
            && matches!(self.recommended_mode.as_str(), "wss" | "https_polling")
    }
}
pub async fn run_doctor(relay_url: Option<&str>, policy: NetworkPolicy) -> DoctorReport {
    let mut report = DoctorReport {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        policy,
        proxy: ProxyInfo {
            https_proxy_configured: env_present("HTTPS_PROXY") || env_present("https_proxy"),
            http_proxy_configured: env_present("HTTP_PROXY") || env_present("http_proxy"),
            all_proxy_configured: env_present("ALL_PROXY") || env_present("all_proxy"),
            no_proxy_configured: env_present("NO_PROXY") || env_present("no_proxy"),
        },
        relay_url: relay_url.map(ToOwned::to_owned),
        http_health_ok: None,
        db_ready_ok: None,
        wss_upgrade_ok: None,
        https_polling_ok: None,
        wss_elapsed_ms: None,
        poll_elapsed_ms: None,
        tls_verified: None,
        protocol_status: "not_checked".into(),
        relay_protocol_version: None,
        relay_clock_offset: None,
        recommended_mode: "not_checked".into(),
        notes: vec![],
    };
    if policy == NetworkPolicy::Offline {
        report.recommended_mode = "offline".into();
        report.protocol_status = "blocked_by_policy".into();
        report
            .notes
            .push("network policy is offline; outbound probes skipped".into());
        return report;
    }
    let Some(url) = relay_url else {
        report
            .notes
            .push("no relay URL provided; only local environment checked".into());
        return report;
    };
    report.recommended_mode = "unavailable".into();
    report.protocol_status = "unavailable".into();
    report.http_health_ok = Some(false);
    report.db_ready_ok = Some(false);
    let Ok(client) = RelayHttpClient::new(url) else {
        report
            .notes
            .push("failed to initialize relay HTTP client".into());
        return report;
    };
    let health = client.health_info("healthz", "ok").await;
    let ready = client.health_info("readyz", "ready").await;
    report.http_health_ok = Some(health.is_ok());
    report.db_ready_ok = Some(ready.is_ok());
    report.tls_verified = health.as_ref().ok().map(|_| url.starts_with("https://"));
    let (Ok(health), Ok(ready)) = (health, ready) else {
        report.notes.push(
            "relay service or database readiness unavailable; check URL, certificate and proxy"
                .into(),
        );
        return report;
    };
    report.relay_protocol_version = health.version();
    if health.legacy() && ready.legacy() {
        report.protocol_status = "legacy_unverified".into();
        report.recommended_mode = "legacy_unverified".into();
        report.notes.push("legacy relay health responds, but service identity, protocol version and transport probes are unverified; strict check does not pass".into());
        return report;
    }
    if !health.compatible() || !ready.compatible() {
        report.protocol_status = "incompatible".into();
        report.recommended_mode = "incompatible".into();
        report
            .notes
            .push("relay service identity or protocol version mismatch".into());
        return report;
    }
    report.protocol_status = "compatible".into();
    report.relay_clock_offset = health
        .clock
        .zip(ready.clock)
        .and_then(|(a, b)| a.reconcile(b));
    if report
        .relay_clock_offset
        .is_some_and(RelayClockOffset::confirmed_skew)
    {
        report.notes.push("Relay HTTP Date and local clock differ by more than 10 seconds; verify both device clocks and the relay/proxy clock before reconnecting. Transport connectivity is not proof that encrypted RPC deadlines will pass.".into());
    }
    // Each challenge uses a fresh nonce through the actual transport route.
    let started = std::time::Instant::now();
    let wss = ws_probe(&client, RequestId::new()).await;
    report.wss_elapsed_ms = Some(started.elapsed().as_millis() as u64);
    report.wss_upgrade_ok = Some(wss.is_ok());
    if let Err(error) = &wss {
        if !crate::ws_upgrade::allows_polling_fallback(error, policy) {
            report.recommended_mode = if error.code() == ErrorCode::PermissionDenied {
                "blocked_by_policy".into()
            } else {
                "unavailable".into()
            };
            report.notes.push(error.message().to_owned());
            // An authentication/policy or malformed-upgrade denial is not
            // permission to try a different business transport.
            return report;
        }
    }
    let started = std::time::Instant::now();
    let polling = client.poll_probe(RequestId::new()).await;
    report.poll_elapsed_ms = Some(started.elapsed().as_millis() as u64);
    report.https_polling_ok = Some(polling.is_ok());
    if wss.is_ok() {
        report.recommended_mode = "wss".into();
    } else if polling.is_ok() {
        report.recommended_mode = "https_polling".into();
        report.notes.push(
            "WebSocket challenge failed; HTTP polling route verified for non-PTY operations".into(),
        );
    } else {
        report
            .notes
            .push("relay protocol compatible, but neither transport challenge succeeded".into());
    }
    if report.tls_verified == Some(false) {
        report
            .notes
            .push("HTTP loopback/unsecured transport; TLS not verified".into());
    }
    report
}
async fn ws_probe(client: &RelayHttpClient, nonce: RequestId) -> Result<(), DomainError> {
    let url = client.probe_ws_url(nonce)?;
    let cfg = WebSocketConfig::default()
        .max_message_size(Some(4096))
        .max_frame_size(Some(4096));
    let mut socket = crate::ws_upgrade::connect(client, &url, cfg).await?;
    let received = tokio::time::timeout(std::time::Duration::from_secs(10), socket.next()).await;
    let confirmed = match received {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str::<RelayProbeResponse>(&text)
            .is_ok_and(|r| r.confirms(nonce, RelayProbeTransport::Websocket)),
        _ => false,
    };
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        socket.send(Message::Close(None)),
    )
    .await;
    if confirmed {
        Ok(())
    } else {
        Err(DomainError::new(
            ErrorCode::NetworkFailure,
            "invalid or missing WebSocket challenge",
        ))
    }
}
fn env_present(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.trim().is_empty())
}

#[cfg(test)]
mod clock_readiness_tests {
    use super::*;

    #[test]
    fn successful_transport_does_not_mask_verified_clock_skew() {
        let mut report = DoctorReport {
            os: "fixture".into(),
            arch: "fixture".into(),
            policy: NetworkPolicy::Auto,
            proxy: ProxyInfo {
                https_proxy_configured: false,
                http_proxy_configured: false,
                all_proxy_configured: false,
                no_proxy_configured: false,
            },
            relay_url: None,
            http_health_ok: Some(true),
            db_ready_ok: Some(true),
            wss_upgrade_ok: Some(true),
            https_polling_ok: Some(true),
            wss_elapsed_ms: None,
            poll_elapsed_ms: None,
            tls_verified: Some(true),
            protocol_status: "compatible".into(),
            relay_protocol_version: Some(1),
            relay_clock_offset: Some(RelayClockOffset {
                lower_ms: -38_000,
                upper_ms: -36_000,
            }),
            recommended_mode: "wss".into(),
            notes: vec![],
        };
        assert!(!report.ready());
        report.relay_clock_offset = Some(RelayClockOffset {
            lower_ms: -1_500,
            upper_ms: 700,
        });
        assert!(report.ready());
        // An unavailable or inconsistent HTTP Date does not alter existing
        // transport readiness; the offset is explicitly unverified (null).
        report.relay_clock_offset = None;
        assert!(report.ready());
    }
}
