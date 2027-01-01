//! A purely local package-staging failure must precede durable dispatch intent.
#![cfg(unix)]
use devbridge_domain::SessionId;
use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agentlink"));
    command.args(["--json", "file", "collection"]);
    command
}

#[test]
fn local_staging_error_keeps_page_pending_and_session_unbound(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("src");
    let selection = root.path().join("selection.json");
    fs::create_dir(&source)?;
    fs::write(source.join("sample.txt"), b"fixture")?;
    fs::write(&selection, br#"["sample.txt"]"#)?;
    let prepared = cli()
        .args(["prepare", "--source-dir"])
        .arg(&source)
        .arg("--manifest")
        .arg(&selection)
        .arg("--work-dir")
        .arg(root.path())
        .output()?;
    assert!(prepared.status.success());
    let prepared: Value = serde_json::from_slice(&prepared.stdout)?;
    let queue = Path::new(prepared["data"]["queue"].as_str().ok_or("missing queue")?);
    // Only the child sees a regular file where a temporary directory is expected.
    let socket = root.path().join("unused.sock");
    let session = SessionId::new().to_string();
    let send = || {
        let mut c = cli();
        c.arg("send")
            .arg("--queue")
            .arg(queue)
            .arg("--session")
            .arg(&session)
            .arg("--socket")
            .arg(&socket);
        c
    };
    let status = || -> Result<Value, Box<dyn std::error::Error>> {
        let out = cli().args(["status", "--queue"]).arg(queue).output()?;
        assert!(out.status.success());
        let result: Value = serde_json::from_slice(&out.stdout)?;
        Ok(result["data"]["summary"].clone())
    };
    let failed = send().env("TMPDIR", &selection).output()?;
    assert!(!failed.status.success());
    let after = status()?;
    assert_eq!(after["pending"], 1);
    assert_eq!(after["unconfirmed"], 0);
    assert_eq!(after["session_id"], Value::Null);
    // A later explicit send can now stage. Without an IPC receipt it must never auto-replay.
    assert!(!send().output()?.status.success());
    let after = status()?;
    assert_eq!(after["unconfirmed"], 1);
    assert_eq!(after["session_id"], session);
    assert!(!send().output()?.status.success());
    assert_eq!(status()?, after);
    Ok(())
}

#[test]
fn queue_files_are_private_and_unsafe_reopen_does_not_repair_or_claim(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::TempDir::new()?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    let selection = root.path().join("list.json");
    fs::write(source.join("a.txt"), b"fixture")?;
    fs::write(&selection, br#"["a.txt"]"#)?;
    let parent = root.path().join("user-chosen");
    fs::create_dir(&parent)?;
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o755))?;
    let result = cli()
        .arg("prepare")
        .arg("--source-dir")
        .arg(source)
        .arg("--manifest")
        .arg(selection)
        .arg("--work-dir")
        .arg(&parent)
        .output()?;
    assert!(result.status.success());
    assert_eq!(fs::metadata(&parent)?.permissions().mode() & 0o777, 0o755);
    let data: Value = serde_json::from_slice(&result.stdout)?;
    let queue = Path::new(data["data"]["queue"].as_str().ok_or("queue")?);
    let db = queue.join("collection.sqlite");
    let page = queue.join("page-0001.dbbatch");
    assert_eq!(fs::metadata(queue)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&db)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(&page)?.permissions().mode() & 0o777, 0o600);
    let status = || cli().args(["status", "--queue"]).arg(queue).output();
    fs::set_permissions(&db, fs::Permissions::from_mode(0o644))?;
    assert!(!status()?.status.success());
    assert_eq!(fs::metadata(&db)?.permissions().mode() & 0o777, 0o644);
    fs::set_permissions(db, fs::Permissions::from_mode(0o600))?;
    fs::set_permissions(&page, fs::Permissions::from_mode(0o644))?;
    let invalid = cli()
        .arg("send")
        .arg("--queue")
        .arg(queue)
        .arg("--session")
        .arg(SessionId::new().to_string())
        .arg("--socket")
        .arg(root.path().join("unused.sock"))
        .output()?;
    assert!(!invalid.status.success());
    assert_eq!(fs::metadata(&page)?.permissions().mode() & 0o777, 0o644);
    let result = status()?;
    assert!(result.status.success());
    let data: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(data["data"]["summary"]["pending"], 1);
    assert_eq!(data["data"]["summary"]["unconfirmed"], 0);
    Ok(())
}
