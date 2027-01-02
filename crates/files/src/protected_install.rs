//! Existing destinations cannot be replaced by a portable pathname CAS.
//! First capture the actual directory entry without clobbering anything. Only
//! then verify what was displaced. Both installation and restoration are
//! exclusive moves: if a local editor publishes meanwhile, it wins the name.
use crate::{
    scope::sha256_reader,
    transfer_fs::{same_file, unsafe_artifact, SafeDir},
};
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    sync::Mutex,
};

// Existing transfer sidecar schema namespace, retained for recovery and cleanup.
const PREFIX: &str = ".agentlink-meta-";
const SUFFIX: &str = ".original";
const MAX_ORIGINALS: usize = 256;

pub(crate) fn recovery_name(id: RequestId) -> OsString {
    format!("{PREFIX}{id}{SUFFIX}").into()
}

pub(crate) fn is_original(name: &str) -> bool {
    name.strip_prefix(PREFIX)
        .and_then(|v| v.strip_suffix(SUFFIX))
        .is_some_and(|v| RequestId::parse(v).is_ok())
}

#[derive(Default)]
pub(crate) struct RecoveryUsage {
    bytes: u64,
    files: usize,
}
impl RecoveryUsage {
    pub(crate) fn account(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.files = self.files.saturating_add(1);
    }
}

pub(crate) struct ProtectedInstall<'a> {
    pub dir: &'a SafeDir,
    pub target: &'a OsStr,
    pub part_name: &'a OsStr,
    pub part: &'a File,
    pub id: RequestId,
    pub usage: &'a Mutex<RecoveryUsage>,
    pub limit: u64,
}

impl ProtectedInstall<'_> {
    pub(crate) fn replace(
        &self,
        observed: &File,
        expected: &str,
        authorize: impl FnOnce() -> Result<(), DomainError>,
    ) -> Result<(), DomainError> {
        let backup = recovery_name(self.id);
        let size = observed.metadata().map_err(|_| unsafe_artifact())?.len();
        let conflict = || {
            DomainError::new(
                ErrorCode::RequestConflict,
                "destination changed after preview; local version preserved",
            )
        };
        let unknown = || {
            DomainError::new(
                ErrorCode::StateUnknown,
                format!(
                    "inspect destination and .agentlink-meta-{}.original locally before retrying",
                    self.id
                ),
            )
        };
        {
            let mut usage = self.usage.lock().map_err(|_| unknown())?;
            if usage.files >= MAX_ORIGINALS || usage.bytes.saturating_add(size) > self.limit {
                return Err(DomainError::new(ErrorCode::MessageTooLarge,
                    "local recovery archive full; owner must inspect or archive saved originals and reopen the project"));
            }
            self.dir.move_exclusive(self.target, &backup)?;
            usage.account(size);
        }

        // Never delete this entry. Even an already-open editor FD continues
        // writing to the recoverable inode, not an unlinked file.
        let captured = self
            .dir
            .open_existing(&backup, false)
            .and_then(|f| f.ok_or_else(unsafe_artifact))
            .map_err(|_| unknown())?;
        let outcome = (|| {
            self.dir.sync()?;
            let version = revision(&captured)?;
            if !same_file(observed, &captured)? || sha256_reader(&captured)?.1 != expected {
                return Err(conflict());
            }
            let perms = replacement_permissions(&captured, self.part)?;
            // Hashing a large incumbent can outlive a grant. Fence again.
            authorize()?;
            if revision(&captured)? != version {
                return Err(conflict());
            }
            self.dir.ensure(&backup, &captured)?;
            self.dir
                .commit_new(self.part_name, self.target, self.part)?;
            Ok(perms)
        })();
        let perms = match outcome {
            Ok(perms) => perms,
            Err(error) => {
                // No replace flag, even when the error was an I/O failure:
                // never "roll back" over a third writer or a completed install.
                if self
                    .dir
                    .commit_new(&backup, self.target, &captured)
                    .and_then(|()| self.dir.sync())
                    .is_err()
                {
                    return Err(unknown());
                }
                let mut usage = self.usage.lock().map_err(|_| unknown())?;
                usage.bytes = usage.bytes.saturating_sub(size);
                usage.files = usage.files.saturating_sub(1);
                return Err(error);
            }
        };
        // Do not open a group/world-readable staging file. Only the newly
        // installed handle receives the approved ordinary permissions.
        if let Some(perms) = perms {
            self.part.set_permissions(perms).map_err(|_| unknown())?;
        }
        self.part.sync_all().map_err(|_| unknown())?;
        self.dir.sync().map_err(|_| unknown())
    }
}

