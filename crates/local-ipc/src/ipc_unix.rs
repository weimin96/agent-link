//! Local Unix IPC boundary. Only dedicated, owner-private directories may host
//! the socket. Never chmod existing directories or replace nonsocket entries.
use crate::ipc::REQUEST_TIMEOUT;
use agentlink_domain::{DomainError, ErrorCode};
use nix::unistd::geteuid;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};

fn err(code: ErrorCode, message: &str) -> DomainError {
    DomainError::new(code, message)
}
fn owner_private(meta: &fs::Metadata) -> bool {
    meta.uid() == geteuid().as_raw() && meta.mode() & 0o077 == 0
}
fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}
fn verify_ancestor_chain(parent: &Path) -> Result<(), DomainError> {
    for ancestor in parent.ancestors() {
        let meta = fs::symlink_metadata(ancestor).map_err(|_| {
            err(
                ErrorCode::PermissionDenied,
                "cannot verify IPC ancestor ownership",
            )
        })?;
        if !meta.is_dir()
            || (meta.uid() != 0 && meta.uid() != geteuid().as_raw())
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(err(
                ErrorCode::PermissionDenied,
                "IPC directory has an untrusted writable ancestor",
            ));
        }
    }
    Ok(())
}
fn prepare_path(path: &Path, create: bool) -> Result<PathBuf, DomainError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            err(
                ErrorCode::InvalidArgument,
                "IPC socket needs a dedicated private parent directory",
            )
        })?;
    let name = path
        .file_name()
        .ok_or_else(|| err(ErrorCode::InvalidArgument, "invalid IPC socket name"))?;
    match fs::symlink_metadata(parent) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            if let Err(e) = builder.create(parent) {
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(err(
                        ErrorCode::InternalError,
                        "cannot create dedicated IPC directory",
                    ));
                }
            }
        }
        Err(_) => {
            return Err(err(
                ErrorCode::NetworkFailure,
                "IPC directory not available",
            ))
        }
    }
    let meta = fs::symlink_metadata(parent)
        .map_err(|_| err(ErrorCode::InternalError, "cannot inspect IPC directory"))?;
    if !meta.is_dir() || !owner_private(&meta) || meta.mode() & 0o700 != 0o700 {
        return Err(err(ErrorCode::PermissionDenied,"IPC requires an existing owner-private directory (mode 0700); no existing permissions changed"));
    }
    let canonical = parent
        .canonicalize()
        .map_err(|_| err(ErrorCode::InternalError, "cannot resolve IPC directory"))?;
    let resolved = fs::symlink_metadata(&canonical).map_err(|_| {
        err(
            ErrorCode::InternalError,
            "cannot inspect canonical IPC directory",
        )
    })?;
    if !same_inode(&meta, &resolved) || !owner_private(&resolved) {
        return Err(err(
            ErrorCode::PermissionDenied,
            "IPC directory identity changed",
        ));
    }
    verify_ancestor_chain(&canonical)?;
    Ok(canonical.join(name))
}

/// Prepare the dedicated owner-private endpoint parent for local metadata.
pub fn prepare_metadata_parent(endpoint: &Path) -> Result<PathBuf, DomainError> {
    prepare_path(endpoint, true)?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            err(
                ErrorCode::PermissionDenied,
                "IPC metadata directory unavailable",
            )
        })
}

fn check_socket(path: &Path) -> Result<Option<fs::Metadata>, DomainError> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if meta.file_type().is_socket()
                && meta.uid() == geteuid().as_raw()
                && meta.nlink() == 1 =>
        {
            Ok(Some(meta))
        }
        Ok(_) => Err(err(
            ErrorCode::PermissionDenied,
            "IPC path is not a single-link socket owned by this user",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(err(
            ErrorCode::InternalError,
            "cannot inspect IPC socket path",
        )),
    }
}
fn unlink_same_socket(path: &Path, expected: &fs::Metadata) -> Result<(), DomainError> {
    match check_socket(path)? {
        Some(current) if same_inode(&current, expected) => fs::remove_file(path).map_err(|_| {
            err(
                ErrorCode::InternalError,
                "cannot remove stale owned IPC socket",
            )
        }),
        Some(_) => Err(err(
            ErrorCode::RequestConflict,
            "IPC socket identity changed; refusing removal",
        )),
        None => Ok(()),
    }
}

