//! Local NTFS database protection: use actual handle identity and Windows DACLs,
//! never a username, file extension, or the absence of a symlink alone.
use agentlink_domain::{DomainError, ErrorCode};
use std::{
    fs::{File, OpenOptions},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
};
use windows_permissions::{
    constants::{AceFlags, AceType, SeObjectType, SecurityInformation},
    utilities::current_process_sid,
    wrappers::{ConvertStringSidToSid, GetSecurityInfo},
    Sid,
};
fn denied() -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, "Windows private database requires an owner-controlled directory, regular single-link files and private DACLs")
}
/// Set a protected inheritable DACL only on a freshly created directory.
pub(super) fn protect_new_directory(path: &Path) -> Result<(), DomainError> {
    use windows_permissions::wrappers::{
        ConvertSidToStringSid, ConvertStringSecurityDescriptorToSecurityDescriptor, SetSecurityInfo,
    };
    let current = current_process_sid().map_err(|_| denied())?;
    let sid = ConvertSidToStringSid(&current).map_err(|_| denied())?;
    let sid = sid.to_str().ok_or_else(denied)?;
    let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})");
    let descriptor =
        ConvertStringSecurityDescriptorToSecurityDescriptor(&sddl).map_err(|_| denied())?;
    // Anchor the update to a directory handle (not a replaceable path). Request
    // READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES and no share-delete.
    let mut file = OpenOptions::new()
        .access_mode(0x0002_0000 | 0x0004_0000 | 0x80)
        .share_mode(3)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(path)
        .map_err(|_| denied())?;
    verify_directory(&file)?;
    let owner = GetSecurityInfo(
        &file,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Owner,
    )
    .map_err(|_| denied())?;
    let admin = ConvertStringSidToSid("S-1-5-32-544").map_err(|_| denied())?;
    if owner
        .owner()
        .is_none_or(|owner| owner != &*current && owner != &*admin)
    {
        return Err(denied());
    }
    SetSecurityInfo(
        &mut file,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
        None,
        None,
        descriptor.dacl(),
        None,
    )
    .map_err(|_| denied())?;
    check_acl(&file, true)?;
    Ok(())
}

