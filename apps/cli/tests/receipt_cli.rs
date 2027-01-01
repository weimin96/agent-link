use agentlink_domain::{RequestId, SessionId};
use std::process::Command;

#[path = "support/private_dir.rs"]
mod private_dir;
use private_dir::PrivateDir;

#[test]
fn actual_cli_keeps_task_request_id_on_failed_dispatch() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("not-running.sock");
    let session = SessionId::new().to_string();
    let id = RequestId::new().to_string();
    let out = Command::new(env!("CARGO_BIN_EXE_agentlink"))
        .args([
            "--json",
            "action",
            "run",
            "build-check",
            "--session",
            &session,
            "--request-id",
            &id,
            "--socket",
        ])
        .arg(&path)
        .output()?;
    assert!(!out.status.success());
    let msg: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(msg["request_id"], id);
    assert_eq!(msg["ok"], false);
    assert!(String::from_utf8(out.stderr)?.contains(&id));
    let auto = Command::new(env!("CARGO_BIN_EXE_agentlink"))
        .args([
            "--json",
            "action",
            "run",
            "build-check",
            "--session",
            &session,
            "--socket",
        ])
        .arg(&path)
        .output()?;
    assert!(!auto.status.success());
    let msg: serde_json::Value = serde_json::from_slice(&auto.stdout)?;
    let id = msg["request_id"].as_str().ok_or("missing request id")?;
    RequestId::parse(id)?;
    assert!(String::from_utf8(auto.stderr)?.contains(id));
    Ok(())
}

#[test]
fn actual_history_cli_requires_exactly_one_lookup_identifier(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("not-running.sock");
    let session = SessionId::new().to_string();
    let id = RequestId::new().to_string();
    for selectors in [vec![], vec![id.as_str(), "--request-id", id.as_str()]] {
        let out = Command::new(env!("CARGO_BIN_EXE_agentlink"))
            .args(["task", "history", "--session", &session, "--socket"])
            .arg(&path)
            .args(selectors)
            .output()?;
        assert_eq!(out.status.code(), Some(2));
    }
    let by_request = Command::new(env!("CARGO_BIN_EXE_agentlink"))
        .args([
            "--json",
            "task",
            "history",
            "--request-id",
            &id,
            "--session",
            &session,
            "--socket",
        ])
        .arg(&path)
        .output()?;
    let response: serde_json::Value = serde_json::from_slice(&by_request.stdout)?;
    assert_eq!(response["ok"], false);
    let by_task = Command::new(env!("CARGO_BIN_EXE_agentlink"))
        .args([
            "--json",
            "task",
            "history",
            &id,
            "--session",
            &session,
            "--socket",
        ])
        .arg(&path)
        .output()?;
    let response: serde_json::Value = serde_json::from_slice(&by_task.stdout)?;
    assert_eq!(response["ok"], false);
    Ok(())
}

#[test]
fn doctor_strict_requires_a_relay() -> Result<(), Box<dyn std::error::Error>> {
    let out = Command::new(env!("CARGO_BIN_EXE_agentlink"))
        .args(["--json", "doctor", "--check"])
        .output()?;
    let report: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert!(!out.status.success());
    assert_eq!(report["data"]["ready"], false);
    assert_eq!(report["data"]["http_health_ok"], serde_json::Value::Null);
    Ok(())
}

#[test]
fn local_unknown_task_logs_do_not_create_database() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PrivateDir::new()?;
    let db = dir.path().join("missing.sqlite");
    let task = agentlink_domain::TaskId::new().to_string();
    for command in ["status", "logs"] {
        let out = Command::new(env!("CARGO_BIN_EXE_agentlink"))
            .args(["--json", "task", command, &task, "--db"])
            .arg(&db)
            .output()?;
        assert!(!out.status.success());
        assert!(!db.exists());
    }
    let store = agentlink_storage::TargetStore::open_for_execution(&db)?;
    drop(store);
    for args in [vec![], vec!["--jsonl"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_agentlink"))
            .args(["--json", "task", "logs", &task, "--db"])
            .arg(&db)
            .args(args)
            .output()?;
        assert_eq!(out.status.code(), Some(2));
    }
    Ok(())
}

