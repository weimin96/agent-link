//! Independent installation contract tests. No Windows binary is run on another OS.
#[allow(dead_code)]
#[path = "../src/plugins/windows_cua.rs"]
mod package;

use std::{fs, path::Path};
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn private_dir(path: &Path) -> TestResult {
    agentlink_storage::ensure_private_directory(path)?;
    Ok(())
}
#[test]
fn rejects_missing_wrong_or_extra_files_before_execution() -> TestResult {
    let base = tempfile::tempdir()?;
    let dir = base.path().canonicalize()?.join("plugin");
    private_dir(&dir)?;
    assert!(package::verify_files(&dir.join(package::ENTRY)).is_err());
    fs::write(dir.join("helper.dll"), b"fixture")?;
    assert!(package::verify_files(&dir.join(package::ENTRY)).is_err());
    assert!(package::extract(&dir.join("missing.zip"), &dir).is_err());
    let empty = base.path().canonicalize()?.join("empty");
    private_dir(&empty)?;
    let a = dir.join("corrupt.zip");
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(&a)?;
    assert!(package::extract(&a, &empty).is_err());
    assert_eq!(fs::read_dir(empty)?.count(), 0);
    Ok(())
}
#[test]
#[ignore = "requires official immutable Windows x64 ZIP in a current-user private directory"]
fn original_asset_and_extra_side_loading_rejected() -> TestResult {
    let p = std::env::var_os("AGENTLINK_CUA_WIN_RELEASE_ARCHIVE").ok_or("absolute original ZIP")?;
    let root = tempfile::tempdir()?;
    let out = root.path().canonicalize()?.join("content");
    private_dir(&out)?;
    package::extract(Path::new(&p), &out)?;
    assert_eq!(fs::read_dir(&out)?.count(), 4);
    let entry = out.join(package::ENTRY);
    package::verify_files(&entry)?;
    fs::write(out.join("unexpected.dll"), b"fixture")?;
    assert!(package::verify_files(&entry).is_err());
    fs::remove_file(out.join("unexpected.dll"))?;
    let helper = out.join("cua-driver-uia.exe");
    std::fs::OpenOptions::new()
        .write(true)
        .open(helper)?
        .set_len(1)?;
    assert!(package::verify_files(&entry).is_err());
    Ok(())
}
#[cfg(not(windows))]
#[tokio::test]
async fn foreign_os_cannot_report_windows_trust_or_probe() {
    assert!(
        package::verify_signatures(Path::new("never.exe"), Path::new("."))
            .await
            .is_err()
    );
    assert!(package::probe(Path::new("never.exe"), Path::new("."))
        .await
        .is_err());
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
#[tokio::test]
#[ignore = "requires a private copy of the official release on an interactive Windows test device"]
async fn native_windows_authenticode_and_version_only() -> TestResult {
    let p = std::env::var_os("AGENTLINK_CUA_WIN_RELEASE_ARCHIVE").ok_or("absolute original ZIP")?;
    let home = tempfile::tempdir()?;
    // Plain tempdir() inherits the user Temp DACL (sandbox/capability SIDs on some hosts);
    // create a protected private root so the trust scratch directory inherits private ACEs.
    let private_root = agentlink_storage::ensure_private_directory(&home.path().join("root"))?;
    let dir = agentlink_storage::ensure_private_directory(&private_root.join("content"))?;
    let scratch = agentlink_storage::ensure_private_directory(&private_root.join("probe"))?;
    package::extract(Path::new(&p), &dir)?;
    package::probe(&dir.join(package::ENTRY), &scratch).await?;
    Ok(())
}