fn check_acl(file: &File, directory: bool) -> Result<(), DomainError> {
    // Unsupported ACE encodings or malformed descriptions fail closed, even
    // if the OS wrapper rejects them via a panic rather than an I/O error.
    let accepted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Option<bool> {
        let current = current_process_sid().ok()?;
        let system = ConvertStringSidToSid("S-1-5-18").ok()?;
        let admins = ConvertStringSidToSid("S-1-5-32-544").ok()?;
        let creator = ConvertStringSidToSid("S-1-3-0").ok()?;
        let trusted = |sid: &Sid| sid == &*current || sid == &*system || sid == &*admins;
        let sd = GetSecurityInfo(
            file,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner | SecurityInformation::Dacl,
        )
        .ok()?;
        if !trusted(sd.owner()?) {
            return Some(false);
        }
        let dacl = sd.dacl()?; // a NULL DACL must never be accepted
        if dacl.len() == 0 {
            return Some(false);
        }
        let mut has_trusted_allow = false;
        for i in 0..dacl.len() {
            let ace = dacl.get_ace(i)?;
            match ace.ace_type() {
                AceType::ACCESS_DENIED_ACE_TYPE => {}
                AceType::ACCESS_ALLOWED_ACE_TYPE => {
                    let sid = ace.sid()?;
                    if trusted(sid) {
                        has_trusted_allow = true;
                    } else if !(directory
                        && sid == &*creator
                        && ace.flags().contains(AceFlags::InheritOnly))
                    {
                        return Some(false);
                    }
                }
                _ => return Some(false),
            }
        }
        Some(has_trusted_allow)
    }))
    .ok()
    .flatten()
    .unwrap_or(false);
    if accepted {
        Ok(())
    } else {
        Err(denied())
    }
}
fn verify_directory(file: &File) -> Result<(), DomainError> {
    let meta = file.metadata().map_err(|_| denied())?;
    if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
        return Err(denied());
    }
    Ok(())
}
/// Retain all directory handles with FILE_SHARE_DELETE disabled. The private
/// root and each path ancestor cannot be replaced while the SQLite owner lives.
pub(super) struct ParentGuard {
    _handles: Vec<File>,
}
impl ParentGuard {
    pub(super) fn open(path: &Path) -> Result<Self, DomainError> {
        let mut parts = path.components();
        let drive = match parts.next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
                _ => return Err(denied()),
            },
            _ => return Err(denied()),
        };
        if parts.next() != Some(Component::RootDir) {
            return Err(denied());
        }
        let mut fd = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(0x0200_0000 | 0x0020_0000)
            .open(PathBuf::from(format!("{}:\\", char::from(drive))))
            .map_err(|_| denied())?;
        verify_directory(&fd)?;
        let mut handles = Vec::new();
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(denied());
            };
            let next = cap_primitives::fs::open_dir_nofollow(&fd, Path::new(name))
                .map_err(|_| denied())?;
            verify_directory(&next)?;
            if winapi_util::file::information(&fd)
                .map_err(|_| denied())?
                .volume_serial_number()
                != winapi_util::file::information(&next)
                    .map_err(|_| denied())?
                    .volume_serial_number()
            {
                return Err(denied());
            }
            handles.push(fd);
            fd = next;
        }
        check_acl(&fd, true)?;
        handles.push(fd);
        Ok(Self { _handles: handles })
    }
}
pub(super) fn verify_regular(file: &File) -> Result<(), DomainError> {
    let meta = file.metadata().map_err(|_| denied())?;
    let info = winapi_util::file::information(file).map_err(|_| denied())?;
    if !meta.is_file()
        || meta.file_attributes() & 0x400 != 0
        || info.number_of_links() != 1
        || !winapi_util::file::typ(file)
            .map_err(|_| denied())?
            .is_disk()
    {
        return Err(denied());
    }
    check_acl(file, false)
}
pub(super) fn open_regular(path: &Path) -> Result<File, DomainError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(0x0020_0000)
        .open(path)
        .map_err(|_| denied())?;
    verify_regular(&file)?;
    Ok(file)
}
pub(super) fn verify_existing(path: &Path) -> Result<(), DomainError> {
    open_regular(path).map(|_| ())
}
pub(super) fn verify_sidecars(path: &Path) -> Result<(), DomainError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let path = PathBuf::from(name);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => verify_existing(&path)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(denied()),
        }
    }
    Ok(())
}
pub(super) fn same_file(a: &File, b: &File) -> Result<bool, DomainError> {
    let a = winapi_util::file::information(a).map_err(|_| denied())?;
    let b = winapi_util::file::information(b).map_err(|_| denied())?;
    Ok(a.volume_serial_number() == b.volume_serial_number()
        && a.file_index() == b.file_index()
        && a.creation_time().is_some()
        && a.creation_time() == b.creation_time())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_permissions::wrappers::{
        ConvertSidToStringSid, ConvertStringSecurityDescriptorToSecurityDescriptor,
        SetNamedSecurityInfo,
    };

    fn fixture_acl(path: &Path, broad: bool) -> Result<(), Box<dyn std::error::Error>> {
        let current = current_process_sid()?;
        let sid = ConvertSidToStringSid(&current)?;
        let sid = sid.to_str().ok_or("current SID is not Unicode")?;
        let untrusted = if broad { "(A;OICI;GR;;;WD)" } else { "" };
        let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid}){untrusted}");
        let descriptor = ConvertStringSecurityDescriptorToSecurityDescriptor(&sddl)?;
        SetNamedSecurityInfo(
            path.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            descriptor.dacl(),
            None,
        )?;
        Ok(())
    }
    #[test]
    fn actual_windows_private_db_rejects_broad_acl_and_hardlink(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let owner_dir = root.path().join("owner");
        std::fs::create_dir(&owner_dir)?;
        fixture_acl(&owner_dir, false)?;
        let path = owner_dir.join("db.sqlite");
        let store = crate::TargetStore::open_for_execution(&path)?;
        assert!(crate::TargetStore::open_for_execution(&path).is_err());
        drop(store);
        let alias = owner_dir.join("alias.sqlite");
        std::fs::hard_link(&path, &alias)?;
        assert!(crate::TargetStore::open_for_execution(&path).is_err());
        assert!(crate::TargetStore::open_for_inspection(&path).is_err());
        std::fs::remove_file(alias)?;
        fixture_acl(&owner_dir, true)?;
        assert!(crate::TargetStore::open_for_execution(&path).is_err());
        assert!(crate::TargetStore::open_for_inspection(&path).is_err());
        fixture_acl(&owner_dir, false)?;
        assert!(crate::TargetStore::open_for_execution(&path).is_ok());
        Ok(())
    }
}
