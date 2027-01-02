//! Private identity directory and file ACL validation using native handle APIs.
use agentlink_domain::{DomainError, ErrorCode};
use std::{
    fs::{self, File, OpenOptions},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_permissions::{
    constants::{AceType, SeObjectType, SecurityInformation},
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
