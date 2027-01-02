#![cfg(unix)]
// Each test invokes a separate process with isolated HOME. No path on the
// actual developer host is consulted, changed or migrated.
use agentlink_identity::{local_paths::discover, CredentialStore, SqliteCredentialStore};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
type TestResult = Result<(), Box<dyn std::error::Error>>;
const MARKER: &str = "AGENTLINK_PROFILE_PATHS_FIXTURE_MODE";

#[test]
fn profile_child() -> TestResult {
    let Ok(mode) = std::env::var(MARKER) else {
        return Ok(());
    };
    let home =
        PathBuf::from(std::env::var_os("HOME").ok_or("isolated home missing")?).canonicalize()?;
    let store = SqliteCredentialStore::new(agentlink_identity::DESKTOP_VAULT_SERVICE_ID);
    if mode == "blocked" {
        assert!(discover().is_err());
        assert!(
            store.load_or_create("fixture-profile").is_err(),
            "unknown layout must never generate a new identity"
        );
        return Ok(());
    }
    let paths = discover()?;
    assert_eq!(paths.workspace, home.join(".agentlink/workspace"));
    assert_eq!(paths.desktop_dir, home.join(".agentlink/desktop"));
    assert_eq!(paths.socket_path, home.join(".agentlink-ipc/core.sock"));
    assert_eq!(
        paths.credential_root,
        home.join(".agentlink-credentials-v2")
    );
    let id = store.load_or_create("fixture-profile")?;
    let actual = discover()?;
    assert_eq!(actual.workspace, paths.workspace);
    assert_eq!(
        fs::metadata(&actual.credential_root)?.permissions().mode() & 0o777,
        0o700
    );
    let output = std::env::var("AGENTLINK_PROFILE_PATHS_FIXTURE_ID")
        .unwrap_or_else(|_| "test-id".to_string());
    fs::write(home.join(output), id.device_id.to_string())?;
    Ok(())
}
fn run(home: &Path, mode: &str) -> TestResult {
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", "profile_child", "--nocapture"])
        .env("HOME", home)
        .env(MARKER, mode)
        .output()?;
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
#[test]
fn fresh_profile_reopens_and_preserves_encrypted_identity() -> TestResult {
    let tmp = tempfile::tempdir()?;
    run(tmp.path(), "fresh")?;
    let original = fs::read(tmp.path().join("test-id"))?;
    run(tmp.path(), "fresh")?;
    assert_eq!(fs::read(tmp.path().join("test-id"))?, original);
    Ok(())
}
#[test]
fn missing_vault_and_unidentified_or_linked_roots_are_blocked() -> TestResult {
    let tmp = tempfile::tempdir()?;
    run(tmp.path(), "fresh")?;
    fs::rename(
        tmp.path().join(".agentlink-credentials-v2"),
        tmp.path().join("test-preserved-vault"),
    )?;
    run(tmp.path(), "blocked")?;
    assert!(!tmp.path().join(".agentlink-credentials-v2").exists());
    assert!(tmp.path().join("test-preserved-vault/master.key").exists());
    let foreign = tempfile::tempdir()?;
    fs::create_dir(foreign.path().join(".agentlink"))?;
    fs::write(foreign.path().join(".agentlink/config"), b"other")?;
    run(foreign.path(), "blocked")?;
    assert_eq!(
        fs::read(foreign.path().join(".agentlink/config"))?,
        b"other"
    );
    let linked = tempfile::tempdir()?;
    let target = tempfile::tempdir()?;
    std::os::unix::fs::symlink(target.path(), linked.path().join(".agentlink"))?;
    run(linked.path(), "blocked")?;
    assert!(fs::read_dir(target.path())?.next().is_none());
    Ok(())
}

#[test]
fn concurrent_first_start_initializes_one_profile_and_identity() -> TestResult {
    for _ in 0..12 {
        let tmp = tempfile::tempdir()?;
        let mut children = Vec::new();
        for n in 0..4 {
            children.push(
                Command::new(std::env::current_exe()?)
                    .args(["--exact", "profile_child", "--nocapture"])
                    .env("HOME", tmp.path())
                    .env(MARKER, "fresh")
                    .env("AGENTLINK_PROFILE_PATHS_FIXTURE_ID", format!("test-id-{n}"))
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?,
            );
        }
        for child in children {
            let output = child.wait_with_output()?;
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let identity = fs::read(tmp.path().join("test-id-0"))?;
        for n in 1..4 {
            assert_eq!(fs::read(tmp.path().join(format!("test-id-{n}")))?, identity);
        }
        run(tmp.path(), "fresh")?;
        assert_eq!(fs::read(tmp.path().join("test-id"))?, identity);
    }
    Ok(())
}

#[test]
fn abandoned_partial_vault_and_unrecognized_coordination_file_fail_closed() -> TestResult {
    let tmp = tempfile::tempdir()?;
    run(tmp.path(), "fresh")?;
    let vault = tmp.path().join(".agentlink-credentials-v2");
    let original_key = fs::read(vault.join("master.key"))?;
    fs::rename(
        vault.join("credentials.sqlite3"),
        tmp.path().join("preserved.sqlite3"),
    )?;
    run(tmp.path(), "blocked")?;
    assert_eq!(fs::read(vault.join("master.key"))?, original_key);
    assert!(!vault.join("credentials.sqlite3").exists());

    let tmp = tempfile::tempdir()?;
    let lock = tmp.path().join(".agentlink-profile-init-v1.lock");
    fs::write(&lock, b"unrelated data")?;
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600))?;
    run(tmp.path(), "blocked")?;
    assert_eq!(fs::read(&lock)?, b"unrelated data");
    assert!(!tmp.path().join(".agentlink").exists());
    Ok(())
}
