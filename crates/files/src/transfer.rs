//! Bounded, checked staging and crash-recoverable byte receipts. Project-side
//! metadata is never remote authentication. It is useful for local recovery
//! only after validating scope, file identity, confirmed prefix and quotas.
use crate::progress_slots::ProgressSlots;
use crate::protected_install::{self, RecoveryUsage};
use crate::scope::{sha256_reader, FileScope};
use crate::transfer_fs::{persistent_token, unsafe_artifact, FileToken, RootDir, SafeDir};
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const DEFAULT_MAX_TEMP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const FORMAT_VERSION: u32 = 3;
const LEGACY_FORMAT_VERSION: u32 = 2;
const MAX_RECORD_BYTES: u64 = 64 * 1024;
const MAX_RECOVERY_ENTRIES: usize = 250_000;
const MAX_TRANSFERS: usize = 256;

/// Measured target-side phases of a successfully durable chunk. Only
/// returned after the data and exact prefix checkpoint have both persisted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DurableChunkTiming {
    pub validation_us: u64,
    pub data_write_sync_us: u64,
    pub prefix_hash_us: u64,
    pub checkpoint_sync_us: u64,
}
fn elapsed_us(start: std::time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Offered,
    InProgress,
    Committed,
    Aborted,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverwritePreview {
    pub relative_path: String,
    pub target_exists: bool,
    pub existing_size: Option<u64>,
    pub existing_sha256: Option<String>,
    pub incoming_size: u64,
    pub incoming_sha256: String,
}
#[derive(Debug, Clone)]
pub struct TransferOffer {
    pub transfer_id: RequestId,
    pub relative_path: String,
    pub expected_size: u64,
    pub expected_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferCheckpoint {
    pub transfer_id: RequestId,
    pub relative_path: String,
    pub expected_size: u64,
    pub expected_sha256: String,
    pub existing_sha256: Option<String>,
    pub confirmed_offset: u64,
    pub prefix_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TransferRecord {
    format_version: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    directory: bool,
    relative_path: String,
    target_path: PathBuf,
    temp_path: PathBuf,
    meta_path: PathBuf,
    expected_size: u64,
    expected_sha256: String,
    expected_existing_sha256: Option<String>,
    confirmed_offset: u64,
    prefix_sha256: String,
    part_token: Option<FileToken>,
    #[serde(default)]
    progress_path: Option<PathBuf>,
    #[serde(default)]
    progress_token: Option<FileToken>,
    state: TransferState,
}
impl TransferRecord {
    fn reservation(&self) -> u64 {
        self.expected_size
            .saturating_mul(if self.directory { 2 } else { 1 })
    }
}
struct ActiveTransfer {
    record: TransferRecord,
    part: File,
    meta: File,
    progress: Option<ProgressSlots>,
    prefix: Sha256,
    poisoned: bool,
}
impl ActiveTransfer {
    fn verify(&self, dir: &SafeDir) -> Result<(), DomainError> {
        if self.poisoned {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer receipt not confirmed; inspect before retry",
            ));
        }
        dir.ensure(name(&self.record.temp_path)?, &self.part)?;
        dir.ensure(name(&self.record.meta_path)?, &self.meta)?;
        if let Some(progress) = &self.progress {
            dir.ensure(
                name(
                    self.record
                        .progress_path
                        .as_deref()
                        .ok_or_else(unsafe_artifact)?,
                )?,
                progress.file(),
            )?;
        }
        Ok(())
    }
    fn persist(
        &mut self,
        dir: &SafeDir,
        next: TransferRecord,
        prefix: Sha256,
    ) -> Result<(), DomainError> {
        if let Some(progress) = &mut self.progress {
            if let Err(err) =
                progress.advance(next.confirmed_offset, prefix.clone().finalize().into())
            {
                self.poisoned = true;
                return Err(err);
            }
            self.record = next;
            self.prefix = prefix;
            return Ok(());
        }
        // Existing v2 partial transfers retain their original safe (slower)
        // atomic metadata replacement until explicitly completed.
        let tmp = OsString::from(format!(".devbridge-meta-{}.tmp", RequestId::new()));
        let mut new_meta = match dir.create(&tmp) {
            Ok(file) => file,
            Err(_) => {
                self.poisoned = true;
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "chunk data written but metadata receipt unavailable",
                ));
            }
        };
        let result = (|| {
            write_record(&mut new_meta, &next)?;
            dir.ensure(name(&self.record.meta_path)?, &self.meta)?;
            dir.replace(&tmp, name(&self.record.meta_path)?, &new_meta)?;
            dir.sync()?;
            Ok::<(), DomainError>(())
        })();
        if let Err(error) = result {
            let _ = dir.remove_owned(&tmp, &new_meta);
            self.poisoned = true;
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                format!(
                    "transfer receipt not durably confirmed: {}",
                    error.message()
                ),
            ));
        }
        self.meta = new_meta;
        self.record = next;
        self.prefix = prefix;
        Ok(())
    }
    fn cleanup(&self, dir: &SafeDir) -> Result<(), DomainError> {
        // Validate both names before touching either; never delete replacements.
        dir.ensure(name(&self.record.temp_path)?, &self.part)?;
        dir.ensure(name(&self.record.meta_path)?, &self.meta)?;
        if let Some(progress) = &self.progress {
            dir.ensure(
                name(
                    self.record
                        .progress_path
                        .as_deref()
                        .ok_or_else(unsafe_artifact)?,
                )?,
                progress.file(),
            )?;
        }
        dir.remove_owned(name(&self.record.temp_path)?, &self.part)?;
        self.cleanup_metadata(dir)?;
        dir.sync()
    }
    fn cleanup_metadata(&self, dir: &SafeDir) -> Result<(), DomainError> {
        if let Some(progress) = &self.progress {
            dir.remove_owned(
                name(
                    self.record
                        .progress_path
                        .as_deref()
                        .ok_or_else(unsafe_artifact)?,
                )?,
                progress.file(),
            )?;
        }
        dir.remove_owned(name(&self.record.meta_path)?, &self.meta)
    }
}
type TransferMap = HashMap<RequestId, Arc<Mutex<ActiveTransfer>>>;

