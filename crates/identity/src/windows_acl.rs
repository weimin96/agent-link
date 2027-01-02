//! Private identity directory and file ACL validation using native handle APIs.
use agentlink_domain::{DomainError, ErrorCode};
use std::{
    fs::{self, File, OpenOptions},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_permissions::{
    constants::{AceFlags, AceType, SeObjectType, SecurityInformation},
    utilities::current_process_sid,
    wrappers::{
        ConvertSecurityDescriptorToStringSecurityDescriptor, GetSecurityInfo, SetSecurityInfo,
    },
    LocalBox, SecurityDescriptor, Sid,
};

fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::Unauthenticated,
        "本机加密凭据库目录或文件权限不安全；拒绝明文回退",
    )
}

fn open(path: &Path, directory: bool, restrict: bool) -> Result<File, DomainError> {
    let handle = OpenOptions::new()
        .access_mode(0x0002_0000 | 0x80 | if restrict { 0x0004_0000 } else { 0 }) // READ_CONTROL | FILE_READ_ATTRIBUTES | WRITE_DAC
        .share_mode(3) // do not permit replacement while checking
        .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        .open(path)
        .map_err(|_| denied())?;
    let meta = handle.metadata().map_err(|_| denied())?;
    if (if directory {
        !meta.is_dir()
    } else {
        !meta.is_file()
    }) || meta.file_attributes() & 0x400 != 0
        || (!directory
            && winapi_util::file::information(&handle)
                .map_err(|_| denied())?
                .number_of_links()
                != 1)
    {
        return Err(denied());
    }
    Ok(handle)
}

fn private_descriptor(sd: &SecurityDescriptor, user: &Sid) -> Result<(), DomainError> {
    // The safe wrapper in windows-permissions v0.2.4 panics on a present
    // NULL ACL, although the Win32 API treats this as a legal descriptor
    // granting everyone access. Reject it before obtaining an ACL reference.
    // Other malformed/unsupported wrapper encodings are also fail-closed.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sddl =
            ConvertSecurityDescriptorToStringSecurityDescriptor(sd, SecurityInformation::Dacl)
                .map_err(|_| denied())?;
        if sddl
            .to_str()
            .ok_or_else(denied)?
            .contains("NO_ACCESS_CONTROL")
        {
            return Err(denied());
        }
        private_non_null_descriptor(sd, user)
    }))
    .map_err(|_| denied())?
}

fn private_non_null_descriptor(sd: &SecurityDescriptor, user: &Sid) -> Result<(), DomainError> {
    if sd.owner() != Some(user) {
        return Err(denied());
    }
    let acl = sd.dacl().ok_or_else(denied)?; // NULL DACL grants everyone.
    let system: LocalBox<Sid> = "S-1-5-18".parse().map_err(|_| denied())?;
    let admins: LocalBox<Sid> = "S-1-5-32-544".parse().map_err(|_| denied())?;
    if acl.len() == 0 {
        return Err(denied());
    }
    let mut trusted_allow = false;
    for index in 0..acl.len() {
        let ace = acl.get_ace(index).ok_or_else(denied)?;
        match ace.ace_type() {
            AceType::ACCESS_DENIED_ACE_TYPE => {}
            AceType::ACCESS_ALLOWED_ACE_TYPE => {
                let sid = ace.sid().ok_or_else(denied)?;
                if sid != user && sid != &*system && sid != &*admins {
                    return Err(denied());
                }
                trusted_allow = true;
            }
            // An unfamiliar ACE is not affirmative evidence of privacy.
            _ => return Err(denied()),
        }
    }
    if !trusted_allow {
        return Err(denied());
    }
    Ok(())
}

fn verify(handle: &File, user: &Sid) -> Result<(), DomainError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sd = GetSecurityInfo(
            handle,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner | SecurityInformation::Dacl,
        )
        .map_err(|_| denied())?;
        private_descriptor(&sd, user)
    }))
    .map_err(|_| denied())?
}

