use devbridge_desktop::ipc::{DesktopAppCore, SameUserIpcGuard};
use devbridge_domain::{Capability, ErrorCode};
use devbridge_identity::MemoryCredentialStore;
use std::collections::BTreeSet;
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn d01_wrong_user_cannot_reuse_session_and_d04_temp_close_revokes_session() -> TestResult {
    let dir = TempDir::new()?;
    let store = MemoryCredentialStore::new();
    let core = DesktopAppCore::with_store_and_dir(
        SameUserIpcGuard::with_owner("alice"),
        dir.path().to_path_buf(),
        &store,
    )?;

    // 错误用户调用 IPC 必须被拒绝
    let wrong_user = core.create_invite_online("bob").await.err();
    assert_eq!(
        wrong_user.map(|e| e.code()),
        Some(ErrorCode::PermissionDenied)
    );

    // No trusted pending request: both verified and unverified frontend claims fail.
    for verified in [false, true] {
        let err = core
            .approve_incoming_session(
                "alice",
                devbridge_domain::SessionId::new(),
                verified,
                BTreeSet::from([Capability::Diagnostics]),
            )
            .err();
        assert_eq!(err.map(|e| e.code()), Some(ErrorCode::PermissionDenied));
    }
    core.on_temporary_window_close("alice")?;
    assert!(core.get_app_state("alice")?.active_session.is_none());

    // 使用现有本机状态与审计接口验证拒绝记录及 owner 门禁。
    let state = core.get_app_state("alice")?;
    assert!(state.active_session.is_none());
    assert!(!state.audit_events.is_empty());
    assert_eq!(
        core.list_audit_events("bob").err().map(|e| e.code()),
        Some(ErrorCode::PermissionDenied)
    );
    assert!(!core.list_audit_events("alice")?.is_empty());
    Ok(())
}

#[test]
fn desktop_audit_defaults_are_private_and_legacy_journal_location_is_preserved() -> TestResult {
    use devbridge_application::LocalHostResources;
    let temp = TempDir::new()?;
    let project = temp.path().join("project");
    std::fs::create_dir(&project)?;
    let data = devbridge_storage::ensure_private_directory(&temp.path().join("desktop"))?;
    let store = MemoryCredentialStore::new();
    let core = DesktopAppCore::with_store_and_dir(
        SameUserIpcGuard::with_owner("alice"),
        data.clone(),
        &store,
    )?;
    let resources = LocalHostResources {
        project_root: Some(project),
        allow_full_terminal: true,
        ..LocalHostResources::default()
    };
    core.configure_resources("alice", resources.clone())?;
    let expected = data.join("owner-audit").join("terminals.sqlite");
    assert_eq!(
        core.get_app_state("alice")?.resources.terminal_db.as_ref(),
        Some(&expected)
    );
    assert!(
        !expected.exists(),
        "configuration must not initialize a database"
    );
    devbridge_storage::verify_private_directory(expected.parent().ok_or("audit parent missing")?)?;

    let old = data.join("terminals.sqlite");
    std::fs::write(&old, b"legacy journal marker")?;
    core.configure_resources("alice", resources)?;
    assert_eq!(
        core.get_app_state("alice")?.resources.terminal_db.as_ref(),
        Some(&old)
    );
    assert_eq!(std::fs::read(old)?, b"legacy journal marker");
    assert!(!expected.exists());
    Ok(())
}

