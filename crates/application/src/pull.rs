//! A single bounded pull stream owned by the authenticated host session.
use crate::REMOTE_FILE_CHUNK_BYTES;
use agentlink_domain::{DomainError, ErrorCode};
use agentlink_files::{FileDigest, FileScope};
use agentlink_protocol::{
    FilePullCheckpointBody, FilePullOpenBody, FilePullRequestBody, FilePullResponseBody,
};
#[cfg(test)]
use sha2::{Digest, Sha256};
use std::fs::Metadata;
use std::io::{Seek, SeekFrom};
use std::path::PathBuf;
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

pub(crate) fn check_root(scope: &FileScope, root_id: &str) -> Result<(), DomainError> {
    if scope.root_id != root_id {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "file root is not authorized",
        ));
    }
    Ok(())
}

fn changed() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "pull source changed or cursor is invalid",
    )
}

fn io_error() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "failed reading pull source")
}

fn check_revoked(revoke: &watch::Receiver<bool>) -> Result<(), DomainError> {
    if *revoke.borrow() || revoke.has_changed().is_err() {
        return Err(DomainError::new(
            ErrorCode::SessionRevoked,
            "local owner revoked session",
        ));
    }
    Ok(())
}

fn same_version(a: &Metadata, b: &Metadata) -> bool {
    if !a.is_file() || !b.is_file() || a.len() != b.len() || a.modified().ok() != b.modified().ok()
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev()
            && a.ino() == b.ino()
            && a.ctime() == b.ctime()
            && a.ctime_nsec() == b.ctime_nsec()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) struct PullReader {
    file: tokio::fs::File,
    path: PathBuf,
    relative_path: String,
    root_id: String,
    // Owned private spool for the verified directory snapshot. Dropped on
    // end/revoke/next stream; an exact resume repacks and verifies the prefix.
    directory_spool: Option<tempfile::TempDir>,
    directory_source: Option<PathBuf>,
    version: Metadata,
    expected_sha: String,
    stream_hash: FileDigest,
    offset: u64,
}

impl PullReader {
    async fn open(
        scope: &FileScope,
        request: &FilePullRequestBody,
        revoke: &watch::Receiver<bool>,
    ) -> Result<Self, DomainError> {
        Self::open_at_inner(
            scope,
            &FilePullOpenBody {
                root_id: request.root_id.clone(),
                path: request.path.clone(),
                checkpoint: None,
            },
            revoke,
            None,
        )
        .await
    }

    pub(crate) async fn open_at(
        scope: &FileScope,
        request: &FilePullOpenBody,
        revoke: &watch::Receiver<bool>,
    ) -> Result<Self, DomainError> {
        Self::open_at_inner(
            scope,
            request,
            revoke,
            Some(agentlink_files::DEFAULT_MAX_TEMP_BYTES),
        )
        .await
    }

    async fn open_at_inner(
        scope: &FileScope,
        request: &FilePullOpenBody,
        revoke: &watch::Receiver<bool>,
        max_size: Option<u64>,
    ) -> Result<Self, DomainError> {
        check_root(scope, &request.root_id)?;
        check_revoked(revoke)?;
        let local_scope = scope.clone();
        let path_request = request.path.clone();
        let checkpoint = request.checkpoint.clone();
        let offset = checkpoint.as_ref().map_or(0, |c| c.offset);
        let worker_revoke = revoke.clone();
        // Keep both IO and hashing off the control executor. The same open file is
        // rewound; the later send stream and the installed output still verify independently.
        let (path, source, version, expected_sha, prefix) = crate::file_io::run(move || {
            check_revoked(&worker_revoke)?;
            let (path, mut source) = local_scope.open_read(&path_request)?;
            let version = source.metadata().map_err(|_| io_error())?;
            let size = version.len();
            if max_size.is_some_and(|max| size > max) {
                return Err(DomainError::new(
                    ErrorCode::MessageTooLarge,
                    "source exceeds bounded resumable pull quota",
                ));
            }
            if offset > size || checkpoint.as_ref().is_some_and(|c| c.total_size != size) {
                return Err(changed());
            }
            let digest = agentlink_files::read_file_digests(&mut source, size, offset, || {
                check_revoked(&worker_revoke)
            })?;
            if digest.bytes != size
                || !same_version(&version, &source.metadata().map_err(|_| io_error())?)
            {
                return Err(changed());
            }
            let expected_sha = digest.full_sha256;
            let prefix = digest.prefix;
            if checkpoint.as_ref().is_some_and(|c| {
                c.sha256 != expected_sha || c.prefix_sha256 != prefix.clone().into_hex()
            }) {
                return Err(changed());
            }
            source
                .seek(SeekFrom::Start(offset))
                .map_err(|_| io_error())?;
            Ok((path, source, version, expected_sha, prefix))
        })
        .await?;
        check_revoked(revoke)?;
        let file = tokio::fs::File::from_std(source);
        Ok(Self {
            file,
            path,
            relative_path: request.path.clone(),
            root_id: request.root_id.clone(),
            directory_spool: None,
            directory_source: None,
            version,
            expected_sha,
            stream_hash: prefix,
            offset,
        })
    }

