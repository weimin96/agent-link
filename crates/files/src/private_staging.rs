//! Owner-private plaintext staging. Never change the ACL of an existing user
//! directory; only protect a freshly allocated empty staging directory.
use crate::transfer_fs::RootDir;
use agentlink_domain::{DomainError, ErrorCode};
use std::{
    fs::{self, File, OpenOptions},
    path::Path,
};

fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "private staging storage unavailable or not owner-private",
    )
}

/// Allocate a new empty directory and verify its permissions before returning.
/// On Windows, use a private parent; refuse shared parents, rather than change
/// their ACL or write data into a directory another principal could replace.
pub fn create_dir(parent: &Path, prefix: &str) -> Result<tempfile::TempDir, DomainError> {
    let parent = fs::canonicalize(parent).map_err(|_| denied())?;
    #[cfg(windows)]
    let _parent = verified_dir(&parent)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let new = builder.tempdir_in(&parent).map_err(|_| denied())?;
    #[cfg(windows)]
    windows::protect_new_directory(new.path())?;
    verify_dir(new.path())?;
    Ok(new)
}

/// Holds the checked directory and its platform-specific path anchors.
pub struct PrivateDirectory {
    _root: RootDir,
}

/// Inspect the named directory without accepting a symlink or reparse point.
pub fn verify_dir(path: &Path) -> Result<PrivateDirectory, DomainError> {
    #[cfg(windows)]
    let _parent = verified_dir(path.parent().ok_or_else(denied)?)?;
    let root = verified_dir(path)?;
    Ok(PrivateDirectory { _root: root })
}

fn verified_dir(path: &Path) -> Result<RootDir, DomainError> {
    let meta = fs::symlink_metadata(path).map_err(|_| denied())?;
    if !meta.is_dir() || meta.is_symlink() {
        return Err(denied());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(denied());
        }
    }
    let path = path.canonicalize().map_err(|_| denied())?;
    let root = RootDir::open(&path)?;
    #[cfg(any(unix, windows))]
    check(root.handle(), true)?;
    #[cfg(not(any(unix, windows)))]
    return Err(denied());
    Ok(root)
}

/// Verify an actual open artifact handle, including the no-hardlink invariant.
/// This checks the object that will be read, not a prior pathname observation.
pub(crate) fn verify_directory_handle(file: &File) -> Result<(), DomainError> {
    check(file, true)
}

pub fn verify_file(file: &File) -> Result<(), DomainError> {
    check(file, false)
}

/// Exclusive empty file creation; verify before any sensitive data is written.
pub fn create_file(path: &Path) -> Result<File, DomainError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|_| denied())?;
    verify_file(&file)?;
    Ok(file)
}

