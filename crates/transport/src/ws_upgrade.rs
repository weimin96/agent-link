//! HTTP/1.1 WebSocket upgrade over the exact relay HTTP client's proxy and TLS
//! configuration. Never fall back to a separate TCP/TLS connector.
use crate::{NetworkPolicy, RelayHttpClient};
use agentlink_domain::{DomainError, ErrorCode};
use reqwest::header::{
    HeaderMap, CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_EXTENSIONS, SEC_WEBSOCKET_KEY,
    SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use reqwest::{StatusCode, Version};
use tokio_tungstenite::{
    tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
    WebSocketStream,
};

pub(crate) fn allows_polling_fallback(error: &DomainError, policy: NetworkPolicy) -> bool {
    match error.code() {
        ErrorCode::CapabilityUnavailable => true,
        // A failed CONNECT authentication, certificate verification, DNS, and
        // a timeout can all surface as reqwest connection errors. Enterprise
        // must not guess which kind of error is permission to downgrade.
        ErrorCode::NetworkFailure | ErrorCode::Timeout => policy != NetworkPolicy::Enterprise,
        _ => false,
    }
}

fn invalid_upgrade() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolViolation,
        "invalid WebSocket upgrade response",
    )
}

fn verify_upgrade(headers: &HeaderMap, request_key: &str) -> Result<(), DomainError> {
    let unique_upgrade = headers.get_all(UPGRADE).iter().count() == 1
        && headers
            .get(UPGRADE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let connection_upgrade = headers.get_all(CONNECTION).iter().any(|value| {
        value.to_str().is_ok_and(|tokens| {
            tokens
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
        })
    });
    // Use tungstenite's RFC 6455 challenge primitive, not a custom handshake
    // hash. No extension or subprotocol has been offered.
    let expected = derive_accept_key(request_key.as_bytes());
    let valid_key = headers.get_all(SEC_WEBSOCKET_ACCEPT).iter().count() == 1
        && headers
            .get(SEC_WEBSOCKET_ACCEPT)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value == expected);
    if !unique_upgrade
        || !connection_upgrade
        || !valid_key
        || headers.contains_key(SEC_WEBSOCKET_EXTENSIONS)
        || headers.contains_key(SEC_WEBSOCKET_PROTOCOL)
    {
        return Err(invalid_upgrade());
    }
    Ok(())
}

pub(crate) async fn connect(
    client: &RelayHttpClient,
    ws_url: &str,
    config: WebSocketConfig,
) -> Result<WebSocketStream<reqwest::Upgraded>, DomainError> {
    connect_with_headers(client, ws_url, config, HeaderMap::new()).await
}

