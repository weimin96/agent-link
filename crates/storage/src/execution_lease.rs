//! A cooperating execution owner holds an OS file lock for its entire task-store
//! lifetime. The lock file is intentionally never unlinked. On owner death, the
//! next owner can conservatively reconcile records without launching any process.
use devbridge_domain::{DomainError, ErrorCode};
#[cfg(windows)]
#[path = "windows_private.rs"]
mod windows_private;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

/// The database connection is dropped before this guard. Explicit unlock is
/// necessary on Unix: a concurrently forked child can transiently retain a
/// duplicate of the open file description until exec closes CLOEXEC FDs.
/// Closing only our FD would leave the flock active even after owner shutdown.
pub(crate) struct ExecutionLease(
    File,
    #[cfg(windows)]
    #[allow(dead_code)]
    windows_private::ParentGuard,
);

impl Drop for ExecutionLease {
    fn drop(&mut self) {
        // Still fall back to OS descriptor cleanup if explicit unlock fails.
        let _ = self.0.unlock();
    }
}

/// Verify actual Windows owner-private directory ACL and anchored non-reparse path.
#[cfg(windows)]
pub fn verify_private_directory(path: &Path) -> Result<(), DomainError> {
    windows_private::ParentGuard::open(path).map(|_| ())
}

/// Check Unix owner-private directory permissions and trusted ancestors.
#[cfg(unix)]
pub fn verify_private_directory(path: &Path) -> Result<(), DomainError> {
    let meta = fs::symlink_metadata(path).map_err(|_| error("private directory inaccessible"))?;
    if !safe_parent(&meta) || meta.file_type().is_symlink() || meta.mode() & 0o077 != 0 {
        return Err(error("directory is not owner-private"));
    }
    check_ancestors(path)
}

/// Prepare a dedicated, owner-private application directory. Never rewrite the
/// ACL or mode of an existing directory. New directories hold no user data until
/// the platform's normal verification succeeds.
#[cfg(any(unix, windows))]
pub fn ensure_private_directory(path: &Path) -> Result<PathBuf, DomainError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| error("private directory needs an existing parent"))?;
    let parent = parent
        .canonicalize()
        .map_err(|_| error("private directory parent unavailable"))?;
    let name = path
        .file_name()
        .ok_or_else(|| error("private directory name unavailable"))?;
    let path = parent.join(name);
    let created = match fs::symlink_metadata(&path) {
        Ok(_) => false,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                builder
            };
            #[cfg(not(unix))]
            let builder = fs::DirBuilder::new();
            match builder.create(&path) {
                Ok(()) => true,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
                Err(_) => return Err(error("cannot create dedicated private directory")),
            }
        }
        Err(_) => return Err(error("cannot inspect dedicated private directory")),
    };
    #[cfg(windows)]
    if created {
        windows_private::protect_new_directory(&path)?;
    }
    #[cfg(unix)]
    let _ = created;
    verify_private_directory(&path)?;
    Ok(path)
}

/// Verify an actual opened regular file's owner, link count and privacy.
#[cfg(unix)]
pub fn verify_private_file(file: &File) -> Result<(), DomainError> {
    let meta = file
        .metadata()
        .map_err(|_| error("private file inaccessible"))?;
    if !safe_lock(&meta) {
        return Err(error("file is not owner-private"));
    }
    Ok(())
}

#[cfg(windows)]
pub fn verify_private_file(file: &File) -> Result<(), DomainError> {
    windows_private::verify_regular(file)
}

fn error(message: &str) -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, message)
}
#[cfg(unix)]
fn safe_parent(meta: &fs::Metadata) -> bool {
    meta.is_dir() && meta.uid() == nix::unistd::geteuid().as_raw() && meta.mode() & 0o022 == 0
}
#[cfg(not(unix))]
fn safe_parent(meta: &fs::Metadata) -> bool {
    meta.is_dir()
}
#[cfg(unix)]
fn safe_database(meta: &fs::Metadata, parent: &fs::Metadata) -> bool {
    meta.is_file()
        && meta.uid() == nix::unistd::geteuid().as_raw()
        && meta.nlink() == 1
        && meta.mode() & 0o022 == 0
        && (meta.mode() & 0o077 == 0 || parent.mode() & 0o077 == 0)
}
#[cfg(not(unix))]
fn safe_database(meta: &fs::Metadata, _: &fs::Metadata) -> bool {
    meta.is_file()
}
#[cfg(unix)]
fn safe_lock(meta: &fs::Metadata) -> bool {
    meta.is_file()
        && meta.uid() == nix::unistd::geteuid().as_raw()
        && meta.nlink() == 1
        && meta.mode() & 0o077 == 0
}
#[cfg(not(unix))]
fn safe_lock(meta: &fs::Metadata) -> bool {
    meta.is_file()
}

#[cfg(unix)]
fn check_ancestors(parent: &Path) -> Result<(), DomainError> {
    let uid = nix::unistd::geteuid().as_raw();
    for ancestor in parent.ancestors() {
        let meta =
            fs::symlink_metadata(ancestor).map_err(|_| error("cannot inspect task DB ancestor"))?;
        if !meta.is_dir()
            || (meta.uid() != uid && meta.uid() != 0)
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(error("task DB has an untrusted writable ancestor"));
        }
    }
    Ok(())
}
#[cfg(not(unix))]
fn check_ancestors(_: &Path) -> Result<(), DomainError> {
    Ok(())
}

