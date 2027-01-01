//! A SQLite writer may be locked when an owner revokes. The live flag is
//! therefore an OS lock, not just a database bit. It vanishes on owner death
//! and can also be checked by a separate read-only CLI process.
use super::{execution_lease, DomainError, ErrorCode, SessionId};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::Mutex,
};

fn fault() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "private task output lease unavailable",
    )
}

pub(super) struct Leases {
    directory: PathBuf,
    active: Mutex<HashMap<SessionId, File>>,
}
impl Leases {
    pub(super) fn for_db(db: &Path) -> Self {
        let mut name = db.as_os_str().to_owned();
        name.push(".output-leases");
        Self {
            directory: PathBuf::from(name),
            active: Mutex::new(HashMap::new()),
        }
    }
    pub(super) fn acquire(&self, epoch: SessionId) -> Result<(), DomainError> {
        let dir = execution_lease::ensure_private_directory(&self.directory)?;
        let path = dir.join(epoch.to_string());
        let file = execution_lease::options()
            .create_new(true)
            .open(&path)
            .map_err(|_| fault())?;
        execution_lease::verify_private_file(&file)?;
        file.try_lock().map_err(|_| fault())?;
        self.active.lock().map_err(|_| fault())?.insert(epoch, file);
        Ok(())
    }
    pub(super) fn live(&self, epoch: SessionId) -> Result<bool, DomainError> {
        if self
            .active
            .lock()
            .map_err(|_| fault())?
            .contains_key(&epoch)
        {
            return Ok(true);
        }
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.custom_flags(0x0020_0000);
        }
        let f = match opts.open(self.directory.join(epoch.to_string())) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(fault()),
        };
        execution_lease::verify_private_file(&f)?;
        match f.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(_) => Err(fault()),
        }
    }
    pub(super) fn release(&self, epoch: SessionId) -> Result<(), DomainError> {
        if let Some(file) = self.active.lock().map_err(|_| fault())?.remove(&epoch) {
            let unlocked = file.unlock();
            drop(file);
            let removal = fs::remove_file(self.directory.join(epoch.to_string()));
            if unlocked.is_err() || removal.is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound)
            {
                return Err(fault());
            }
        }
        Ok(())
    }
    // Only the exclusive new execution owner can discard stale marker files.
    // No contents are read and unrecognized directory entries are untouched.
    pub(super) fn clear_stale(&self) -> Result<(), DomainError> {
        if !self.directory.try_exists().map_err(|_| fault())? {
            return Ok(());
        }
        execution_lease::verify_private_directory(&self.directory)?;
        for entry in fs::read_dir(&self.directory).map_err(|_| fault())? {
            let entry = entry.map_err(|_| fault())?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|s| SessionId::parse(s).is_ok())
                && entry.file_type().map_err(|_| fault())?.is_file()
            {
                fs::remove_file(entry.path()).map_err(|_| fault())?;
            }
        }
        Ok(())
    }
}
impl Drop for Leases {
    fn drop(&mut self) {
        if let Ok(active) = self.active.get_mut() {
            for (epoch, file) in active.drain() {
                let _ = file.unlock();
                drop(file);
                let _ = fs::remove_file(self.directory.join(epoch.to_string()));
            }
        }
    }
}
