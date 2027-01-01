//! HTTPS 有界长轮询传输实现：当 WSS 不可用且策略允许时接管密文收发。
//! 首版不支持交互式 PTY（`supports_pty = false`）。

use crate::relay_client::{map_mailbox_status, RelayHttpClient};
use crate::{Transport, TransportCapabilities, TransportMode};
use agentlink_domain::{DeviceId, DomainError, ErrorCode, MessageId, RouteId};
use agentlink_protocol::{Envelope, MAX_RELAY_FRAME_BYTES, RELAY_BATCH_LIMIT};
use async_trait::async_trait;
use serde::Deserialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use tokio::sync::Mutex;

#[derive(Deserialize)]
struct PolledItem {
    cursor: i64,
    envelope: Envelope,
}

#[derive(Deserialize)]
struct PollResp {
    envelopes: Vec<PolledItem>,
}

pub struct HttpsPollingTransport {
    client: RelayHttpClient,
    route_id: RouteId,
    local_device_id: DeviceId,
    peer_device_id: DeviceId,
    cursor: AtomicI64,
    buffer: Mutex<VecDeque<Envelope>>,
    closed: AtomicBool,
    poll_wait_ms: u64,
}

impl HttpsPollingTransport {
    #[must_use]
    pub fn new(
        client: RelayHttpClient,
        route_id: RouteId,
        local_device_id: DeviceId,
        peer_device_id: DeviceId,
    ) -> Self {
        Self {
            client,
            route_id,
            local_device_id,
            peer_device_id,
            cursor: AtomicI64::new(0),
            buffer: Mutex::new(VecDeque::new()),
            closed: AtomicBool::new(false),
            poll_wait_ms: 2_000,
        }
    }
}

#[async_trait]
impl Transport for HttpsPollingTransport {
    async fn send(&self, envelope: Envelope) -> Result<(), DomainError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(DomainError::new(
                ErrorCode::NetworkFailure,
                "HTTPS transport is closed",
            ));
        }
        let resp = self
            .client
            .http()
            .post(format!("{}/v1/envelopes", self.client.base_url()))
            .headers(
                self.client
                    .mailbox_headers(self.route_id, self.local_device_id)?,
            )
            .json(&serde_json::json!({
                "recipient_device_id": self.peer_device_id,
                "envelope": envelope,
            }))
            .send()
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::NetworkFailure, "failed to send HTTPS envelope")
            })?;
        map_mailbox_status(resp.status())
    }

    async fn recv(&self) -> Result<Option<Envelope>, DomainError> {
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Ok(None);
            }
            {
                let mut buf = self.buffer.lock().await;
                if let Some(env) = buf.pop_front() {
                    return Ok(Some(env));
                }
            }

            let after = self.cursor.load(Ordering::Acquire);
            let mut resp = self
                .client
                .http()
                .get(format!("{}/v1/envelopes", self.client.base_url()))
                .headers(
                    self.client
                        .mailbox_headers(self.route_id, self.local_device_id)?,
                )
                .query(&[
                    ("route_id", self.route_id.to_string()),
                    ("device_id", self.local_device_id.to_string()),
                    ("after_cursor", after.to_string()),
                    ("wait_ms", self.poll_wait_ms.to_string()),
                    ("limit", RELAY_BATCH_LIMIT.to_string()),
                ])
                .send()
                .await
                .map_err(|_| {
                    DomainError::new(ErrorCode::NetworkFailure, "HTTPS poll request failed")
                })?;
            map_mailbox_status(resp.status())?;

            // Bound even a malicious or misconfigured relay which ignores the
            // requested batch limit, without relying on Content-Length.
            const MAX_POLL_BYTES: usize = RELAY_BATCH_LIMIT * MAX_RELAY_FRAME_BYTES + 4096;
            let invalid =
                || DomainError::new(ErrorCode::ProtocolViolation, "invalid HTTPS poll payload");
            if resp
                .content_length()
                .is_some_and(|n| n > MAX_POLL_BYTES as u64)
            {
                return Err(invalid());
            }
            let mut raw = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|_| invalid())? {
                if chunk.len() > MAX_POLL_BYTES - raw.len() {
                    return Err(invalid());
                }
                raw.extend_from_slice(&chunk);
            }
            let body: PollResp = serde_json::from_slice(&raw).map_err(|_| invalid())?;
            if body.envelopes.len() > RELAY_BATCH_LIMIT {
                return Err(invalid());
            }
            if body.envelopes.is_empty() {
                continue;
            }
            let mut buf = self.buffer.lock().await;
            for item in body.envelopes {
                self.cursor.store(item.cursor, Ordering::Release);
                buf.push_back(item.envelope);
            }
            if let Some(env) = buf.pop_front() {
                return Ok(Some(env));
            }
        }
    }

    async fn ack(&self, message_id: MessageId) -> Result<(), DomainError> {
        let resp = self
            .client
            .http()
            .post(format!("{}/v1/envelopes/ack", self.client.base_url()))
            .headers(
                self.client
                    .mailbox_headers(self.route_id, self.local_device_id)?,
            )
            .json(&serde_json::json!({
                "route_id": self.route_id,
                "device_id": self.local_device_id,
                "message_id": message_id,
            }))
            .send()
            .await
            .map_err(|_| DomainError::new(ErrorCode::NetworkFailure, "HTTPS ack request failed"))?;
        map_mailbox_status(resp.status())
    }

    async fn close(&self) -> Result<(), DomainError> {
        self.closed.store(true, Ordering::Release);
        Ok(())
    }

    fn capabilities(&self) -> TransportCapabilities {
        TransportCapabilities {
            supports_pty: false,
            supports_realtime_push: false,
            mode: TransportMode::HttpsPolling,
        }
    }
}