    pub(crate) async fn open_directory_at(
        scope: &FileScope,
        request: &FilePullOpenBody,
        revoke: &watch::Receiver<bool>,
    ) -> Result<Self, DomainError> {
        if request.root_id != agentlink_protocol::DIRECTORY_TRANSFER_ROOT
            || scope.root_id != "PROJECT"
            || !scope.allows_directory_tree_transfers()
        {
            return Err(changed());
        }
        check_revoked(revoke)?;
        let scope = scope.clone();
        let relative = request.path.clone();
        let prior = request.checkpoint.clone();
        let offset = prior.as_ref().map_or(0, |c| c.offset);
        let worker_revoke = revoke.clone();
        let (spool, path, source_dir, source, version, expected_sha, prefix) =
            crate::file_io::run(move || {
                let checked = || check_revoked(&worker_revoke);
                checked()?;
                let source_dir = scope.resolve_safe(&relative, true)?;
                if source_dir == scope.canonical_root() {
                    return Err(changed());
                }
                let spool = agentlink_files::private_staging::create_dir(
                    &std::env::temp_dir(),
                    ".agentlink-dir-spool-",
                )?;
                let path = spool.path().join("snapshot");
                let mut source = agentlink_files::private_staging::create_file(&path)?;
                let limits = agentlink_files::directory_bundle::DirectoryLimits {
                    bytes: agentlink_files::DEFAULT_MAX_TEMP_BYTES / 2 - 4 * 1024 * 1024,
                    ..agentlink_files::directory_bundle::DirectoryLimits::default()
                };
                let summary = agentlink_files::directory_bundle::pack(
                    &source_dir,
                    &mut source,
                    limits,
                    checked,
                )?;
                let version = source.metadata().map_err(|_| io_error())?;
                let size = version.len();
                if size != summary.archive_bytes
                    || offset > size
                    || prior.as_ref().is_some_and(|c| c.total_size != size)
                {
                    return Err(changed());
                }
                let digest =
                    agentlink_files::read_file_digests(&mut source, size, offset, checked)?;
                let expected_sha = digest.full_sha256;
                let prefix = digest.prefix;
                if digest.bytes != size
                    || !same_version(&version, &source.metadata().map_err(|_| io_error())?)
                    || prior.as_ref().is_some_and(|c| {
                        c.sha256 != expected_sha || c.prefix_sha256 != prefix.clone().into_hex()
                    })
                {
                    return Err(changed());
                }
                source
                    .seek(SeekFrom::Start(offset))
                    .map_err(|_| io_error())?;
                Ok((
                    spool,
                    path,
                    source_dir,
                    source,
                    version,
                    expected_sha,
                    prefix,
                ))
            })
            .await?;
        check_revoked(revoke)?;
        Ok(Self {
            file: tokio::fs::File::from_std(source),
            path,
            relative_path: request.path.clone(),
            root_id: request.root_id.clone(),
            directory_spool: Some(spool),
            directory_source: Some(source_dir),
            version,
            expected_sha,
            stream_hash: prefix,
            offset,
        })
    }

