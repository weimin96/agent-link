//! Controller browsing, verified file transfer, and local commit.
use super::*;
use agentlink_storage::OwnerTransferStopKind;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Per-invocation upload telemetry. Roundtrip includes both target work
/// and transport/codec/scheduling; target timing is optional and not proof
/// of anything beyond the already independently verified durable ACK.
#[derive(Default, serde::Serialize)]
struct UploadProfile {
    elapsed_us: u64,
    bulk_queue_us: u64,
    source_hash_us: u64,
    offer_approval_roundtrip_us: u64,
    resume_prefix_us: u64,
    source_read_us: u64,
    source_stream_hash_us: u64,
    wire_queue_us: u64,
    chunk_ack_roundtrip_us: u64,
    commit_or_suspend_roundtrip_us: u64,
    payload_bytes: u64,
    ack_count: u64,
    sent_frames: u64,
    direct_reference_count: u64,
    negotiated_window_chunks: u8,
    reduced_windows: u64,
    largest_window_used: u8,
    compact_file_frames: bool,
    wire_payload_bytes: u64,
    direct_ciphertext_bytes: u64,
    peak_unconfirmed_bytes: u64,
    timed_ack_count: u64,
    target_decode_us: u64,
    target_validation_us: u64,
    target_data_write_sync_us: u64,
    target_prefix_hash_us: u64,
    target_checkpoint_sync_us: u64,
}
fn micros(start: std::time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}
impl UploadProfile {
    fn ack(&mut self, bytes: u64, target: Option<agentlink_protocol::TransferChunkTiming>) {
        self.payload_bytes = self.payload_bytes.saturating_add(bytes);
        self.ack_count = self.ack_count.saturating_add(1);
        if let Some(t) = target {
            self.timed_ack_count = self.timed_ack_count.saturating_add(1);
            self.target_decode_us = self.target_decode_us.saturating_add(t.decode_us);
            self.target_validation_us = self.target_validation_us.saturating_add(t.validation_us);
            self.target_data_write_sync_us = self
                .target_data_write_sync_us
                .saturating_add(t.data_write_sync_us);
            self.target_prefix_hash_us =
                self.target_prefix_hash_us.saturating_add(t.prefix_hash_us);
            self.target_checkpoint_sync_us = self
                .target_checkpoint_sync_us
                .saturating_add(t.checkpoint_sync_us);
        }
    }
}
#[derive(Default, serde::Serialize)]
struct DownloadProfile {
    elapsed_us: u64,
    bulk_queue_us: u64,
    prepare_destination_us: u64,
    wire_queue_us: u64,
    chunk_roundtrip_us: u64,
    window_assembly_us: u64,
    local_write_us: u64,
    local_hash_us: u64,
    local_sync_us: u64,
    local_commit_us: u64,
    payload_bytes: u64,
    chunk_count: u64,
    window_count: u64,
    reduced_windows: u64,
    largest_window_used: u8,
    direct_ciphertext_bytes: u64,
}
/// One bounded download window; all fragments must be correlated and complete
/// before releasing the ordered RPC gate. The local write/checkpoint follows.
pub(super) struct PullWindow {
    pub bytes: Vec<u8>,
    #[allow(dead_code)]
    live: crate::transfer_memory_metrics::RecvLiveGuard,
    pub next: u64,
    pub total: u64,
    pub final_sha: Option<String>,
    frames: u64,
    decode_us: u64,
    direct_bytes: u64,
}
impl ControllerSession {
    pub(super) async fn receive_pull_window(
        &self,
        request: &InnerMessage,
        expected_total: Option<u64>,
        expected_sha: Option<&str>,
        receipt: &mut PendingReceipt<'_>,
        path: &mut Option<TransferDataPath>,
    ) -> Result<PullWindow, DomainError> {
        let invalid = || {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid pull response cursor, window, length or digest",
            )
        };
        let body = match &request.body {
            MessageBody::FilePullRequest(body) | MessageBody::FilePullRead(body) => body,
            _ => return Err(invalid()),
        };
        let count = body
            .pull_window_chunks
            .unwrap_or(1)
            .clamp(1, agentlink_protocol::MAX_DIRECT_FILE_WINDOW_PARTS);
        let mut next = body.offset;
        let mut total = expected_total;
        let mut remaining = None;
        let mut bytes = Vec::new();
        let mut live_guard = crate::transfer_memory_metrics::RecvLiveGuard::new(0);
        let mut frames = 0u64;
        let mut decode_us = 0u64;
        let mut direct_bytes = 0u64;
        self.send_request(request, receipt).await?;
        loop {
            let before = self.transport.direct_received_bytes();
            let response = self
                .recv_response_for(request.request_id, request.deadline)
                .await?;
            if let MessageBody::SessionRevoke(rev) = &response.body {
                return Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    format!("session revoked: {}", rev.reason),
                ));
            }
            if response.session_id != self.session_id || response.request_id != request.request_id {
                return Err(invalid());
            }
            let chunk = match response.body {
                MessageBody::FilePullResponse(chunk) => chunk,
                MessageBody::Error(err) => {
                    receipt.confirm();
                    return Err(DomainError::new(err.code, err.message));
                }
                _ => return Err(invalid()),
            };
            let started = std::time::Instant::now();
            let raw = chunk.data;
            let end = next.checked_add(raw.len() as u64).ok_or_else(invalid)?;
            if chunk.path != body.path
                || chunk.offset != next
                || total.is_some_and(|n| n != chunk.total_size)
                || raw.len() > body.limit.clamp(1, REMOTE_FILE_CHUNK_BYTES)
                || end > chunk.total_size
                || chunk.eof != (end == chunk.total_size)
                || (!chunk.eof && raw.is_empty())
            {
                return Err(invalid());
            }
            if chunk.eof
                && (chunk.sha256.len() != 64
                    || !chunk.sha256.bytes().all(|c| c.is_ascii_hexdigit())
                    || expected_sha.is_some_and(|sha| sha != chunk.sha256))
            {
                return Err(invalid());
            }
            let left = chunk.window_remaining.unwrap_or(0);
            if let Some(expected) = remaining {
                if chunk.window_remaining != Some(expected) {
                    return Err(invalid());
                }
            } else if left >= count {
                return Err(invalid());
            }
            if left > 0 && chunk.eof {
                return Err(invalid());
            }
            frames += 1;
            if frames > u64::from(count) {
                return Err(invalid());
            }
            let direct = self
                .transport
                .direct_received_bytes()
                .saturating_sub(before);
            direct_bytes = direct_bytes.saturating_add(direct);
            TransferDataPath::record(
                path,
                if direct > 0 {
                    self.transport.direct_file_kind()
                } else {
                    None
                },
            );
            if bytes.is_empty() {
                bytes = raw;
                bytes.reserve_exact(
                    usize::from(left) * body.limit.clamp(1, REMOTE_FILE_CHUNK_BYTES),
                );
            } else {
                bytes.extend_from_slice(&raw);
            }
            live_guard.set(bytes.len());
            decode_us = decode_us.saturating_add(micros(started));
            total = Some(chunk.total_size);
            next = end;
            if left == 0 {
                receipt.confirm();
                return Ok(PullWindow {
                    bytes,
                    live: live_guard,
                    next,
                    total: chunk.total_size,
                    final_sha: chunk.eof.then_some(chunk.sha256),
                    frames,
                    decode_us,
                    direct_bytes,
                });
            }
            remaining = Some(left - 1);
        }
    }
}
struct UploadRequest {
    dry_run: bool,
    resumable: Option<ResumablePush>,
    requested_window: u8,
    auto: Option<PreparedAutoPush>,
    control: Option<TransferControl>,
}
impl ControllerSession {
    /// 列出目标端授权目录中的允许文件（`agentlink file list --session`）。
    pub async fn file_list_page(
        &self,
        root_id: &str,
        path: &str,
        cursor: Option<String>,
        limit: Option<u16>,
    ) -> Result<FileListResponseBody, DomainError> {
        if !self.paged_file_list {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "target does not support bounded directory pages; upgrade target",
            ));
        }
        let limit = limit.unwrap_or(128);
        if !(1..=256).contains(&limit) || cursor.as_ref().is_some_and(|s| s.len() > 48) {
            return Err(DomainError::invalid_argument(
                "invalid directory page limit or cursor",
            ));
        }
        let _rpc = self.begin_rpc().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let msg = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq,
            deadline: Utc::now() + Duration::seconds(30),
            body: MessageBody::FileListRequest(FileListRequestBody {
                root_id: root_id.to_owned(),
                path: path.to_owned(),
                cursor,
                limit: Some(limit),
            }),
        };
        self.send_request(&msg, &mut receipt).await?;
        let resp = self.recv_response_for(msg.request_id, msg.deadline).await?;
        match resp.body {
            MessageBody::FileListResponse(body)
                if resp.session_id == self.session_id && resp.request_id == msg.request_id =>
            {
                if body.entries.len() > usize::from(limit)
                    || body.has_more != body.next_cursor.is_some()
                    || body
                        .next_cursor
                        .as_ref()
                        .is_some_and(|c| c.is_empty() || c.len() > 48 || body.entries.is_empty())
                {
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "invalid directory page receipt",
                    ));
                }
                receipt.confirm();
                Ok(body)
            }
            MessageBody::Error(err)
                if resp.session_id == self.session_id && resp.request_id == msg.request_id =>
            {
                receipt.confirm();
                Err(DomainError::new(err.code, err.message))
            }
            MessageBody::SessionRevoke(rev) if resp.session_id == self.session_id => {
                Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    format!("session revoked: {}", rev.reason),
                ))
            }
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected response to file.list.request",
            )),
        }
    }

    /// 流式分块推送本地文件到目标端授权目录（O(1) 内存，支持 `dry_run` 覆盖预览）。
    pub async fn push_file(
        &self,
        local_path: &Path,
        root_id: &str,
        remote_rel_path: &str,
        dry_run: bool,
    ) -> Result<serde_json::Value, DomainError> {
        self.push_file_observed(local_path, root_id, remote_rel_path, dry_run, &|_| {})
            .await
    }

    pub async fn push_file_observed(
        &self,
        local_path: &Path,
        root_id: &str,
        remote_rel_path: &str,
        dry_run: bool,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        self.push_file_observed_with_window(
            local_path,
            root_id,
            remote_rel_path,
            dry_run,
            self.transport.file_window_cap(),
            observe,
        )
        .await
    }

    /// Explicit smaller window is useful for constrained networks and the
    /// backwards-compatible single-frame mode. Never ask for more than the
    /// protocol bound.
    pub async fn push_file_observed_with_window(
        &self,
        local_path: &Path,
        root_id: &str,
        remote_rel_path: &str,
        dry_run: bool,
        window_chunks: u8,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        if window_chunks == 0 || window_chunks > agentlink_protocol::MAX_DIRECT_FILE_WINDOW_PARTS {
            return Err(DomainError::invalid_argument("invalid upload window size"));
        }
        self.push_file_impl(
            local_path,
            root_id,
            remote_rel_path,
            UploadRequest {
                dry_run,
                resumable: None,
                requested_window: window_chunks,
                auto: None,
                control: None,
            },
            observe,
        )
        .await
    }

    pub async fn push_file_resumable_observed(
        &self,
        local_path: &Path,
        root_id: &str,
        remote_rel_path: &str,
        options: ResumablePush,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        self.push_file_impl(
            local_path,
            root_id,
            remote_rel_path,
            UploadRequest {
                dry_run: false,
                resumable: Some(options),
                requested_window: self.transport.file_window_cap(),
                auto: None,
                control: None,
            },
            observe,
        )
        .await
    }

    /// Execute the selected owner-local receipt without reopening the source path.
    pub async fn push_auto_observed(
        &self,
        prepared: PreparedAutoPush,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        self.push_auto_with_control(prepared, None, observe).await
    }
    /// An exact owner-local operation only; the control never aborts an
    /// in-flight future or its shared ordered protocol channel.
    pub async fn push_auto_observed_controlled(
        &self,
        prepared: PreparedAutoPush,
        control: &TransferControl,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        let _run = control.begin()?;
        self.push_auto_with_control(prepared, Some(control.clone()), observe)
            .await
    }
    async fn push_auto_with_control(
        &self,
        prepared: PreparedAutoPush,
        control: Option<TransferControl>,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        if prepared.session_id != self.session_id
            || prepared.receipt.peer_id != self.target_device_id
            || prepared.receipt.peer_key_sha256
                != hex::encode(Sha256::digest(self.noise.remote_public_key()))
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "auto upload receipt belongs to another session",
            ));
        }
        let root = prepared.receipt.remote_root.clone();
        let remote = prepared.receipt.remote_path.clone();
        let local = std::path::PathBuf::from(&prepared.receipt.local_source);
        let options = ResumablePush {
            transfer_id: prepared.transfer_id(),
            resume: prepared.resume,
            pause_after_bytes: None,
        };
        let directory = root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT;
        let summary = if directory {
            let mut source = prepared.source.try_clone().map_err(|_| {
                DomainError::new(ErrorCode::StateUnknown, "directory snapshot unavailable")
            })?;
            let summary = crate::file_io::run(move || {
                let summary =
                    agentlink_files::directory_bundle::inspect(&mut source, Default::default())?;
                use std::io::Seek;
                source.rewind().map_err(|_| {
                    DomainError::new(ErrorCode::StateUnknown, "directory snapshot rewind failed")
                })?;
                Ok(summary)
            })
            .await?;
            if summary.archive_bytes != prepared.receipt.size_bytes {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "directory snapshot length changed",
                ));
            }
            Some(summary)
        } else {
            None
        };
        let archive_sha = prepared.receipt.sha256.clone();
        let result = self
            .push_file_impl(
                &local,
                &root,
                &remote,
                UploadRequest {
                    dry_run: false,
                    resumable: Some(options),
                    requested_window: self.transport.file_window_cap(),
                    auto: Some(prepared),
                    control,
                },
                observe,
            )
            .await;
        if let Some(summary) = summary {
            let mut value = result?;
            crate::directory_transfer_receipt(&mut value, &remote, Some(&summary))?;
            if value.get("completed").and_then(serde_json::Value::as_bool) == Some(true)
                || value.get("state").and_then(serde_json::Value::as_str) == Some("cancelled")
            {
                let path = local.clone();
                let _ = crate::file_io::run(move || {
                    agentlink_files::directory_bundle::retire_spool(&path, &archive_sha)
                })
                .await;
            }
            Ok(value)
        } else {
            result
        }
    }

    async fn push_file_impl(
        &self,
        local_path: &Path,
        root_id: &str,
        remote_rel_path: &str,
        upload: UploadRequest,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        self.check_directory_negotiated(root_id)?;
        let UploadRequest {
            dry_run,
            resumable,
            requested_window,
            auto,
            control,
        } = upload;
        let started = std::time::Instant::now();
        let _bulk = self.begin_bulk_transfer().await?;
        let mut data_path = None;
        let mut profile = UploadProfile {
            bulk_queue_us: micros(started),
            ..Default::default()
        };
        let hash_started = std::time::Instant::now();
        observe(TransferProgress::new(TransferPhase::Preparing, 0, None));
        let (source, total_size, sha256, auto_journal) = if let Some(prepared) = auto {
            let (source, size, sha, journal) = prepared.consume();
            (source, size, sha, Some(journal))
        } else {
            let owned_path = local_path.to_owned();
            let (source, total_size, sha256) = tokio::task::spawn_blocking(move || {
                agentlink_files::local_io::open_upload(&owned_path)
            })
            .await
            .map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "local hash worker failed")
            })??;
            (source, total_size, sha256, None)
        };
        profile.source_hash_us = micros(hash_started);
        if !dry_run {
            observe(TransferProgress::new(
                TransferPhase::AwaitingApproval,
                0,
                Some(total_size),
            ));
        }
        if self.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "file transfer stopped",
            ));
        }
        let transfer_id = resumable.map_or_else(RequestId::new, |r| r.transfer_id);
        // No offer has been sent for a fresh task. A cancelled queued/new
        // operation can retire immediately without soliciting target approval.
        if resumable.is_some_and(|r| !r.resume)
            && control
                .as_ref()
                .is_some_and(|c| c.pending() == Some(TransferStopIntent::Cancel))
        {
            let owner_intent = control.as_ref().and_then(TransferControl::take_pending);
            if owner_intent == Some(TransferStopIntent::Cancel) {
                observe(TransferProgress::new(
                    TransferPhase::Cancelled,
                    0,
                    Some(total_size),
                ));
                return Ok(
                    serde_json::json!({"cancelled":true,"suspended":false,"transfer_id":transfer_id,"confirmed_offset":0,"size_bytes":total_size,"sha256":sha256,"relative_path":remote_rel_path}),
                );
            }
        }
        let queue_started = std::time::Instant::now();
        let wire = self.begin_transfer_frame().await?;
        profile.wire_queue_us = micros(queue_started);
        let requested_window = requested_window.min(self.transport.file_window_cap());
        let offer_started = std::time::Instant::now();
        let mut receipt = PendingReceipt::new(&self.closing);

        // 1. offer 覆盖预览
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let offer_body = TransferOfferBody {
            preview_only: dry_run,
            transfer_id,
            root_id: root_id.to_owned(),
            relative_path: remote_rel_path.to_owned(),
            size_bytes: total_size,
            sha256: sha256.clone(),
            upload_window_chunks: (requested_window > 1).then_some(requested_window),
            compact_file_frames: Some(true),
        };
        let offer_msg = InnerMessage {
            session_id: self.session_id,
            request_id: if resumable.is_none() {
                transfer_id
            } else {
                RequestId::new()
            },
            seq,
            deadline: Utc::now() + Duration::seconds(if dry_run { 30 } else { 120 }),
            body: match resumable {
                Some(options) if options.resume => MessageBody::TransferResume(offer_body),
                Some(_) => MessageBody::TransferResumableOffer(offer_body),
                None => MessageBody::TransferOffer(offer_body),
            },
        };
        if let Some(journal) = &auto_journal {
            journal.before_offer().await?;
        }
        self.send_request(&offer_msg, &mut receipt).await?;
        let ack_msg = self
            .recv_response_for(offer_msg.request_id, offer_msg.deadline)
            .await?;
        profile.offer_approval_roundtrip_us = micros(offer_started);
        let invalid = || {
            DomainError::new(
                ErrorCode::ProtocolViolation,
                "invalid transfer response receipt",
            )
        };
        if ack_msg.session_id != self.session_id || ack_msg.request_id != offer_msg.request_id {
            return Err(invalid());
        }
        let (offer_ack, prefix_sha) = match ack_msg.body {
            MessageBody::TransferOfferAck(ack) if resumable.is_none() => (ack, None),
            MessageBody::TransferResumeAck(ack) if resumable.is_some() => {
                (ack.offer, Some(ack.prefix_sha256))
            }
            MessageBody::Error(err) => {
                receipt.confirm();
                if let Some(journal) = &auto_journal {
                    // Only authoritative pre-staging refusals can unblock a new offer.
                    // A generic error may follow a target-side disk/journal fault.
                    if err.code == ErrorCode::CapabilityUnavailable
                        || (err.code == ErrorCode::PermissionDenied
                            && err.message == "resumable write denied by target owner")
                    {
                        journal.known_denial().await?;
                    }
                }
                return Err(DomainError::new(err.code, err.message));
            }
            _ => {
                return Err(DomainError::new(
                    ErrorCode::ProtocolViolation,
                    "unexpected response to transfer.offer",
                ))
            }
        };

        if offer_ack.transfer_id != transfer_id || offer_ack.confirmed_offset > total_size {
            return Err(invalid());
        }
        let window_chunks = match offer_ack.upload_window_chunks {
            None => 1,
            Some(n)
                if n >= 2
                    && n <= requested_window
                    && n <= agentlink_protocol::MAX_DIRECT_FILE_WINDOW_PARTS =>
            {
                n
            }
            Some(_) => return Err(invalid()),
        };
        profile.negotiated_window_chunks = window_chunks;
        let mut window = file_window::FileWindow::new(window_chunks);
        let compact = offer_ack.compact_file_frames == Some(true);
        profile.compact_file_frames = compact;

        receipt.confirm();
        drop(receipt);
        drop(wire);
        if dry_run {
            profile.elapsed_us = micros(started);
            return Ok(serde_json::json!({
                "dry_run": true,
                "transfer_id": transfer_id,
                "relative_path": remote_rel_path,
                "size_bytes": total_size,
                "sha256": sha256,
                "target_exists": offer_ack.target_exists,
                "existing_size": offer_ack.existing_size,
                "existing_sha256": offer_ack.existing_sha256,
                "performance":profile,
            }));
        }

        // A failed locally approved upload still closes the transfer's
        // session conservatively; each wire receipt is independently fenced.
        let mut transfer_receipt = PendingReceipt::new(&self.closing);
        // 2. 从 confirmed_offset 流式分块上传（32 KiB 固定缓冲）
        let prefix_started = std::time::Instant::now();
        let mut file = tokio::fs::File::from_std(source);
        let mut offset = offer_ack.confirmed_offset;
        if resumable.is_none() && offset != 0 || resumable.is_some_and(|o| !o.resume) && offset != 0
        {
            return Err(invalid());
        }
        let mut stream_hash = Sha256::new();
        let mut prefix_remaining = offset;
        let mut prefix_buf = [0u8; 64 * 1024];
        while prefix_remaining > 0 {
            if self.is_closed() {
                return Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    "upload stopped checking resume prefix",
                ));
            }
            let n = prefix_remaining.min(prefix_buf.len() as u64) as usize;
            file.read_exact(&mut prefix_buf[..n]).await.map_err(|_| {
                DomainError::new(
                    ErrorCode::RequestConflict,
                    "local resume prefix unavailable",
                )
            })?;
            stream_hash.update(&prefix_buf[..n]);
            prefix_remaining -= n as u64;
        }
        if prefix_sha
            .as_ref()
            .is_some_and(|sha| *sha != hex::encode(stream_hash.clone().finalize()))
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "local source prefix differs from confirmed target checkpoint",
            ));
        }
        if let Some(journal) = &auto_journal {
            journal.checkpoint_confirmed(offset).await?;
        }
        observe(TransferProgress::new(
            TransferPhase::Streaming,
            offset,
            Some(total_size),
        ));
        profile.resume_prefix_us = micros(prefix_started);
        while offset < total_size
            && !control.as_ref().is_some_and(|c| c.pending().is_some())
            && !resumable
                .and_then(|r| r.pause_after_bytes)
                .is_some_and(|limit| offset >= limit)
        {
            if self.is_closed() {
                return Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    "file transfer stopped",
                ));
            }
            // Cap a group at the previous single-frame pause boundary. Each
            // Noise frame remains independently bounded, but the wire gate
            // is held through one cumulative, durable response.
            window.constrain(self.transport.file_window_cap());
            let chunk_bytes = REMOTE_PUSH_CHUNK_BYTES as u64;
            let remaining_parts = (total_size - offset).div_ceil(chunk_bytes);
            let pause_parts = resumable
                .and_then(|r| r.pause_after_bytes)
                .map_or(remaining_parts, |limit| {
                    limit.saturating_sub(offset).div_ceil(chunk_bytes)
                });
            let count = remaining_parts
                .min(pause_parts)
                .min(u64::from(window.next())) as u8;
            profile.reduced_windows += u64::from(window.next() < window_chunks);
            profile.largest_window_used = profile.largest_window_used.max(count);
            if count == 0 {
                return Err(invalid());
            }
            let queue_started = std::time::Instant::now();
            let wire = self.begin_transfer_frame().await?;
            profile.wire_queue_us = profile.wire_queue_us.saturating_add(micros(queue_started));
            let mut receipt = PendingReceipt::new(&self.closing);
            let request_id = RequestId::new();
            let mut sent_offset = offset;
            let ack_started = std::time::Instant::now();
            let group_deadline = Utc::now() + Duration::seconds(60);
            let mut inflight = crate::transfer_memory_metrics::WindowInflightGuard::new();
            for index in 0..count {
                if self.is_closed() {
                    return Err(DomainError::new(
                        ErrorCode::SessionRevoked,
                        "file transfer stopped",
                    ));
                }
                let n = (total_size - sent_offset).min(chunk_bytes) as usize;
                let read_started = std::time::Instant::now();
                let mut buf = vec![0u8; n];
                file.read_exact(&mut buf).await.map_err(|_| {
                    DomainError::new(
                        ErrorCode::RequestConflict,
                        "local push source changed during transfer",
                    )
                })?;
                profile.source_read_us =
                    profile.source_read_us.saturating_add(micros(read_started));
                let stream_hash_started = std::time::Instant::now();
                stream_hash.update(&buf);
                profile.source_stream_hash_us = profile
                    .source_stream_hash_us
                    .saturating_add(micros(stream_hash_started));
                let chunk_msg = InnerMessage {
                    session_id: self.session_id,
                    request_id,
                    seq: self.seq.fetch_add(1, Ordering::AcqRel),
                    deadline: group_deadline,
                    body: MessageBody::TransferChunk(TransferChunkBody {
                        transfer_id,
                        offset: sent_offset,
                        data: buf,
                        window: (count > 1)
                            .then_some(agentlink_protocol::UploadWindowPart { index, count }),
                    }),
                };
                let sent = self
                    .rpc_io(
                        group_deadline,
                        "sending transfer window",
                        send_encrypted_file(
                            &*self.transport,
                            &self.noise,
                            self.route_id,
                            chunk_msg,
                            compact,
                        ),
                    )
                    .await?;
                inflight.add(n);
                profile.wire_payload_bytes = profile
                    .wire_payload_bytes
                    .saturating_add(sent.relay_payload_bytes);
                if sent.direct_kind.is_some() && sent.relay_payload_bytes > 0 {
                    profile.direct_reference_count += 1;
                }
                profile.direct_ciphertext_bytes = profile
                    .direct_ciphertext_bytes
                    .saturating_add(sent.direct_ciphertext_bytes);
                sent_offset += n as u64;
                profile.sent_frames = profile.sent_frames.saturating_add(1);
                profile.peak_unconfirmed_bytes =
                    profile.peak_unconfirmed_bytes.max(sent_offset - offset);
                // Tell observers bytes entered the local transport send path; confirmed offset
                // stays unchanged until actual cumulative durable ACK.
                let mut progress =
                    TransferProgress::new(TransferPhase::Streaming, offset, Some(total_size));
                progress.sent_bytes = Some(sent_offset);
                TransferDataPath::record(&mut data_path, sent.direct_kind);
                progress.data_path = data_path;
                observe(progress);
            }
            let chunk_ack = self.recv_response_for(request_id, group_deadline).await?;
            profile.chunk_ack_roundtrip_us = profile
                .chunk_ack_roundtrip_us
                .saturating_add(micros(ack_started));
            if chunk_ack.session_id != self.session_id || chunk_ack.request_id != request_id {
                return Err(invalid());
            }
            match chunk_ack.body {
                MessageBody::TransferChunkAck(ack) => {
                    if ack.transfer_id != transfer_id || ack.confirmed_offset != sent_offset {
                        return Err(invalid());
                    }
                    let disk_us = ack.timing.map_or(0, |t| {
                        t.data_write_sync_us.saturating_add(t.checkpoint_sync_us)
                    });
                    window.observe(
                        sent_offset - offset,
                        REMOTE_PUSH_CHUNK_BYTES,
                        micros(ack_started),
                        disk_us,
                        self.rpc_stats.has_control_waiters(),
                        data_path,
                    );
                    profile.ack(sent_offset - offset, ack.timing);
                    offset = ack.confirmed_offset;
                    inflight.reset();
                    receipt.confirm();
                    drop(receipt);
                    drop(wire);
                    observe(TransferProgress::new(
                        TransferPhase::Streaming,
                        offset,
                        Some(total_size),
                    ));
                }
                MessageBody::Error(err) => {
                    receipt.confirm();
                    return Err(DomainError::new(err.code, err.message));
                }
                _ => {
                    return Err(DomainError::new(
                        ErrorCode::ProtocolViolation,
                        "unexpected response to transfer.chunk",
                    ))
                }
            }
        }

        // All bytes at offset were independently acknowledged by the target;
        // no partially sent window is being abandoned. Taking intent here
        // serializes a late cancel/pause against the final commit decision.
        let owner_intent = control
            .as_ref()
            .and_then(TransferControl::seal_before_commit);
        if owner_intent.is_some()
            || resumable
                .and_then(|r| r.pause_after_bytes)
                .is_some_and(|limit| offset >= limit)
        {
            let owner_kind = owner_intent.map(|intent| match intent {
                TransferStopIntent::Pause => OwnerTransferStopKind::Pause,
                TransferStopIntent::Cancel => OwnerTransferStopKind::Cancel,
            });
            // Keep the local stop intent even if the next reply is lost. A
            // storage failure cannot justify abandoning an outstanding RPC;
            // still reconcile the real target stop before reporting unknown.
            let owner_pending = if let (Some(journal), Some(kind)) = (&auto_journal, owner_kind) {
                journal.begin_owner_stop(kind, offset).await
            } else {
                Ok(())
            };
            let _wire = self.begin_transfer_frame().await?;
            let mut receipt = PendingReceipt::new(&self.closing);
            let request_id = RequestId::new();
            let suspend = InnerMessage {
                session_id: self.session_id,
                request_id,
                seq: self.seq.fetch_add(1, Ordering::AcqRel),
                deadline: Utc::now() + Duration::seconds(60),
                body: MessageBody::TransferSuspend(TransferSuspendBody { transfer_id }),
            };
            let suspend_started = std::time::Instant::now();
            self.send_request(&suspend, &mut receipt).await?;
            let ack = self
                .recv_response_for(suspend.request_id, suspend.deadline)
                .await?;
            profile.commit_or_suspend_roundtrip_us = micros(suspend_started);
            if ack.session_id != self.session_id || ack.request_id != request_id {
                return Err(invalid());
            }
            match ack.body {
                MessageBody::TransferSuspendAck(a)
                    if a.transfer_id == transfer_id
                        && a.confirmed_offset == offset
                        && a.prefix_sha256 == hex::encode(stream_hash.clone().finalize()) =>
                {
                    receipt.confirm();
                    transfer_receipt.confirm();
                    // The target's exact durable stop was confirmed. From
                    // this point on, a local journal failure is not a reason
                    // to revoke other commands on the same session.
                    owner_pending?;
                    if let (Some(journal), Some(kind)) = (&auto_journal, owner_kind) {
                        journal.confirm_owner_stop(kind, offset).await?;
                    }
                    let phase = match owner_intent {
                        Some(TransferStopIntent::Pause) => TransferPhase::Paused,
                        Some(TransferStopIntent::Cancel) => TransferPhase::Cancelled,
                        None => TransferPhase::Suspended,
                    };
                    observe(TransferProgress::new(phase, offset, Some(total_size)));
                    profile.elapsed_us = micros(started);
                    let cancelled = owner_intent == Some(TransferStopIntent::Cancel);
                    return Ok(
                        serde_json::json!({"performance":profile,"suspended":!cancelled,"paused":owner_intent==Some(TransferStopIntent::Pause),"cancelled":cancelled,"transfer_id":transfer_id,"confirmed_offset":offset,"size_bytes":total_size,"sha256":sha256,"prefix_sha256":a.prefix_sha256,"relative_path":remote_rel_path}),
                    );
                }
                MessageBody::Error(err) if owner_intent.is_some() => {
                    // Correlated rejection: no commit was sent and the prior
                    // window is fully acknowledged. Stop this local worker,
                    // keep its durable intent unresolved, preserve the rest
                    // of the assistance session.
                    receipt.confirm();
                    transfer_receipt.confirm();
                    return Err(DomainError::new(
                        ErrorCode::StateUnknown,
                        format!("target stop not confirmed ({:?})", err.code),
                    ));
                }
                MessageBody::Error(err) => return Err(DomainError::new(err.code, err.message)),
                _ => return Err(invalid()),
            }
        }
        if offset != total_size || hex::encode(stream_hash.finalize()) != sha256 {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "local source changed during transfer",
            ));
        }
        observe(TransferProgress::new(
            TransferPhase::Verifying,
            offset,
            Some(total_size),
        ));
        // 3. 原子提交并核验目标端回传 SHA-256
        if self.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "file transfer stopped before commit",
            ));
        }
        let wire = self.begin_transfer_frame().await?;
        let mut receipt = PendingReceipt::new(&self.closing);
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let request_id = RequestId::new();
        let commit_msg = InnerMessage {
            session_id: self.session_id,
            request_id,
            seq,
            deadline: Utc::now() + Duration::seconds(60),
            body: MessageBody::TransferCommit(TransferCommitBody {
                transfer_id,
                sha256: sha256.clone(),
            }),
        };
        let unknown_commit = |_: DomainError| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "commit receipt unavailable; inspect original transfer, do not retry with new ID",
            )
        };
        let commit_started = std::time::Instant::now();
        if let Some(journal) = &auto_journal {
            journal.before_commit().await?;
        }
        self.send_request(&commit_msg, &mut receipt)
            .await
            .map_err(unknown_commit)?;
        let commit_ack = self
            .recv_response_for(commit_msg.request_id, commit_msg.deadline)
            .await
            .map_err(unknown_commit)?;
        profile.commit_or_suspend_roundtrip_us = micros(commit_started);
        if commit_ack.session_id != self.session_id || commit_ack.request_id != request_id {
            return Err(invalid());
        }
        match commit_ack.body {
            MessageBody::TransferCommitAck(ack)
                if ack.transfer_id == transfer_id && ack.sha256 == sha256 =>
            {
                receipt.confirm();
                drop(receipt);
                drop(wire);
                if let Some(journal) = &auto_journal {
                    journal.committed().await?;
                }
                transfer_receipt.confirm();
                observe(TransferProgress::new(
                    TransferPhase::Verified,
                    total_size,
                    Some(total_size),
                ));
                profile.elapsed_us = micros(started);
                Ok(serde_json::json!({
                    "performance":profile,
                    "dry_run": false,
                    "transfer_id": transfer_id,
                    "relative_path": remote_rel_path,
                    "size_bytes": total_size,
                    "sha256": ack.sha256,
                    "target_exists": offer_ack.target_exists,
                }))
            }
            MessageBody::Error(err) => Err(DomainError::new(err.code, err.message)),
            _ => Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "unexpected response to transfer.commit",
            )),
        }
    }

    /// 流式分块从目标端授权目录拉取只读文件到本地路径（O(1) 内存 + 增量 SHA-256 校验）。
    pub async fn pull_file(
        &self,
        root_id: &str,
        remote_rel_path: &str,
        local_dest: &Path,
    ) -> Result<(u64, String), DomainError> {
        self.pull_file_observed(root_id, remote_rel_path, local_dest, &|_| {})
            .await
    }

    pub async fn pull_file_observed(
        &self,
        root_id: &str,
        remote_rel_path: &str,
        local_dest: &Path,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<(u64, String), DomainError> {
        self.pull_file_profiled(root_id, remote_rel_path, local_dest, observe)
            .await
            .map(|(size, sha, _)| (size, sha))
    }

    pub async fn pull_file_profiled(
        &self,
        root_id: &str,
        remote_rel_path: &str,
        local_dest: &Path,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<(u64, String, serde_json::Value), DomainError> {
        self.pull_file_profiled_with_window(
            root_id,
            remote_rel_path,
            local_dest,
            self.transport.file_window_cap(),
            observe,
        )
        .await
    }

    /// Explicit ceiling for comparisons and constrained callers. The live
    /// negotiated path is still authoritative.
    pub async fn pull_file_profiled_with_window(
        &self,
        root_id: &str,
        remote_rel_path: &str,
        local_dest: &Path,
        window_chunks: u8,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<(u64, String, serde_json::Value), DomainError> {
        if window_chunks == 0 || window_chunks > agentlink_protocol::MAX_DIRECT_FILE_WINDOW_PARTS {
            return Err(DomainError::invalid_argument(
                "invalid download window size",
            ));
        }
        let started = std::time::Instant::now();
        let _bulk = self.begin_bulk_transfer().await?;
        let window_memory = crate::file_window_memory::ControllerWindowMemory::reserve(
            window_chunks.min(self.transport.file_window_cap()),
            REMOTE_FILE_CHUNK_BYTES,
        )?;
        let mut data_path = None;
        let mut profile = DownloadProfile {
            bulk_queue_us: micros(started),
            ..Default::default()
        };
        let prepare_started = std::time::Instant::now();
        observe(TransferProgress::new(TransferPhase::Preparing, 0, None));
        // Never create/truncate the caller's destination before the full response
        // is authorized, structurally valid and verified. The temporary file is
        // removed automatically on error, cancellation or dropped future.
        let destination = local_dest.to_owned();
        let (file, stage) = crate::file_io::run(move || {
            agentlink_files::local_io::DownloadStage::create(&destination)
        })
        .await?;
        let mut staged = tokio::fs::File::from_std(file);
        profile.prepare_destination_us = micros(prepare_started);
        let mut hasher = Sha256::new();
        let mut offset: u64 = 0;
        let mut expected_size = None;
        let expected_sha;
        let mut window = file_window::FileWindow::new(window_memory.parts());
        loop {
            window.constrain(self.transport.file_window_cap());
            let queue_started = std::time::Instant::now();
            let wire = self.begin_transfer_frame().await?;
            profile.wire_queue_us = profile.wire_queue_us.saturating_add(micros(queue_started));
            let mut receipt = PendingReceipt::new(&self.closing);
            let seq = self.seq.fetch_add(1, Ordering::AcqRel);
            let request_id = RequestId::new();
            let req = InnerMessage {
                session_id: self.session_id,
                request_id,
                seq,
                deadline: Utc::now() + Duration::seconds(60),
                body: MessageBody::FilePullRequest(FilePullRequestBody {
                    root_id: root_id.to_owned(),
                    path: remote_rel_path.to_owned(),
                    offset,
                    limit: REMOTE_FILE_CHUNK_BYTES,
                    compact_file_frames: Some(true),
                    pull_window_chunks: Some(window.next()),
                }),
            };
            let chunk_started = std::time::Instant::now();
            let batch = self
                .receive_pull_window(&req, expected_size, None, &mut receipt, &mut data_path)
                .await?;
            let wire_us = micros(chunk_started);
            let control_waiting = self.rpc_stats.has_control_waiters();
            profile.chunk_roundtrip_us = profile.chunk_roundtrip_us.saturating_add(wire_us);
            profile.window_assembly_us = profile.window_assembly_us.saturating_add(batch.decode_us);
            drop(receipt);
            drop(wire);
            expected_size = Some(batch.total);
            let write_started = std::time::Instant::now();
            staged.write_all(&batch.bytes).await.map_err(|_| {
                DomainError::new(ErrorCode::InternalError, "failed writing pulled window")
            })?;
            profile.local_write_us = profile.local_write_us.saturating_add(micros(write_started));
            let hash_started = std::time::Instant::now();
            hasher.update(&batch.bytes);
            profile.local_hash_us = profile.local_hash_us.saturating_add(micros(hash_started));
            profile.direct_ciphertext_bytes = profile
                .direct_ciphertext_bytes
                .saturating_add(batch.direct_bytes);
            profile.chunk_count = profile.chunk_count.saturating_add(batch.frames);
            profile.window_count = profile.window_count.saturating_add(1);
            profile.reduced_windows += u64::from(window.next() < self.transport.file_window_cap());
            profile.largest_window_used = profile.largest_window_used.max(batch.frames as u8);
            window.observe(
                batch.next - offset,
                REMOTE_FILE_CHUNK_BYTES,
                wire_us,
                micros(write_started),
                control_waiting,
                data_path,
            );
            profile.payload_bytes = batch.next;
            offset = batch.next;
            let mut progress =
                TransferProgress::new(TransferPhase::Streaming, offset, expected_size);
            progress.data_path = data_path;
            observe(progress);
            if let Some(sha) = batch.final_sha {
                expected_sha = sha;
                break;
            }
        }

        observe(TransferProgress::new(
            TransferPhase::Verifying,
            offset,
            expected_size,
        ));
        let actual_sha = hex::encode(hasher.finalize());
        if actual_sha != expected_sha {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "pulled file SHA-256 mismatch (source may have changed during transfer)",
            ));
        }
        let sync_started = std::time::Instant::now();
        staged.flush().await.map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "failed flushing pulled file")
        })?;
        staged.sync_all().await.map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "failed syncing pulled file")
        })?;
        drop(staged);
        profile.local_sync_us = micros(sync_started);
        if self.is_closed() {
            return Err(DomainError::new(
                ErrorCode::SessionRevoked,
                "pull stopped before local commit",
            ));
        }
        // Recheck collision atomically even if a user created the destination during transfer.
        let commit_started = std::time::Instant::now();
        crate::file_io::run(move || stage.commit()).await?;
        profile.local_commit_us = micros(commit_started);
        observe(TransferProgress::new(
            TransferPhase::Verified,
            offset,
            expected_size,
        ));
        profile.elapsed_us = micros(started);
        Ok((offset, actual_sha, serde_json::json!(profile)))
    }
}
