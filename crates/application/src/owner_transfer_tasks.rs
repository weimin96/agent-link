//! Same-owner recovery of explicitly stopped automatic transfer tasks. The
//! UI/daemon never supplies an alternate path, peer identity or source hash
//! when continuing a receipt. This is not a remote enumeration API.
use super::{auto_push_journal, ControllerSession, PreparedAutoPull, PreparedAutoPush};
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_storage::{OwnerTransferStop, OwnerTransferStopKind, TargetStore};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerTransferDirection {
    Push,
    Pull,
}

#[derive(Debug, Clone, Serialize)]
pub struct OwnerTransferTask {
    pub transfer_id: RequestId,
    pub direction: OwnerTransferDirection,
    pub target_path: String,
    pub confirmed_offset: u64,
    pub size_bytes: u64,
    pub stop: OwnerTransferStop,
    pub expired: bool,
    // Local source/destination is kept inside the owner process.
    #[serde(skip)]
    remote_root: String,
    #[serde(skip)]
    local: PathBuf,
}
impl OwnerTransferTask {
    pub fn is_directory(&self) -> bool {
        self.remote_root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT
    }
    pub fn descriptor(
        &self,
        session_id: agentlink_domain::SessionId,
    ) -> super::OwnerTransferDescriptor {
        super::OwnerTransferDescriptor {
            session_id,
            transfer_id: self.transfer_id,
            direction: self.direction,
            remote_root: self.remote_root.clone(),
            local_path: self.local.clone(),
            target_path: self.target_path.clone(),
        }
    }
}

fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "explicit paused transfer unavailable for this session",
    )
}

fn journal_present(path: &Path) -> Result<bool, DomainError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(DomainError::new(
            ErrorCode::StateUnknown,
            "transfer recovery journal unavailable",
        )),
    }
}

fn read_owner_transfer_tasks(
    peer: agentlink_domain::DeviceId,
    peer_key: &str,
    pull: &Path,
    push: &Path,
) -> Result<Vec<OwnerTransferTask>, DomainError> {
    let now = chrono::Utc::now().timestamp();
    let mut result = Vec::new();
    if journal_present(push)? {
        let store = TargetStore::open_for_inspection(push)?;
        for (r, stop) in store.local_auto_push_stops()? {
            if r.peer_id != peer
                || r.peer_key_sha256 != peer_key
                || (stop.kind == OwnerTransferStopKind::Cancel && stop.confirmed)
            {
                continue;
            }
            result.push(OwnerTransferTask {
                transfer_id: r.transfer_id,
                direction: OwnerTransferDirection::Push,
                target_path: r.remote_path,
                confirmed_offset: stop.confirmed_offset,
                size_bytes: r.size_bytes,
                stop,
                expired: r.expires_at_epoch <= now,
                remote_root: r.remote_root,
                local: PathBuf::from(r.local_source),
            });
        }
    }
    if journal_present(pull)? {
        let store = TargetStore::open_for_inspection(pull)?;
        for row in store.local_pull_receipts()? {
            let Some(stop) = row.owner_stop else {
                continue;
            };
            let r = row.receipt;
            if r.peer_id != peer
                || r.peer_key_sha256 != peer_key
                || (stop.kind == OwnerTransferStopKind::Cancel && stop.confirmed)
            {
                continue;
            }
            result.push(OwnerTransferTask {
                transfer_id: r.transfer_id,
                direction: OwnerTransferDirection::Pull,
                target_path: r.remote_path,
                confirmed_offset: stop.confirmed_offset,
                size_bytes: r.expected_size,
                stop,
                expired: r.expires_at_epoch <= now,
                remote_root: r.remote_root,
                local: PathBuf::from(r.local_destination),
            });
        }
    }
    Ok(result)
}

impl ControllerSession {
    /// Only receipts matching the current exact authenticated peer are returned.
    /// Cancelled terminal receipts remain in the private journals but are not
    /// recreated as visible tasks after a user dismisses the current queue.
    pub async fn owner_transfer_tasks(
        &self,
        pull_journal: &Path,
    ) -> Result<Vec<OwnerTransferTask>, DomainError> {
        let peer = self.target_device_id;
        let peer_key = hex::encode(Sha256::digest(self.noise.remote_public_key()));
        let pull = pull_journal.to_owned();
        let push = auto_push_journal(&pull);
        crate::file_io::run(move || read_owner_transfer_tasks(peer, &peer_key, &pull, &push)).await
    }
    async fn paused_task(
        &self,
        journal: &Path,
        id: RequestId,
        direction: OwnerTransferDirection,
    ) -> Result<OwnerTransferTask, DomainError> {
        self.owner_transfer_tasks(journal)
            .await?
            .into_iter()
            .find(|row| {
                row.transfer_id == id
                    && row.direction == direction
                    && row.stop.kind == OwnerTransferStopKind::Pause
                    && row.stop.confirmed
            })
            .ok_or_else(conflict)
    }
    pub async fn prepare_paused_owner_push(
        &self,
        pull_journal: &Path,
        id: RequestId,
    ) -> Result<PreparedAutoPush, DomainError> {
        let row = self
            .paused_task(pull_journal, id, OwnerTransferDirection::Push)
            .await?;
        if row.expired {
            return Err(conflict());
        }
        self.prepare_auto_push_for_transfer(
            &row.local,
            &row.remote_root,
            &row.target_path,
            &auto_push_journal(pull_journal),
            id,
        )
        .await
    }
    pub async fn prepare_paused_owner_pull(
        &self,
        pull_journal: &Path,
        id: RequestId,
    ) -> Result<PreparedAutoPull, DomainError> {
        let row = self
            .paused_task(pull_journal, id, OwnerTransferDirection::Pull)
            .await?;
        if row.expired {
            return Err(conflict());
        }
        self.prepare_auto_pull_for_transfer(
            &row.remote_root,
            &row.target_path,
            &row.local,
            pull_journal,
            id,
        )
        .await
    }