    pub(crate) fn checkpoint(&self) -> FilePullCheckpointBody {
        FilePullCheckpointBody {
            offset: self.offset,
            total_size: self.version.len(),
            sha256: self.expected_sha.clone(),
            prefix_sha256: self.stream_hash.clone().into_hex(),
        }
    }

    pub(crate) async fn validate_source(&self, scope: &FileScope) -> Result<(), DomainError> {
        let scope = scope.clone();
        let relative_path = self.relative_path.clone();
        let scoped = crate::file_io::run(move || scope.resolve_safe(&relative_path, true)).await?;
        if scoped != *self.directory_source.as_ref().unwrap_or(&self.path)
            || !same_version(
                &self.version,
                &tokio::fs::symlink_metadata(&self.path)
                    .await
                    .map_err(|_| io_error())?,
            )
            || !same_version(
                &self.version,
                &self.file.metadata().await.map_err(|_| io_error())?,
            )
        {
            return Err(changed());
        }
        Ok(())
    }

    pub(crate) async fn chunk(
        &mut self,
        scope: &FileScope,
        request: &FilePullRequestBody,
        revoke: &watch::Receiver<bool>,
    ) -> Result<FilePullResponseBody, DomainError> {
        if request.root_id != self.root_id {
            return Err(changed());
        }
        if self.directory_spool.is_none() {
            check_root(scope, &request.root_id)?;
        }
        check_revoked(revoke)?;
        if request.path != self.relative_path || request.offset != self.offset {
            return Err(changed());
        }
        self.validate_source(scope).await?;
        let total_size = self.version.len();
        let limit = request.limit.clamp(1, REMOTE_FILE_CHUNK_BYTES);
        let n =
            usize::try_from((total_size - self.offset).min(limit as u64)).map_err(|_| changed())?;
        let mut data = vec![0u8; n];
        self.file
            .read_exact(&mut data)
            .await
            .map_err(|_| changed())?;
        check_revoked(revoke)?;
        self.stream_hash.update(&data);
        let start = self.offset;
        self.offset += n as u64;
        let eof = self.offset == total_size;
        if eof
            && (self.stream_hash.clone().into_hex() != self.expected_sha
                || !same_version(
                    &self.version,
                    &self.file.metadata().await.map_err(|_| io_error())?,
                ))
        {
            return Err(changed());
        }
        Ok(FilePullResponseBody {
            window_remaining: None,
            path: self.relative_path.clone(),
            offset: start,
            total_size,
            sha256: if eof {
                self.expected_sha.clone()
            } else {
                String::new()
            },
            data,
            eof,
        })
    }
}