/// Only called on the exact handle returned by create_new: no pre-existing
/// file is adopted or changed. A protected DACL prevents inherited read ACEs
/// from exposing new private files. Never write private data before this step.
pub(super) fn restrict_created_file(handle: &mut File) -> Result<(), DomainError> {
    restrict_owner_file(handle)
}

fn restrict_owner_file(handle: &mut File) -> Result<(), DomainError> {
    let meta = handle.metadata().map_err(|_| denied())?;
    if !meta.is_file()
        || meta.file_attributes() & 0x400 != 0
        || winapi_util::file::information(&*handle)
            .map_err(|_| denied())?
            .number_of_links()
            != 1
    {
        return Err(denied());
    }
    let user = current_process_sid().map_err(|_| denied())?;
    let owner = GetSecurityInfo(
        &*handle,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Owner,
    )
    .map_err(|_| denied())?;
    if owner.owner() != Some(&*user) {
        return Err(denied());
    }
    let desired: LocalBox<SecurityDescriptor> = format!("D:P(A;;FA;;;{})", &*user)
        .parse()
        .map_err(|_| denied())?;
    SetSecurityInfo(
        handle,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
        None,
        None,
        Some(desired.dacl().ok_or_else(denied)?),
        None,
    )
    .map_err(|_| denied())?;
    verify(handle, &user)
}

// No credentials or identity information are ever stored in this fixed
// zero-byte interprocess coordination file. Never apply legacy handling to
// vault directories, master keys, databases, or arbitrary files.
fn empty_lock_metadata(handle: &File) -> Result<(), DomainError> {
    let meta = handle.metadata().map_err(|_| denied())?;
    if !meta.is_file()
        || meta.len() != 0
        || meta.file_attributes() & 0x400 != 0
        || winapi_util::file::information(handle)
            .map_err(|_| denied())?
            .number_of_links()
            != 1
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn open_existing_profile_lock(path: &Path) -> Result<File, DomainError> {
    if path.file_name().and_then(|p| p.to_str()) != Some(".agentlink-profile-init-v1.lock") {
        return Err(denied());
    }
    let file = OpenOptions::new()
        .access_mode(0xC006_0000) // read/write + READ_CONTROL + WRITE_DAC
        .share_mode(3) // pin exact file; no delete/replacement while held
        .custom_flags(0x0020_0000) // OPEN_REPARSE_POINT
        .open(path)
        .map_err(|_| denied())?;
    empty_lock_metadata(&file)?;
    let sid = current_process_sid().map_err(|_| denied())?;
    let owner = GetSecurityInfo(
        &file,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Owner,
    )
    .map_err(|_| denied())?;
    if owner.owner() != Some(&*sid) {
        return Err(denied());
    }
    Ok(file)
}

fn inherited_lock_descriptor(sd: &SecurityDescriptor, user: &Sid) -> Result<(), DomainError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sddl =
            ConvertSecurityDescriptorToStringSecurityDescriptor(sd, SecurityInformation::Dacl)
                .map_err(|_| denied())?;
        if sddl
            .to_str()
            .ok_or_else(denied)?
            .contains("NO_ACCESS_CONTROL")
            || sd.owner() != Some(user)
        {
            return Err(denied());
        }
        let acl = sd.dacl().ok_or_else(denied)?;
        let system: LocalBox<Sid> = "S-1-5-18".parse().map_err(|_| denied())?;
        let admins: LocalBox<Sid> = "S-1-5-32-544".parse().map_err(|_| denied())?;
        let mut owner_allowed = false;
        let mut inherited_extra = false;
        for index in 0..acl.len() {
            let ace = acl.get_ace(index).ok_or_else(denied)?;
            // Never remove an explicit grant to another principal or a deny
            // ACE that may express an administrator's intentional policy.
            if ace.ace_type() != AceType::ACCESS_ALLOWED_ACE_TYPE {
                return Err(denied());
            }
            let sid = ace.sid().ok_or_else(denied)?;
            if sid == user {
                owner_allowed = true;
            } else if sid != &*system && sid != &*admins {
                if !ace.flags().contains(AceFlags::Inherited) {
                    return Err(denied());
                }
                inherited_extra = true;
            }
        }
        if owner_allowed && inherited_extra {
            Ok(())
        } else {
            Err(denied())
        }
    }))
    .map_err(|_| denied())?
}