// Change detection during hashing/fencing is supplementary. The no-replace
// publication and the retained displaced inode, not this stamp, prevent loss.
fn revision(file: &File) -> Result<(u64, std::time::SystemTime, i128), DomainError> {
    let meta = file.metadata().map_err(|_| unsafe_artifact())?;
    #[cfg(unix)]
    let change = {
        use std::os::unix::fs::MetadataExt;
        i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let change = 0;
    Ok((
        meta.len(),
        meta.modified().map_err(|_| unsafe_artifact())?,
        change,
    ))
}

fn unsupported_metadata() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "replacement would change ownership or unsupported access controls",
    )
}

fn replacement_permissions(
    original: &File,
    part: &File,
) -> Result<Option<std::fs::Permissions>, DomainError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let old = original.metadata().map_err(|_| unsafe_artifact())?;
        let new = part.metadata().map_err(|_| unsafe_artifact())?;
        if old.uid() != new.uid() || old.gid() != new.gid() {
            return Err(unsupported_metadata());
        }
        plain_acl(original)?;
        plain_acl(part)?;
        Ok(Some(std::fs::Permissions::from_mode(old.mode() & 0o777)))
    }
    #[cfg(windows)]
    {
        use windows_permissions::{
            constants::{SeObjectType, SecurityInformation},
            wrappers::{ConvertSecurityDescriptorToStringSecurityDescriptor, GetSecurityInfo},
        };
        let descriptor = |file: &File| {
            let info =
                SecurityInformation::Owner | SecurityInformation::Group | SecurityInformation::Dacl;
            let sd = GetSecurityInfo(file, SeObjectType::SE_FILE_OBJECT, info)
                .map_err(|_| unsupported_metadata())?;
            if sd.dacl().is_none() {
                return Err(unsupported_metadata());
            }
            ConvertSecurityDescriptorToStringSecurityDescriptor(&sd, info)
                .map_err(|_| unsupported_metadata())
        };
        if original
            .metadata()
            .map_err(|_| unsafe_artifact())?
            .permissions()
            .readonly()
            || descriptor(original)? != descriptor(part)?
        {
            return Err(unsupported_metadata());
        }
        Ok(None)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (original, part);
        Err(unsupported_metadata())
    }
}

#[cfg(target_os = "macos")]
fn plain_acl(file: &File) -> Result<(), DomainError> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    // Darwin does not expose extended ACLs via flistxattr. Use the signed
    // system utility on the resolved FD path; require a matching inode and
    // exactly one escaped status line (no ACL entries), or fail closed.
    let path = rustix::fs::getpath(file).map_err(|_| unsupported_metadata())?;
    let status = std::process::Command::new("/bin/ls")
        .env_clear()
        .env("LC_ALL", "C")
        .args(["-ibden", "--"])
        .arg(OsStr::from_bytes(path.as_bytes()))
        .output()
        .map_err(|_| unsupported_metadata())?;
    let text = std::str::from_utf8(&status.stdout).map_err(|_| unsupported_metadata())?;
    let mut lines = text.lines();
    let inode = lines
        .next()
        .and_then(|s| s.split_ascii_whitespace().next())
        .and_then(|s| s.parse::<u64>().ok());
    if !status.status.success()
        || inode != Some(file.metadata().map_err(|_| unsupported_metadata())?.ino())
        || lines.next().is_some()
    {
        return Err(unsupported_metadata());
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn plain_acl(file: &File) -> Result<(), DomainError> {
    use rustix::{fs::fgetxattr_query, io::Errno};
    match fgetxattr_query(file, "system.posix_acl_access") {
        Err(Errno::NODATA | Errno::NOTSUP) => Ok(()),
        _ => Err(unsupported_metadata()),
    }
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "linux", target_os = "android"))
))]
fn plain_acl(_: &File) -> Result<(), DomainError> {
    Err(unsupported_metadata())
}