#[test]
fn local_follow_drains_terminal_utf8_and_jsonl_by_cursor() -> Result<(), Box<dyn std::error::Error>>
{
    use agentlink_domain::{DeviceId, TaskState};
    use agentlink_storage::{compute_request_digest, TargetStore};
    let dir = PrivateDir::new()?;
    let db = dir.path().join("target.sqlite");
    let store = TargetStore::open_for_execution(&db)?;
    let now = chrono::Utc::now();
    let digest = compute_request_digest("fixture", &[]);
    let (record, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        &digest,
        now,
    )?;
    let accepted = store.approve_task(record.id, &digest, now)?;
    let running = store.claim_for_execution(accepted.id, accepted.revision, now)?;
    store.append_event(running.id, "stdout", 0, "中文", now)?;
    store.transition_state(
        running.id,
        running.revision,
        TaskState::Succeeded,
        Some(0),
        now,
    )?;
    let id = running.id.to_string();
    let cli = env!("CARGO_BIN_EXE_agentlink");
    let out = Command::new(cli)
        .args(["task", "logs", &id, "--db"])
        .arg(&db)
        .args(["--follow", "--limit", "1"])
        .output()?;
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout)?, "中文");
    let out = Command::new(cli)
        .args(["task", "logs", &id, "--db"])
        .arg(&db)
        .args(["--follow", "--jsonl", "--limit", "1"])
        .output()?;
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = String::from_utf8(out.stdout)?
        .lines()
        .map(serde_json::from_str::<agentlink_storage::TaskEvent>)
        .collect::<Result<Vec<_>, _>>()?;
    assert!(rows.windows(2).all(|p| p[0].seq < p[1].seq));
    assert!(rows.iter().any(|e| e.payload == "中文"));
    Ok(())
}

#[test]
fn actual_cli_expired_body_is_hidden_before_cleanup_in_plain_jsonl_and_follow_modes(
) -> Result<(), Box<dyn std::error::Error>> {
    use agentlink_domain::{DeviceId, TaskState};
    use agentlink_storage::{compute_request_digest, TargetStore};
    let dir = PrivateDir::new()?;
    let db = dir.path().join("target.sqlite");
    let store = TargetStore::open_for_execution(&db)?;
    let now = chrono::Utc::now();
    let digest = compute_request_digest("fixture", &[]);
    let (task, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        &digest,
        now,
    )?;
    let accepted = store.approve_task(task.id, &digest, now)?;
    let running = store.claim_for_execution(task.id, accepted.revision, now)?;
    store.append_event(task.id, "stdout", 0, "SYNTHETIC-RETENTION-CANARY", now)?;
    store.transition_state(
        task.id,
        running.revision,
        TaskState::Succeeded,
        Some(0),
        now,
    )?;
    let sql = rusqlite::Connection::open(&db)?;
    // Age only the chunk. Even if the task receipt is new and no cleanup or
    // migration has run, a separately launched read-only inspector must deny it.
    sql.execute(
        "UPDATE task_events SET created_at=?1 WHERE kind='stdout'",
        [(now - chrono::Duration::days(35)).to_rfc3339()],
    )?;
    let id = task.id.to_string();
    for extra in [
        vec![],
        vec!["--jsonl"],
        vec!["--follow"],
        vec!["--follow", "--jsonl"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_agentlink"))
            .args(["task", "logs", &id, "--db"])
            .arg(&db)
            .args(&extra)
            .output()?;
        assert!(out.status.success());
        let stdout = String::from_utf8(out.stdout)?;
        assert!(!stdout.contains("SYNTHETIC-RETENTION-CANARY"));
        if extra.contains(&"--jsonl") {
            assert!(stdout.contains("succeeded"));
        } else {
            assert!(stdout.is_empty());
        }
    }
    Ok(())
}

#[test]
fn actual_cli_revoke_hides_output_even_with_sqlite_writer_held(
) -> Result<(), Box<dyn std::error::Error>> {
    use agentlink_domain::DeviceId;
    use agentlink_storage::{TargetStore, TaskBinding};
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    let dir = PrivateDir::new()?;
    let db = dir.path().join("target.sqlite");
    let store = Arc::new(TargetStore::open_for_execution(&db)?);
    let epoch = SessionId::new();
    let now = chrono::Utc::now();
    store.begin_output_grant(epoch, now + chrono::Duration::minutes(2))?;
    let (task, _) = store.register_bound_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        "digest",
        now,
        &TaskBinding {
            peer_key_sha256: "f".repeat(64),
            grant_epoch: epoch,
        },
    )?;
    store.append_event(task.id, "stdout", 0, "SYNTHETIC-LIVE-CANARY", now)?;
    let logs = || {
        Command::new(env!("CARGO_BIN_EXE_agentlink"))
            .args(["task", "logs", &task.id.to_string(), "--db"])
            .arg(&db)
            .output()
    };
    let live = logs()?;
    assert!(live.status.success());
    assert_eq!(live.stdout, b"SYNTHETIC-LIVE-CANARY");
    // A separate real SQLite writer prevents updating/deleting the DB grant.
    let raw = rusqlite::Connection::open(&db)?;
    raw.execute_batch("BEGIN IMMEDIATE")?;
    let owner = store.clone();
    let revoke = std::thread::spawn(move || owner.end_output_grant(epoch));
    let observer = TargetStore::open_for_inspection(&db)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !observer.read_output_page(task.id, 0, 64)?.data.is_empty() {
        if Instant::now() >= deadline {
            return Err("did not revoke prior to SQLite write".into());
        }
        std::thread::yield_now();
    }
    let denied = logs()?;
    assert!(denied.status.success());
    assert!(denied.stdout.is_empty());
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE payload='SYNTHETIC-LIVE-CANARY'",
            [],
            |r| r.get(0)
        )?,
        1
    );
    raw.execute_batch("ROLLBACK")?;
    revoke.join().map_err(|_| "revoke worker failed")??;
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE payload='SYNTHETIC-LIVE-CANARY'",
            [],
            |r| r.get(0)
        )?,
        0
    );
    Ok(())
}

