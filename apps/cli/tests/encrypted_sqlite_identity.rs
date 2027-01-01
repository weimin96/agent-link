//! Production CLI credential backend in temporary owner profiles; no real credentials,
//! keychain, network, or production endpoint. Separate processes prove persistence.
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(home: &Path, action: &str) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_agentlink"))
        .env("HOME", home)
        .env("LOCALAPPDATA", home)
        .env("APPDATA", home)
        .env("USERPROFILE", home)
        .args(["identity", action, "--profile", "isolated-profile"])
        .output()
}
fn public(output: Output) -> Result<Value, Box<dyn std::error::Error>> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}
fn vault(home: &Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        home.join("AgentLink-credentials-v2")
    }
    #[cfg(unix)]
    {
        home.join(".agentlink-credentials-v2")
    }
}
#[test]
fn fresh_two_local_clients_without_platform_credentials_persist_distinct_identities(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let a = root.path().join("a");
    let b = root.path().join("b");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    let first = public(cli(&a, "init")?)?;
    let second = public(cli(&b, "init")?)?;
    assert_ne!(first["device_id"], second["device_id"]);
    assert_ne!(first["fingerprint"], second["fingerprint"]);
    assert_eq!(public(cli(&a, "show")?)?, first);
    assert_eq!(public(cli(&a, "init")?)?, first);
    let a_vault = vault(&a);
    let key = a_vault.join("master.key");
    let db = a_vault.join("credentials.sqlite3");
    assert_eq!(fs::metadata(&key)?.len(), 32);
    assert!(
        fs::read(&key)? != fs::read(vault(&b).join("master.key"))?,
        "different homes reused a master key"
    );
    let raw = fs::read(&db)?;
    let id = first["device_id"].as_str().ok_or("device id")?;
    assert!(!raw.windows(id.len()).any(|w| w == id.as_bytes()));
    assert!(!raw
        .windows(b"private_key_b64".len())
        .any(|w| w == b"private_key_b64"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&key)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&db)?.permissions().mode() & 0o777, 0o600);
    }
    fs::remove_file(&key)?;
    let invalid = cli(&a, "init")?;
    assert!(!invalid.status.success());
    assert!(!key.exists());
    assert_eq!(public(cli(&b, "show")?)?, second);
    Ok(())
}

#[cfg(unix)]
#[test]
fn concurrent_first_start_has_one_identity() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let home = root.path().join("concurrent");
    fs::create_dir(&home)?;
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| cli(&home, "init"));
        let b = scope.spawn(|| cli(&home, "init"));
        (a.join(), b.join())
    });
    let a = public(a.map_err(|_| "first launch panicked")??)?;
    let b = public(b.map_err(|_| "second launch panicked")??)?;
    assert_eq!(a, b);
    Ok(())
}
