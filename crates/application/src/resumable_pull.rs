//! Controller-owned, explicitly resumable pull. Target grants are never
//! persisted as permissions; every new stream requires fresh FileRead and
//! version-bound target-owner approval before any bytes are released.
use super::{
    ControllerSession, PendingReceipt, TransferControl, TransferPhase, TransferProgress,
    TransferStopIntent, REMOTE_FILE_CHUNK_BYTES,
};
use agentlink_domain::{Capability, DomainError, ErrorCode, RequestId, SessionId};
use agentlink_files::{FileScope, TransferManager, TransferOffer, DEFAULT_MAX_TEMP_BYTES};
use agentlink_protocol::{
    FilePullCheckpointBody, FilePullOpenBody, FilePullRequestBody, InnerMessage, MessageBody,
};
use agentlink_storage::{
    LocalPullReceipt, OwnerTransferStop, OwnerTransferStopKind, PullReceipt, TargetStore,
};
use chrono::{Duration, Utc};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
};

#[derive(Clone, Copy, Debug)]
pub struct ResumablePull {
    pub transfer_id: RequestId,
    pub resume: bool,
    pub pause_after_bytes: Option<u64>,
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "local pull destination, identity or checkpoint conflicts",
    )
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "local pull receipt or staging state unknown",
    )
}
fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolViolation,
        "invalid version-bound pull receipt",
    )
}
fn sha_valid(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn local_scope(dest: &Path) -> Result<(FileScope, String, PathBuf), DomainError> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let scope = FileScope::new("LOCAL_PULL", parent, None)?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(conflict)?
        .to_owned();
    let canonical = scope.resolve_safe(&name, false)?;
    if canonical != scope.canonical_root().join(&name) {
        return Err(conflict());
    }
    Ok((scope, name, canonical))
}
/// Commit one already-correlated response window as a single durable local
/// prefix. The single-frame helper permits only 256 KiB; current direct
/// negotiation permits sixteen 32 KiB frames in a verified response.
fn write_confirmed_pull_window(
    manager: &TransferManager,
    id: RequestId,
    offset: u64,
    data: &[u8],
    closing: &tokio::sync::watch::Receiver<bool>,
    expires: chrono::DateTime<Utc>,
) -> Result<u64, DomainError> {
    manager
        .write_chunk_checked(id, offset, data, || {
            if *closing.borrow() || Utc::now() >= expires {
                return Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    "pull stopped before durability checkpoint",
                ));
            }
            Ok(())
        })
        .map(|(offset, _)| offset)
}

fn proposal(r: &PullReceipt, name: &str) -> TransferOffer {
    TransferOffer {
        transfer_id: r.transfer_id,
        relative_path: name.to_owned(),
        expected_size: r.expected_size,
        expected_sha256: r.expected_sha256.clone(),
    }
}

