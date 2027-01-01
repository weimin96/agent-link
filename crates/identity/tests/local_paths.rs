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
    if mode == "confirmed-fresh" {
        let error = discover().err().ok_or("owner decision required")?;
        assert!(agentlink_identity::local_paths::needs_independent_profile_confirmation(&error));
        assert!(!home.join(".agentlink").exists());
        agentlink_identity::local_paths::prepare_independent_profile_after_confirmation()?;
    }
    let paths = discover()?;
    let brand = if mode == "legacy" {
        ".devbridge"
    } else {
        ".agentlink"
    };
    assert_eq!(paths.workspace, home.join(brand).join("workspace"));
    assert_eq!(paths.desktop_dir, home.join(brand).join("desktop"));
    assert_eq!(
        paths.socket_path,
        home.join(format!("{brand}-ipc/core.sock"))
    );
    assert_eq!(
        paths.credential_root,
        home.join(format!("{brand}-credentials-v2"))
    );
    assert_eq!(paths.legacy, mode == "legacy");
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
fn fresh_profile_reopens_and_legacy_profile_preserves_encrypted_identity() -> TestResult {
    let tmp = tempfile::tempdir()?;
    run(tmp.path(), "fresh")?;
    let original = fs::read(tmp.path().join("test-id"))?;
    run(tmp.path(), "fresh")?;
    assert_eq!(fs::read(tmp.path().join("test-id"))?, original);
    assert!(!tmp.path().join(".devbridge-credentials-v2").exists());
    // The actual encrypted vault format and record service names did not
    // change. Construct a realistic old installation by relocating *only*
    // this synthetic profile to its historical locations.
    for (new, old) in [
        (".agentlink", ".devbridge"),
        (".agentlink-credentials-v2", ".devbridge-credentials-v2"),
        (".agentlink-ipc", ".devbridge-ipc"),
    ] {
        let new = tmp.path().join(new);
        let old = tmp.path().join(old);
        fs::rename(new, &old)?;
        fs::remove_file(old.join(".devbridge-profile-v1"))?;
        let marker = old.join(".devbridge-vault-initialized-v1");
        if marker.exists() {
            fs::remove_file(marker)?;
        }
    }
    let vault = tmp
        .path()
        .join(".devbridge-credentials-v2/credentials.sqlite3");
    let key = fs::metadata(tmp.path().join(".devbridge-credentials-v2/master.key"))?;
    let before = fs::read(&vault)?;
    run(tmp.path(), "legacy")?;
    run(tmp.path(), "legacy")?;
    assert_eq!(fs::read(tmp.path().join("test-id"))?, original);
    assert_eq!(fs::read(&vault)?, before);
    assert_eq!(
        fs::metadata(tmp.path().join(".devbridge-credentials-v2/master.key"))?.len(),
        key.len()
    );
    assert!(!tmp.path().join(".agentlink").exists());
    // A same-named third-party directory must never be adopted or overwritten.
    fs::create_dir(tmp.path().join(".agentlink"))?;
    fs::set_permissions(
        tmp.path().join(".agentlink"),
        fs::Permissions::from_mode(0o700),
    )?;
    let sentinel = tmp.path().join(".agentlink/other-product.data");
    fs::write(&sentinel, b"unrelated")?;
    run(tmp.path(), "blocked")?;
    assert_eq!(fs::read(&sentinel)?, b"unrelated");
    assert_eq!(fs::read(&vault)?, before);
    assert!(!tmp.path().join(".agentlink-credentials-v2").exists());
    // Two genuinely marked profiles are equally ambiguous; no implicit winner.
    fs::remove_file(&sentinel)?;
    let fresh = tempfile::tempdir()?;
    run(fresh.path(), "fresh")?;
    let marker = tmp.path().join(".agentlink/.devbridge-profile-v1");
    fs::copy(
        fresh.path().join(".agentlink/.devbridge-profile-v1"),
        &marker,
    )?;
    let known = fs::read(&marker)?;
    run(tmp.path(), "blocked")?;
    assert_eq!(fs::read(&marker)?, known);
    assert_eq!(fs::read(&vault)?, before);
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
    let unrelated = tempfile::tempdir()?;
    fs::create_dir(unrelated.path().join(".devbridge"))?;
    fs::write(unrelated.path().join(".devbridge/unknown"), b"keep")?;
    run(unrelated.path(), "blocked")?;
    assert!(!unrelated.path().join(".agentlink").exists());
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
        assert!(!tmp.path().join(".devbridge").exists());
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

fn published_old_config() -> Vec<u8> {
    // Exact serialized shape from public 0.1.9 source 0f44435:
    // the later STUN/TURN fields and all encrypted-vault markers are absent.
    br#"{"relay_url":"https://dev.wiblog.cn","network_policy":"auto",
        "alias":"old fixture","profile":"desktop-default","long_invite_device":null,
        "resources":{"project_root":null,"allow_file_write":false,"allow_full_terminal":false,
        "terminal_db":null,"actions_file":null,"task_db":null,"transfer_db":null}}"#
        .to_vec()
}

