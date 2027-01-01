//! 受限目录作用域（C01）：逐段校验相对路径、拦截符号链接逃逸、Windows 保留名、ADS 与敏感文件。

use crate::sensitive_path::{ensure_shareable_path, is_sensitive_name};
use agentlink_domain::{DomainError, ErrorCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub relative_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct FileScope {
    pub root_id: String,
    canonical_root: PathBuf,
    allowed_extensions: Option<BTreeSet<String>>,
}

impl FileScope {
    pub fn new(
        root_id: impl Into<String>,
        root_dir: &Path,
        allowed_extensions: Option<BTreeSet<String>>,
    ) -> Result<Self, DomainError> {
        let canonical_root = fs::canonicalize(root_dir).map_err(|_| {
            DomainError::invalid_argument("authorized root directory does not exist")
        })?;
        // Selecting a new root must not turn a protected subtree into an ordinary scope.
        ensure_shareable_path(root_dir)?;
        ensure_shareable_path(&canonical_root)?;
        if !canonical_root.is_dir() {
            return Err(DomainError::invalid_argument(
                "authorized root path is not a directory",
            ));
        }
        Ok(Self {
            root_id: root_id.into(),
            canonical_root,
            allowed_extensions,
        })
    }

    #[must_use]
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    /// Local-only key for *this directory*, including its current OS object identity.
    /// Never send this path-derived value over the protocol.
    pub fn local_baseline_scope_key(&self) -> Result<String, DomainError> {
        let root = crate::transfer_fs::RootDir::open(&self.canonical_root)?;
        let (dev, ino, created) = root.stable_directory_id()?;
        let bytes = serde_json::to_vec(&(
            dev,
            ino,
            created,
            &self.root_id,
            &self.allowed_extensions,
            self.canonical_root.as_os_str().as_encoded_bytes(),
        ))
        .map_err(|_| DomainError::new(ErrorCode::StateUnknown, "cannot identify project scope"))?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    /// Whole-tree snapshots must not bypass a per-extension scope. Keep
    /// directory streams unavailable for a restricted extension policy.
    #[must_use]
    pub fn allows_directory_tree_transfers(&self) -> bool {
        self.allowed_extensions.is_none()
    }

    /// Whether the selected filesystem supplies the platform's verified local
    /// file identity, independently of any staged-transfer recovery state.
    #[must_use]
    pub fn supports_durable_file_identity(&self) -> bool {
        crate::transfer_fs::RootDir::open(&self.canonical_root)
            .is_ok_and(|root| root.durable_resume())
    }

    /// 严格校验相对路径并解析为位于授权根目录内部的规范路径。
    /// `must_exist = true` 用于只读访问；`must_exist = false` 用于写入目标校验。
    pub fn resolve_safe(&self, rel_path: &str, must_exist: bool) -> Result<PathBuf, DomainError> {
        validate_raw_relative_path(rel_path)?;

        let mut current = self.canonical_root.clone();
        let rel = Path::new(rel_path);
        let components: Vec<Component<'_>> = rel.components().collect();

        for (idx, comp) in components.iter().enumerate() {
            let is_last = idx + 1 == components.len();
            match comp {
                Component::CurDir => continue,
                Component::Normal(seg) => {
                    let seg_str = seg.to_str().ok_or_else(|| {
                        DomainError::invalid_argument("non-UTF8 path segment rejected")
                    })?;
                    validate_segment(seg_str)?;
                    if is_sensitive_name(seg_str) {
                        return Err(DomainError::new(
                            ErrorCode::PermissionDenied,
                            "access to sensitive file is denied by default policy",
                        ));
                    }
                    let next = current.join(seg);
                    ensure_shareable_path(&next)?;
                    match fs::symlink_metadata(&next) {
                        Ok(meta) => {
                            if unsafe_scope_entry(&meta) {
                                return Err(DomainError::new(
                                    ErrorCode::PermissionDenied,
                                    "symlinks are rejected inside authorized file scope",
                                ));
                            }
                            let canon = fs::canonicalize(&next).map_err(|_| {
                                DomainError::new(
                                    ErrorCode::PermissionDenied,
                                    "failed to verify path boundary",
                                )
                            })?;
                            if !canon.starts_with(&self.canonical_root) {
                                return Err(DomainError::new(
                                    ErrorCode::PermissionDenied,
                                    "path escapes authorized root directory",
                                ));
                            }
                            current = canon;
                        }
                        Err(e)
                            if !must_exist
                                && is_last
                                && e.kind() == std::io::ErrorKind::NotFound =>
                        {
                            // 写入新文件时，父目录必须已存在且在根内
                            current = next;
                        }
                        Err(_) => {
                            return Err(DomainError::invalid_argument(
                                "target path does not exist",
                            ));
                        }
                    }
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "path traversal or absolute path is forbidden",
                    ));
                }
            }
        }

        if let Some(allowed) = &self.allowed_extensions {
            if current.is_file() || (!must_exist && current != self.canonical_root) {
                let ext = current
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                if !allowed.contains(&ext) {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "file extension is not allowed in this scope",
                    ));
                }
            }
        }

        Ok(current)
    }

    /// Bounded traversal for remotely requested project exploration. Names from linked,
    /// special, policy-denied and multiply-linked entries never become observations.
    pub fn explore_dir(
        &self,
        relative: &str,
        remaining: &mut usize,
    ) -> Result<(Vec<FileEntry>, bool), DomainError> {
        let dir_path = if relative.is_empty() {
            self.canonical_root.clone()
        } else {
            self.resolve_safe(relative, true)?
        };
        let anchored = crate::transfer_fs::RootDir::open(&self.canonical_root)?;
        let directory = anchored.parent(&dir_path.join("scope-entry"))?;
        let (names, truncated) = directory.names(remaining)?;
        let mut entries = Vec::new();
        for name in names {
            let path = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            if path.len() > 512 || path.chars().any(char::is_control) {
                continue;
            }
            let Ok(resolved) = self.resolve_safe(&path, true) else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&resolved) else {
                continue;
            };
            if unsafe_scope_entry(&meta) || !(meta.is_file() || meta.is_dir()) {
                continue;
            }
            entries.push(FileEntry {
                relative_path: path,
                is_dir: meta.is_dir(),
                size_bytes: meta.len(),
            });
        }
        entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok((entries, truncated))
    }

    /// Build one bounded, sorted snapshot. Filtering hidden/unauthorized names
    /// is normal policy, not evidence that an unreadable entry exists.
    pub fn list_snapshot(
        &self,
        rel_path: &str,
        check: impl Fn() -> Result<(), DomainError>,
    ) -> Result<(Vec<FileEntry>, bool), DomainError> {
        let dir = if rel_path.trim().is_empty() || rel_path == "." {
            self.canonical_root.clone()
        } else {
            self.resolve_safe(rel_path, true)?
        };
        if !dir.is_dir() {
            return Err(DomainError::invalid_argument("path is not a directory"));
        }
        let root = crate::transfer_fs::RootDir::open(&self.canonical_root)?;
        let handle = root.parent(&dir.join("scope-entry"))?;
        let entries = handle.entries()?;
        let parent = dir
            .strip_prefix(&self.canonical_root)
            .map_err(|_| DomainError::invalid_argument("invalid directory scope"))?;
        let mut out = Vec::new();
        let mut partial = false;
        let mut bytes = 0usize;
        for (i, item) in entries.enumerate() {
            check()?;
            if i >= 65_536 {
                partial = true;
                break;
            }
            let Ok(entry) = item else {
                partial = true;
                continue;
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                partial = true;
                continue;
            };
            if is_sensitive_name(name) || validate_segment(name).is_err() || name.contains(':') {
                continue;
            }
            // Both enumeration and metadata refer to the verified open parent.
            let path = parent.join(name);
            if ensure_shareable_path(&path).is_err() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                partial = true;
                continue;
            };
            #[cfg(unix)]
            {
                use cap_primitives::fs::MetadataExt;
                if meta.is_file() && meta.nlink() != 1 {
                    continue;
                }
            }
            #[cfg(windows)]
            {
                use cap_primitives::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    continue;
                }
            }
            if !(meta.is_file() || meta.is_dir()) {
                continue;
            }
            if meta.is_file()
                && self.allowed_extensions.as_ref().is_some_and(|allowed| {
                    !allowed.contains(
                        &path
                            .extension()
                            .and_then(|x| x.to_str())
                            .unwrap_or_default()
                            .to_ascii_lowercase(),
                    )
                })
            {
                continue;
            }
            let Some(relative_path) = path.to_str() else {
                partial = true;
                continue;
            };
            bytes += relative_path.len() + std::mem::size_of::<FileEntry>();
            if out.len() >= 32_768 || bytes > 4 * 1024 * 1024 {
                partial = true;
                break;
            }
            out.push(FileEntry {
                relative_path: relative_path.to_owned(),
                is_dir: meta.is_dir(),
                size_bytes: if meta.is_file() { meta.len() } else { 0 },
            });
        }
        out.sort_unstable_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok((out, partial))
    }

    /// Legacy local callers require a complete result.
    pub fn list_dir(&self, rel_path: &str) -> Result<Vec<FileEntry>, DomainError> {
        let (entries, partial) = self.list_snapshot(rel_path, || Ok(()))?;
        if partial {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "directory listing is partial",
            ));
        }
        Ok(entries)
    }

    /// Open an authorized regular file through a scoped directory handle.
    /// On Unix every parent and final component is opened without following links.
    pub fn open_read(&self, rel_path: &str) -> Result<(PathBuf, File), DomainError> {
        let target = self.resolve_safe(rel_path, true)?;
        if target == self.canonical_root {
            return Err(DomainError::invalid_argument(
                "target is not a regular file",
            ));
        }
        let root = crate::transfer_fs::RootDir::open(&self.canonical_root)?;
        let dir = root.parent(&target)?;
        let name = target
            .file_name()
            .ok_or_else(crate::transfer_fs::unsafe_artifact)?;
        let file = dir
            .open_existing(name, false)?
            .ok_or_else(crate::transfer_fs::unsafe_artifact)?;
        Ok((target, file))
    }
    /// Delete only the exact reviewed regular file, through its anchored parent.
    /// This is a local commit primitive, not an authorization decision.
    pub fn remove_verified(
        &self,
        rel_path: &str,
        expected_sha: &str,
        authorize: impl FnOnce() -> Result<(), DomainError>,
    ) -> Result<(), DomainError> {
        let target = self.resolve_safe(rel_path, true)?;
        let root = crate::transfer_fs::RootDir::open(&self.canonical_root)?;
        let dir = root.parent(&target)?;
        let name = target
            .file_name()
            .ok_or_else(crate::transfer_fs::unsafe_artifact)?;
        let file = dir
            .open_existing(name, false)?
            .ok_or_else(crate::transfer_fs::unsafe_artifact)?;
        let (_, sha) = sha256_reader(&file)?;
        if sha != expected_sha {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "reviewed deletion source changed",
            ));
        }
        authorize()?;
        dir.remove_owned(name, &file)?;
        dir.sync().map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "file removed but durable receipt unavailable",
            )
        })
    }
    /// Verify and durably sync a reviewed installed path or deletion.
    /// No path is created and no symlink is followed.
    pub fn sync_verified(
        &self,
        rel_path: &str,
        expected_sha: Option<&str>,
    ) -> Result<(), DomainError> {
        let target = self.resolve_safe(rel_path, false)?;
        let root = crate::transfer_fs::RootDir::open(&self.canonical_root)?;
        let dir = root.parent(&target)?;
        let name = target
            .file_name()
            .ok_or_else(crate::transfer_fs::unsafe_artifact)?;
        // Windows FlushFileBuffers requires a write-capable file handle.
        let current = dir.open_existing(name, cfg!(windows) && expected_sha.is_some())?;
        match (current, expected_sha) {
            (Some(file), Some(expected)) => {
                if sha256_reader(&file)?.1 != expected {
                    return Err(DomainError::new(
                        ErrorCode::StateUnknown,
                        "installed reviewed file changed before durability check",
                    ));
                }
                file.sync_all().map_err(|_| {
                    DomainError::new(
                        ErrorCode::StateUnknown,
                        "reviewed file durability unavailable",
                    )
                })?;
                dir.ensure(name, &file)?;
            }
            (None, None) => {}
            _ => {
                return Err(DomainError::new(
                    ErrorCode::StateUnknown,
                    "reviewed path existence changed before durability check",
                ))
            }
        }
        dir.sync().map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "reviewed directory durability unavailable",
            )
        })
    }
    /// 受限只读文件读取：返回字节与 SHA-256（本机小文件接口）。
    pub fn read_file(&self, rel_path: &str) -> Result<(Vec<u8>, String), DomainError> {
        let (_, mut file) = self.open_read(rel_path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed reading file"))?;
        let sha = sha256_hex(&bytes);
        Ok((bytes, sha))
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 流式计算文件大小与 SHA-256（有界缓冲，O(1) 内存，支持 1 GiB+ 大文件）。
pub fn sha256_file(path: &Path) -> Result<(u64, String), DomainError> {
    let file = File::open(path).map_err(|_| {
        DomainError::new(ErrorCode::PermissionDenied, "failed opening file for hash")
    })?;
    sha256_reader(file)
}

pub(crate) fn sha256_reader(file: impl Read) -> Result<(u64, String), DomainError> {
    let digest = crate::read_file_digests(file, u64::MAX, 0, || Ok(()))?;
    Ok((digest.bytes, digest.full_sha256))
}

fn validate_raw_relative_path(raw: &str) -> Result<(), DomainError> {
    if raw.contains('\0') {
        return Err(DomainError::invalid_argument("path contains NUL byte"));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "absolute path is forbidden",
        ));
    }
    // 拦截 Windows 盘符与备用数据流 (ADS)，如 C:\foo 或 report.txt:secret
    if raw.contains(':') {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "colon / drive prefix / alternate data stream is forbidden",
        ));
    }
    Ok(())
}

pub(crate) fn validate_segment(seg: &str) -> Result<(), DomainError> {
    if seg.is_empty()
        || seg == ".."
        || seg.ends_with(['.', ' '])
        || seg.chars().any(char::is_control)
        || seg.contains('\\')
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "invalid path segment",
        ));
    }
    let stem = seg.split('.').next().unwrap_or(seg).to_ascii_uppercase();
    if WINDOWS_RESERVED_NAMES.contains(&stem.as_str()) {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            format!("reserved device name '{seg}' is forbidden"),
        ));
    }
    Ok(())
}

fn unsafe_scope_entry(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.is_file() && meta.nlink() != 1 {
            return true;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}
