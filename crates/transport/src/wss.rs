//! WSS 实时双向传输实现（基于 tokio-tungstenite + rustls）。
//! 所有内部通道均为有界通道，遵循禁止无界通道红线。

use crate::queue_metrics::Queued;
use crate::relay_client::RelayHttpClient;
use crate::{Transport, TransportCapabilities, TransportMode};
use agentlink_domain::{DeviceId, DomainError, ErrorCode, MessageId, RouteId};
use agentlink_protocol::{Envelope, MAX_RELAY_FRAME_BYTES, RELAY_BATCH_LIMIT};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, Notify};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};

const BOUNDED_CHANNEL_CAPACITY: usize = RELAY_BATCH_LIMIT;

fn out_frame_bytes(frame: &WsOutFrame) -> usize {
    match frame {
        WsOutFrame::Send { envelope, .. } => envelope.payload.len(),
        WsOutFrame::Ack { .. } => 0,
    }
}
fn in_item_bytes(item: &Result<Envelope, DomainError>) -> usize {
    item.as_ref().ok().map(|e| e.payload.len()).unwrap_or(0)
}
async fn send_out(
    tx: &mpsc::Sender<Queued<WsOutFrame>>,
    frame: WsOutFrame,
) -> Result<(), DomainError> {
    let permit = tx
        .reserve()
        .await
        .map_err(|_| DomainError::new(ErrorCode::NetworkFailure, "WSS outbound channel closed"))?;
    let bytes = out_frame_bytes(&frame);
    permit.send(Queued::outbound(frame, bytes));
    Ok(())
}
async fn send_in(
    tx: &mpsc::Sender<Queued<Result<Envelope, DomainError>>>,
    item: Result<Envelope, DomainError>,
) -> bool {
    let Ok(permit) = tx.reserve().await else {
        return false;
    };
    let bytes = in_item_bytes(&item);
    permit.send(Queued::inbound(item, bytes));
    true
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum WsOutFrame {
    Send {
        recipient_device_id: DeviceId,
        envelope: Envelope,
    },
    Ack {
        message_id: MessageId,
    },
}

#[derive(Deserialize)]
struct WsInFrame {
    #[allow(dead_code)]
    cursor: i64,
    envelope: Envelope,
}

#[derive(Deserialize)]
struct WsErrorFrame {
    error: WsErrorPayload,
}
#[derive(Deserialize)]
struct WsErrorPayload {
    code: ErrorCode,
}

fn decode_text(text: &str) -> Result<Envelope, DomainError> {
    if let Ok(frame) = serde_json::from_str::<WsInFrame>(text) {
        return Ok(frame.envelope);
    }
    if let Ok(frame) = serde_json::from_str::<WsErrorFrame>(text) {
        // Relay text is untrusted; retain only the stable typed code.
        return Err(DomainError::new(
            frame.error.code,
            "relay rejected a WebSocket frame; reconnect required",
        )
        .with_retryable(false));
    }
    Err(DomainError::new(
        ErrorCode::ProtocolViolation,
        "invalid relay WebSocket frame",
    ))
}

pub struct WssTransport {
    peer_device_id: DeviceId,
    out_tx: Mutex<Option<mpsc::Sender<Queued<WsOutFrame>>>>,
    in_rx: Mutex<mpsc::Receiver<Queued<Result<Envelope, DomainError>>>>,
    closed: AtomicBool,
    loss: tokio::sync::watch::Receiver<bool>,
    io_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl WssTransport {
    pub async fn connect(
        client: &RelayHttpClient,
        route_id: RouteId,
        local_device_id: DeviceId,
        peer_device_id: DeviceId,
    ) -> Result<Self, DomainError> {
        let ws_url = client.ws_url(route_id, local_device_id)?;
        let mut headers = client.mailbox_headers(route_id, local_device_id)?;
        headers.extend(client.network_control_headers(route_id, local_device_id)?);
        let ws_stream = crate::ws_upgrade::connect_with_headers(
            client,
            &ws_url,
            WebSocketConfig::default()
                .max_message_size(Some(MAX_RELAY_FRAME_BYTES))
                .max_frame_size(Some(MAX_RELAY_FRAME_BYTES)),
            headers,
        )
        .await?;

        let (mut ws_write, mut ws_read) = ws_stream.split();
        let (out_tx, mut out_rx) = mpsc::channel::<Queued<WsOutFrame>>(BOUNDED_CHANNEL_CAPACITY);
        let (in_tx, in_rx) =
            mpsc::channel::<Queued<Result<Envelope, DomainError>>>(BOUNDED_CHANNEL_CAPACITY);
        let flush = Arc::new(Notify::new());
        let flush_read = Arc::clone(&flush);
        let write_error = in_tx.clone();

        let (lost, loss) = tokio::sync::watch::channel(false);
        let io_task = tokio::spawn(async move {
            let write_fut = async move {
                loop {
                    let result = tokio::select! {
                        frame = out_rx.recv() => {
                            match frame {
                                Some(frame) => {
                                    let frame = frame.into_inner();
                                    match serde_json::to_string(&frame) {
                                        Ok(text) => ws_write.send(Message::Text(text.into())).await,
                                        Err(_) => {
                                            let _ = send_in(&write_error, Err(DomainError::new(
                                                ErrorCode::InternalError, "cannot encode WebSocket frame"))).await;
                                            return;
                                        }
                                    }
                                },
                                None => {
                                    let _ = ws_write.send(Message::Close(None)).await;
                                    return;
                                }
                            }
                        },
                        _ = flush.notified() => ws_write.flush().await,
                    };
                    if result.is_err() {
                        let _ = send_in(
                            &write_error,
                            Err(DomainError::new(
                                ErrorCode::NetworkFailure,
                                "WebSocket write failed",
                            )),
                        )
                        .await;
                        return;
                    }
                }
            };

            let read_fut = async move {
                while let Some(result) = ws_read.next().await {
                    match result {
                        Ok(Message::Text(text)) => {
                            let frame = decode_text(&text);
                            let failed = frame.is_err();
                            if !send_in(&in_tx, frame).await || failed {
                                return;
                            }
                        }
                        Ok(Message::Ping(_)) => flush_read.notify_one(),
                        Ok(Message::Close(_)) => break,
                        Ok(_) => {}
                        Err(_) => {
                            let _ = send_in(
                                &in_tx,
                                Err(DomainError::new(
                                    ErrorCode::NetworkFailure,
                                    "WebSocket read failed",
                                )),
                            )
                            .await;
                            return;
                        }
                    }
                }
            };

            tokio::select! {
                () = write_fut => {}
                () = read_fut => {}
            }
            lost.send_replace(true);
        });

        Ok(Self {
            peer_device_id,
            out_tx: Mutex::new(Some(out_tx)),
            in_rx: Mutex::new(in_rx),
            closed: AtomicBool::new(false),
            loss,
            io_task: Mutex::new(Some(io_task)),
        })
    }
}

#[async_trait]
impl Transport for WssTransport {
    async fn send(&self, envelope: Envelope) -> Result<(), DomainError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(DomainError::new(
                ErrorCode::NetworkFailure,
                "WSS transport is closed",
            ));
        }
        let tx = {
            let guard = self.out_tx.lock().await;
            guard.clone()
        }
        .ok_or_else(|| DomainError::new(ErrorCode::NetworkFailure, "WSS transport is closed"))?;
        send_out(
            &tx,
            WsOutFrame::Send {
                recipient_device_id: self.peer_device_id,
                envelope,
            },
        )
        .await
    }

    async fn recv(&self) -> Result<Option<Envelope>, DomainError> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut rx = self.in_rx.lock().await;
        rx.recv().await.map(Queued::into_inner).transpose()
    }

    async fn ack(&self, message_id: MessageId) -> Result<(), DomainError> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let tx = {
            let guard = self.out_tx.lock().await;
            guard.clone()
        };
        if let Some(tx) = tx {
            let _ = send_out(&tx, WsOutFrame::Ack { message_id }).await;
        }
        Ok(())
    }

    async fn close(&self) -> Result<(), DomainError> {
        self.closed.store(true, Ordering::Release);
        let _ = self.out_tx.lock().await.take();
        if let Some(handle) = self.io_task.lock().await.take() {
            let abort_handle = handle.abort_handle();
            if tokio::time::timeout(std::time::Duration::from_millis(250), handle)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
        // The IO task owns every inbound sender. Once it stops, an
        // in-flight recv releases the lock; discard data that close() makes
        // inaccessible instead of retaining it until the outer Arc drops.
        let mut rx = self.in_rx.lock().await;
        rx.close();
        while rx.try_recv().is_ok() {}
        Ok(())
    }

    fn loss_signal(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        Some(self.loss.clone())
    }

    fn capabilities(&self) -> TransportCapabilities {
        TransportCapabilities {
            supports_pty: true,
            supports_realtime_push: true,
            mode: TransportMode::Wss,
        }
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use crate::{relay_ws_queue_snapshot, RelayWsQueueSnapshot};
    use std::time::Duration;

    fn envelope(payload: &str) -> Envelope {
        Envelope {
            v: agentlink_protocol::PROTOCOL_VERSION_V1,
            route_id: RouteId::new(),
            message_id: MessageId::new(),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(1),
            payload: payload.into(),
        }
    }
    fn frame(payload: &str) -> WsOutFrame {
        WsOutFrame::Send {
            recipient_device_id: DeviceId::new(),
            envelope: envelope(payload),
        }
    }

    // Gauges are process-wide. Exercise every path sequentially in one test,
    // with exact deltas across multiple real bounded Tokio channels.
    #[tokio::test]
    async fn cancelled_full_queue_does_not_leave_phantom_messages(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let initial = relay_ws_queue_snapshot();
        assert_eq!(initial, RelayWsQueueSnapshot::default());
        let (tx, mut rx) = mpsc::channel(1);
        let (in_tx, mut in_rx) = mpsc::channel(1);
        send_out(&tx, frame("abcd")).await?;
        assert!(send_in(&in_tx, Ok(envelope("12345678"))).await);
        assert_eq!(
            relay_ws_queue_snapshot(),
            RelayWsQueueSnapshot {
                out_messages: 1,
                out_bytes: 4,
                in_messages: 1,
                in_bytes: 8,
            }
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(5), send_out(&tx, frame("cancel!")))
                .await
                .is_err()
        );
        assert!(tokio::time::timeout(
            Duration::from_millis(5),
            send_in(&in_tx, Ok(envelope("cancel!")))
        )
        .await
        .is_err());
        // A bounded wait that times out must not count the rejected frame.
        assert_eq!(
            relay_ws_queue_snapshot(),
            RelayWsQueueSnapshot {
                out_messages: 1,
                out_bytes: 4,
                in_messages: 1,
                in_bytes: 8,
            }
        );

        // Explicit task cancellation while waiting for capacity.
        let tx2 = tx.clone();
        let waiting = tokio::spawn(async move { send_out(&tx2, frame("waiting")).await });
        tokio::task::yield_now().await;
        waiting.abort();
        assert!(waiting.await.is_err());
        assert_eq!(relay_ws_queue_snapshot().out_messages, 1);
        assert_eq!(relay_ws_queue_snapshot().out_bytes, 4);
        let _ = rx
            .recv()
            .await
            .ok_or("missing accepted frame")?
            .into_inner();
        let _ = in_rx
            .recv()
            .await
            .ok_or("missing accepted envelope")?
            .into_inner()?;
        assert_eq!(relay_ws_queue_snapshot(), initial);

        // Two concurrent connections hold independent gauges. Closing one
        // receiver while full drops the admitted messages, not the waiters.
        let (other_tx, other_rx) = mpsc::channel(1);
        send_out(
            &tx,
            WsOutFrame::Ack {
                message_id: MessageId::new(),
            },
        )
        .await?;
        send_out(&other_tx, frame("other")).await?;
        assert_eq!(relay_ws_queue_snapshot().out_messages, 2);
        let abortable = tokio::spawn(async move {
            let _held_receiver = other_rx;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        abortable.abort();
        assert!(abortable.await.is_err());
        assert_eq!(relay_ws_queue_snapshot().out_messages, 1);
        assert!(send_out(&other_tx, frame("closed")).await.is_err());
        assert_eq!(
            relay_ws_queue_snapshot(),
            RelayWsQueueSnapshot {
                out_messages: 1,
                out_bytes: 0,
                in_messages: 0,
                in_bytes: 0,
            }
        );
        assert!(
            send_in(
                &in_tx,
                Err(DomainError::new(ErrorCode::NetworkFailure, "fixture"))
            )
            .await
        );
        // An error item occupies a bounded slot but has no payload bytes.
        assert_eq!(
            relay_ws_queue_snapshot(),
            RelayWsQueueSnapshot {
                out_messages: 1,
                out_bytes: 0,
                in_messages: 1,
                in_bytes: 0,
            }
        );
        let _ = in_rx.recv().await.ok_or("missing error item")?;
        assert_eq!(
            relay_ws_queue_snapshot(),
            RelayWsQueueSnapshot {
                out_messages: 1,
                out_bytes: 0,
                in_messages: 0,
                in_bytes: 0,
            }
        );
        drop(in_rx);
        assert!(!send_in(&in_tx, Ok(envelope("closed"))).await);
        drop(rx);
        assert_eq!(relay_ws_queue_snapshot(), initial);

        // Closing a live transport releases inaccessible inbound receipts
        // even while the caller still holds the transport object.
        let (closing_tx, closing_rx) = mpsc::channel(1);
        let (_loss_tx, loss) = tokio::sync::watch::channel(false);
        assert!(send_in(&closing_tx, Ok(envelope("data"))).await);
        let transport = WssTransport {
            peer_device_id: DeviceId::new(),
            out_tx: Mutex::new(None),
            in_rx: Mutex::new(closing_rx),
            closed: AtomicBool::new(false),
            loss,
            io_task: Mutex::new(None),
        };
        tokio::time::timeout(Duration::from_secs(1), transport.close()).await??;
        assert_eq!(relay_ws_queue_snapshot(), initial);
        assert!(!send_in(&closing_tx, Ok(envelope("closed"))).await);
        assert_eq!(transport.recv().await?, None);
        Ok(())
    }
}
