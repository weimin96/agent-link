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
            &json!({"device_id":state.device_id,"fingerprint":state.local_fingerprint,"workspace":paths.workspace,"alias":state.local_device_name}),
        )?,
    )?;
    Ok(())
}
fn run(home: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let output = Command::new(std::env::current_exe()?)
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
    }
    Ok(())
}