/// Business credentials stay out of URLs, redirects and error strings.
pub(crate) async fn connect_with_headers(
    client: &RelayHttpClient,
    ws_url: &str,
    config: WebSocketConfig,
    extra: HeaderMap,
) -> Result<WebSocketStream<reqwest::Upgraded>, DomainError> {
    let url = if let Some(rest) = ws_url.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = ws_url.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        return Err(DomainError::invalid_argument("invalid WebSocket URL"));
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let key = generate_key();
        let response = client
            .http()
            .get(url)
            .headers(extra)
            .version(Version::HTTP_11)
            .header(CONNECTION, "Upgrade")
            .header(UPGRADE, "websocket")
            .header(SEC_WEBSOCKET_VERSION, "13")
            .header(SEC_WEBSOCKET_KEY, &key)
            .send()
            .await
            .map_err(|_| {
                // reqwest retains the same configured proxy/TLS trust on
                // polling. Never expose its detailed error (may include URLs).
                DomainError::new(
                    ErrorCode::NetworkFailure,
                    "WebSocket connection unavailable",
                )
            })?;
        match response.status() {
            StatusCode::SWITCHING_PROTOCOLS => {}
            StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
            | StatusCode::PROXY_AUTHENTICATION_REQUIRED => {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "WebSocket upgrade denied by relay or proxy",
                ));
            }
            StatusCode::UPGRADE_REQUIRED
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::NOT_FOUND
            | StatusCode::NOT_IMPLEMENTED => {
                return Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "WebSocket upgrade unsupported",
                ));
            }
            status if status.is_server_error() => {
                return Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "WebSocket service unavailable",
                ));
            }
            _ => return Err(invalid_upgrade()),
        }
        verify_upgrade(response.headers(), &key)?;
        let stream = response.upgrade().await.map_err(|_| invalid_upgrade())?;
        Ok(WebSocketStream::from_raw_socket(stream, Role::Client, Some(config)).await)
    })
    .await
    .map_err(|_| DomainError::new(ErrorCode::Timeout, "WebSocket connection timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_wrong_key_unsolicited_extension_or_subprotocol() -> Result<(), DomainError> {
        let key = generate_key();
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, "WebSocket".parse().map_err(|_| invalid_upgrade())?);
        headers.insert(
            CONNECTION,
            "Keep-Alive, Upgrade"
                .parse()
                .map_err(|_| invalid_upgrade())?,
        );
        headers.insert(
            SEC_WEBSOCKET_ACCEPT,
            derive_accept_key(key.as_bytes())
                .parse()
                .map_err(|_| invalid_upgrade())?,
        );
        verify_upgrade(&headers, &key)?;
        assert!(verify_upgrade(&headers, &generate_key()).is_err());
        headers.insert(
            SEC_WEBSOCKET_EXTENSIONS,
            "permessage-deflate"
                .parse()
                .map_err(|_| invalid_upgrade())?,
        );
        assert!(verify_upgrade(&headers, &key).is_err());
        headers.remove(SEC_WEBSOCKET_EXTENSIONS);
        headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            "unrequested".parse().map_err(|_| invalid_upgrade())?,
        );
        assert!(verify_upgrade(&headers, &key).is_err());
        Ok(())
    }
    #[test]
    fn enterprise_requires_explicit_technical_evidence_before_degrading() {
        for code in [ErrorCode::NetworkFailure, ErrorCode::Timeout] {
            let error = DomainError::new(code, "fixture ambiguous transport failure");
            assert!(!allows_polling_fallback(&error, NetworkPolicy::Enterprise));
            assert!(allows_polling_fallback(&error, NetworkPolicy::Auto));
        }
        let explicit = DomainError::new(ErrorCode::CapabilityUnavailable, "explicit 426");
        assert!(allows_polling_fallback(
            &explicit,
            NetworkPolicy::Enterprise
        ));
        for code in [ErrorCode::PermissionDenied, ErrorCode::ProtocolViolation] {
            let error = DomainError::new(code, "fixture policy/protocol refusal");
            assert!(!allows_polling_fallback(&error, NetworkPolicy::Enterprise));
            assert!(!allows_polling_fallback(&error, NetworkPolicy::Auto));
        }
    }

    #[tokio::test]
    async fn explicit_upgrade_denial_is_not_business_transport_fallback(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::{connect_with_policy, TransportMode, TransportPreference};
        use agentlink_domain::{DeviceId, RouteId};
        use axum::{routing::get, Json, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        for (status, allowed) in [
            (StatusCode::UNAUTHORIZED, false),
            (StatusCode::FORBIDDEN, false),
            (StatusCode::PROXY_AUTHENTICATION_REQUIRED, false),
            (StatusCode::UPGRADE_REQUIRED, true),
        ] {
            let probes = Arc::new(AtomicUsize::new(0));
            let count = probes.clone();
            let router = Router::new()
                .route("/v1/ws", get(move || async move { status }))
                .route(
                    "/healthz",
                    get(move || {
                        let count = count.clone();
                        async move {
                            count.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({"status":"ok"}))
                        }
                    }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?;
            let server = tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            });
            let client = RelayHttpClient::new(format!("http://{address}"))?;
            let route = RouteId::new();
            let local = DeviceId::new();
            let mut proof: crate::MailboxCredential =
                serde_json::from_value(serde_json::json!(uuid::Uuid::new_v4()))?;
            proof.bind(&client, route, local);
            let client = client.with_mailbox(proof);
            let result = connect_with_policy(
                &client,
                NetworkPolicy::Enterprise,
                TransportPreference::Auto,
                route,
                local,
                DeviceId::new(),
            )
            .await;
            server.abort();
            if allowed {
                let (transport, _) = result?;
                assert_eq!(transport.capabilities().mode, TransportMode::HttpsPolling);
                assert_eq!(probes.load(Ordering::SeqCst), 1);
            } else {
                assert_eq!(
                    result.err().map(|error| error.code()),
                    Some(ErrorCode::PermissionDenied)
                );
                assert_eq!(
                    probes.load(Ordering::SeqCst),
                    0,
                    "a healthy polling endpoint does not override an explicit Upgrade denial"
                );
            }
        }
        Ok(())
    }
}