    /// Abandon a confirmed paused local task. A push's remote staging was
    /// already explicitly suspended; it expires under target owner's policy,
    /// never impersonating a confirmed remote delete.
    pub async fn cancel_paused_owner_transfer(
        &self,
        pull_journal: &Path,
        id: RequestId,
        direction: OwnerTransferDirection,
    ) -> Result<OwnerTransferTask, DomainError> {
        let task = self.paused_task(pull_journal, id, direction).await?;
        let peer = self.target_device_id;
        let key = hex::encode(Sha256::digest(self.noise.remote_public_key()));
        let offset = task.confirmed_offset;
        let total = task.size_bytes;
        let pull = pull_journal.to_owned();
        crate::file_io::run(move || {
            match direction {
                OwnerTransferDirection::Push => {
                    let store = TargetStore::open_for_execution(&auto_push_journal(&pull))?;
                    let (r, stop) = store
                        .local_auto_push_stops()?
                        .into_iter()
                        .find(|(r, s)| {
                            r.transfer_id == id
                                && r.peer_id == peer
                                && r.peer_key_sha256 == key
                                && s.kind == OwnerTransferStopKind::Pause
                                && s.confirmed
                                && s.confirmed_offset == offset
                                && r.size_bytes == total
                        })
                        .ok_or_else(conflict)?;
                    store.cancel_owner_paused_push(&r, stop.confirmed_offset)?;
                    if r.remote_root == agentlink_protocol::DIRECTORY_TRANSFER_ROOT {
                        let _ = agentlink_files::directory_bundle::retire_spool(
                            Path::new(&r.local_source),
                            &r.sha256,
                        );
                    }
                }
                OwnerTransferDirection::Pull => {
                    super::resumable_pull::discard_owner_paused_pull(
                        &pull, id, peer, &key, offset, total,
                    )?;
                }
            }
            Ok(())
        })
        .await?;
        let mut result = task;
        result.stop.kind = OwnerTransferStopKind::Cancel;
        result.stop.confirmed = true;
        Ok(result)
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use agentlink_storage::{AutoPushReceipt, AutoPushState};
    #[test]
    fn fresh_recovery_inspection_sees_independent_writer_without_inventing_confirmation(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let pull = dir.path().join("controller-pulls.sqlite");
        let push = auto_push_journal(&pull);
        let peer = agentlink_domain::DeviceId::new();
        let key = "a".repeat(64);
        let receipt = AutoPushReceipt {
            transfer_id: RequestId::new(),
            peer_id: peer,
            peer_key_sha256: key.clone(),
            remote_root: "PROJECT".into(),
            remote_path: "remote.bin".into(),
            local_source: dir.path().join("file.bin").display().to_string(),
            size_bytes: 64,
            sha256: "b".repeat(64),
            expires_at_epoch: chrono::Utc::now().timestamp() + 3600,
        };
        assert!(read_owner_transfer_tasks(peer, &key, &pull, &push)?.is_empty());
        let writer = TargetStore::open_for_execution(&push)?;
        writer.reserve_auto_push(&receipt)?;
        writer.transition_auto_push(&receipt, AutoPushState::Prepared, AutoPushState::Staged)?;
        writer.begin_auto_push_owner_stop(&receipt, OwnerTransferStopKind::Pause, 32)?;
        let observed = read_owner_transfer_tasks(peer, &key, &pull, &push)?;
        assert_eq!(observed.len(), 1);
        assert!(!observed[0].stop.confirmed);
        writer.confirm_auto_push_owner_stop(&receipt, OwnerTransferStopKind::Pause, 32)?;
        assert!(read_owner_transfer_tasks(peer, &"c".repeat(64), &pull, &push)?.is_empty());
        let observed = read_owner_transfer_tasks(peer, &key, &pull, &push)?;
        assert_eq!(observed[0].confirmed_offset, 32);
        assert!(observed[0].stop.confirmed);
        drop(writer);
        let different_owner = TargetStore::open_for_execution(&push)?;
        different_owner.cancel_owner_paused_push(&receipt, 32)?;
        assert!(read_owner_transfer_tasks(peer, &key, &pull, &push)?.is_empty());
        Ok(())
    }
}
