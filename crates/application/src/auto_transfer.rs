//! Owner-local selection of exact durable transfer receipts. The regular
//! resumable kernels still validate fresh grants, source version and checkpoint.
//! This module does not read from or enumerate the remote filesystem itself.
use super::*;
use agentlink_storage::{
    AutoPushReceipt, AutoPushState, OwnerTransferStop, OwnerTransferStopKind, TargetStore,
};
use std::{fs::File, path::PathBuf};

pub struct PreparedAutoPush {
    pub(super) session_id: SessionId,
    pub(super) store: Arc<TargetStore>,
    pub(super) receipt: AutoPushReceipt,
    pub(super) source: File,
    pub(super) resume: bool,
    owner_stop: Option<OwnerTransferStop>,
}
impl PreparedAutoPush {
    pub fn transfer_id(&self) -> RequestId {
        self.receipt.transfer_id
    }
    /// Exact path already pinned and validated during preparation.
    pub fn local_path(&self) -> PathBuf {
        PathBuf::from(&self.receipt.local_source)
    }
    pub fn is_resume(&self) -> bool {
        self.resume
    }
    pub(super) fn consume(self) -> (File, u64, String, PushJournal) {
        let size = self.receipt.size_bytes;
        let hash = self.receipt.sha256.clone();
        (
            self.source,
            size,
            hash,
            PushJournal {
                store: self.store,
                receipt: self.receipt,
                resume: self.resume,
                owner_stop: self.owner_stop,
            },
        )
    }
}
pub(super) struct PushJournal {
    store: Arc<TargetStore>,
    receipt: AutoPushReceipt,
    resume: bool,
    owner_stop: Option<OwnerTransferStop>,
}
impl PushJournal {
    pub(super) async fn before_offer(&self) -> Result<(), DomainError> {
        if self.resume {
            return Ok(());
        }
        let (store, row) = (self.store.clone(), self.receipt.clone());
        crate::file_io::run(move || store.reserve_auto_push(&row)).await
    }
    pub(super) async fn known_denial(&self) -> Result<(), DomainError> {
        if self.resume {
            return Ok(());
        }
        self.transition(AutoPushState::Prepared, AutoPushState::Aborted)
            .await
    }
    pub(super) async fn checkpoint_confirmed(&self, offset: u64) -> Result<(), DomainError> {
        if let Some(stop) = self.owner_stop {
            if !stop.confirmed
                || stop.kind != OwnerTransferStopKind::Pause
                || stop.confirmed_offset != offset
            {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "paused upload checkpoint differs",
                ));
            }
            let (store, row) = (self.store.clone(), self.receipt.clone());
            return crate::file_io::run(move || store.activate_owner_paused_push(&row, offset))
                .await;
        }
        if self.resume {
            return Ok(());
        }
        self.transition(AutoPushState::Prepared, AutoPushState::Staged)
            .await
    }
    pub(super) async fn begin_owner_stop(
        &self,
        kind: OwnerTransferStopKind,
        offset: u64,
    ) -> Result<(), DomainError> {
        let (store, row) = (self.store.clone(), self.receipt.clone());
        crate::file_io::run(move || store.begin_auto_push_owner_stop(&row, kind, offset)).await
    }
    pub(super) async fn confirm_owner_stop(
        &self,
        kind: OwnerTransferStopKind,
        offset: u64,
    ) -> Result<(), DomainError> {
        let (store, row) = (self.store.clone(), self.receipt.clone());
        crate::file_io::run(move || store.confirm_auto_push_owner_stop(&row, kind, offset)).await
    }
    pub(super) async fn before_commit(&self) -> Result<(), DomainError> {
        self.transition(AutoPushState::Staged, AutoPushState::Committing)
            .await
    }
    pub(super) async fn committed(&self) -> Result<(), DomainError> {
        self.transition(AutoPushState::Committing, AutoPushState::Committed)
            .await
    }
    async fn transition(&self, old: AutoPushState, new: AutoPushState) -> Result<(), DomainError> {
        let (store, row) = (self.store.clone(), self.receipt.clone());
        crate::file_io::run(move || store.transition_auto_push(&row, old, new)).await
    }
}

