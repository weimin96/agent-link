//! Fail-closed, owner-local stop intents. A request interrupted before IPC
//! acknowledgement still closes the exact in-process session at its next
//! dispatch boundary or the independent daemon stop poll.
use agentlink_domain::{DomainError, ErrorCode, SessionId};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "local stop intent storage unavailable",
    )
}

fn path(socket: &Path, session: SessionId) -> Result<PathBuf, DomainError> {
    // Reuse the same private endpoint-directory policy as the device book.
    let base = crate::device_book::storage_path(socket)?.ok_or_else(unknown)?;
    let mut name = socket.file_name().ok_or_else(unknown)?.to_os_string();
    name.push(".stop-");
    name.push(session.to_string());
    Ok(base.parent().ok_or_else(unknown)?.join(name))
}

fn present(file: &Path) -> Result<bool, DomainError> {
    let meta = match fs::symlink_metadata(file) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(unknown()),
    };
    if !meta.is_file() || meta.len() != 0 {
        return Err(unknown());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(unknown());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(unknown());
        }
    }
    Ok(true)
}

pub fn record(socket: &Path, session: SessionId) -> Result<(), DomainError> {
    let file = path(socket, session)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&file) {
        Ok(handle) => handle.sync_all().map_err(|_| unknown())?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if !present(&file)? {
                return Err(unknown());
            }
        }
        Err(_) => return Err(unknown()),
    }
    #[cfg(unix)]
    fs::File::open(file.parent().ok_or_else(unknown)?)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| unknown())?;
    Ok(())
}

pub fn contains(socket: &Path, session: SessionId) -> Result<bool, DomainError> {
    present(&path(socket, session)?)
}

/// Only after the local core has revoked/removed the exact session.
pub fn clear(socket: &Path, session: SessionId) -> Result<(), DomainError> {
    let file = path(socket, session)?;
    if present(&file)? {
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(unknown()),
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    #[test]
    fn exact_idempotent_private_intent_and_reopen() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700))?;
        let socket = root.path().join("core.sock");
        let first = SessionId::new();
        let other = SessionId::new();
        assert!(!contains(&socket, first)?);
        record(&socket, first)?;
        record(&socket, first)?;
        assert!(contains(&socket, first)?);
        assert!(!contains(&socket, other)?);
        assert_eq!(fs::metadata(path(&socket, first)?)?.mode() & 0o777, 0o600);
        let unrelated = root.path().join("unrelated");
        fs::write(&unrelated, b"unchanged")?;
        symlink(&unrelated, path(&socket, other)?)?;
        assert!(record(&socket, other).is_err());
        assert!(contains(&socket, other).is_err());
        assert!(clear(&socket, other).is_err());
        assert_eq!(fs::read(&unrelated)?, b"unchanged");
        clear(&socket, first)?;
        assert!(!contains(&socket, first)?);
        Ok(())
    }
}