pub struct TransferManager {
    scope: FileScope,
    root: Option<RootDir>,
    max_temp_bytes: u64,
    transfers: Mutex<TransferMap>,
    recovery_incomplete: bool,
    durable_resume: bool,
    unowned_bytes: u64,
    recovery_usage: Mutex<RecoveryUsage>,
}
impl TransferManager {
    #[must_use]
    pub fn new(scope: FileScope, max_temp_bytes: u64) -> Self {
        let root = RootDir::open(scope.canonical_root()).ok();
        let durable_resume = root.as_ref().is_some_and(RootDir::durable_resume);
        let mut mgr = Self {
            scope,
            root,
            max_temp_bytes: max_temp_bytes.max(1024),
            transfers: Mutex::new(HashMap::new()),
            recovery_incomplete: false,
            durable_resume,
            unowned_bytes: 0,
            recovery_usage: Mutex::default(),
        };
        if mgr.recover_persisted_transfers().is_err() {
            mgr.recovery_incomplete = true;
        }
        mgr
    }
    #[must_use]
    pub fn supports_durable_resume(&self) -> bool {
        self.durable_resume && !self.recovery_incomplete && self.root.is_some()
    }
    pub fn scope(&self) -> &FileScope {
        &self.scope
    }
    fn parent(&self, target: &Path) -> Result<SafeDir, DomainError> {
        self.root
            .as_ref()
            .ok_or_else(unsafe_artifact)?
            .parent(target)
    }
    fn target(&self, relative: &str) -> Result<PathBuf, DomainError> {
        let target = self.scope.resolve_safe(relative, false)?;
        if target == self.scope.canonical_root() {
            return Err(DomainError::invalid_argument(
                "target file must reside inside authorized root",
            ));
        }
        Ok(target)
    }
    fn record_paths(
        &self,
        id: RequestId,
        relative: &str,
    ) -> Result<(PathBuf, PathBuf, PathBuf), DomainError> {
        let target = self.target(relative)?;
        let parent = target.parent().ok_or_else(unsafe_artifact)?;
        // Stable transfer namespace: recovery/cleanup must find prior sidecars.
        let part = parent.join(format!(".devbridge-part-{id}"));
        let meta = parent.join(format!(".devbridge-meta-{id}.json"));
        Ok((target, part, meta))
    }
    fn validated_dir(&self, record: &TransferRecord) -> Result<SafeDir, DomainError> {
        if self.target(&record.relative_path)? != record.target_path {
            return Err(unsafe_artifact());
        }
        self.parent(&record.target_path)
    }
    fn recover_persisted_transfers(&mut self) -> Result<(), DomainError> {
        if self.root.is_none() {
            return Err(unsafe_artifact());
        }
        let mut stack = vec![self.scope.canonical_root().to_owned()];
        let mut count = 0usize;
        let mut reserved = 0u64;
        let mut verify_budget = self.max_temp_bytes;
        let mut candidate_count = 0usize;
        let mut staging_bytes = 0u64;
        let mut recovered_bytes = 0u64;
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for item in entries.flatten() {
                count += 1;
                if count > MAX_RECOVERY_ENTRIES {
                    return Err(DomainError::new(
                        ErrorCode::RateLimited,
                        "transfer recovery scan limit exceeded",
                    ));
                }
                let path = item.path();
                let Ok(info) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if info.file_type().is_symlink() {
                    continue;
                }
                if info.is_dir() {
                    if path
                        .file_name()
                        .and_then(OsStr::to_str)
                        .is_some_and(|n| n.starts_with(".agentlink-dir-stage-"))
                    {
                        // Interrupted tree publication needs local inspection.
                        // Do not count an unverified partial tree as reusable
                        // space or silently remove potentially changed files.
                        return Err(DomainError::new(
                            ErrorCode::StateUnknown,
                            "retained directory installation needs owner inspection",
                        ));
                    }
                    if let Ok(rel) = path.strip_prefix(self.scope.canonical_root()) {
                        if let Some(relative) = rel.to_str() {
                            if self.scope.resolve_safe(relative, true).is_ok() {
                                stack.push(path);
                            }
                        }
                    }
                    continue;
                }
                if !info.is_file() {
                    continue;
                }
                if path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(protected_install::is_original)
                {
                    self.recovery_usage
                        .get_mut()
                        .map_err(|_| internal())?
                        .account(info.len());
                    continue;
                }
                if path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .and_then(|n| n.strip_prefix(".devbridge-part-"))
                    .and_then(|n| RequestId::parse(n).ok())
                    .is_some()
                {
                    staging_bytes = staging_bytes.saturating_add(info.len());
                    if staging_bytes > self.max_temp_bytes {
                        return Err(DomainError::new(
                            ErrorCode::MessageTooLarge,
                            "existing staging bytes exceed quota",
                        ));
                    }
                }
                let Some(id) = path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .and_then(|n| n.strip_prefix(".devbridge-meta-"))
                    .and_then(|n| n.strip_suffix(".json"))
                    .and_then(|n| RequestId::parse(n).ok())
                else {
                    continue;
                };
                candidate_count += 1;
                if candidate_count > 1024 {
                    return Err(DomainError::new(
                        ErrorCode::RateLimited,
                        "transfer recovery candidate limit exceeded",
                    ));
                }
                let tx = match self.recover_one(id, &path, &mut verify_budget) {
                    Ok(tx) => tx,
                    Err(err) if err.code() == ErrorCode::RateLimited => return Err(err),
                    Err(_) => continue,
                };
                let mut guard = self.lock_map()?;
                if guard.contains_key(&id)
                    || guard.values().any(|existing| {
                        existing
                            .lock()
                            .map(|entry| entry.record.target_path == tx.record.target_path)
                            .unwrap_or(true)
                    })
                {
                    return Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "ambiguous recovered transfer ID",
                    ));
                }
                if guard.len() >= MAX_TRANSFERS
                    || reserved.saturating_add(tx.record.reservation()) > self.max_temp_bytes
                {
                    return Err(DomainError::new(
                        ErrorCode::MessageTooLarge,
                        "recovered transfer quota exceeded",
                    ));
                }
                reserved += tx.record.reservation();
                recovered_bytes = recovered_bytes
                    .saturating_add(tx.part.metadata().map_err(|_| internal())?.len());
                guard.insert(id, Arc::new(Mutex::new(tx)));
            }
        }
        self.unowned_bytes = staging_bytes.saturating_sub(recovered_bytes);
        if reserved.saturating_add(self.unowned_bytes) > self.max_temp_bytes {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "recovered and orphan staging exceed quota",
            ));
        }
        Ok(())
    }
    fn recover_one(
        &self,
        id: RequestId,
        meta_path: &Path,
        verify_budget: &mut u64,
    ) -> Result<ActiveTransfer, DomainError> {
        if !self.durable_resume {
            return Err(unsafe_artifact());
        }
        let parent = self.parent(meta_path)?;
        let mut meta = parent
            .open_existing(name(meta_path)?, false)?
            .ok_or_else(unsafe_artifact)?;
        let mut bytes = Vec::new();
        (&mut meta)
            .take(MAX_RECORD_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unsafe_artifact())?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(unsafe_artifact());
        }
        let mut record: TransferRecord =
            serde_json::from_slice(&bytes).map_err(|_| unsafe_artifact())?;
        let (target, part_path, expected_meta) = self.record_paths(id, &record.relative_path)?;
        let paths_match = target == record.target_path
            && part_path == record.temp_path
            && expected_meta == record.meta_path
            && meta_path == expected_meta;
        if !paths_match
            || !matches!(
                record.format_version,
                FORMAT_VERSION | LEGACY_FORMAT_VERSION
            )
            || record.reservation() > self.max_temp_bytes
            || record.directory
                && (record.expected_existing_sha256.is_some()
                    || !self.scope.allows_directory_tree_transfers())
            || record.confirmed_offset > record.expected_size
            || !active(record.state)
            || !valid_sha(&record.expected_sha256)
            || !valid_sha(&record.prefix_sha256)
            || record
                .expected_existing_sha256
                .as_ref()
                .is_some_and(|s| !valid_sha(s))
        {
            return Err(unsafe_artifact());
        }
        // A captured original is never permission to replay an interrupted install.
        if parent
            .open_existing(&protected_install::recovery_name(id), false)?
            .is_some()
        {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "interrupted protected install requires local inspection",
            ));
        }
        let mut part = parent
            .open_existing(name(&part_path)?, true)?
            .ok_or_else(unsafe_artifact)?;
        // Legacy/unverifiable platform metadata never authorizes resumption.
        let actual_token = persistent_token(&part)?;
        if actual_token.is_none() || actual_token != record.part_token {
            return Err(unsafe_artifact());
        }
        let progress = if record.format_version == FORMAT_VERSION {
            let path = expected_meta
                .parent()
                .ok_or_else(unsafe_artifact)?
                .join(format!(".devbridge-meta-{id}.progress"));
            if record.progress_path.as_ref() != Some(&path)
                || record.confirmed_offset != 0
                || record.prefix_sha256 != hex::encode(Sha256::digest([]))
                || record.state != TransferState::Offered
            {
                return Err(unsafe_artifact());
            }
            let file = parent
                .open_existing(name(&path)?, true)?
                .ok_or_else(unsafe_artifact)?;
            let token = persistent_token(&file)?;
            if token.is_none() || record.progress_token != token {
                return Err(unsafe_artifact());
            }
            let slots = ProgressSlots::open(file, Sha256::digest(&bytes).into())?;
            record.confirmed_offset = slots.latest().offset;
            record.prefix_sha256 = hex::encode(slots.latest().prefix_sha256);
            if record.confirmed_offset > 0 {
                record.state = TransferState::InProgress;
            }
            if record.confirmed_offset > record.expected_size {
                return Err(unsafe_artifact());
            }
            parent.ensure(name(&path)?, slots.file())?;
            Some(slots)
        } else {
            if record.progress_path.is_some() || record.progress_token.is_some() {
                return Err(unsafe_artifact());
            }
            None
        };
        let len = part.metadata().map_err(|_| unsafe_artifact())?.len();
        if len < record.confirmed_offset || len > record.expected_size {
            return Err(unsafe_artifact());
        }
        if record.confirmed_offset > *verify_budget {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "transfer prefix recovery byte budget exceeded",
            ));
        }
        *verify_budget -= record.confirmed_offset;
        let prefix = read_prefix(&mut part, record.confirmed_offset)?;
        if hex::encode(prefix.clone().finalize()) != record.prefix_sha256 {
            return Err(unsafe_artifact());
        }
        parent.ensure(name(&expected_meta)?, &meta)?;
        parent.ensure(name(&part_path)?, &part)?;
        Ok(ActiveTransfer {
            record,
            part,
            meta,
            progress,
            prefix,
            poisoned: false,
        })
    }
    /// Read the exact current target through the anchored parent, never follow
    /// a symlink or hardlinked staged/destination file.
    pub fn preview(&self, offer: &TransferOffer) -> Result<OverwritePreview, DomainError> {
        self.preview_kind(offer, false)
    }
    pub fn preview_directory(
        &self,
        offer: &TransferOffer,
    ) -> Result<OverwritePreview, DomainError> {
        self.preview_kind(offer, true)
    }
    fn preview_kind(
        &self,
        offer: &TransferOffer,
        directory: bool,
    ) -> Result<OverwritePreview, DomainError> {
        if directory && !self.scope.allows_directory_tree_transfers() {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "directory transfer is unavailable in extension-restricted scope",
            ));
        }
        if offer
            .expected_size
            .saturating_mul(if directory { 2 } else { 1 })
            > self.max_temp_bytes
        {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "incoming file exceeds temporary transfer quota",
            ));
        }
        if !valid_sha(&offer.expected_sha256) {
            return Err(DomainError::invalid_argument("invalid file SHA-256"));
        }
        let target = self.target(&offer.relative_path)?;
        let dir = self.parent(&target)?;
        let existing = if directory {
            dir.directory_entry_absent(name(&target)?)?;
            None
        } else {
            dir.open_existing(name(&target)?, false)?
                .map(sha256_reader)
                .transpose()?
        };
        Ok(OverwritePreview {
            relative_path: offer.relative_path.clone(),
            target_exists: existing.is_some(),
            existing_size: existing.as_ref().map(|v| v.0),
            existing_sha256: existing.map(|v| v.1),
            incoming_size: offer.expected_size,
            incoming_sha256: offer.expected_sha256.clone(),
        })
    }
    pub fn offer(&self, offer: TransferOffer) -> Result<OverwritePreview, DomainError> {
        self.offer_kind(offer, false)
    }
    pub fn offer_directory(&self, offer: TransferOffer) -> Result<OverwritePreview, DomainError> {
        self.offer_kind(offer, true)
    }
    fn offer_kind(
        &self,
        offer: TransferOffer,
        directory: bool,
    ) -> Result<OverwritePreview, DomainError> {
        if self.recovery_incomplete {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer recovery incomplete; inspect local staging before new writes",
            ));
        }
        let preview = self.preview_kind(&offer, directory)?;
        let (target_path, temp_path, meta_path) =
            self.record_paths(offer.transfer_id, &offer.relative_path)?;
        let dir = self.parent(&target_path)?;
        let mut guard = self.lock_map()?;
        if guard.contains_key(&offer.transfer_id) || guard.len() >= MAX_TRANSFERS {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "transfer id or active-transfer limit conflict",
            ));
        }
        let mut reserved = offer
            .expected_size
            .saturating_mul(if directory { 2 } else { 1 })
            .saturating_add(self.unowned_bytes);
        for entry in guard.values() {
            let other = entry.lock().map_err(|_| internal())?;
            if active(other.record.state) {
                if other.record.target_path == target_path {
                    return Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "another transfer already owns this destination",
                    ));
                }
                reserved = reserved.saturating_add(other.record.reservation());
            }
        }
        if reserved > self.max_temp_bytes {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "temporary transfer quota already reserved",
            ));
        }
        let part = dir.create(name(&temp_path)?)?;
        let mut meta = match dir.create(name(&meta_path)?) {
            Ok(file) => file,
            Err(error) => {
                let _ = dir.remove_owned(name(&temp_path)?, &part);
                return Err(error);
            }
        };
        let progress_path = meta_path
            .parent()
            .ok_or_else(unsafe_artifact)?
            .join(format!(".devbridge-meta-{}.progress", offer.transfer_id));
        let progress_file = match dir.create(name(&progress_path)?) {
            Ok(f) => f,
            Err(err) => {
                let _ = dir.remove_owned(name(&temp_path)?, &part);
                let _ = dir.remove_owned(name(&meta_path)?, &meta);
                return Err(err);
            }
        };
        let setup = (|| -> Result<(File, Option<FileToken>, Option<FileToken>), DomainError> {
            let progress_cleanup = progress_file.try_clone().map_err(|_| internal())?;
            let (part_token, progress_token) = if self.durable_resume {
                (persistent_token(&part)?, persistent_token(&progress_file)?)
            } else {
                (None, None)
            };
            Ok((progress_cleanup, part_token, progress_token))
        })();
        let (progress_cleanup, part_token, progress_token) = match setup {
            Ok(v) => v,
            Err(error) => {
                let _ = dir.remove_owned(name(&progress_path)?, &progress_file);
                let _ = dir.remove_owned(name(&temp_path)?, &part);
                let _ = dir.remove_owned(name(&meta_path)?, &meta);
                return Err(error);
            }
        };
        let prefix = Sha256::new();
        let record = TransferRecord {
            format_version: FORMAT_VERSION,
            directory,
            relative_path: offer.relative_path,
            target_path,
            temp_path,
            meta_path,
            expected_size: offer.expected_size,
            expected_sha256: offer.expected_sha256,
            expected_existing_sha256: preview.existing_sha256.clone(),
            confirmed_offset: 0,
            prefix_sha256: hex::encode(prefix.clone().finalize()),
            part_token,
            progress_path: Some(progress_path.clone()),
            progress_token,
            state: TransferState::Offered,
        };
        let raw = serde_json::to_vec(&record).map_err(|_| internal())?;
        let progress = match ProgressSlots::initialize(progress_file, Sha256::digest(&raw).into()) {
            Ok(p) => p,
            Err(error) => {
                let _ = dir.remove_owned(name(&progress_path)?, &progress_cleanup);
                let _ = dir.remove_owned(name(&record.temp_path)?, &part);
                let _ = dir.remove_owned(name(&record.meta_path)?, &meta);
                return Err(error);
            }
        };
        if let Err(error) = part
            .sync_all()
            .map_err(|_| internal())
            .and_then(|()| write_record(&mut meta, &record))
            .and_then(|()| dir.sync())
        {
            let _ = dir.remove_owned(name(&record.temp_path)?, &part);
            let _ = dir.remove_owned(name(&record.meta_path)?, &meta);
            let _ = dir.remove_owned(name(&progress_path)?, &progress_cleanup);
            return Err(error);
        }
        guard.insert(
            offer.transfer_id,
            Arc::new(Mutex::new(ActiveTransfer {
                record,
                part,
                meta,
                progress: Some(progress),
                prefix,
                poisoned: false,
            })),
        );
        Ok(preview)
    }
    pub fn write_chunk(&self, id: RequestId, offset: u64, data: &[u8]) -> Result<u64, DomainError> {
        self.write_chunk_measured(id, offset, data)
            .map(|(confirmed, _)| confirmed)
    }
    pub fn write_chunk_measured(
        &self,
        id: RequestId,
        offset: u64,
        data: &[u8],
    ) -> Result<(u64, DurableChunkTiming), DomainError> {
        if data.len() > 256 * 1024 {
            return Err(DomainError::invalid_argument("invalid transfer chunk size"));
        }
        self.write_chunk_checked(id, offset, data, || Ok(()))
    }

    /// Checks the grant under the transfer lock before writing and again before
    /// checkpointing. A revoked post-sync suffix is never a durable receipt.
    pub fn write_chunk_checked(
        &self,
        id: RequestId,
        offset: u64,
        data: &[u8],
        authorize: impl Fn() -> Result<(), DomainError>,
    ) -> Result<(u64, DurableChunkTiming), DomainError> {
        self.write_chunk_with(id, offset, data, authorize, |file, offset, data| {
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(data)?;
            file.sync_data()
        })
    }
    fn write_chunk_with(
        &self,
        id: RequestId,
        offset: u64,
        data: &[u8],
        authorize: impl Fn() -> Result<(), DomainError>,
        write_data: impl FnOnce(&mut File, u64, &[u8]) -> std::io::Result<()>,
    ) -> Result<(u64, DurableChunkTiming), DomainError> {
        let start = std::time::Instant::now();
        authorize()?;
        if self.recovery_incomplete {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer recovery incomplete; inspect staging",
            ));
        }
        if data.is_empty() || data.len() > 16 * 44 * 1024 {
            return Err(DomainError::invalid_argument("invalid transfer chunk size"));
        }
        let entry = self.get_entry(id)?;
        let mut tx = entry.lock().map_err(|_| internal())?;
        let dir = self.validated_dir(&tx.record)?;
        tx.verify(&dir)?;
        if !active(tx.record.state) || offset != tx.record.confirmed_offset {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "transfer state or chunk offset conflict",
            ));
        }
        let next_offset = offset.checked_add(data.len() as u64).ok_or_else(|| {
            DomainError::new(ErrorCode::MessageTooLarge, "transfer chunk size overflow")
        })?;
        if next_offset > tx.record.expected_size {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "transfer chunk exceeds expected size",
            ));
        }
        let size = tx.part.metadata().map_err(|_| internal())?.len();
        if size < offset || size > tx.record.expected_size {
            return Err(unsafe_artifact());
        }
        let validation_us = elapsed_us(start);
        let data_started = std::time::Instant::now();
        authorize()?;
        // Discard an unacknowledged suffix left after a crash, never the confirmed prefix.
        if size > offset {
            tx.part.set_len(offset).map_err(|_| internal())?;
        }
        if write_data(&mut tx.part, offset, data).is_err() {
            tx.poisoned = true;
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "chunk write durability unconfirmed",
            ));
        }
        let data_write_sync_us = elapsed_us(data_started);
        let hash_started = std::time::Instant::now();
        let mut prefix = tx.prefix.clone();
        prefix.update(data);
        let mut next = tx.record.clone();
        next.confirmed_offset = next_offset;
        next.state = TransferState::InProgress;
        next.prefix_sha256 = hex::encode(prefix.clone().finalize());
        let prefix_hash_us = elapsed_us(hash_started);
        let checkpoint_started = std::time::Instant::now();
        authorize()?;
        tx.persist(&dir, next, prefix)?;
        Ok((
            next_offset,
            DurableChunkTiming {
                validation_us,
                data_write_sync_us,
                prefix_hash_us,
                checkpoint_sync_us: elapsed_us(checkpoint_started),
            },
        ))
    }
    pub fn confirmed_offset(&self, id: RequestId) -> Result<u64, DomainError> {
        if self.recovery_incomplete {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer recovery incomplete; inspect staging",
            ));
        }
        let entry = self.get_entry(id)?;
        let tx = entry.lock().map_err(|_| internal())?;
        let dir = self.validated_dir(&tx.record)?;
        tx.verify(&dir)?;
        if !active(tx.record.state) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "transfer is not active",
            ));
        }
        Ok(tx.record.confirmed_offset)
    }
    /// Re-read the exact confirmed prefix and current destination before a
    /// local resume decision. This is integrity evidence, not an authorization.
    pub fn verified_checkpoint(&self, id: RequestId) -> Result<TransferCheckpoint, DomainError> {
        self.verified_resume_snapshot(id)
            .map(|(checkpoint, _)| checkpoint)
    }

    /// The preview and checkpoint describe the same opened destination. Do
    /// not hash it a second time or report a preview from a different instant.
    pub fn is_directory_transfer(&self, id: RequestId) -> Result<bool, DomainError> {
        let entry = self.get_entry(id)?;
        let tx = entry.lock().map_err(|_| internal())?;
        Ok(tx.record.directory)
    }
    pub fn directory_summary(
        &self,
        id: RequestId,
    ) -> Result<crate::directory_bundle::DirectorySummary, DomainError> {
        let entry = self.get_entry(id)?;
        let mut tx = entry.lock().map_err(|_| internal())?;
        let dir = self.validated_dir(&tx.record)?;
        tx.verify(&dir)?;
        if !tx.record.directory || tx.record.confirmed_offset != tx.record.expected_size {
            return Err(unsafe_artifact());
        }
        crate::directory_bundle::inspect(
            &mut tx.part,
            crate::directory_bundle::DirectoryLimits::default(),
        )
    }
    pub fn verified_resume_snapshot(
        &self,
        id: RequestId,
    ) -> Result<(TransferCheckpoint, OverwritePreview), DomainError> {
        if self.recovery_incomplete {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer recovery incomplete; inspect staging",
            ));
        }
        let entry = self.get_entry(id)?;
        let mut tx = entry.lock().map_err(|_| internal())?;
        let dir = self.validated_dir(&tx.record)?;
        tx.verify(&dir)?;
        if !active(tx.record.state) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "transfer is not active",
            ));
        }
        let offset = tx.record.confirmed_offset;
        let len = tx.part.metadata().map_err(|_| internal())?.len();
        if len < offset || len > tx.record.expected_size {
            return Err(unsafe_artifact());
        }
        let actual_prefix = hex::encode(read_prefix(&mut tx.part, offset)?.finalize());
        if actual_prefix != tx.record.prefix_sha256 {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "confirmed prefix changed",
            ));
        }
        let current = if tx.record.directory {
            dir.directory_entry_absent(name(&tx.record.target_path)?)?;
            None
        } else {
            dir.open_existing(name(&tx.record.target_path)?, false)?
                .map(sha256_reader)
                .transpose()?
        };
        if current.as_ref().map(|entry| &entry.1) != tx.record.expected_existing_sha256.as_ref() {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "destination changed after approval",
            ));
        }
        let preview = OverwritePreview {
            relative_path: tx.record.relative_path.clone(),
            target_exists: current.is_some(),
            existing_size: current.as_ref().map(|entry| entry.0),
            existing_sha256: current.map(|entry| entry.1),
            incoming_size: tx.record.expected_size,
            incoming_sha256: tx.record.expected_sha256.clone(),
        };
        Ok((
            TransferCheckpoint {
                transfer_id: id,
                relative_path: tx.record.relative_path.clone(),
                expected_size: tx.record.expected_size,
                expected_sha256: tx.record.expected_sha256.clone(),
                existing_sha256: tx.record.expected_existing_sha256.clone(),
                confirmed_offset: offset,
                prefix_sha256: actual_prefix,
            },
            preview,
        ))
    }

    /// Owner cleanup uses private immutable grant metadata. It does not need
    /// the original destination to remain unchanged, but still verifies the
    /// exact staging handles and never deletes an unowned replacement.
    pub fn abort_bound(
        &self,
        offer: &TransferOffer,
        existing_sha256: Option<&str>,
    ) -> Result<(), DomainError> {
        let entry = self.get_entry(offer.transfer_id)?;
        let mut tx = entry.lock().map_err(|_| internal())?;
        if tx.record.relative_path != offer.relative_path
            || tx.record.expected_size != offer.expected_size
            || tx.record.expected_sha256 != offer.expected_sha256
            || tx.record.expected_existing_sha256.as_deref() != existing_sha256
        {
            return Err(unsafe_artifact());
        }
        let dir = self.validated_dir(&tx.record)?;
        tx.verify(&dir)?;
        tx.cleanup(&dir)?;
        tx.record.state = TransferState::Aborted;
        drop(tx);
        self.remove_entry(offer.transfer_id, &entry)
    }

    pub fn commit(&self, id: RequestId) -> Result<String, DomainError> {
        self.commit_checked(id, || Ok(()))
    }
    /// Supply a non-interactive, repeatable check of the current grant. For
    /// overwrite it runs before capturing the local file and again after hashing
    /// that captured file, immediately before publishing the incoming version.
    pub fn commit_checked(
        &self,
        id: RequestId,
        still_authorized: impl FnMut() -> Result<(), DomainError>,
    ) -> Result<String, DomainError> {
        self.commit_pinned(id, None, still_authorized)
    }
    /// Local delta import also binds an already-open, explicitly reviewed old object.
    pub(crate) fn commit_pinned(
        &self,
        id: RequestId,
        reviewed: Option<&File>,
        mut still_authorized: impl FnMut() -> Result<(), DomainError>,
    ) -> Result<String, DomainError> {
        if self.recovery_incomplete {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "transfer recovery incomplete; inspect staging",
            ));
        }
        let entry = self.get_entry(id)?;
        let mut tx = entry.lock().map_err(|_| internal())?;
        let dir = self.validated_dir(&tx.record)?;
        tx.verify(&dir)?;
        if !active(tx.record.state) {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "transfer cannot be committed in current state",
            ));
        }
        tx.part.seek(SeekFrom::Start(0)).map_err(|_| internal())?;
        let (size, sha) = sha256_reader(&mut tx.part)?;
        if tx.record.confirmed_offset != tx.record.expected_size
            || size != tx.record.expected_size
            || sha != tx.record.expected_sha256
        {
            tx.cleanup(&dir)?;
            tx.record.state = TransferState::Aborted;
            drop(tx);
            self.remove_entry(id, &entry)?;
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "integrity mismatch; original target untouched",
            ));
        }
        if tx.record.directory {
            if !self.scope.allows_directory_tree_transfers() {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "directory transfer is unavailable in extension-restricted scope",
                ));
            }
            if reviewed.is_some() {
                return Err(unsafe_artifact());
            }
            let path = tx.record.target_path.clone();
            let expected_parent = dir.directory_identity()?;
            let publish = crate::directory_bundle::publish_bound(
                &mut tx.part,
                &path,
                crate::directory_bundle::DirectoryLimits::default(),
                Some(expected_parent),
                || {
                    still_authorized()?;
                    if self.parent(&path)?.directory_identity()? != expected_parent {
                        return Err(unsafe_artifact());
                    }
                    Ok(())
                },
            );
            if let Err(error) = publish {
                if error.code() == ErrorCode::StateUnknown {
                    tx.poisoned = true;
                } else {
                    tx.cleanup(&dir).map_err(|_| {
                        DomainError::new(
                            ErrorCode::StateUnknown,
                            "directory refused; staging cleanup unconfirmed",
                        )
                    })?;
                    tx.record.state = TransferState::Aborted;
                    drop(tx);
                    self.remove_entry(id, &entry)?;
                }
                return Err(error);
            }
            tx.record.state = TransferState::Committed;
            if tx.cleanup(&dir).is_err() {
                tx.poisoned = true;
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "directory published but final cleanup receipt unavailable",
                ));
            }
            drop(tx);
            self.remove_entry(id, &entry)?;
            return Ok(sha);
        }
        let target = name(&tx.record.target_path)?.to_owned();
        let existing = dir.open_existing(&target, false)?;
        if let Some(approved) = reviewed {
            let same = existing
                .as_ref()
                .map(|file| crate::transfer_fs::same_file(approved, file))
                .transpose()?;
            if same != Some(true) {
                tx.cleanup(&dir)?;
                tx.record.state = TransferState::Aborted;
                drop(tx);
                self.remove_entry(id, &entry)?;
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "approved destination identity changed",
                ));
            }
        }
        if existing.is_some() != tx.record.expected_existing_sha256.is_some() {
            tx.cleanup(&dir)?;
            tx.record.state = TransferState::Aborted;
            drop(tx);
            self.remove_entry(id, &entry)?;
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "destination changed after preview; original preserved",
            ));
        }
        tx.verify(&dir)?;
        if let Err(error) = still_authorized() {
            tx.cleanup(&dir).map_err(|_| {
                DomainError::new(
                    ErrorCode::StateUnknown,
                    "authorization expired; staging cleanup unconfirmed",
                )
            })?;
            tx.record.state = TransferState::Aborted;
            drop(tx);
            self.remove_entry(id, &entry)?;
            return Err(error);
        }
        let result = if let (Some(original), Some(expected)) =
            (existing, tx.record.expected_existing_sha256.as_deref())
        {
            protected_install::ProtectedInstall {
                dir: &dir,
                target: &target,
                part_name: name(&tx.record.temp_path)?,
                part: &tx.part,
                id,
                usage: &self.recovery_usage,
                limit: self.max_temp_bytes,
            }
            .replace(&original, expected, &mut still_authorized)
        } else {
            dir.commit_new(name(&tx.record.temp_path)?, &target, &tx.part)
        };
        if let Err(error) = result {
            if error.code() == ErrorCode::StateUnknown {
                tx.poisoned = true;
            } else {
                tx.cleanup(&dir).map_err(|_| {
                    DomainError::new(
                        ErrorCode::StateUnknown,
                        "install refused; staging cleanup unconfirmed",
                    )
                })?;
                tx.record.state = TransferState::Aborted;
                drop(tx);
                self.remove_entry(id, &entry)?;
            }
            return Err(error);
        }
        tx.record.state = TransferState::Committed;
        // Verify the installed file itself, not only the pre-rename staging
        // handle. Any uncertainty after installation is never reported as rollback or success.
        let installed = dir
            .open_existing(&target, false)
            .and_then(|file| file.ok_or_else(unsafe_artifact))
            .and_then(sha256_reader);
        if !matches!(installed,Ok((size,ref installed_sha)) if size==tx.record.expected_size && installed_sha==&sha)
        {
            tx.poisoned = true;
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "destination installed; final readback not confirmed",
            ));
        }
        if tx.cleanup_metadata(&dir).and_then(|()| dir.sync()).is_err() {
            tx.poisoned = true;
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "destination installed but final durable receipt unavailable",
            ));
        }
        drop(tx);
        self.remove_entry(id, &entry)?;
        Ok(sha)
    }
    pub fn abort(&self, id: RequestId) -> Result<(), DomainError> {
        let entry = { self.lock_map()?.get(&id).cloned() };
        if let Some(entry) = entry {
            let mut tx = entry.lock().map_err(|_| internal())?;
            if active(tx.record.state) {
                let dir = self.validated_dir(&tx.record)?;
                tx.cleanup(&dir)?;
                tx.record.state = TransferState::Aborted;
            }
            drop(tx);
            self.remove_entry(id, &entry)?;
        }
        Ok(())
    }
    fn remove_entry(
        &self,
        id: RequestId,
        entry: &Arc<Mutex<ActiveTransfer>>,
    ) -> Result<(), DomainError> {
        let mut guard = self.lock_map()?;
        if guard
            .get(&id)
            .is_some_and(|current| Arc::ptr_eq(current, entry))
        {
            guard.remove(&id);
        }
        Ok(())
    }
    fn get_entry(&self, id: RequestId) -> Result<Arc<Mutex<ActiveTransfer>>, DomainError> {
        self.lock_map()?
            .get(&id)
            .cloned()
            .ok_or_else(|| DomainError::invalid_argument("unknown transfer_id"))
    }
    fn lock_map(&self) -> Result<std::sync::MutexGuard<'_, TransferMap>, DomainError> {
        self.transfers.lock().map_err(|_| internal())
    }
}
fn active(state: TransferState) -> bool {
    matches!(state, TransferState::Offered | TransferState::InProgress)
}
fn valid_sha(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn name(path: &Path) -> Result<&OsStr, DomainError> {
    path.file_name().ok_or_else(unsafe_artifact)
}
fn internal() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "transfer operation failed")
}
fn write_record(file: &mut File, record: &TransferRecord) -> Result<(), DomainError> {
    let raw = serde_json::to_vec(record).map_err(|_| internal())?;
    if raw.len() as u64 > MAX_RECORD_BYTES {
        return Err(DomainError::new(
            ErrorCode::MessageTooLarge,
            "transfer metadata exceeds bound",
        ));
    }
    file.write_all(&raw)
        .and_then(|()| file.sync_all())
        .map_err(|_| internal())
}
fn read_prefix(file: &mut File, len: u64) -> Result<Sha256, DomainError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|_| unsafe_artifact())?;
    let mut prefix = Sha256::new();
    let mut remaining = len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n])
            .map_err(|_| unsafe_artifact())?;
        prefix.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(prefix)
}