impl ControllerSession {
    pub async fn prepare_auto_push(
        &self,
        local_path: &Path,
        root_id: &str,
        remote_path: &str,
        journal: &Path,
    ) -> Result<PreparedAutoPush, DomainError> {
        self.prepare_auto_push_inner(local_path, root_id, remote_path, journal, None)
            .await
    }
    /// Capture a deterministic owner-private snapshot for the exact local
    /// directory selection and authenticated remote destination.
    pub async fn prepare_directory_push(
        &self,
        source: &Path,
        remote_path: &str,
        journal: &Path,
    ) -> Result<PreparedAutoPush, DomainError> {
        let root = agentlink_protocol::DIRECTORY_TRANSFER_ROOT;
        self.check_directory_negotiated(root)?;
        if self.is_closed() || !self.granted_capabilities.contains(&Capability::FileWrite) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "FileWrite not granted",
            ));
        }
        if remote_path.is_empty()
            || remote_path
                .split('/')
                .any(|v| v.is_empty() || v == "." || v == ".." || v.contains('\\'))
        {
            return Err(DomainError::invalid_argument(
                "select an exact directory destination",
            ));
        }
        let source = source.to_owned();
        let parent = journal
            .parent()
            .ok_or_else(|| {
                DomainError::invalid_argument("private upload journal has no directory")
            })?
            .to_owned();
        let identity = serde_json::to_vec(&(
            self.target_device_id,
            hex::encode(Sha256::digest(self.noise.remote_public_key())),
            remote_path,
            &source,
        ))
        .map_err(|_| DomainError::invalid_argument("invalid directory selection"))?;
        let key = hex::encode(Sha256::digest(identity));
        let revoke = self.closing.subscribe();
        let spool = crate::file_io::run(move || {
            let limits = agentlink_files::directory_bundle::DirectoryLimits {
                bytes: agentlink_files::DEFAULT_MAX_TEMP_BYTES / 2 - 4 * 1024 * 1024,
                ..Default::default()
            };
            agentlink_files::directory_bundle::prepare_spool(&parent, &key, &source, limits, || {
                if *revoke.borrow() || revoke.has_changed().is_err() {
                    Err(DomainError::new(
                        ErrorCode::SessionRevoked,
                        "directory preparation stopped",
                    ))
                } else {
                    Ok(())
                }
            })
            .map(|(p, _)| p)
        })
        .await?;
        self.prepare_auto_push(&spool, root, remote_path, journal)
            .await
    }
    /// Exact owner-local continuation. The existing immutable path, peer
    /// identity/hash and durable checkpoint are revalidated before use.
    pub async fn prepare_auto_push_for_transfer(
        &self,
        local_path: &Path,
        root_id: &str,
        remote_path: &str,
        journal: &Path,
        transfer_id: RequestId,
    ) -> Result<PreparedAutoPush, DomainError> {
        self.prepare_auto_push_inner(local_path, root_id, remote_path, journal, Some(transfer_id))
            .await
    }
    async fn prepare_auto_push_inner(
        &self,
        local_path: &Path,
        root_id: &str,
        remote_path: &str,
        journal: &Path,
        explicit: Option<RequestId>,
    ) -> Result<PreparedAutoPush, DomainError> {
        self.check_directory_negotiated(root_id)?;
        if self.is_closed() || !self.granted_capabilities.contains(&Capability::FileWrite) {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "FileWrite not granted",
            ));
        }
        if remote_path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || part.contains('\\'))
        {
            return Err(DomainError::invalid_argument(
                "select an exact relative destination",
            ));
        }
        if !local_path.is_absolute() {
            return Err(DomainError::invalid_argument(
                "select an absolute local path",
            ));
        }
        let peer = self.target_device_id;
        let session_id = self.session_id;
        let peer_key = hex::encode(Sha256::digest(self.noise.remote_public_key()));
        let (local_path, root_id, remote_path, journal) = (
            local_path.to_owned(),
            root_id.to_owned(),
            remote_path.to_owned(),
            journal.to_owned(),
        );
        crate::file_io::run(move || {
            let store = Arc::new(TargetStore::open_for_execution(&journal)?);
            let (source, size, sha256, path) =
                if root_id == agentlink_protocol::DIRECTORY_TRANSFER_ROOT {
                    let parent = journal.parent().ok_or_else(|| {
                        DomainError::invalid_argument("invalid directory journal path")
                    })?;
                    agentlink_files::directory_bundle::open_verified_spool(&local_path, parent)?
                } else {
                    agentlink_files::local_io::open_upload_identified(&local_path)?
                };
            let receipt = AutoPushReceipt {
                transfer_id: RequestId::new(),
                peer_id: peer,
                peer_key_sha256: peer_key,
                remote_root: root_id,
                remote_path,
                local_source: path
                    .to_str()
                    .ok_or_else(|| DomainError::invalid_argument("invalid local path"))?
                    .to_owned(),
                size_bytes: size,
                sha256,
                expires_at_epoch: Utc::now().timestamp() + 24 * 60 * 60,
            };
            let (prior, owner_stop) = if let Some(expected) = explicit {
                let (prior, stop) = store.match_auto_push_for_resume(&receipt, expected)?;
                (Some(prior), stop)
            } else {
                (store.match_auto_push(&receipt)?, None)
            };
            let resume = prior.is_some();
            Ok(PreparedAutoPush {
                session_id,
                store,
                receipt: prior.unwrap_or(receipt),
                source,
                resume,
                owner_stop,
            })
        })
        .await
    }
}
/// Keep automatic upload's private journal separate from resumable downloads.
pub fn auto_push_journal(pull_journal: &Path) -> PathBuf {
    pull_journal.with_file_name("controller-pushes.sqlite")
}