pub(super) fn options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000).share_mode(3);
    }
    #[cfg(unix)]
    opts.mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC);
    opts
}

pub(crate) fn acquire(path: &Path) -> Result<(PathBuf, ExecutionLease), DomainError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()
        .map_err(|_| error("task DB needs an existing local parent"))?;
    let parent_meta =
        fs::symlink_metadata(&parent).map_err(|_| error("task DB parent inaccessible"))?;
    if !safe_parent(&parent_meta) {
        return Err(error("task DB parent is not an owner-controlled directory"));
    }
    check_ancestors(&parent)?;
    #[cfg(windows)]
    let private_parent = windows_private::ParentGuard::open(&parent)?;
    let name = path
        .file_name()
        .ok_or_else(|| error("invalid task DB path"))?;
    let db = parent.join(name);
    let mut lock_path = db.as_os_str().to_os_string();
    lock_path.push(".execution.lock");
    let lock_path = PathBuf::from(lock_path);
    match fs::symlink_metadata(&lock_path) {
        Ok(meta) if !safe_lock(&meta) => {
            return Err(error(
                "task owner lock is not an owner-private regular file",
            ))
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(error("cannot inspect task owner lock")),
    }
    let lock = options()
        .create(true)
        .open(&lock_path)
        .map_err(|_| error("cannot open task owner lock"))?;
    let meta = lock
        .metadata()
        .map_err(|_| error("cannot verify task owner lock"))?;
    if !safe_lock(&meta) {
        return Err(error("task owner lock is unsafe"));
    }
    #[cfg(windows)]
    windows_private::verify_regular(&lock)?;
    lock.try_lock().map_err(|_| {
        DomainError::new(
            ErrorCode::RequestConflict,
            "task database already has an execution owner",
        )
    })?;
    let lock = ExecutionLease(
        lock,
        #[cfg(windows)]
        private_parent,
    );
    let current =
        fs::symlink_metadata(&lock_path).map_err(|_| error("task owner lock disappeared"))?;
    if !safe_lock(&current) {
        return Err(error("task owner lock path changed"));
    }
    #[cfg(unix)]
    if current.dev() != meta.dev() || current.ino() != meta.ino() {
        return Err(error("task owner lock identity changed"));
    }
    match fs::symlink_metadata(&db) {
        Ok(meta) if safe_database(&meta, &parent_meta) => {}
        Ok(_) => return Err(error(
            "task DB must be a private, single-link regular file; existing permissions not changed",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Pre-create the intended DB using owner-only permissions before SQLite opens it.
            options()
                .create_new(true)
                .open(&db)
                .map_err(|_| error("cannot safely create new task DB"))?;
        }
        Err(_) => return Err(error("cannot inspect task DB")),
    }
    #[cfg(windows)]
    {
        windows_private::verify_existing(&db)?;
        windows_private::verify_sidecars(&db)?;
        let named = windows_private::open_regular(&lock_path)?;
        if !windows_private::same_file(&lock.0, &named)? {
            return Err(error("task owner lock identity changed"));
        }
    }
    Ok((db, lock))
}

pub fn inspect_private(path: &Path) -> Result<PathBuf, DomainError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()
        .map_err(|_| error("private DB parent unavailable"))?;
    let parent_meta =
        fs::symlink_metadata(&parent).map_err(|_| error("private DB parent unavailable"))?;
    if !safe_parent(&parent_meta) {
        return Err(error("private DB parent is unsafe"));
    }
    check_ancestors(&parent)?;
    #[cfg(windows)]
    let _private_parent = windows_private::ParentGuard::open(&parent)?;
    let db = parent.join(
        path.file_name()
            .ok_or_else(|| error("private DB filename missing"))?,
    );
    let metadata = fs::symlink_metadata(&db).map_err(|_| error("private DB unavailable"))?;
    if !safe_database(&metadata, &parent_meta) {
        return Err(error("private DB identity or permissions unsafe"));
    }
    for suffix in ["-wal", "-shm"] {
        let mut name = db.as_os_str().to_owned();
        name.push(suffix);
        match fs::symlink_metadata(PathBuf::from(name)) {
            Ok(meta) if !safe_database(&meta, &parent_meta) => {
                return Err(error("private DB sidecar unsafe"))
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(error("private DB sidecar unavailable")),
        }
    }
    #[cfg(windows)]
    {
        windows_private::verify_existing(&db)?;
        windows_private::verify_sidecars(&db)?;
    }
    Ok(db)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn graceful_owner_release_does_not_wait_for_duplicated_descriptor(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let db = directory.path().join("target.sqlite");
        let (_, owner) = acquire(&db)?;
        // Same open file description, equivalent to a descriptor inherited
        // during fork before CLOEXEC. It never becomes an authorized owner.
        let inherited = owner.0.try_clone()?;
        assert!(acquire(&db).is_err());
        drop(owner);
        let (_, successor) = acquire(&db)?;
        assert!(acquire(&db).is_err());
        drop(inherited);
        // Dropping the old descriptor cannot release the successor's lock.
        assert!(acquire(&db).is_err());
        drop(successor);
        assert!(acquire(&db).is_ok());
        Ok(())
    }
}
