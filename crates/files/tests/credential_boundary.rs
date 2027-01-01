use devbridge_domain::{ErrorCode, RequestId};
use devbridge_files::{
    batch::Batch,
    local_browser::TransferFolder,
    local_io::{open_upload, DownloadStage},
    sha256_hex, FileScope, TransferManager, TransferOffer,
};
use std::fs;
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn credential_material_is_protected_across_file_operations() -> TestResult {
    let dir = tempdir()?;
    let project = dir.path().join("project");
    fs::create_dir(&project)?;
    let scoped = FileScope::new("PROJECT", &project, None)?;
    let chooser = TransferFolder::selected(&project)?;
    let manager = TransferManager::new(scoped.clone(), 4096);
    for allowed in [
        ".editorconfig",
        "settings.toml",
        "id_dsa.pub",
        "client.ovpn.md",
    ] {
        fs::write(project.join(allowed), b"ordinary")?;
        assert_eq!(scoped.read_file(allowed)?.0, b"ordinary");
    }
    for relative in [
        ".npmrc",
        ".pypirc",
        ".NETRC",
        "_netrc",
        ".git-credentials",
        "id_dsa",
        "credentials.toml",
        "device.JKS",
        "private.keystore",
        "connection.ovpn",
        ".docker/config.json",
        ".kube/config",
        ".gnupg/keys/entry",
        ".devbridge-credentials-v2/credentials.sqlite3",
        "DevBridge-credentials-v2/initialize.lock",
        ".agentlink-credentials-v2/credentials.sqlite3",
        "AgentLink-credentials-v2/initialize.lock",
        ".agentlink-ipc/core.sock.history.sqlite",
        ".agentlink-profile-init-v1.lock",
        ".agentlink-legacy-vault-v1",
        ".agentlink/.devbridge-keychain-era-isolated-v1",
        ".agentlink/desktop/desktop-config.json",
        ".devbridge/desktop/desktop-config.json",
        ".agentlink/.devbridge-profile-v1",
    ] {
        let path = project.join(relative);
        fs::create_dir_all(path.parent().ok_or("missing parent")?)?;
        fs::write(&path, b"synthetic")?;
        assert_eq!(
            scoped.open_read(relative).err().map(|e| e.code()),
            Some(ErrorCode::PermissionDenied)
        );
        assert!(Batch::pack(&scoped, &[relative.to_string()]).is_err());
        assert!(chooser.selection(relative, false).is_err());
        assert!(open_upload(&path).is_err());
        assert!(manager
            .offer(TransferOffer {
                transfer_id: RequestId::new(),
                relative_path: relative.into(),
                expected_size: 0,
                expected_sha256: sha256_hex(b""),
            })
            .is_err());
        assert_eq!(fs::read(path)?, b"synthetic");
    }
    let listed = scoped.list_dir(".")?;
    let mut budget = 200;
    let explored = scoped.explore_dir("", &mut budget)?.0;
    for listing in [listed, explored] {
        assert_eq!(listing.len(), 4);
        assert!(listing.iter().all(|e| matches!(
            e.relative_path.as_str(),
            ".editorconfig" | "settings.toml" | "id_dsa.pub" | "client.ovpn.md"
        )));
    }
    assert_eq!(chooser.list("")?.entries.len(), 3);
    let workspace = project.join(".agentlink/workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("sample.txt"), b"allowed workspace")?;
    let workspace_scope = FileScope::new("PROJECT", &workspace, None)?;
    assert_eq!(
        workspace_scope.read_file("sample.txt")?.0,
        b"allowed workspace"
    );
    assert!(TransferFolder::selected(&workspace).is_ok());
    assert!(open_upload(&workspace.join("sample.txt")).is_ok());
    let protected_dir = project.join(".kube");
    assert!(FileScope::new("PROJECT", &protected_dir, None).is_err());
    assert!(TransferFolder::selected(&protected_dir).is_err());
    let new_key = project.join("new.JKS");
    assert!(DownloadStage::create(&new_key).is_err());
    assert!(!new_key.exists());
    Ok(())
}
