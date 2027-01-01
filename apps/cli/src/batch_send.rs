//! Common CLI/MCP package delivery: exact bytes, ordinary target file authorization,
//! and a verified package-only receipt. This module has no remote import operation.
use devbridge_domain::{DomainError, ErrorCode, SessionId};
use devbridge_files::{batch::Batch, private_staging, FileScope};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
};

fn file_error() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "batch file operation failed")
}
pub async fn blocking<T: Send + 'static>(
    op: impl FnOnce() -> Result<T, DomainError> + Send + 'static,
) -> Result<T, DomainError> {
    tokio::task::spawn_blocking(op)
        .await
        .map_err(|_| file_error())?
}

#[derive(Clone)]
pub struct BatchSource {
    scope: FileScope,
    original_scope: String,
}
impl BatchSource {
    pub fn new(path: &Path) -> Result<Self, DomainError> {
        let scope = FileScope::new("SOURCE", path, None)?;
        let original_scope = scope.local_baseline_scope_key()?;
        Ok(Self {
            scope,
            original_scope,
        })
    }

    pub async fn pack(&self, paths: Vec<String>) -> Result<Batch, DomainError> {
        let source = self.clone();
        blocking(move || {
            let check = || {
                if source.scope.local_baseline_scope_key()? != source.original_scope {
                    return Err(DomainError::new(
                        ErrorCode::RequestConflict,
                        "batch source directory changed",
                    ));
                }
                Ok(())
            };
            check()?;
            let batch = Batch::pack(&source.scope, &paths)?;
            check()?;
            Ok(batch)
        })
        .await
    }
}

pub fn output_file(batch: &Batch, output: &Path) -> Result<(), DomainError> {
    write_output(batch, output, false)
}

/// Only internal staging files use mandatory owner-private permissions.
/// An explicitly selected export destination retains its existing contract.
pub fn output_private_file(batch: &Batch, output: &Path) -> Result<(), DomainError> {
    write_output(batch, output, true)
}

fn write_output(batch: &Batch, output: &Path, private: bool) -> Result<(), DomainError> {
    if output.extension().and_then(|v| v.to_str()) != Some("dbbatch") {
        return Err(DomainError::invalid_argument("expected .dbbatch output"));
    }
    let parent = output
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let _guard = if private {
        Some(private_staging::verify_dir(parent)?)
    } else {
        None
    };
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|_| file_error())?;
    if private {
        private_staging::verify_file(file.as_file())?;
    }
    batch.write(file.as_file_mut())?;
    file.as_file().sync_all().map_err(|_| file_error())?;
    file.persist_noclobber(output).map_err(|e| {
        if e.error.kind() == io::ErrorKind::AlreadyExists {
            DomainError::new(ErrorCode::RequestConflict, "batch output already exists")
        } else {
            file_error()
        }
    })?;
    Ok(())
}

pub async fn deliver(
    socket: &Path,
    session_id: SessionId,
    batch: Batch,
    root_id: String,
    to: String,
) -> Result<Value, DomainError> {
    let prepared = blocking(move || PreparedBatch::stage(batch, to)).await?;
    prepared.send(socket, session_id, root_id).await
}

/// All local fallible preparation is complete. Holding this value pins the package
/// until the IPC request returns; constructing it never sends a remote request.
pub struct PreparedBatch {
    // The guard drops before TempDir; on Windows this releases held directory handles.
    _guard: private_staging::PrivateDirectory,
    private: tempfile::TempDir,
    to: String,
    size: u64,
    digest: String,
    manifest: String,
    member_count: usize,
}

impl PreparedBatch {
    pub fn stage(batch: Batch, to: String) -> Result<Self, DomainError> {
        if !to.ends_with(".dbbatch") {
            return Err(DomainError::invalid_argument(
                "expected .dbbatch destination",
            ));
        }
        let private = private_staging::create_dir(&std::env::temp_dir(), "devbridge-batch-")?;
        let guard = private_staging::verify_dir(private.path())?;
        let path = private.path().join("batch.dbbatch");
        output_private_file(&batch, &path)?;
        let (size, digest) = devbridge_files::sha256_file(&path)?;
        Ok(Self {
            _guard: guard,
            private,
            to,
            size,
            digest,
            manifest: batch.manifest_sha256().to_owned(),
            member_count: batch.members().len(),
        })
    }

    pub async fn send(
        self,
        socket: &Path,
        session_id: SessionId,
        root_id: String,
    ) -> Result<Value, DomainError> {
        let receipt = send_checked_file(
            socket,
            session_id,
            self.private.path().join("batch.dbbatch"),
            root_id,
            &self.to,
            self.size,
            &self.digest,
        )
        .await?;
        Ok(json!({
            "state":"package_delivered","bundle":self.to,"manifest_sha256":self.manifest,
            "member_count":self.member_count,"member_import_verified":false,"transfer":receipt
        }))
    }
}

/// Dispatch a private immutable local artifact; verify the exact ordinary FilePush receipt.
/// A successful package write grants no authority to import members at the receiver.
pub async fn send_checked_file(
    socket: &Path,
    session_id: SessionId,
    local_file: PathBuf,
    root_id: String,
    to: &str,
    size: u64,
    digest: &str,
) -> Result<Value, DomainError> {
    let receipt = devbridge_session_core::daemon::send_daemon_request(
        socket,
        &devbridge_session_core::daemon::DaemonRequest::FilePush {
            session_id,
            local_file,
            root_id,
            to: to.to_owned(),
            dry_run: false,
        },
    )
    .await?;
    if receipt["dry_run"] != false
        || receipt["relative_path"] != to
        || receipt["size_bytes"] != size
        || receipt["sha256"] != digest
    {
        return Err(DomainError::new(
            ErrorCode::StateUnknown,
            "package commit receipt does not match; inspect before retrying",
        ));
    }
    Ok(receipt)
}
