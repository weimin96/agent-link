mod common;

use agentlink_domain::{DeviceId, RequestId, SessionId};
use agentlink_storage::{compute_request_digest, TargetStore};
use chrono::{Duration, Utc};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn thirty_five_day_output_is_gone_after_restart_but_receipt_survives() -> TestResult {
    let dir = common::PrivateDir::new()?;
    let path = dir.path().join("target.sqlite");
    let store = TargetStore::open_for_execution(&path)?;
    let peer = DeviceId::new();
    let session = SessionId::new();
    let request = RequestId::new();
    let digest = compute_request_digest("synthetic", &[]);
    let now = Utc::now();
    let (task, _) = store.register_task(peer, session, request, "synthetic", &digest, now)?;
    store.append_event(task.id, "process_started", 0, "spawn_confirmed", now)?;
    store.append_event(task.id, "stdout", 0, "secret", now)?;
    store.append_event(
        task.id,
        "stderr",
        6,
        "stale-arrival",
        now - Duration::days(35),
    )?;
    assert_eq!(store.read_output_page(task.id, 0, 64)?.data, "secret");
    drop(store);
    // Synthetic fixture: age a real SQLite task and its output without sleeping.
    let db = rusqlite::Connection::open(&path)?;
    let past = (now - Duration::days(35)).to_rfc3339();
    db.execute("UPDATE tasks SET created_at=?1", [&past])?;
    db.execute("UPDATE task_events SET created_at=?1", [&past])?;
    drop(db);
    let restarted = TargetStore::open_for_execution(&path)?;
    assert!(restarted.read_output_page(task.id, 0, 64)?.data.is_empty());
    assert!(restarted
        .read_events_after(task.id, 0, 32)?
        .iter()
        .all(|e| e.payload != "secret"));
    assert!(restarted
        .lookup_request(peer, session, request, &digest)?
        .is_some());
    assert!(restarted.task_receipt_facts(task.id)?.1.is_some());
    Ok(())
}

#[test]
fn failed_cleanup_retries_without_releasing_bytes_or_deleting_other_grants() -> TestResult {
    use agentlink_storage::TaskBinding;
    let dir = common::PrivateDir::new()?;
    let path = dir.path().join("target.sqlite");
    let store = TargetStore::open_for_execution(&path)?;
    let now = Utc::now();
    let until = now + Duration::minutes(3);
    let make = || -> Result<_, Box<dyn std::error::Error>> {
        let binding = TaskBinding {
            peer_key_sha256: "a".repeat(64),
            grant_epoch: SessionId::new(),
        };
        store.begin_output_grant(binding.grant_epoch, until)?;
        let (task, _) = store.register_bound_task(
            DeviceId::new(),
            SessionId::new(),
            RequestId::new(),
            "fixture",
            &compute_request_digest("fixture", &[]),
            now,
            &binding,
        )?;
        store.append_event(task.id, "process_started", 0, "spawn_confirmed", now)?;
        store.append_event(task.id, "stdout", 0, "fixture-A", now)?;
        store.append_event(task.id, "stderr", 9, "fixture-B", now)?;
        Ok((task, binding.grant_epoch))
    };
    let (target, epoch) = make()?;
    let (other, other_epoch) = make()?;
    let reader = TargetStore::open_for_inspection(&path)?;
    let raw = rusqlite::Connection::open(&path)?;
    raw.execute_batch("CREATE TRIGGER fixture_delete_failure BEFORE DELETE ON task_events BEGIN SELECT RAISE(ABORT,'synthetic cleanup failure'); END;")?;
    assert!(store.end_output_grant(epoch).is_err());
    assert!(store.refresh_output_grant(epoch, until).is_err());
    assert!(store.begin_output_grant(epoch, until).is_err());
    assert!(reader.read_output_page(target.id, 0, 64)?.data.is_empty());
    assert!(reader
        .read_events_after(target.id, 0, 32)?
        .iter()
        .all(|e| !e.payload.contains("fixture-")));
    store.append_event(target.id, "stdout", 18, "late-pipe", now)?;
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE payload='late-pipe'",
            [],
            |r| r.get(0)
        )?,
        0
    );
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE task_id=?1 AND kind IN ('stdout','stderr')",
            [target.id.to_string()],
            |r| r.get(0)
        )?,
        2
    );
    assert_eq!(
        reader.read_output_page(other.id, 0, 64)?.data,
        "fixture-Afixture-B"
    );
    raw.execute_batch("DROP TRIGGER fixture_delete_failure;")?;
    store.prune_expired_output()?;
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE task_id=?1 AND kind IN ('stdout','stderr')",
            [target.id.to_string()],
            |r| r.get(0)
        )?,
        0
    );
    assert!(store.task_receipt_facts(target.id)?.1.is_some());
    // Expiry gates inspection and writes before the next sweep without sleeping.
    raw.execute(
        "UPDATE task_output_grants SET until_ms=0 WHERE epoch=?1",
        [other_epoch.to_string()],
    )?;
    assert!(reader.read_output_page(other.id, 0, 64)?.data.is_empty());
    store.append_event(other.id, "stderr", 18, "late-expiry", now)?;
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE payload='late-expiry'",
            [],
            |r| r.get(0)
        )?,
        0
    );
    assert!(store.refresh_output_grant(other_epoch, until).is_err());
    Ok(())
}

