#![cfg(unix)]

use agentlink_domain::{DeviceId, ErrorCode, RequestId, SessionId, TaskId, TaskState};
use agentlink_storage::{compute_request_digest, TargetStore};
use chrono::Utc;
use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
fn make_record(
    store: &TargetStore,
    state: TaskState,
) -> Result<TaskId, Box<dyn std::error::Error>> {
    let digest = compute_request_digest("fixture", &[]);
    let (record, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        &digest,
        Utc::now(),
    )?;
    if state == TaskState::AwaitingApproval {
        return Ok(record.id);
    }
    let approved = store.approve_task(record.id, &digest, Utc::now())?;
    if state == TaskState::Accepted {
        return Ok(record.id);
    }
    let running = store.claim_for_execution(approved.id, approved.revision, Utc::now())?;
    if state != TaskState::Running {
        store.transition_state(running.id, running.revision, state, Some(0), Utc::now())?;
    }
    Ok(record.id)
}

#[test]
#[ignore = "subprocess fixture; invoked by actual crash recovery test"]
fn execution_owner_child() -> TestResult {
    let db = std::env::var_os("AGENTLINK_TEST_DB").ok_or("fixture db missing")?;
    let ready = std::env::var_os("AGENTLINK_TEST_READY").ok_or("fixture ready missing")?;
    let store = TargetStore::open_for_execution(Path::new(&db))?;
    let states = [
        TaskState::AwaitingApproval,
        TaskState::Accepted,
        TaskState::Running,
        TaskState::Cancelling,
        TaskState::Succeeded,
    ];
    let ids = states
        .iter()
        .map(|s| make_record(&store, *s))
        .collect::<Result<Vec<_>, _>>()?;
    let text = ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let ready = std::path::PathBuf::from(ready);
    let staged = ready.with_extension("tmp");
    std::fs::write(&staged, text)?;
    std::fs::rename(staged, ready)?;
    // The parent kills this actual process while the ownership lease is held.
    loop {
        thread::park();
    }
}

#[test]
fn task_owner_crash_recovers_uncertainty_without_replaying_or_rewriting_terminal_rows() -> TestResult
{
    let dir = tempfile::tempdir()?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let db = dir.path().join("target.sqlite");
    let ready = dir.path().join("ready");
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "execution_owner_child"])
        .env("AGENTLINK_TEST_DB", &db)
        .env("AGENTLINK_TEST_READY", &ready)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let observed = (|| -> TestResult {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            if child.try_wait()?.is_some() {
                return Err("fixture owner exited".into());
            }
            if Instant::now() >= deadline {
                return Err("fixture owner timeout".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        let err = TargetStore::open_for_execution(&db)
            .err()
            .ok_or("second owner admitted")?;
        assert_eq!(err.code(), ErrorCode::RequestConflict);
        let ids = std::fs::read_to_string(&ready)?
            .lines()
            .map(TaskId::parse)
            .collect::<Result<Vec<_>, _>>()?;
        let reader = TargetStore::open(&db)?;
        assert_eq!(
            reader
                .get_task(ids[2])?
                .ok_or("missing running record")?
                .state,
            TaskState::Running
        );
        Ok(())
    })();
    let _ = child.kill();
    child.wait()?;
    observed?;
    let ids = std::fs::read_to_string(&ready)?
        .lines()
        .map(TaskId::parse)
        .collect::<Result<Vec<_>, _>>()?;
    let recovered = TargetStore::open_for_execution(&db)?;
    let expected = [
        TaskState::Expired,
        TaskState::Unknown,
        TaskState::Unknown,
        TaskState::Unknown,
        TaskState::Succeeded,
    ];
    for (id, state) in ids.iter().zip(expected) {
        let row = recovered.get_task(*id)?.ok_or("missing recovery row")?;
        assert_eq!(row.state, state);
        let events = recovered.read_events_after(*id, 0, 100)?;
        if !state.is_terminal() || state == TaskState::Expired {
            assert!(events.iter().any(|event| event.kind == "owner_restart"));
        } else {
            assert!(!events.iter().any(|event| event.kind == "owner_restart"));
        }
    }
    drop(recovered);
    let recovered_again = TargetStore::open_for_execution(&db)?;
    let count = recovered_again
        .read_events_after(ids[2], 0, 100)?
        .iter()
        .filter(|e| e.kind == "owner_restart")
        .count();
    assert_eq!(count, 1);
    Ok(())
}

#[test]
fn recovery_transaction_failure_rejects_execution_owner_and_can_retry() -> TestResult {
    let dir = tempfile::tempdir()?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let db = dir.path().join("target.sqlite");
    let owner = TargetStore::open_for_execution(&db)?;
    let id = make_record(&owner, TaskState::Running)?;
    drop(owner);
    let fault = rusqlite::Connection::open(&db)?;
    fault.execute_batch("CREATE TRIGGER stop_recovery BEFORE UPDATE ON tasks WHEN NEW.state='unknown' BEGIN SELECT RAISE(ABORT,'fixture recovery failure'); END;")?;
    assert!(TargetStore::open_for_execution(&db).is_err());
    assert_eq!(
        TargetStore::open(&db)?
            .get_task(id)?
            .ok_or("missing task")?
            .state,
        TaskState::Running
    );
    fault.execute_batch("DROP TRIGGER stop_recovery;")?;
    let owner = TargetStore::open_for_execution(&db)?;
    assert_eq!(
        owner.get_task(id)?.ok_or("missing task")?.state,
        TaskState::Unknown
    );
    Ok(())
}
