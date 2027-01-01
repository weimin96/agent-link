//! Owner-local selection of exact durable transfer receipts. The regular
//! resumable kernels still validate fresh grants, source version and checkpoint.
//! This module does not read from or enumerate the remote filesystem itself.
use super::*;
use agentlink_storage::{AutoPushReceipt, AutoPushState, TargetStore};
use std::{fs::File, path::PathBuf};

pub struct PreparedAutoPush {
    pub(super) session_id: SessionId,
    pub(super) store: Arc<TargetStore>,
    pub(super) receipt: AutoPushReceipt,
    pub(super) source: File,
    pub(super) resume: bool,
}
impl PreparedAutoPush {
    pub fn transfer_id(&self) -> RequestId {
        self.receipt.transfer_id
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
            },
        )
    }
}
pub(super) struct PushJournal {
    store: Arc<TargetStore>,
    receipt: AutoPushReceipt,
    resume: bool,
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
    pub(super) async fn checkpoint_confirmed(&self) -> Result<(), DomainError> {
        if self.resume {
            return Ok(());
        }
        self.transition(AutoPushState::Prepared, AutoPushState::Staged)
            .await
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
                agentlink_files::local_io::open_upload_identified(&local_path)?;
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
            let prior = store.match_auto_push(&receipt)?;
            let resume = prior.is_some();
            Ok(PreparedAutoPush {
                session_id,
                store,
                receipt: prior.unwrap_or(receipt),
                source,
                resume,
            })
        })
        .await
    }
}
/// Keep automatic upload's private journal separate from resumable downloads.
pub fn auto_push_journal(pull_journal: &Path) -> PathBuf {
    pull_journal.with_file_name("controller-pushes.sqlite")
}