#[test]
fn restart_ends_existing_grant_and_audit_lifetime_is_independent() -> TestResult {
    use agentlink_identity::{AuditEvent, AuditSink};
    use agentlink_storage::TaskBinding;
    let dir = common::PrivateDir::new()?;
    let path = dir.path().join("target.sqlite");
    let store = TargetStore::open_for_execution(&path)?;
    let now = Utc::now();
    let binding = TaskBinding {
        peer_key_sha256: "b".repeat(64),
        grant_epoch: SessionId::new(),
    };
    store.begin_output_grant(binding.grant_epoch, now + Duration::minutes(2))?;
    let (task, _) = store.register_bound_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        "digest",
        now,
        &binding,
    )?;
    store.append_event(task.id, "stdout", 0, "crash-body", now)?;
    for age in [2, 35] {
        store.record(AuditEvent {
            event_id: uuid::Uuid::new_v4(),
            actor: "fixture".into(),
            action: "task.start".into(),
            decision: "approved".into(),
            result: "ok".into(),
            at: now - Duration::days(age),
        })?;
    }
    drop(store);
    let restarted = TargetStore::open_for_execution(&path)?;
    assert!(restarted.read_output_page(task.id, 0, 64)?.data.is_empty());
    assert_eq!(restarted.list_audit_events(20)?.len(), 1);
    let raw = rusqlite::Connection::open(&path)?;
    assert_eq!(
        raw.query_row::<i64, _, _>("SELECT count(*) FROM audit", [], |r| r.get(0))?,
        1
    );
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE payload='crash-body'",
            [],
            |r| r.get(0)
        )?,
        0
    );
    Ok(())
}

#[test]
fn failing_even_the_durable_revoke_cannot_release_a_body_to_another_reader() -> TestResult {
    use agentlink_storage::TaskBinding;
    let dir = common::PrivateDir::new()?;
    let path = dir.path().join("target.sqlite");
    let store = TargetStore::open_for_execution(&path)?;
    let now = Utc::now();
    let binding = TaskBinding {
        peer_key_sha256: "c".repeat(64),
        grant_epoch: SessionId::new(),
    };
    let until = now + Duration::minutes(3);
    store.begin_output_grant(binding.grant_epoch, until)?;
    let (task, _) = store.register_bound_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "test",
        "digest",
        now,
        &binding,
    )?;
    store.append_event(task.id, "stdout", 0, "six123", now)?;
    let reader = TargetStore::open_for_inspection(&path)?;
    assert_eq!(reader.read_output_page(task.id, 0, 64)?.data, "six123");
    let raw = rusqlite::Connection::open(&path)?;
    raw.execute_batch("CREATE TRIGGER fixture_revoke_block BEFORE DELETE ON task_output_grants BEGIN SELECT RAISE(ABORT,'synthetic write failure'); END;")?;
    assert!(store.end_output_grant(binding.grant_epoch).is_err());
    // SQL still says live; independent OS lease already ended.
    assert_eq!(
        raw.query_row::<i64, _, _>("SELECT count(*) FROM task_output_grants", [], |r| r.get(0))?,
        1
    );
    assert!(reader.read_output_page(task.id, 0, 64)?.data.is_empty());
    assert!(reader
        .read_events_after(task.id, 0, 20)?
        .iter()
        .all(|e| e.kind != "stdout"));
    store.append_event(task.id, "stderr", 6, "late", now)?;
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE payload='late'",
            [],
            |r| r.get(0)
        )?,
        0
    );
    raw.execute_batch("DROP TRIGGER fixture_revoke_block")?;
    store.prune_expired_output()?;
    assert_eq!(
        raw.query_row::<i64, _, _>("SELECT count(*) FROM task_output_grants", [], |r| r.get(0))?,
        0
    );
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE kind IN ('stdout','stderr')",
            [],
            |r| r.get(0)
        )?,
        0
    );
    Ok(())
}

#[test]
fn legacy_inspection_and_upgrade_never_invent_an_output_grant() -> TestResult {
    let dir = common::PrivateDir::new()?;
    let path = dir.path().join("target.sqlite");
    let store = TargetStore::open_for_execution(&path)?;
    let now = Utc::now();
    let (task, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        "digest",
        now,
    )?;
    store.append_event(task.id, "stdout", 0, "old-body", now)?;
    drop(store);
    let raw = rusqlite::Connection::open(&path)?;
    raw.execute_batch("DROP VIEW readable_task_output; DROP TABLE task_output_grants;
        DROP INDEX idx_task_output_bodies; DROP INDEX idx_output_event_age;
        DROP INDEX idx_output_tombstone; DROP INDEX idx_output_epoch; DROP INDEX idx_target_audit_age;
        DELETE FROM schema_migrations WHERE version=10;")?;
    let inspect = TargetStore::open_for_inspection(&path)?;
    assert!(inspect.read_output_page(task.id, 0, 64)?.data.is_empty());
    assert!(inspect
        .read_events_after(task.id, 0, 20)?
        .iter()
        .all(|e| e.kind != "stdout"));
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE payload='old-body'",
            [],
            |r| r.get(0)
        )?,
        1
    );
    drop(inspect);
    let upgraded = TargetStore::open_for_execution(&path)?;
    assert!(upgraded.get_task(task.id)?.is_some());
    assert!(upgraded.read_output_page(task.id, 0, 64)?.data.is_empty());
    assert_eq!(
        raw.query_row::<i64, _, _>(
            "SELECT count(*) FROM task_events WHERE payload='old-body'",
            [],
            |r| r.get(0)
        )?,
        0
    );
    Ok(())
}