#[derive(Default)]
struct PullRunControl {
    owner_stop: Option<OwnerTransferStop>,
    control: Option<TransferControl>,
}
struct PullStage {
    name: String,
    destination: String,
    store: Arc<TargetStore>,
    manager: Arc<TransferManager>,
}
/// A durable local selection remains exclusively owned until execution completes.
pub struct PreparedAutoPull {
    session_id: SessionId,
    peer_key: String,
    root_id: String,
    remote: String,
    stage: PullStage,
    options: ResumablePull,
    owner_stop: Option<OwnerTransferStop>,
}
impl PreparedAutoPull {
    pub fn transfer_id(&self) -> RequestId {
        self.options.transfer_id
    }
    /// Exact anchored destination, including for previously suspended work.
    pub fn local_path(&self) -> PathBuf {
        PathBuf::from(&self.stage.destination)
    }
}
async fn prepare_stage(local_dest: &Path, journal: &Path) -> Result<PullStage, DomainError> {
    let dest_path = local_dest.to_owned();
    let journal = journal.to_owned();
    crate::file_io::run(move || {
        let anchored = agentlink_files::local_io::anchor_download_path(&dest_path)?;
        let (scope, name, dest) = local_scope(&anchored)?;
        let destination = dest.to_str().ok_or_else(conflict)?.to_owned();
        if dest.try_exists().map_err(|_| unknown())? {
            return Err(conflict());
        }
        let store = TargetStore::open_for_execution(&journal)?;
        let mgr = TransferManager::new(scope, DEFAULT_MAX_TEMP_BYTES);
        if !mgr.supports_durable_resume() {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "durable local pull identity unavailable on this destination",
            ));
        }
        Ok(PullStage {
            name,
            destination,
            store: Arc::new(store),
            manager: Arc::new(mgr),
        })
    })
    .await
}
impl ControllerSession {
    pub async fn pull_file_resumable(
        &self,
        root_id: &str,
        remote_rel_path: &str,
        local_dest: &Path,
        journal: &Path,
        options: ResumablePull,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        self.check_pull_capability()?;
        observe(TransferProgress::new(TransferPhase::Preparing, 0, None));
        let stage = prepare_stage(local_dest, journal).await?;
        self.pull_prepared(
            root_id,
            remote_rel_path,
            stage,
            options,
            PullRunControl::default(),
            observe,
        )
        .await
    }
    fn check_pull_capability(&self) -> Result<(), DomainError> {
        if self.is_closed() || !self.granted_capabilities.contains(&Capability::FileRead) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "FileRead not granted",
            ));
        }
        Ok(())
    }
    pub async fn prepare_auto_pull(
        &self,
        root_id: &str,
        remote: &str,
        local: &Path,
        journal: &Path,
    ) -> Result<PreparedAutoPull, DomainError> {
        self.prepare_auto_pull_inner(root_id, remote, local, journal, None)
            .await
    }
    pub async fn prepare_auto_pull_for_transfer(
        &self,
        root_id: &str,
        remote: &str,
        local: &Path,
        journal: &Path,
        transfer_id: RequestId,
    ) -> Result<PreparedAutoPull, DomainError> {
        self.prepare_auto_pull_inner(root_id, remote, local, journal, Some(transfer_id))
            .await
    }
    async fn prepare_auto_pull_inner(
        &self,
        root_id: &str,
        remote: &str,
        local: &Path,
        journal: &Path,
        explicit: Option<RequestId>,
    ) -> Result<PreparedAutoPull, DomainError> {
        self.check_directory_negotiated(root_id)?;
        self.check_pull_capability()?;
        if !local.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let stage = prepare_stage(local, journal).await?;
        let store = stage.store.clone();
        let rows = crate::file_io::run(move || store.local_pull_receipts()).await?;
        let mut matched = rows.iter().filter(|row| {
            row.receipt.local_destination.to_lowercase() == stage.destination.to_lowercase()
        });
        let peer_key = hex::encode(Sha256::digest(self.noise.remote_public_key()));
        let existing = matched.next();
        if matched.next().is_some() {
            return Err(unknown());
        }
        let mut owner_stop = None;
        let options = match existing {
            None if explicit.is_some() => return Err(conflict()),
            None => ResumablePull {
                transfer_id: RequestId::new(),
                resume: false,
                pause_after_bytes: None,
            },
            Some(row) => {
                let r = &row.receipt;
                if explicit.is_some_and(|id| id != r.transfer_id) {
                    return Err(conflict());
                }
                match row.owner_stop {
                    Some(stop)
                        if row.state == "unknown"
                            && explicit == Some(r.transfer_id)
                            && stop.kind == OwnerTransferStopKind::Pause
                            && stop.confirmed =>
                    {
                        owner_stop = Some(stop)
                    }
                    Some(_) => return Err(conflict()),
                    None if row.state == "staged" => {}
                    None => return Err(unknown()),
                }
                if r.local_destination != stage.destination
                    || r.peer_id != self.target_device_id
                    || r.peer_key_sha256 != peer_key
                    || r.remote_root != root_id
                    || r.remote_path != remote
                    || r.expires_at_epoch <= Utc::now().timestamp()
                {
                    return Err(conflict());
                }
                ResumablePull {
                    transfer_id: r.transfer_id,
                    resume: true,
                    pause_after_bytes: None,
                }
            }
        };
        Ok(PreparedAutoPull {
            session_id: self.session_id,
            peer_key,
            root_id: root_id.to_owned(),
            remote: remote.to_owned(),
            stage,
            options,
            owner_stop,
        })
    }
    pub async fn pull_auto_observed(
        &self,
        prepared: PreparedAutoPull,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        self.pull_auto_with_control(prepared, None, observe).await
    }
    pub async fn pull_auto_observed_controlled(
        &self,
        prepared: PreparedAutoPull,
        control: &TransferControl,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        let _run = control.begin()?;
        self.pull_auto_with_control(prepared, Some(control.clone()), observe)
            .await
    }
    async fn pull_auto_with_control(
        &self,
        prepared: PreparedAutoPull,
        control: Option<TransferControl>,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        if prepared.session_id != self.session_id
            || prepared.peer_key != hex::encode(Sha256::digest(self.noise.remote_public_key()))
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "auto pull receipt belongs to another session",
            ));
        }
        self.check_pull_capability()?;
        observe(TransferProgress::new(TransferPhase::Preparing, 0, None));
        let directory = prepared.root_id == agentlink_protocol::DIRECTORY_TRANSFER_ROOT;
        let remote = prepared.remote.clone();
        let mut result = self
            .pull_prepared(
                &prepared.root_id,
                &prepared.remote,
                prepared.stage,
                prepared.options,
                PullRunControl {
                    owner_stop: prepared.owner_stop,
                    control,
                },
                observe,
            )
            .await?;
        if directory {
            crate::directory_transfer_receipt(&mut result, &remote, None)?;
        }
        Ok(result)
    }
    async fn pull_prepared(
        &self,
        root_id: &str,
        remote_rel_path: &str,
        stage: PullStage,
        options: ResumablePull,
        run_control: PullRunControl,
        observe: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<serde_json::Value, DomainError> {
        let PullRunControl {
            owner_stop,
            control,
        } = run_control;
        self.check_directory_negotiated(root_id)?;
        let directory = root_id == agentlink_protocol::DIRECTORY_TRANSFER_ROOT;
        let _bulk = self.begin_bulk_transfer().await?;
        let window_memory = crate::file_window_memory::ControllerWindowMemory::reserve(
            self.transport.file_window_cap(),
            REMOTE_FILE_CHUNK_BYTES,
        )?;
        let mut data_path = None;
        let PullStage {
            name,
            destination: dest_str,
            store,
            manager: mgr,
        } = stage;
        // Revalidate the local destination before offering a remote request;
        // a destination appearing while queued must never be overwritten.
        if tokio::fs::try_exists(&dest_str)
            .await
            .map_err(|_| unknown())?
        {
            return Err(conflict());
        }
        let peer_key = hex::encode(Sha256::digest(self.noise.remote_public_key()));
        let existing = if let Some(expected) = owner_stop {
            let (receipt, stop) = store
                .owner_paused_pull_receipt(options.transfer_id)?
                .ok_or_else(conflict)?;
            if stop != expected {
                return Err(conflict());
            }
            Some(receipt)
        } else {
            store.local_pull_receipt(options.transfer_id)?
        };
        let checkpoint = if options.resume {
            let r = existing.as_ref().ok_or_else(conflict)?;
            if r.peer_id != self.target_device_id
                || r.peer_key_sha256 != peer_key
                || r.remote_root != root_id
                || r.remote_path != remote_rel_path
                || r.local_destination != dest_str
                || r.expires_at_epoch <= Utc::now().timestamp()
            {
                return Err(conflict());
            }
            let checkpoint_mgr = mgr.clone();
            let id = options.transfer_id;
            let c = tokio::task::spawn_blocking(move || {
                if checkpoint_mgr.is_directory_transfer(id)? != directory {
                    return Err(conflict());
                }
                checkpoint_mgr.verified_checkpoint(id)
            })
            .await
            .map_err(|_| unknown())??;
            if c.expected_sha256 != r.expected_sha256
                || c.expected_size != r.expected_size
                || c.relative_path != name
                || c.existing_sha256.is_some()
            {
                return Err(conflict());
            }
            Some(FilePullCheckpointBody {
                offset: c.confirmed_offset,
                total_size: c.expected_size,
                sha256: c.expected_sha256,
                prefix_sha256: c.prefix_sha256,
            })
        } else {
            if existing.is_some() {
                return Err(conflict());
            }
            None
        };
        if !options.resume
            && control
                .as_ref()
                .is_some_and(|c| c.pending() == Some(TransferStopIntent::Cancel))
            && control.as_ref().and_then(TransferControl::take_pending)
                == Some(TransferStopIntent::Cancel)
        {
            observe(TransferProgress::new(TransferPhase::Cancelled, 0, None));
            return Ok(
                serde_json::json!({"transfer_id":options.transfer_id,"cancelled":true,"suspended":false,"confirmed_offset":0}),
            );
        }
        let wire = self.begin_transfer_frame().await?;
        let mut pending = PendingReceipt::new(&self.closing);
        let open = InnerMessage {
            session_id: self.session_id,
            request_id: RequestId::new(),
            seq: self.seq.fetch_add(1, Ordering::AcqRel),
            deadline: Utc::now() + Duration::seconds(120),
            body: MessageBody::FilePullOpen(FilePullOpenBody {
                root_id: root_id.to_owned(),
                path: remote_rel_path.to_owned(),
                checkpoint: checkpoint.clone(),
            }),
        };
        observe(TransferProgress::new(
            TransferPhase::AwaitingApproval,
            checkpoint.as_ref().map_or(0, |c| c.offset),
            checkpoint.as_ref().map(|c| c.total_size),
        ));
        self.send_request(&open, &mut pending).await?;
        let response = self
            .recv_response_for(open.request_id, open.deadline)
            .await?;
        if response.session_id != self.session_id || response.request_id != open.request_id {
            return Err(invalid());
        }
        let opened = match response.body {
            MessageBody::FilePullOpened(opened) => opened,
            MessageBody::Error(err) => {
                pending.confirm();
                return Err(DomainError::new(err.code, err.message));
            }
            _ => return Err(invalid()),
        };
        let c = opened.checkpoint;
        if opened.path != remote_rel_path
            || c.offset > c.total_size
            || c.total_size > DEFAULT_MAX_TEMP_BYTES
            || !sha_valid(&c.sha256)
            || !sha_valid(&c.prefix_sha256)
            || checkpoint.as_ref().is_some_and(|prior| prior != &c)
            || (checkpoint.is_none()
                && (c.offset != 0 || c.prefix_sha256 != hex::encode(Sha256::digest([]))))
        {
            return Err(invalid());
        }
        pending.confirm();
        drop(pending);
        drop(wire);
        let mut transfer_receipt = PendingReceipt::new(&self.closing);
        let record = if let Some(r) = existing {
            r
        } else {
            let r = PullReceipt {
                transfer_id: options.transfer_id,
                peer_id: self.target_device_id,
                peer_key_sha256: peer_key,
                remote_root: root_id.to_owned(),
                remote_path: remote_rel_path.to_owned(),
                local_destination: dest_str,
                expected_size: c.total_size,
                expected_sha256: c.sha256.clone(),
                expires_at_epoch: Utc::now().timestamp() + 24 * 60 * 60,
            };
            let offer = proposal(&r, &name);
            let manager = mgr.clone();
            let proposed = offer.clone();
            if crate::file_io::run(move || {
                if directory {
                    manager.preview_directory(&proposed)
                } else {
                    manager.preview(&proposed)
                }
            })
            .await?
            .target_exists
            {
                return Err(conflict());
            }
            store.register_pull_receipt(&r, DEFAULT_MAX_TEMP_BYTES)?;
            match crate::file_io::PreparedOffer::new_kind(
                mgr.clone(),
                offer,
                self.closing.subscribe(),
                directory,
            )
            .await
            {
                Ok(staging) if !staging.preview.target_exists && !self.is_closed() => {
                    staging.adopt();
                }
                Ok(_) => {
                    let _ = store.mark_pull_unknown(&r);
                    return Err(conflict());
                }
                Err(err) => {
                    let _ = store.mark_pull_unknown(&r);
                    return Err(err);
                }
            }
            r
        };
        if let Some(expected) = owner_stop {
            if expected.confirmed_offset != c.offset {
                transfer_receipt.confirm();
                return Err(conflict());
            }
            let (resume_store, resume_record, offset) = (store.clone(), record.clone(), c.offset);
            if let Err(error) = crate::file_io::run(move || {
                resume_store.activate_owner_paused_pull(&resume_record, offset)
            })
            .await
            {
                transfer_receipt.confirm();
                return Err(error);
            }
        }
        let mut offset = c.offset;
        let total = c.total_size;
        let mut window = crate::file_window::FileWindow::new(window_memory.parts());
        observe(TransferProgress::new(
            TransferPhase::Streaming,
            offset,
            Some(total),
        ));
        // Even offset == total must receive version-bound EOF from the new
        // stream; the cached local digest cannot grant a new read session.
        loop {
            if self.is_closed() {
                return Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    "pull session closed",
                ));
            }
            if let Some(intent) = control.as_ref().and_then(TransferControl::take_pending) {
                // No further read has been issued after this durable window.
                // Local staging/journal errors cannot revoke the shared stream.
                transfer_receipt.confirm();
                return finish_controlled_pull(
                    &store, &mgr, &record, &name, intent, offset, observe,
                )
                .await;
            }
            if offset < total
                && options
                    .pause_after_bytes
                    .is_some_and(|limit| offset >= limit)
            {
                transfer_receipt.confirm();
                observe(TransferProgress::new(
                    TransferPhase::Suspended,
                    offset,
                    Some(total),
                ));
                return Ok(
                    serde_json::json!({"transfer_id":record.transfer_id,"suspended":true,"confirmed_offset":offset,"size_bytes":total}),
                );
            }
            window.constrain(self.transport.file_window_cap());
            let wire = self.begin_transfer_frame().await?;
            let mut pending = PendingReceipt::new(&self.closing);
            let wire_started = std::time::Instant::now();
            let request = InnerMessage {
                session_id: self.session_id,
                request_id: RequestId::new(),
                seq: self.seq.fetch_add(1, Ordering::AcqRel),
                deadline: Utc::now() + Duration::seconds(60),
                body: MessageBody::FilePullRead(FilePullRequestBody {
                    root_id: root_id.to_owned(),
                    path: remote_rel_path.to_owned(),
                    offset,
                    limit: REMOTE_FILE_CHUNK_BYTES,
                    compact_file_frames: Some(true),
                    pull_window_chunks: Some(
                        options
                            .pause_after_bytes
                            .map(|limit| {
                                limit
                                    .saturating_sub(offset)
                                    .div_ceil(REMOTE_FILE_CHUNK_BYTES as u64)
                                    .clamp(1, u64::from(window.next()))
                                    as u8
                            })
                            .unwrap_or(window.next()),
                    ),
                }),
            };
            let batch = match self
                .receive_pull_window(
                    &request,
                    Some(total),
                    Some(&record.expected_sha256),
                    &mut pending,
                    &mut data_path,
                )
                .await
            {
                Ok(batch) => batch,
                Err(err) => {
                    // A correlated terminal error confirms no more responses.
                    // Otherwise dropping the receipt closes the uncertain session.
                    if pending.complete {
                        transfer_receipt.confirm();
                    }
                    return Err(err);
                }
            };
            let wire_us = u64::try_from(wire_started.elapsed().as_micros()).unwrap_or(u64::MAX);
            let control_waiting = self.rpc_stats.has_control_waiters();
            drop(pending);
            drop(wire);
            let disk_started = std::time::Instant::now();
            let next = batch.next;
            if !batch.bytes.is_empty() {
                let manager = mgr.clone();
                let id = record.transfer_id;
                let lease = store.clone();
                let data = batch.bytes;
                let memory = window_memory.hold_for_disk();
                let closing = self.closing.subscribe();
                let expires = self.live_until();
                let confirmed = tokio::task::spawn_blocking(move || {
                    let _lease = lease;
                    let _memory = memory;
                    write_confirmed_pull_window(&manager, id, offset, &data, &closing, expires)
                })
                .await
                .map_err(|_| unknown())??;
                if confirmed != next {
                    return Err(unknown());
                }
            }
            let disk_us = u64::try_from(disk_started.elapsed().as_micros()).unwrap_or(u64::MAX);
            window.observe(
                next - offset,
                REMOTE_FILE_CHUNK_BYTES,
                wire_us,
                disk_us,
                control_waiting,
                data_path,
            );
            offset = next;
            let mut progress = TransferProgress::new(TransferPhase::Streaming, offset, Some(total));
            progress.data_path = data_path;
            observe(progress);
            if batch.final_sha.is_some() {
                break;
            }
        }
        if let Some(intent) = control
            .as_ref()
            .and_then(TransferControl::seal_before_commit)
        {
            transfer_receipt.confirm();
            return finish_controlled_pull(&store, &mgr, &record, &name, intent, offset, observe)
                .await;
        }
        observe(TransferProgress::new(
            TransferPhase::Verifying,
            offset,
            Some(total),
        ));
        let mgr_commit = mgr.clone();
        let id = record.transfer_id;
        let mut closing = self.closing.subscribe();
        let expires = self.live_until();
        let committed_record = record.clone();
        let commit_store = store.clone();
        let (sha, directory_summary) = tokio::task::spawn_blocking(move || {
            let summary = if directory {
                Some(mgr_commit.directory_summary(id)?)
            } else {
                None
            };
            let result = mgr_commit.commit_checked(id, || {
                if *closing.borrow_and_update() || Utc::now() >= expires {
                    return Err(DomainError::new(
                        ErrorCode::SessionRevoked,
                        "pull stopped before local commit",
                    ));
                }
                Ok(())
            });
            let sha = match result {
                Ok(sha) => sha,
                Err(err) => {
                    let _ = commit_store.mark_pull_unknown(&committed_record);
                    return Err(err);
                }
            };
            if sha != committed_record.expected_sha256 {
                let _ = commit_store.mark_pull_unknown(&committed_record);
                return Err(unknown());
            }
            commit_store.finish_pull_receipt(&committed_record, true)?;
            Ok((sha, summary))
        })
        .await
        .map_err(|_| unknown())??;
        transfer_receipt.confirm();
        observe(TransferProgress::new(
            TransferPhase::Verified,
            offset,
            Some(total),
        ));
        if let Some(summary) = directory_summary {
            Ok(
                serde_json::json!({"entry_kind":"directory","state":"completed","completed":true,"transfer_id":record.transfer_id,"confirmed_offset":total,"archive_bytes":total,"size_bytes":summary.content_bytes,"files_count":summary.files_count,"directories_count":summary.directories_count,"sha256":sha,"relative_path":remote_rel_path,"to":record.local_destination}),
            )
        } else {
            Ok(
                serde_json::json!({"transfer_id":record.transfer_id,"suspended":false,"size_bytes":total,"sha256":sha,"to":record.local_destination}),
            )
        }
    }
}