#[test]
fn published_keychain_profile_starts_independent_new_profile_without_touching_old_data(
) -> TestResult {
    let tmp = tempfile::tempdir()?;
    let desktop = tmp.path().join(".devbridge/desktop");
    fs::create_dir_all(&desktop)?;
    let config = desktop.join("desktop-config.json");
    let original = published_old_config();
    fs::write(&config, &original)?;
    fs::write(desktop.join("audit.jsonl"), b"old private history")?;
    run(tmp.path(), "fresh")?;
    let new_identity = fs::read(tmp.path().join("test-id"))?;
    run(tmp.path(), "fresh")?;
    assert_eq!(fs::read(tmp.path().join("test-id"))?, new_identity);
    assert_eq!(fs::read(&config)?, original);
    assert_eq!(
        fs::read(desktop.join("audit.jsonl"))?,
        b"old private history"
    );
    assert!(!tmp.path().join(".devbridge-credentials-v2").exists());
    // Even with a retained old-format config, the new profile's lost vault
    // must not cause another new identity to be created.
    fs::rename(
        tmp.path().join(".agentlink-credentials-v2"),
        tmp.path().join("preserved-new-vault"),
    )?;
    run(tmp.path(), "blocked")?;
    assert!(!tmp.path().join(".agentlink-credentials-v2").exists());
    Ok(())
}

#[test]
fn audit_only_profile_requires_explicit_confirmation_and_existing_vault_evidence_blocks(
) -> TestResult {
    let tmp = tempfile::tempdir()?;
    let desktop = tmp.path().join(".devbridge/desktop");
    fs::create_dir_all(&desktop)?;
    let audit = serde_json::to_vec(&serde_json::json!({
        "event_id":"7d76e472-89b7-4b41-bcb8-0b87cc1ffc23",
        "actor":"local-owner","action":"desktop.start","decision":"ready",
        "result":"ok","at":"2026-12-31T01:00:00Z"
    }))?;
    let audit_file = desktop.join("audit.jsonl");
    fs::write(&audit_file, &audit)?;
    run(tmp.path(), "blocked")?;
    assert!(!tmp.path().join(".agentlink").exists());
    run(tmp.path(), "confirmed-fresh")?;
    let identity = fs::read(tmp.path().join("test-id"))?;
    run(tmp.path(), "fresh")?;
    assert_eq!(fs::read(tmp.path().join("test-id"))?, identity);
    assert_eq!(fs::read(&audit_file)?, audit);
    // A newer config without a vault is not accepted as keychain-era.
    let corrupt = tempfile::tempdir()?;
    let d = corrupt.path().join(".devbridge/desktop");
    fs::create_dir_all(&d)?;
    let mut cfg: serde_json::Value = serde_json::from_slice(&published_old_config())?;
    cfg["stun_endpoint"] = serde_json::Value::Null;
    cfg["turn_endpoint"] = serde_json::Value::Null;
    fs::write(d.join("desktop-config.json"), serde_json::to_vec(&cfg)?)?;
    fs::write(d.join("audit.jsonl"), &audit)?;
    run(corrupt.path(), "blocked")?;
    assert!(!corrupt.path().join(".agentlink").exists());
    // Presence of the legacy vault path, even if incomplete, defeats the
    // old schema check rather than silently choosing a separate new identity.
    let partial = tempfile::tempdir()?;
    let d = partial.path().join(".devbridge/desktop");
    fs::create_dir_all(&d)?;
    fs::write(d.join("desktop-config.json"), published_old_config())?;
    let v = partial.path().join(".devbridge-credentials-v2");
    fs::create_dir(&v)?;
    fs::set_permissions(&v, fs::Permissions::from_mode(0o700))?;
    run(partial.path(), "blocked")?;
    assert!(!partial.path().join(".agentlink").exists());
    Ok(())
}

#[test]
fn recognized_legacy_encrypted_vault_removal_cannot_be_read_as_keychain_profile() -> TestResult {
    let tmp = tempfile::tempdir()?;
    run(tmp.path(), "fresh")?;
    let identity = fs::read(tmp.path().join("test-id"))?;
    for (new, old) in [
        (".agentlink", ".devbridge"),
        (".agentlink-credentials-v2", ".devbridge-credentials-v2"),
        (".agentlink-ipc", ".devbridge-ipc"),
    ] {
        let target = tmp.path().join(old);
        fs::rename(tmp.path().join(new), &target)?;
        fs::remove_file(target.join(".devbridge-profile-v1"))?;
        if target.join(".devbridge-vault-initialized-v1").exists() {
            fs::remove_file(target.join(".devbridge-vault-initialized-v1"))?;
        }
    }
    let desktop = tmp.path().join(".devbridge/desktop");
    fs::create_dir_all(&desktop)?;
    fs::write(desktop.join("desktop-config.json"), published_old_config())?;
    run(tmp.path(), "legacy")?;
    assert_eq!(fs::read(tmp.path().join("test-id"))?, identity);
    assert!(tmp.path().join(".agentlink-legacy-vault-v1").is_file());
    fs::rename(
        tmp.path().join(".devbridge-credentials-v2"),
        tmp.path().join("preserved-old-vault"),
    )?;
    run(tmp.path(), "blocked")?;
    assert!(!tmp.path().join(".agentlink").exists());
    Ok(())
}