#[test]
fn canonical_binary_and_version_receipt_use_agentlink_name(
) -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_agentlink"))
        .arg("--version")
        .output()?;
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout)?.trim(),
        concat!("agentlink ", env!("CARGO_PKG_VERSION"))
    );
    let output = Command::new(env!("CARGO_BIN_EXE_agentlink"))
        .args(["version", "--json"])
        .output()?;
    assert!(output.status.success());
    let data: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(data["data"]["name"], "agentlink");
    assert_eq!(data["data"]["version"], env!("CARGO_PKG_VERSION"));
    let dir = tempfile::tempdir()?;
    #[cfg(windows)]
    let alias = dir.path().join("devbridge.exe");
    #[cfg(not(windows))]
    let alias = dir.path().join("devbridge");
    // Packaging uses identical signed executable copies for old names.
    std::fs::copy(env!("CARGO_BIN_EXE_agentlink"), &alias)?;
    let old_version = Command::new(&alias).arg("--version").output()?;
    assert!(old_version.status.success());
    assert_eq!(
        String::from_utf8(old_version.stdout)?.trim(),
        concat!("devbridge ", env!("CARGO_PKG_VERSION"))
    );
    let old_json = Command::new(&alias).args(["version", "--json"]).output()?;
    assert!(old_json.status.success());
    let old_data: serde_json::Value = serde_json::from_slice(&old_json.stdout)?;
    assert_eq!(old_data["data"]["name"], "devbridge");
    let out = Command::new(alias)
        .args(["session", "list", "--help"])
        .output()?;
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout)?.contains("--socket"));
    Ok(())
}

#[test]
fn local_task_database_default_preserves_prior_history() -> Result<(), Box<dyn std::error::Error>> {
    let work = tempfile::tempdir()?;
    let help = || -> Result<String, Box<dyn std::error::Error>> {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_agentlink"))
            .current_dir(work.path())
            .args(["task", "status", "--help"])
            .output()?;
        assert!(output.status.success());
        Ok(String::from_utf8(output.stdout)?)
    };
    assert!(help()?.contains(".agentlink-local/target.sqlite"));
    let legacy = work.path().join(".devbridge-local");
    std::fs::create_dir(&legacy)?;
    let file = legacy.join("target.sqlite");
    std::fs::write(&file, b"legacy history sentinel")?;
    assert!(help()?.contains(".devbridge-local/target.sqlite"));
    assert_eq!(std::fs::read(&file)?, b"legacy history sentinel");
    assert!(!work.path().join(".agentlink-local").exists());
    Ok(())
}