async fn finish_controlled_pull(
    store: &Arc<TargetStore>,
    manager: &Arc<TransferManager>,
    record: &PullReceipt,
    name: &str,
    intent: TransferStopIntent,
    offset: u64,
    observe: &(dyn Fn(TransferProgress) + Send + Sync),
) -> Result<serde_json::Value, DomainError> {
    let total = record.expected_size;
    let kind = match intent {
        TransferStopIntent::Pause => OwnerTransferStopKind::Pause,
        TransferStopIntent::Cancel => OwnerTransferStopKind::Cancel,
    };
    let (store, manager, receipt, offer) = (
        store.clone(),
        manager.clone(),
        record.clone(),
        proposal(record, name),
    );
    crate::file_io::run(move || {
        store.begin_pull_owner_stop(&receipt, kind, offset)?;
        if kind == OwnerTransferStopKind::Cancel {
            // Remove only the privately staged, identity-bound fragment;
            // destination contents (including a newly appeared file) are untouched.
            manager.abort_bound(&offer, None).map_err(|_| unknown())?;
        }
        store.confirm_pull_owner_stop(&receipt, kind, offset)
    })
    .await?;
    let cancelled = intent == TransferStopIntent::Cancel;
    observe(TransferProgress::new(
        if cancelled {
            TransferPhase::Cancelled
        } else {
            TransferPhase::Paused
        },
        offset,
        Some(total),
    ));
    Ok(
        serde_json::json!({"transfer_id":record.transfer_id,"suspended":!cancelled,"paused":!cancelled,"cancelled":cancelled,"confirmed_offset":offset,"size_bytes":total,"sha256":record.expected_sha256,"to":record.local_destination}),
    )
}

