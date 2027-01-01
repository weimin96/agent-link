//! Production DesktopAppCore startup in two isolated profiles, without GUI
//! prompts or platform credential access. Only test identities/files are used.
use agentlink_desktop::ipc::{DesktopAppCore, SameUserIpcGuard};
use agentlink_identity::SqliteCredentialStore;
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

#[test]
fn encrypted_desktop_child() -> Result<(), Box<dyn std::error::Error>> {
    let Some(home) = std::env::var_os("AGENTLINK_SQLITE_DESKTOP_FIXTURE_HOME") else {
        return Ok(());
    };
    let home = std::path::PathBuf::from(home);
    // This test entry is reachable only from the test binary, never the app.
    assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
    assert_eq!(
        std::env::var_os("LOCALAPPDATA").as_deref(),
        Some(home.as_os_str())
    );
    if std::env::var_os("AGENTLINK_FIXTURE_CONFIRM_INDEPENDENT").is_some() {
        let error = DesktopAppCore::new(SameUserIpcGuard::for_current_user())
            .err()
            .ok_or("expected owner confirmation")?;
        assert!(agentlink_identity::local_paths::needs_independent_profile_confirmation(&error));
        agentlink_identity::local_paths::prepare_independent_profile_after_confirmation()?;
    }
    let core = DesktopAppCore::new(SameUserIpcGuard::for_current_user())?;
    let state = core.get_app_state(core.owner_user())?;
    let paths = agentlink_identity::local_paths::discover()?;
    assert_eq!(
        state.resources.project_root.as_ref(),
        Some(&paths.workspace)
    );
    assert!(state.active_session.is_none());
    let vault = SqliteCredentialStore::new("desktop-encrypted-fixture");
    vault.save_secret("synthetic-credential", "test-secret-value")?;
    assert_eq!(
        vault
            .load_secret("synthetic-credential")?
            .ok_or("missing test value")?
            .expose(),
        "test-secret-value"
    );
    vault.forget_secret("synthetic-credential")?;
    assert!(vault.load_secret("synthetic-credential")?.is_none());
    #[cfg(unix)]
    {
        use agentlink_session_core::{
            daemon::{run_daemon, send_daemon_request, DaemonRequest},
            shared_daemon::SharedDaemonClient,
        };
        use std::time::Duration;
        let path = paths.socket_path.clone();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let endpoint = path.clone();
            let daemon = tokio::spawn(async move { run_daemon(&endpoint).await });
            let client = SharedDaemonClient::default();
            tokio::time::timeout(Duration::from_secs(10), async {
                while client.require_connect_support().await.is_err() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await?;
            assert!(path.exists());
            send_daemon_request(&path, &DaemonRequest::Shutdown).await?;
            tokio::time::timeout(Duration::from_secs(5), daemon).await???;
            Ok::<(), Box<dyn std::error::Error>>(())
        })?;
    }
    fs::write(
        home.join("identity-result.json"),
        serde_json::to_vec(
            &json!({"device_id":state.device_id,"fingerprint":state.local_fingerprint,"workspace":paths.workspace,"legacy":paths.legacy,"alias":state.local_device_name}),
        )?,
    )?;
    Ok(())
}
fn run(home: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    run_with_confirmation(home, false)
}
fn run_with_confirmation(home: &Path, confirm: bool) -> Result<Value, Box<dyn std::error::Error>> {
    let mut command = Command::new(std::env::current_exe()?);
    if confirm {
        command.env("AGENTLINK_FIXTURE_CONFIRM_INDEPENDENT", "1");
    }
    let output = command
        .args(["--exact", "encrypted_desktop_child"])
        .env("HOME", home)
        .env("LOCALAPPDATA", home)
        .env("APPDATA", home)
        .env("USERPROFILE", home)
        .env("AGENTLINK_SQLITE_DESKTOP_FIXTURE_HOME", home)
        .output()?;
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&fs::read(
        home.join("identity-result.json"),
    )?)?)
}
#[test]
fn two_production_desktop_profiles_reopen_without_platform_keychain(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let a = root.path().join("a");
    let b = root.path().join("b");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    let one = run(&a)?;
    let two = run(&b)?;
    assert_ne!(one["device_id"], two["device_id"]);
    assert_ne!(one["fingerprint"], two["fingerprint"]);
    assert_eq!(run(&a)?, one);
    assert_eq!(run(&b)?, two);
    #[cfg(unix)]
    {
        assert_eq!(
            one["workspace"],
            a.canonicalize()?
                .join(".agentlink/workspace")
                .to_string_lossy()
                .as_ref()
        );
        // Build an older installed layout in this synthetic fixture only.
        for (new, old) in [
            (".agentlink", ".devbridge"),
            (".agentlink-credentials-v2", ".devbridge-credentials-v2"),
            (".agentlink-ipc", ".devbridge-ipc"),
        ] {
            let folder = a.join(old);
            fs::rename(a.join(new), &folder)?;
            fs::remove_file(folder.join(".devbridge-profile-v1"))?;
            let marker = folder.join(".devbridge-vault-initialized-v1");
            if marker.exists() {
                fs::remove_file(marker)?;
            }
        }
        let config = a.join(".devbridge/desktop/desktop-config.json");
        let mut data: Value = serde_json::from_slice(&fs::read(&config)?)?;
        let workspace = a.canonicalize()?.join(".devbridge/workspace");
        data["resources"]["project_root"] = json!(workspace);
        data["alias"] = json!("legacy preserved alias");
        fs::write(&config, serde_json::to_vec_pretty(&data)?)?;
        let legacy = run(&a)?;
        assert_eq!(legacy["legacy"], true);
        assert_eq!(legacy["alias"], "legacy preserved alias");
        assert_eq!(legacy["device_id"], one["device_id"]);
        assert_eq!(legacy["fingerprint"], one["fingerprint"]);
        assert_eq!(legacy["workspace"], workspace.to_string_lossy().as_ref());
        assert_eq!(run(&a)?, legacy);
        assert!(!a.join(".agentlink").exists());
        assert!(workspace.is_dir());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn original_0_1_9_keychain_profile_starts_new_desktop_without_reading_old_credentials(
) -> Result<(), Box<dyn std::error::Error>> {
    for confirm in [false, true] {
        let root = tempfile::tempdir()?;
        let home = root.path();
        let desktop = home.join(".devbridge/desktop");
        fs::create_dir_all(&desktop)?;
        let old = if confirm {
            desktop.join("audit.jsonl")
        } else {
            desktop.join("desktop-config.json")
        };
        let content = if confirm {
            serde_json::to_vec(&json!({"event_id":"7d76e472-89b7-4b41-bcb8-0b87cc1ffc23",
                "actor":"local-owner","action":"desktop.start","decision":"ready","result":"ok","at":"2026-12-31T01:00:00Z"}))?
        } else {
            serde_json::to_vec_pretty(
                &json!({"relay_url":"https://dev.wiblog.cn","network_policy":"auto","alias":"old fixture",
                "profile":"desktop-default","long_invite_device":null,"resources":{
                    "project_root":null,"allow_file_write":false,"allow_full_terminal":false,
                    "terminal_db":null,"actions_file":null,"task_db":null,"transfer_db":null}}),
            )?
        };
        fs::write(&old, &content)?;
        let first = run_with_confirmation(home, confirm)?;
        assert_eq!(first["legacy"], false);
        assert_eq!(
            first["workspace"],
            home.canonicalize()?
                .join(".agentlink/workspace")
                .to_string_lossy()
                .as_ref()
        );
        assert_eq!(run(home)?, first);
        assert_eq!(fs::read(&old)?, content);
        assert!(!home.join(".devbridge-credentials-v2").exists());
        assert!(!home.join(".devbridge-ipc").exists());
    }
    Ok(())
}