/// Offset zero starts a new stream. A nonzero cursor cannot open arbitrary
/// files or skip ranges; the retained handle is released at EOF or error.
pub(crate) async fn read_chunk(
    active: &mut Option<PullReader>,
    scope: &FileScope,
    request: &FilePullRequestBody,
    revoke: &watch::Receiver<bool>,
) -> Result<FilePullResponseBody, DomainError> {
    let result = async {
        if request.offset == 0 {
            *active = Some(PullReader::open(scope, request, revoke).await?);
        }
        let reader = active.as_mut().ok_or_else(changed)?;
        reader.chunk(scope, request, revoke).await
    }
    .await;
    if result.as_ref().is_err() || result.as_ref().is_ok_and(|body| body.eof) {
        *active = None;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn changed_source_and_wrong_cursor_are_rejected() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("中文.txt");
        std::fs::write(&path, b"abcdef")?;
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let (_tx, rx) = watch::channel(false);
        let mut active = None;
        let mut req = FilePullRequestBody {
            root_id: "PROJECT".into(),
            path: "中文.txt".into(),
            offset: 0,
            limit: 3,
            compact_file_frames: None,
            pull_window_chunks: None,
        };
        assert!(!read_chunk(&mut active, &scope, &req, &rx).await?.eof);
        req.offset = 2;
        assert!(read_chunk(&mut active, &scope, &req, &rx).await.is_err());
        req.offset = 0;
        read_chunk(&mut active, &scope, &req, &rx).await?;
        std::fs::write(&path, b"xyz123")?;
        req.offset = 3;
        assert!(read_chunk(&mut active, &scope, &req, &rx).await.is_err());
        Ok(())
    }
    #[tokio::test]
    async fn bounded_worker_resumes_large_open_and_honors_stop_before_next_chunk(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let data: Vec<u8> = (0..2_631_117).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.path().join("input.bin"), &data)?;
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let (stop, rx) = watch::channel(false);
        let offset = data.len() - 1539;
        let request = FilePullOpenBody {
            root_id: "PROJECT".into(),
            path: "input.bin".into(),
            checkpoint: Some(FilePullCheckpointBody {
                offset: offset as u64,
                total_size: data.len() as u64,
                sha256: hex::encode(Sha256::digest(&data)),
                prefix_sha256: hex::encode(Sha256::digest(&data[..offset])),
            }),
        };
        let mut reader = PullReader::open_at(&scope, &request, &rx).await?;
        let mut next = FilePullRequestBody {
            root_id: "PROJECT".into(),
            path: "input.bin".into(),
            offset: offset as u64,
            limit: 19,
            compact_file_frames: None,
            pull_window_chunks: None,
        };
        assert_eq!(
            reader.chunk(&scope, &next, &rx).await?.data,
            data[offset..offset + 19]
        );
        next.offset += 19;
        next.limit = 2048;
        stop.send(true)?;
        assert_eq!(
            reader
                .chunk(&scope, &next, &rx)
                .await
                .err()
                .map(|e| e.code()),
            Some(ErrorCode::SessionRevoked)
        );
        // A new authorized reader must verify the same retained prefix anew.
        let (_owner, fresh) = watch::channel(false);
        let resume = FilePullOpenBody {
            checkpoint: Some(reader.checkpoint()),
            ..request
        };
        let mut reopened = PullReader::open_at(&scope, &resume, &fresh).await?;
        let tail = reopened.chunk(&scope, &next, &fresh).await?;
        assert!(tail.eof);
        assert_eq!(tail.data, data[offset + 19..]);
        assert_eq!(tail.sha256, hex::encode(Sha256::digest(&data)));
        Ok(())
    }

    #[tokio::test]
    async fn resumable_open_requires_exact_prefix_full_digest_and_size(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("input.bin"), b"abcdef")?;
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let (_tx, rx) = watch::channel(false);
        let mut open = FilePullOpenBody {
            root_id: "PROJECT".into(),
            path: "input.bin".into(),
            checkpoint: Some(FilePullCheckpointBody {
                offset: 3,
                total_size: 6,
                sha256: hex::encode(Sha256::digest(b"abcdef")),
                prefix_sha256: hex::encode(Sha256::digest(b"wrong")),
            }),
        };
        assert!(PullReader::open_at(&scope, &open, &rx).await.is_err());
        if let Some(c) = open.checkpoint.as_mut() {
            c.prefix_sha256 = hex::encode(Sha256::digest(b"abc"));
        }
        let mut reader = PullReader::open_at(&scope, &open, &rx).await?;
        assert_eq!(
            reader.checkpoint(),
            open.checkpoint.clone().ok_or("checkpoint")?
        );
        let chunk = reader
            .chunk(
                &scope,
                &FilePullRequestBody {
                    root_id: "PROJECT".into(),
                    path: "input.bin".into(),
                    offset: 3,
                    limit: 3,
                    compact_file_frames: None,
                    pull_window_chunks: None,
                },
                &rx,
            )
            .await?;
        assert!(chunk.eof);
        assert_eq!(chunk.data, b"def");
        assert_eq!(chunk.sha256, hex::encode(Sha256::digest(b"abcdef")));
        Ok(())
    }
}