pub fn local_pull_receipts(journal: &Path) -> Result<Vec<LocalPullReceipt>, DomainError> {
    if !journal.exists() {
        return Ok(Vec::new());
    }
    TargetStore::open_for_inspection(journal)?.local_pull_receipts()
}
pub fn discard_local_pull(journal: &Path, id: RequestId) -> Result<(), DomainError> {
    let store = TargetStore::open_for_execution(journal)?;
    let row = store
        .local_pull_receipts()?
        .into_iter()
        .find(|r| r.receipt.transfer_id == id)
        .ok_or_else(conflict)?;
    let record = &row.receipt;
    let (scope, name, dest) = local_scope(Path::new(&record.local_destination))?;
    if dest.to_str() != Some(&record.local_destination) {
        return Err(conflict());
    }
    let parent = scope.canonical_root().to_owned();
    let manager = TransferManager::new(scope, DEFAULT_MAX_TEMP_BYTES);
    // Never delete an unverified artifact. A previously unknown commit can
    // leave no stage at all; explicitly discarding that receipt releases its
    // reservation without reading or changing the user's destination.
    if manager.abort_bound(&proposal(record, &name), None).is_err() {
        for artifact in [
            // Stable on-disk recovery names shared with earlier clients.
            format!(".agentlink-part-{id}"),
            format!(".agentlink-meta-{id}.json"),
            format!(".agentlink-meta-{id}.progress"),
        ] {
            match std::fs::symlink_metadata(parent.join(artifact)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(unknown()),
            }
        }
    }
    store.discard_pull_receipt(&row)
}