// Keep the lock inode persistent. Unlinking a locked file creates a split-lock
// race, so only the authenticated socket inode is removed at shutdown.
fn acquire_lock(path: &Path) -> Result<File, DomainError> {
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC | nix::libc::O_NONBLOCK)
        .open(&lock_path)
        .map_err(|_| {
            err(
                ErrorCode::PermissionDenied,
                "cannot safely open IPC ownership lock",
            )
        })?;
    let meta = lock
        .metadata()
        .map_err(|_| err(ErrorCode::InternalError, "cannot check IPC lock metadata"))?;
    if !meta.is_file() || !owner_private(&meta) || meta.nlink() != 1 {
        return Err(err(
            ErrorCode::PermissionDenied,
            "IPC lock is not an owner-private regular file",
        ));
    }
    lock.try_lock().map_err(|_| {
        err(
            ErrorCode::RequestConflict,
            "another daemon owns this IPC socket",
        )
    })?;
    let current = fs::symlink_metadata(&lock_path)
        .map_err(|_| err(ErrorCode::RequestConflict, "IPC lock path changed"))?;
    if !same_inode(&current, &meta) {
        return Err(err(ErrorCode::RequestConflict, "IPC lock inode changed"));
    }
    Ok(lock)
}

/// During the default-path migration, never create a second default daemon if
/// an older listener is still live. Do not modify the legacy path.
pub async fn refuse_live_legacy(path: &Path) -> Result<(), DomainError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() && meta.uid()==geteuid().as_raw()=>{
            match tokio::time::timeout(Duration::from_secs(2), UnixStream::connect(path)).await {
                Ok(Err(e)) if e.kind()==io::ErrorKind::ConnectionRefused || e.kind()==io::ErrorKind::NotFound => Ok(()),
                _=>Err(err(ErrorCode::RequestConflict,"legacy default daemon may be active; stop it before starting the new private default socket")),
            }
        }
        Ok(_)=>Ok(()),
        Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(()),
        Err(_)=>Err(err(ErrorCode::PermissionDenied,"cannot inspect legacy default IPC path")),
    }
}

pub struct SocketOwner {
    pub listener: UnixListener,
    path: PathBuf,
    meta: fs::Metadata,
    _lock: File,
}
impl SocketOwner {
    pub async fn bind(path: &Path) -> Result<Self, DomainError> {
        let path = prepare_path(path, true)?;
        let lock = acquire_lock(&path)?;
        if let Some(stale) = check_socket(&path)? {
            // The ownership lock prevents cooperating new daemons racing.
            // A pre-upgrade daemon may not own it: probe before stale removal.
            match tokio::time::timeout(Duration::from_secs(2), UnixStream::connect(&path)).await {
                Ok(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    unlink_same_socket(&path, &stale)?
                }
                _ => {
                    return Err(err(
                        ErrorCode::RequestConflict,
                        "IPC socket may have a live owner; refusing replacement",
                    ))
                }
            }
        }
        let listener = UnixListener::bind(&path).map_err(|_| {
            err(
                ErrorCode::InternalError,
                "failed to bind private IPC socket",
            )
        })?;
        let meta = check_socket(&path)?
            .ok_or_else(|| err(ErrorCode::InternalError, "new IPC socket missing"))?;
        let owner = Self {
            listener,
            path,
            meta,
            _lock: lock,
        };
        fs::set_permissions(&owner.path, fs::Permissions::from_mode(0o600)).map_err(|_| {
            err(
                ErrorCode::PermissionDenied,
                "failed to restrict socket permissions",
            )
        })?;
        Ok(owner)
    }
}
impl Drop for SocketOwner {
    fn drop(&mut self) {
        let _ = unlink_same_socket(&self.path, &self.meta);
    }
}

pub fn verify_peer(stream: &UnixStream) -> Result<(), DomainError> {
    let peer = stream.peer_cred().map_err(|_| {
        err(
            ErrorCode::Unauthenticated,
            "cannot verify OS peer credentials",
        )
    })?;
    if peer.uid() != geteuid().as_raw() {
        return Err(err(
            ErrorCode::PermissionDenied,
            "IPC peer is not the same OS user",
        ));
    }
    Ok(())
}
pub async fn connect(path: &Path) -> Result<UnixStream, DomainError> {
    let path = prepare_path(path, false)?;
    let meta = check_socket(&path)?.ok_or_else(|| {
        err(
            ErrorCode::NetworkFailure,
            "local daemon socket not present; start agentlink daemon --background",
        )
    })?;
    if !owner_private(&meta) {
        return Err(err(
            ErrorCode::PermissionDenied,
            "daemon socket is not owner-private",
        ));
    }
    let stream = tokio::time::timeout(REQUEST_TIMEOUT, UnixStream::connect(&path))
        .await
        .map_err(|_| err(ErrorCode::Timeout, "IPC connect timed out"))?
        .map_err(|_| {
            err(
                ErrorCode::NetworkFailure,
                "local session daemon not running; start agentlink daemon --background",
            )
        })?;
    verify_peer(&stream)?;
    Ok(stream)
}