#[cfg(all(test, any(unix, windows)))]
mod disk_fault_tests {
    use super::*;

    #[test]
    fn partial_enospc_window_never_advances_durable_checkpoint(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let mgr = TransferManager::new(scope.clone(), 1024 * 1024);
        let id = RequestId::new();
        let bytes = b"durable-prefix / retransmit entire unconfirmed window";
        let mid = 15;
        let sha = hex::encode(Sha256::digest(bytes));
        mgr.offer(TransferOffer {
            transfer_id: id,
            relative_path: "out.bin".into(),
            expected_size: bytes.len() as u64,
            expected_sha256: sha.clone(),
        })?;
        let off = mgr.write_chunk(id, 0, &bytes[..mid])?;
        let error = mgr
            .write_chunk_with(
                id,
                off,
                &bytes[mid..],
                || Ok(()),
                |file, start, part| {
                    file.seek(SeekFrom::Start(start))?;
                    file.write_all(&part[..3])?;
                    Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
                },
            )
            .err()
            .ok_or("failed data window unexpectedly received an ACK")?;
        assert_eq!(error.code(), ErrorCode::StateUnknown);
        assert!(mgr.confirmed_offset(id).is_err());
        drop(mgr);
        let recovered = TransferManager::new(scope.clone(), 1024 * 1024);
        assert_eq!(recovered.confirmed_offset(id)?, off);
        recovered.write_chunk(id, off, &bytes[mid..])?;
        assert_eq!(recovered.commit(id)?, sha);
        assert_eq!(scope.read_file("out.bin")?.0, bytes);
        Ok(())
    }
}