/// Local owner cancellation of an exact previously confirmed paused pull.
/// Called from the owner-task recovery path; no remote reads are issued.
pub(super) fn discard_owner_paused_pull(
    journal: &Path,
    id: RequestId,
    peer: agentlink_domain::DeviceId,
    peer_key: &str,
    offset: u64,
    total: u64,
) -> Result<(), DomainError> {
    let store = TargetStore::open_for_execution(journal)?;
    let (receipt, stop) = store.owner_paused_pull_receipt(id)?.ok_or_else(conflict)?;
    if receipt.peer_id != peer
        || receipt.peer_key_sha256 != peer_key
        || receipt.expected_size != total
        || stop.confirmed_offset != offset
    {
        return Err(conflict());
    }
    let (scope, name, dest) = local_scope(Path::new(&receipt.local_destination))?;
    if dest.to_str() != Some(&receipt.local_destination) {
        return Err(conflict());
    }
    let manager = TransferManager::new(scope, DEFAULT_MAX_TEMP_BYTES);
    store.begin_cancel_paused_pull(&receipt, offset)?;
    manager
        .abort_bound(&proposal(&receipt, &name), None)
        .map_err(|_| unknown())?;
    store.confirm_pull_owner_stop(&receipt, OwnerTransferStopKind::Cancel, offset)
}

