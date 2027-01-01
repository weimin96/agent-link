//! WSS 实时双向传输实现（基于 tokio-tungstenite + rustls）。
//! 所有内部通道均为有界通道，遵循禁止无界通道红线。

use crate::queue_metrics::{in_add, in_sub, out_add, out_sub};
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
async fn send_out(tx: &mpsc::Sender<WsOutFrame>, frame: WsOutFrame) -> Result<(), DomainError> {
    let bytes = out_frame_bytes(&frame);
    out_add(bytes);
    match tx.send(frame).await {
        Ok(()) => Ok(()),
        Err(_) => {
            out_sub(bytes);
            Err(DomainError::new(
                ErrorCode::NetworkFailure,
                "WSS outbound channel closed",
            ))
        }
    }
}
async fn send_in(
    tx: &mpsc::Sender<Result<Envelope, DomainError>>,
    item: Result<Envelope, DomainError>,
) -> bool {
    let bytes = in_item_bytes(&item);
    in_add(bytes);
    match tx.send(item).await {
        Ok(()) => true,
        Err(_) => {
            in_sub(bytes);
            false
        }
    }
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
    out_tx: Mutex<Option<mpsc::Sender<WsOutFrame>>>,
    in_rx: Mutex<mpsc::Receiver<Result<Envelope, DomainError>>>,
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
        let (out_tx, mut out_rx) = mpsc::channel::<WsOutFrame>(BOUNDED_CHANNEL_CAPACITY);
        let (in_tx, in_rx) =
            mpsc::channel::<Result<Envelope, DomainError>>(BOUNDED_CHANNEL_CAPACITY);
        let flush = Arc::new(Notify::new());
        let flush_read = Arc::clone(&flush);
        let write_error = in_tx.clone();

        let (lost, loss) = tokio::sync::watch::channel(false);
        let io_task = tokio::spawn(async move {
            let write_fut = async move {
                async {
                loop {
                    let result = tokio::select! {
                        frame = out_rx.recv() => {
                            match frame {
                                Some(frame) => {
                                    out_sub(out_frame_bytes(&frame));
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
                        let _ = send_in(&write_error, Err(DomainError::new(
                            ErrorCode::NetworkFailure,
                            "WebSocket write failed",
                        ))).await;
                        return;
                    }
                }
            }.await;
                // Release gauges for frames abandoned when the writer loop exits.
                while let Ok(frame) = out_rx.try_recv() {
                    out_sub(out_frame_bytes(&frame));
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
        let next = rx.recv().await;
        if let Some(item) = &next {
            in_sub(in_item_bytes(item));
        }
        next.transpose()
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

impl Drop for WssTransport {
    fn drop(&mut self) {
        if let Ok(mut rx) = self.in_rx.try_lock() {
            while let Ok(item) = rx.try_recv() {
                in_sub(in_item_bytes(&item));
            }
        }
    }
}