/// Caller must hold the exclusive coordination lock. Validate the exact handle,
/// not a second pathname. Discovery remains read-only (repair=false); only
/// explicit local initialization can restrict a safely recognized legacy lock.
pub(super) fn validate_profile_lock(handle: &mut File, repair: bool) -> Result<(), DomainError> {
    empty_lock_metadata(handle)?;
    let user = current_process_sid().map_err(|_| denied())?;
    if verify(handle, &user).is_ok() {
        return Ok(());
    }
    let sd = GetSecurityInfo(
        &*handle,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Owner | SecurityInformation::Dacl,
    )
    .map_err(|_| denied())?;
    inherited_lock_descriptor(&sd, &user)?;
    if repair {
        empty_lock_metadata(handle)?;
        restrict_owner_file(handle)?;
        empty_lock_metadata(handle)?;
    }
    Ok(())
}

pub(super) fn check(path: &Path, restrict: bool, children: &[&str]) -> Result<(), DomainError> {
    let meta = fs::symlink_metadata(path).map_err(|_| denied())?;
    let directory = meta.is_dir();
    if restrict && !directory {
        return Err(denied());
    }
    let user = current_process_sid().map_err(|_| denied())?;
    let mut handle = open(path, directory, restrict)?;
    if restrict {
        // Only initialize a newly-created owner directory, never repair an
        // existing foreign or broad ACL. Preserve exact current-user ownership.
        let owner = GetSecurityInfo(
            &handle,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner,
        )
        .map_err(|_| denied())?;
        if owner.owner() != Some(&*user) {
            return Err(denied());
        }
        let desired: LocalBox<SecurityDescriptor> = format!("D:P(A;OICI;FA;;;{})", &*user)
            .parse()
            .map_err(|_| denied())?;
        SetSecurityInfo(
            &mut handle,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            Some(desired.dacl().ok_or_else(denied)?),
            None,
        )
        .map_err(|_| denied())?;
    }
    verify(&handle, &user)?;
    if directory {
        // Keep the checked root open while verifying every present vault child.
        for child in children {
            let child = path.join(child);
            match fs::symlink_metadata(&child) {
                Ok(_) => verify(&open(&child, false, false)?, &user)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(denied()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_handle_checks_existing_directory_children_and_extended_path(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use windows_permissions::wrappers::SetNamedSecurityInfo;
        let root = tempfile::tempdir()?;
        let path = root.path().canonicalize()?.join("private");
        fs::create_dir(&path)?;
        let user = current_process_sid()?;
        // Elevated test runners may default new object ownership to
        // Administrators. Set ownership only on this disposable fixture.
        let initial: LocalBox<SecurityDescriptor> =
            format!("O:{}D:P(A;OICI;FA;;;{})", &*user, &*user).parse()?;
        SetNamedSecurityInfo(
            path.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner
                | SecurityInformation::Dacl
                | SecurityInformation::ProtectedDacl,
            initial.owner(),
            None,
            initial.dacl(),
            None,
        )?;
        check(&path, false, &[])?;
        check(&path, true, &[])?;
        let child = path.join("master.key");
        fs::write(&child, b"synthetic")?;
        SetNamedSecurityInfo(
            child.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner
                | SecurityInformation::Dacl
                | SecurityInformation::ProtectedDacl,
            initial.owner(),
            None,
            initial.dacl(),
            None,
        )?;
        check(&path, false, &["master.key"])?;
        let alias = path.join("alias");
        fs::hard_link(&child, &alias)?;
        assert!(check(&path, false, &["master.key"]).is_err());
        fs::remove_file(&alias)?;
        let broad: LocalBox<SecurityDescriptor> =
            format!("D:P(A;;FA;;;{})(A;;GR;;;WD)", &*user).parse()?;
        SetNamedSecurityInfo(
            child.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            broad.dacl(),
            None,
        )?;
        assert!(check(&path, false, &["master.key"]).is_err());
        Ok(())
    }

    #[test]
    fn empty_owner_coordination_lock_repairs_only_on_prepare(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use windows_permissions::wrappers::SetNamedSecurityInfo;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?.join("fixture");
        fs::create_dir(&root)?;
        let user = current_process_sid()?;
        let broad: LocalBox<SecurityDescriptor> =
            format!("O:{}D:P(A;OICI;FA;;;{})(A;OICI;GR;;;WD)", &*user, &*user).parse()?;
        SetNamedSecurityInfo(
            root.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner
                | SecurityInformation::Dacl
                | SecurityInformation::ProtectedDacl,
            broad.owner(),
            None,
            broad.dacl(),
            None,
        )?;
        let lock = root.join(".agentlink-profile-init-v1.lock");
        fs::write(&lock, b"")?;
        // The elevated CI runner's default owner may be Administrators.
        // Set only the owner of this throwaway fixture, not its inherited ACL.
        SetNamedSecurityInfo(
            lock.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner,
            broad.owner(),
            None,
            None,
            None,
        )?;
        assert!(check(&lock, false, &[]).is_err());
        {
            let mut handle = open_existing_profile_lock(&lock)?;
            handle.try_lock()?;
            validate_profile_lock(&mut handle, false)?;
        }
        assert!(
            check(&lock, false, &[]).is_err(),
            "read-only discovery changed permissions"
        );
        {
            let mut handle = open_existing_profile_lock(&lock)?;
            handle.try_lock()?;
            validate_profile_lock(&mut handle, true)?;
        }
        check(&lock, false, &[])?;
        let alias = root.join("alias");
        fs::hard_link(&lock, &alias)?;
        assert!(open_existing_profile_lock(&lock).is_err());
        fs::remove_file(alias)?;
        fs::write(&lock, b"unexpected")?;
        assert!(open_existing_profile_lock(&lock).is_err());
        Ok(())
    }

    #[test]
    fn legacy_lock_acl_only_accepts_inherited_allow() -> Result<(), Box<dyn std::error::Error>> {
        let user: LocalBox<Sid> = "S-1-5-21-100-200-300-1001".parse()?;
        for (tail, expected) in [
            ("(A;ID;GR;;;WD)", true),
            ("(A;;GR;;;WD)", false),
            ("(D;ID;GR;;;WD)", false),
        ] {
            let sd: LocalBox<SecurityDescriptor> =
                format!("O:{}D:(A;;FA;;;{}){tail}", &*user, &*user).parse()?;
            assert_eq!(inherited_lock_descriptor(&sd, &user).is_ok(), expected);
        }
        let null: LocalBox<SecurityDescriptor> =
            format!("O:{}D:NO_ACCESS_CONTROL", &*user).parse()?;
        assert!(inherited_lock_descriptor(&null, &user).is_err());
        Ok(())
    }

    #[test]
    fn reject_broad_unknown_null_or_foreign_acl() -> Result<(), Box<dyn std::error::Error>> {
        let user: LocalBox<Sid> = "S-1-5-21-100-200-300-1001".parse()?;
        for (descriptor, accepted) in [
            (
                format!(
                    "O:{}D:P(A;OICI;FA;;;{})(A;;FA;;;SY)(A;;FA;;;BA)",
                    &*user, &*user
                ),
                true,
            ),
            (
                format!("O:{}D:P(A;;FA;;;{})(A;;GR;;;WD)", &*user, &*user),
                false,
            ),
            (format!("O:{}D:NO_ACCESS_CONTROL", &*user), false),
            (format!("O:SYD:P(A;;FA;;;{})", &*user), false),
        ] {
            let sd: LocalBox<SecurityDescriptor> = descriptor.parse()?;
            assert_eq!(private_descriptor(&sd, &user).is_ok(), accepted);
        }
        Ok(())
    }
}
