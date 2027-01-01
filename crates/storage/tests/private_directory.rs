use devbridge_storage::TargetStore;

#[test]
#[cfg(any(unix, windows))]
fn dedicated_owner_audit_directory_is_reusable_and_rejects_unsafe_existing_path(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("owner-audit");
    let private = devbridge_storage::ensure_private_directory(&path)?;
    let store = TargetStore::open_for_execution(&private.join("terminal.sqlite"))?;
    drop(store);
    assert_eq!(devbridge_storage::ensure_private_directory(&path)?, private);
    let blocker = temp.path().join("occupied");
    std::fs::write(&blocker, b"preserve")?;
    assert!(devbridge_storage::ensure_private_directory(&blocker).is_err());
    assert_eq!(std::fs::read(&blocker)?, b"preserve");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let broad = temp.path().join("broad");
        std::fs::create_dir(&broad)?;
        std::fs::set_permissions(&broad, std::fs::Permissions::from_mode(0o755))?;
        assert!(devbridge_storage::ensure_private_directory(&broad).is_err());
        assert_eq!(
            std::fs::metadata(&broad)?.permissions().mode() & 0o777,
            0o755
        );
        let alias = temp.path().join("alias");
        symlink(&path, &alias)?;
        assert!(devbridge_storage::ensure_private_directory(&alias).is_err());
    }
    #[cfg(windows)]
    {
        use windows_permissions::{
            constants::{SeObjectType, SecurityInformation},
            utilities::current_process_sid,
            wrappers::{
                ConvertSidToStringSid, ConvertStringSecurityDescriptorToSecurityDescriptor,
                SetNamedSecurityInfo,
            },
        };
        let broad = temp.path().join("broad");
        std::fs::create_dir(&broad)?;
        let current = current_process_sid()?;
        let sid = ConvertSidToStringSid(&current)?;
        let sid = sid.to_str().ok_or("non-Unicode SID")?;
        let sddl =
            format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})(A;OICI;GR;;;WD)");
        let sd = ConvertStringSecurityDescriptorToSecurityDescriptor(&sddl)?;
        SetNamedSecurityInfo(
            broad.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            sd.dacl(),
            None,
        )?;
        std::fs::write(broad.join("existing.txt"), b"preserve")?;
        assert!(devbridge_storage::ensure_private_directory(&broad).is_err());
        assert!(devbridge_storage::verify_private_directory(&broad).is_err());
        assert_eq!(std::fs::read(broad.join("existing.txt"))?, b"preserve");
    }
    Ok(())
}
