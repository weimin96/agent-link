//! Compatibility boundaries: a code cannot be consumed through the legacy route.
use agentlink_domain::{DeviceId, ErrorCode, RouteId};
use agentlink_transport::RelayHttpClient;
use axum::{routing::post, Json, Router};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[tokio::test]
async fn unsupported_relay_does_not_receive_a_code_only_retry(
) -> Result<(), Box<dyn std::error::Error>> {
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let app = Router::new().route(
        "/v1/invites/claim-target",
        post(move || async move {
            calls.fetch_add(1, Ordering::Relaxed);
            "legacy"
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let result = RelayHttpClient::new(&url)?
        .claim_invite(DeviceId::new(), DeviceId::new(), &"b".repeat(64))
        .await;
    assert_eq!(
        result.err().map(|e| e.code()),
        Some(ErrorCode::UnsupportedVersion)
    );
    assert_eq!(count.load(Ordering::Relaxed), 0);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn mismatched_target_receipt_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let app=Router::new().route("/v1/mailbox/claim-target",post(||async {Json(serde_json::json!({
        "mailbox_credential":uuid::Uuid::new_v4(),"invite_id":uuid::Uuid::new_v4(),"route_id":RouteId::new(),"target_device_id":DeviceId::new()
    }))}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let result = RelayHttpClient::new(&url)?
        .claim_invite(DeviceId::new(), DeviceId::new(), &"b".repeat(64))
        .await;
    assert_eq!(
        result.err().map(|e| e.code()),
        Some(ErrorCode::ProtocolViolation)
    );
    server.abort();
    Ok(())
}

/// An old relay may accept the parent remembered-invite request while missing
/// both the alias and the target-bound claim endpoints.
#[tokio::test]
async fn old_invite_relay_reports_required_upgrade_on_aliases(
) -> Result<(), Box<dyn std::error::Error>> {
    let app = Router::new().route(
        "/v1/mailbox/remembered-invites",
        post(|| async {
            Json(serde_json::json!({
                "mailbox_credential":uuid::Uuid::new_v4(),"invite_id": uuid::Uuid::new_v4(),
                "route_id": RouteId::new(),
                "expires_at": chrono::Utc::now()+chrono::Duration::minutes(10)
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = RelayHttpClient::new(url)?;
    let device = DeviceId::new();
    let publisher = "fixture-publisher";
    let receipt = client
        .arm_remembered_invite(device, publisher, Some(600))
        .await?;
    for long in [false, true] {
        let error = client
            .set_invite_alias(
                device,
                receipt.route_id,
                publisher,
                long,
                Some("fixture-lookup"),
                Some(publisher),
            )
            .await
            .err()
            .ok_or("old relay must fail")?;
        assert_eq!(error.code(), ErrorCode::UnsupportedVersion);
        assert_eq!(error.message(), "RELAY_ASSISTANCE_UPGRADE_REQUIRED");
        assert!(!error.retryable());
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn required_invite_http_errors_keep_auth_conflict_and_version_distinct(
) -> Result<(), Box<dyn std::error::Error>> {
    use axum::http::StatusCode;
    for (status, expected) in [
        (StatusCode::NOT_FOUND, ErrorCode::UnsupportedVersion),
        (StatusCode::UPGRADE_REQUIRED, ErrorCode::UnsupportedVersion),
        (StatusCode::UNAUTHORIZED, ErrorCode::Unauthenticated),
        (StatusCode::FORBIDDEN, ErrorCode::InviteInvalid),
        (StatusCode::CONFLICT, ErrorCode::RequestConflict),
        (StatusCode::TOO_MANY_REQUESTS, ErrorCode::RateLimited),
        (StatusCode::BAD_GATEWAY, ErrorCode::NetworkFailure),
    ] {
        let app = Router::new()
            .route(
                "/v1/invite-alias",
                post(move || async move { (status, "fixture-secret") }),
            )
            .route(
                "/v1/mailbox/remembered-invites",
                post(move || async move { (status, "fixture-secret") }),
            )
            .route(
                "/v1/mailbox/claim-target",
                post(move || async move { (status, "fixture-secret") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = RelayHttpClient::new(url)?;
        let device = DeviceId::new();
        let alias = client
            .set_invite_alias(
                device,
                RouteId::new(),
                "fixture-publisher",
                false,
                Some("fixture-hash"),
                None,
            )
            .await
            .err();
        let arm = client
            .arm_remembered_invite(device, "fixture-publisher", Some(600))
            .await
            .err();
        let claim = client
            .claim_invite(DeviceId::new(), device, &"b".repeat(64))
            .await
            .err();
        for error in [alias, arm, claim] {
            let error = error.ok_or("operation must fail")?;
            assert_eq!(error.code(), expected, "unexpected mapping for {status}");
            assert!(!error.message().contains("fixture-secret"));
            if expected == ErrorCode::UnsupportedVersion {
                assert_eq!(error.message(), "RELAY_ASSISTANCE_UPGRADE_REQUIRED");
            }
        }
        server.abort();
    }
    Ok(())
}

#[tokio::test]
async fn public_pake_claim_does_not_blame_the_untransmitted_password(
) -> Result<(), Box<dyn std::error::Error>> {
    use axum::http::StatusCode;
    for (status, expected, reason) in [
        (
            StatusCode::FORBIDDEN,
            ErrorCode::CapabilityUnavailable,
            Some("assistance_receive_unavailable"),
        ),
        (StatusCode::TOO_MANY_REQUESTS, ErrorCode::RateLimited, None),
        (StatusCode::BAD_GATEWAY, ErrorCode::NetworkFailure, None),
        (StatusCode::NOT_FOUND, ErrorCode::UnsupportedVersion, None),
    ] {
        let app = Router::new().route(
            "/v1/mailbox/claim-target",
            post(move || async move { status }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let client = RelayHttpClient::new(format!("http://{}", listener.local_addr()?))?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        for tag in ["pake1-short", "pake1-long"] {
            let err = client
                .claim_pake_invite(DeviceId::new(), DeviceId::new(), tag)
                .await
                .err()
                .ok_or("expected claim failure")?;
            assert_eq!(err.code(), expected);
            if let Some(reason) = reason {
                assert_eq!(err.message(), reason);
            }
        }
        server.abort();
    }
    Ok(())
}