#[test]
fn production_default_workspace_isolated_home_and_explicit_root() -> TestResult {
    // Execute the production constructor in a fresh process; never mutate
    // this test suite's real HOME or the user's actual credential directory.
    const MARKER: &str = "DEVBRIDGE_ISOLATED_SHARING_HOME_TEST";
    if std::env::var_os(MARKER).is_none() {
        let temp = TempDir::new()?;
        let appdata = temp.path().join("appdata");
        std::fs::create_dir(&appdata)?;
        let localappdata = temp.path().join("localappdata");
        std::fs::create_dir(&localappdata)?;
        let mut cmd = std::process::Command::new(std::env::current_exe()?);
        cmd.arg("--exact")
            .arg("production_default_workspace_isolated_home_and_explicit_root")
            .arg("--nocapture")
            .env(MARKER, temp.path())
            .env("USERPROFILE", temp.path())
            .env("APPDATA", appdata)
            .env("LOCALAPPDATA", localappdata);
        #[cfg(unix)]
        cmd.env("HOME", temp.path());
        #[cfg(windows)]
        cmd.env_remove("HOME");
        let child = cmd.output()?;
        assert!(
            child.status.success(),
            "isolated production constructor failed: {} {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        return Ok(());
    }
    use devbridge_application::LocalHostResources;
    let home = std::path::PathBuf::from(std::env::var_os(MARKER).ok_or("missing isolated home")?)
        .canonicalize()?;
    let expected = home.join(".agentlink").join("workspace");
    let core = DesktopAppCore::new(SameUserIpcGuard::with_owner("owner"))?;
    let resources = core.get_app_state("owner")?.resources;
    assert_eq!(resources.project_root.as_ref(), Some(&expected));
    assert!(resources.allow_file_write && resources.allow_full_terminal);
    assert!(expected.is_dir());
    devbridge_storage::verify_private_directory(&expected)?;
    assert!(resources.actions_file.is_none() && resources.task_db.is_none());
    assert!(resources
        .transfer_db
        .as_ref()
        .is_some_and(|path| !path.starts_with(&expected)));
    let private_sibling = home.join(".agentlink").join("private-sibling");
    std::fs::create_dir(&private_sibling)?;
    for root in [home.clone(), home.join(".agentlink"), private_sibling] {
        assert!(core
            .configure_resources(
                "owner",
                LocalHostResources {
                    project_root: Some(root),
                    ..Default::default()
                }
            )
            .is_err());
    }
    let explicit = home.join("user-project");
    std::fs::create_dir(&explicit)?;
    let manifest = home.join("old-action.json");
    std::fs::write(&manifest, b"not valid action JSON")?;
    core.configure_resources(
        "owner",
        LocalHostResources {
            project_root: Some(explicit.clone()),
            actions_file: Some(manifest.clone()),
            ..Default::default()
        },
    )?;
    drop(core);
    let reopened = DesktopAppCore::new(SameUserIpcGuard::with_owner("owner"))?;
    let saved = reopened.get_app_state("owner")?.resources;
    assert_eq!(saved.project_root.as_ref(), Some(&explicit));
    assert!(saved.allow_file_write && saved.allow_full_terminal);
    assert!(saved.actions_file.is_none());
    assert_eq!(std::fs::read(&manifest)?, b"not valid action JSON");
    reopened.configure_resources("owner", LocalHostResources::default())?;
    assert_eq!(
        reopened
            .get_app_state("owner")?
            .resources
            .project_root
            .as_ref(),
        Some(&expected)
    );
    #[cfg(unix)]
    {
        // A replaced default directory must not turn an unrelated folder into
        // an implicitly authorized root, even after a restart.
        drop(reopened);
        std::fs::remove_dir(&expected)?;
        std::os::unix::fs::symlink(&explicit, &expected)?;
        let reopened = DesktopAppCore::new(SameUserIpcGuard::with_owner("owner"))?;
        let state = reopened.get_app_state("owner")?;
        assert!(!state.resources.allow_file_write && !state.resources.allow_full_terminal);
        assert!(reopened
            .configure_resources("owner", LocalHostResources::default())
            .is_err());
    }
    Ok(())
}

#[tokio::test]
async fn legacy_action_configuration_is_ignored_but_existing_receipts_remain_visible() -> TestResult
{
    use devbridge_application::LocalHostResources;
    use devbridge_desktop::ipc::DesktopConfig;
    use devbridge_domain::{DeviceId, RequestId, SessionId};
    use devbridge_storage::{TargetStore, TaskBinding, TransferGrant, TransferGrantState};
    use sha2::{Digest, Sha256};
    let dir = TempDir::new()?;
    let root = dir.path().join("project");
    std::fs::create_dir(&root)?;
    let data = devbridge_storage::ensure_private_directory(&dir.path().join("desktop"))?;
    let audit = devbridge_storage::ensure_private_directory(&data.join("owner-audit"))?;
    let db = audit.join("tasks.sqlite");
    let root = root.canonicalize()?;
    let transfer_id = RequestId::new();
    let grant = TransferGrant {
        transfer_id,
        peer_id: DeviceId::new(),
        binding: TaskBinding {
            peer_key_sha256: "a".repeat(64),
            grant_epoch: SessionId::new(),
        },
        root_sha256: format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes())),
        root_id: "PROJECT".into(),
        relative_path: "retained.txt".into(),
        expected_size: 16,
        expected_sha256: "b".repeat(64),
        existing_sha256: None,
        state: TransferGrantState::Staged,
        revision: 1,
        expires_at_epoch: chrono::Utc::now().timestamp() + 120,
    };
    {
        let store = TargetStore::open_for_execution(&db)?;
        store.register_transfer_grant(&grant)?;
    }
    let manifest = dir.path().join("legacy-actions.json");
    std::fs::write(&manifest, b"intentionally invalid JSON")?;
    let mut config = DesktopConfig::default_for_user("owner");
    config.resources = LocalHostResources {
        project_root: Some(root.clone()),
        allow_file_write: true,
        allow_full_terminal: true,
        actions_file: Some(manifest.clone()),
        task_db: Some(db.clone()),
        ..Default::default()
    };
    std::fs::write(
        data.join("desktop-config.json"),
        serde_json::to_vec(&config)?,
    )?;
    let core = DesktopAppCore::with_store_and_dir(
        SameUserIpcGuard::with_owner("owner"),
        data,
        &MemoryCredentialStore::new(),
    )?;
    let resources = core.get_app_state("owner")?.resources;
    assert_eq!(resources.project_root.as_ref(), Some(&root));
    assert!(resources.actions_file.is_none() && resources.task_db.is_none());
    assert_eq!(resources.transfer_db.as_ref(), Some(&db));
    assert_eq!(resources.terminal_db.as_ref(), Some(&db));
    assert_eq!(
        core.local_transfer_receipts("owner").await?[0].transfer_id,
        transfer_id
    );
    assert_eq!(std::fs::read(manifest)?, b"intentionally invalid JSON");
    Ok(())
}