#[cfg(unix)]
fn check(file: &File, directory: bool) -> Result<(), DomainError> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().map_err(|_| denied())?;
    if meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o7777 != if directory { 0o700 } else { 0o600 }
        || (directory && !meta.is_dir())
        || (!directory && (!meta.is_file() || meta.nlink() != 1))
    {
        return Err(denied());
    }
    Ok(())
}
#[cfg(windows)]
fn check(file: &File, directory: bool) -> Result<(), DomainError> {
    use std::os::windows::fs::MetadataExt;
    let meta = file.metadata().map_err(|_| denied())?;
    if meta.file_attributes() & 0x400 != 0
        || (directory && !meta.is_dir())
        || (!directory
            && (!meta.is_file()
                || winapi_util::file::information(file)
                    .map_err(|_| denied())?
                    .number_of_links()
                    != 1))
    {
        return Err(denied());
    }
    windows::verify_owner_acl(file, directory)
}
#[cfg(not(any(unix, windows)))]
fn check(_: &File, _: bool) -> Result<(), DomainError> {
    Err(denied())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_permissions::{
        constants::{AccessRights, AceFlags, AceType, SeObjectType, SecurityInformation},
        utilities::current_process_sid,
        wrappers::{GetSecurityInfo, SetSecurityInfo},
        LocalBox, SecurityDescriptor, Sid,
    };

    // Same trusted principal boundary as the local identity vault; unlike a
    // per-page PowerShell invocation this verifies the actual open file handle.
    fn private_acl(
        sd: &SecurityDescriptor,
        user: &Sid,
        directory: bool,
    ) -> Result<(), DomainError> {
        if sd.owner() != Some(user) {
            return Err(denied());
        }
        let acl = sd.dacl().ok_or_else(denied)?; // NULL DACL grants everyone.
        let system: LocalBox<Sid> = "S-1-5-18".parse().map_err(|_| denied())?;
        let administrators: LocalBox<Sid> = "S-1-5-32-544".parse().map_err(|_| denied())?;
        let mut owner_inheritable = false;
        for index in 0..acl.len() {
            let ace = acl.get_ace(index).ok_or_else(denied)?;
            match ace.ace_type() {
                AceType::ACCESS_ALLOWED_ACE_TYPE => {
                    let sid = ace.sid().ok_or_else(denied)?;
                    if sid != user && sid != &*system && sid != &*administrators {
                        return Err(denied());
                    }
                    if sid == user
                        && (ace.mask().contains(AccessRights::FileAllAccess)
                            || ace.mask().contains(AccessRights::GenericAll))
                        && ace
                            .flags()
                            .contains(AceFlags::ContainerInherit | AceFlags::ObjectInherit)
                        && !ace
                            .flags()
                            .intersects(AceFlags::NoPropagateInherit | AceFlags::InheritOnly)
                    {
                        owner_inheritable = true;
                    }
                }
                AceType::ACCESS_DENIED_ACE_TYPE => {}
                // Conditional, object-specific, audit, or otherwise unfamiliar
                // ACEs are not accepted as evidence of a private staging ACL.
                _ => return Err(denied()),
            }
        }
        if directory && !owner_inheritable {
            return Err(denied());
        }
        Ok(())
    }

    pub(super) fn verify_owner_acl(file: &File, directory: bool) -> Result<(), DomainError> {
        let user = current_process_sid().map_err(|_| denied())?;
        let descriptor = GetSecurityInfo(
            file,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner | SecurityInformation::Dacl,
        )
        .map_err(|_| denied())?;
        private_acl(&descriptor, &user, directory)
    }

    pub(super) fn protect_new_directory(path: &Path) -> Result<(), DomainError> {
        // Keep the ancestor chain pinned and compare the same directory from
        // its read-control/write-DACL handle before restricting inherited ACLs.
        let root = RootDir::open(&path.canonicalize().map_err(|_| denied())?)?;
        let mut handle = OpenOptions::new()
            .access_mode((AccessRights::FileGenericRead | AccessRights::WriteDac).bits())
            .share_mode(3)
            .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            .open(path)
            .map_err(|_| denied())?;
        if !crate::transfer_fs::same_file(root.handle(), &handle)? {
            return Err(denied());
        }
        let user = current_process_sid().map_err(|_| denied())?;
        let old = GetSecurityInfo(
            &handle,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner | SecurityInformation::Dacl,
        )
        .map_err(|_| denied())?;
        if old.owner() != Some(&*user) {
            return Err(denied());
        }
        // Protected DACL, only current-user full access inherited by new
        // packages/journal. The descriptor contains a SID, never a pathname.
        let desired: LocalBox<SecurityDescriptor> = format!("D:P(A;OICI;FA;;;{})", &*user)
            .parse()
            .map_err(|_| denied())?;
        let acl = desired.dacl().ok_or_else(denied)?;
        SetSecurityInfo(
            &mut handle,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            Some(acl),
            None,
        )
        .map_err(|_| denied())?;
        verify_owner_acl(&handle, true)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn allow_only_owner_and_trusted_system_principals() -> Result<(), Box<dyn std::error::Error>>
        {
            let user: LocalBox<Sid> = "S-1-5-21-100-200-300-1001".parse()?;
            for (dacl, ok) in [
                (
                    "P(A;OICI;FA;;;S-1-5-21-100-200-300-1001)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
                    true,
                ),
                (
                    "P(A;OICI;FA;;;S-1-5-21-100-200-300-1001)(A;OIIO;FR;;;WD)",
                    false,
                ),
                ("P(A;;FA;;;S-1-5-21-100-200-300-1001)", false),
                ("NO_ACCESS_CONTROL", false),
            ] {
                let sd: LocalBox<SecurityDescriptor> = format!("O:{}D:{dacl}", &*user).parse()?;
                assert_eq!(private_acl(&sd, &user, true).is_ok(), ok);
            }
            Ok(())
        }
        #[test]
        fn new_directory_inherits_private_files_without_changing_parent(
        ) -> Result<(), Box<dyn std::error::Error>> {
            use windows_permissions::wrappers::ConvertSecurityDescriptorToStringSecurityDescriptor;
            let parent = super::super::create_dir(&std::env::temp_dir(), "agentlink-acl-test-")?;
            let root = RootDir::open(parent.path())?;
            let snapshot = |file: &File| -> Result<_, std::io::Error> {
                let info = SecurityInformation::Owner | SecurityInformation::Dacl;
                let sd = GetSecurityInfo(file, SeObjectType::SE_FILE_OBJECT, info)?;
                ConvertSecurityDescriptorToStringSecurityDescriptor(&sd, info)
            };
            let before = snapshot(root.handle())?;
            let child = super::super::create_dir(parent.path(), "fixture-")?;
            let guard = super::super::verify_dir(child.path())?;
            let file = super::super::create_file(&child.path().join("empty-fixture"))?;
            super::super::verify_file(&file)?;
            assert_eq!(snapshot(root.handle())?, before);
            drop(file);
            drop(guard);
            Ok(())
        }
    }
}