#[cfg(test)]
mod wide_window_tests {
    use super::*;
    #[test]
    fn full_width_received_window_checkpoints_once_and_revoke_cannot_advance_prefix(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let manager = TransferManager::new(
            FileScope::new("LOCAL_PULL", dir.path(), None)?,
            2 * 1024 * 1024,
        );
        let wide = vec![
            7u8;
            usize::from(agentlink_protocol::MAX_DIRECT_FILE_WINDOW_PARTS)
                * REMOTE_FILE_CHUNK_BYTES
        ];
        let suffix = vec![9u8; REMOTE_FILE_CHUNK_BYTES];
        let mut data = wide.clone();
        data.extend_from_slice(&suffix);
        let id = RequestId::new();
        manager.offer(TransferOffer {
            transfer_id: id,
            relative_path: "wide-pull.bin".into(),
            expected_size: data.len() as u64,
            expected_sha256: hex::encode(Sha256::digest(&data)),
        })?;
        assert_eq!(
            manager
                .write_chunk(id, 0, &wide)
                .err()
                .ok_or("expected rejection: old single-frame cap")?
                .code(),
            ErrorCode::InvalidArgument
        );
        let (stop, closing) = tokio::sync::watch::channel(false);
        let expiry = Utc::now() + Duration::minutes(1);
        assert_eq!(
            write_confirmed_pull_window(&manager, id, 0, &wide, &closing, expiry)?,
            wide.len() as u64
        );
        assert_eq!(manager.confirmed_offset(id)?, wide.len() as u64);
        stop.send_replace(true);
        assert_eq!(
            write_confirmed_pull_window(&manager, id, wide.len() as u64, &suffix, &closing, expiry)
                .err()
                .ok_or("expected rejection: revoked window")?
                .code(),
            ErrorCode::SessionRevoked
        );
        assert_eq!(manager.confirmed_offset(id)?, wide.len() as u64);
        assert!(!dir.path().join("wide-pull.bin").exists());
        Ok(())
    }
}
