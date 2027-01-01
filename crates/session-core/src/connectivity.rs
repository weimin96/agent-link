//! Read-only observation on one explicitly selected, already authenticated session.
//! No new connection, reconnect, approval override, or device metadata export.
use devbridge_application::ControllerSession;
use devbridge_domain::{DomainError, ErrorCode};
use devbridge_transport::{DirectFileKind, TransportMode};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Copy, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlPath {
    Wss,
    HttpsPolling,
    MemoryFixture,
}
#[derive(Debug, Copy, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PeerReceipt {
    pub control_path: ControlPath,
    /// Includes local admission/queueing, remote handling and the authenticated reply.
    pub control_request_elapsed_ms: u64,
    /// Ready authenticated file lane, not proof of bytes delivered by that lane.
    pub ready_direct_file_lane: Option<DirectFileKind>,
}
pub async fn peer_receipt(session: &ControllerSession) -> Result<PeerReceipt, DomainError> {
    let started = Instant::now();
    // query_info validates session/request/target identity and the normal target grant.
    // Do not add a cancellation timeout around an in-flight ordered business RPC.
    session.query_info().await.map_err(|e| {
        DomainError::new(
            e.code(),
            "selected peer did not confirm the information request",
        )
    })?;
    let elapsed = started.elapsed();
    if session.is_closed() {
        return Err(DomainError::new(
            ErrorCode::SessionRevoked,
            "selected session stopped",
        ));
    }
    let control_path = match session.transport_mode {
        TransportMode::Wss => ControlPath::Wss,
        TransportMode::HttpsPolling => ControlPath::HttpsPolling,
        TransportMode::InMemory => ControlPath::MemoryFixture,
    };
    Ok(PeerReceipt {
        control_path,
        control_request_elapsed_ms: elapsed.as_millis().min(u64::MAX as u128) as u64,
        ready_direct_file_lane: session
            .direct_file_kind()
            .filter(|_| session.direct_file_lane_available()),
    })
}
