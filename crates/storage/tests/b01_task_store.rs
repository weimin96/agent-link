use chrono::Utc;
use devbridge_domain::{DeviceId, ErrorCode, RequestId, SessionId, TaskState};
use devbridge_storage::{compute_request_digest, RegistrationOutcome, TargetStore};
use std::sync::{Arc, Barrier};
use std::thread;
use tempfile::TempDir;

mod common;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn concurrent_identical_submissions_produce_exactly_one_task() -> TestResult {
    let dir = TempDir::new()?;
    let store = Arc::new(TargetStore::open(&dir.path().join("target.sqlite"))?);
    let peer = DeviceId::new();
    let session = SessionId::new();
    let req_id = RequestId::new();
    let digest = compute_request_digest("build-check", &["--release".to_owned()]);

    let threads = 16;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for _ in 0..threads {
        let s = Arc::clone(&store);
        let b = Arc::clone(&barrier);
        let d = digest.clone();
        handles.push(thread::spawn(move || {
            b.wait();
            s.register_task(peer, session, req_id, "build-check", &d, Utc::now())
        }));
    }

    let mut created_count = 0usize;
    let mut dedup_count = 0usize;
    let mut observed_id = None;

    for h in handles {
        let (record, outcome) = h.join().map_err(|_| "thread panicked")??;
        match observed_id {
            None => observed_id = Some(record.id),
            Some(first) => assert_eq!(first, record.id),
        }
        match outcome {
            RegistrationOutcome::Created => created_count += 1,
            RegistrationOutcome::Deduplicated => dedup_count += 1,
        }
    }

    assert_eq!(created_count, 1);
    assert_eq!(dedup_count, threads - 1);

    // 同 request_id 但参数摘要不同 -> 必须返回 RequestConflict
    let different_digest = compute_request_digest("build-check", &["--tampered".to_owned()]);
    let conflict = store
        .register_task(
            peer,
            session,
            req_id,
            "build-check",
            &different_digest,
            Utc::now(),
        )
        .err();
    assert_eq!(conflict.map(|e| e.code()), Some(ErrorCode::RequestConflict));
    Ok(())
}

#[test]
fn approval_binding_single_launch_claim_and_event_cursor() -> TestResult {
    let dir = TempDir::new()?;
    let store = TargetStore::open(&dir.path().join("target.sqlite"))?;
    let peer = DeviceId::new();
    let session = SessionId::new();
    let req_id = RequestId::new();
    let digest = compute_request_digest("diag-summary", &[]);
    let now = Utc::now();

    let (task, _) = store.register_task(peer, session, req_id, "diag-summary", &digest, now)?;

    // 审批摘要不匹配必须拒绝
    let bad_approve = store.approve_task(task.id, "wrong-digest", now).err();
    assert_eq!(
        bad_approve.map(|e| e.code()),
        Some(ErrorCode::RequestConflict)
    );

    // 正确审批绑定
    let accepted = store.approve_task(task.id, &digest, now)?;
    assert_eq!(accepted.state, TaskState::Accepted);

    // 条件更新领取启动权：第一次成功，第二次同版本必须冲突
    let running = store.claim_for_execution(accepted.id, accepted.revision, now)?;
    assert_eq!(running.state, TaskState::Running);
    let double_claim = store
        .claim_for_execution(accepted.id, accepted.revision, now)
        .err();
    assert_eq!(
        double_claim.map(|e| e.code()),
        Some(ErrorCode::RequestConflict)
    );

    // 事件游标与分页日志
    store.append_event(running.id, "stdout", 0, "hello ", now)?;
    store.append_event(running.id, "stdout", 6, "devbridge!", now)?;
    let done = store.transition_state(
        running.id,
        running.revision,
        TaskState::Succeeded,
        Some(0),
        now,
    )?;
    assert_eq!(done.exit_code, Some(0));

    let events = store.read_events_after(running.id, 0, 100)?;
    assert!(events.len() >= 5);

    let page1 = store.read_output_page(running.id, 0, 6)?;
    assert_eq!(page1.data, "hello ");
    assert_eq!(page1.next_offset, 6);
    let page2 = store.read_output_page(running.id, page1.next_offset, 100)?;
    assert_eq!(page2.data, "devbridge!");
    Ok(())
}

#[test]
fn utf8_chinese_pagination_never_emits_replacement_chars_and_cursor_advances() -> TestResult {
    let dir = TempDir::new()?;
    let store = TargetStore::open(&dir.path().join("target.sqlite"))?;
    let peer = DeviceId::new();
    let session = SessionId::new();
    let digest = compute_request_digest("utf8-test", &[]);
    let now = Utc::now();

    let (task, _) =
        store.register_task(peer, session, RequestId::new(), "utf8-test", &digest, now)?;
    let accepted = store.approve_task(task.id, &digest, now)?;
    let running = store.claim_for_execution(accepted.id, accepted.revision, now)?;

    store.append_event(running.id, "stdout", 0, "中文", now)?;

    // 单字节 limit 读取时，必须对齐完整 UTF-8 字符而不产生 U+FFFD ()
    let mut offset = 0u64;
    let mut rebuilt = String::new();
    for _ in 0..10 {
        let page = store.read_output_page(running.id, offset, 1)?;
        assert!(
            !page.data.contains('\u{FFFD}'),
            "got replacement char: {:?}",
            page.data
        );
        if page.data.is_empty() {
            break;
        }
        rebuilt.push_str(&page.data);
        assert!(page.next_offset > offset);
        offset = page.next_offset;
    }
    assert_eq!(rebuilt, "中文");

    // 2 字节 limit 同样无乱码
    let p1 = store.read_output_page(running.id, 0, 2)?;
    let p2 = store.read_output_page(running.id, p1.next_offset, 2)?;
    assert_eq!(format!("{}{}", p1.data, p2.data), "中文");

    // 验证 read_events_after 使用非零 seq 游标正确前进
    let first_batch = store.read_events_after(running.id, 0, 2)?;
    assert_eq!(first_batch.len(), 2);
    let last_seq = first_batch.last().map_or(0, |e| e.seq);
    let second_batch = store.read_events_after(running.id, last_seq, 10)?;
    assert!(!second_batch.is_empty());
    assert!(second_batch.iter().all(|e| e.seq > last_seq));
    Ok(())
}

#[test]
fn task_grants_are_durable_and_never_backfilled() -> TestResult {
    use devbridge_storage::TaskBinding;
    let dir = TempDir::new()?;
    let db = dir.path().join("target.sqlite");
    let peer = DeviceId::new();
    let session = SessionId::new();
    let request = RequestId::new();
    let digest = compute_request_digest("build", &[]);
    let binding = TaskBinding {
        peer_key_sha256: "a".repeat(64),
        grant_epoch: SessionId::new(),
    };
    let id;
    let legacy_id;
    {
        let store = TargetStore::open(&db)?;
        let (task, outcome) = store.register_bound_task(
            peer,
            session,
            request,
            "build",
            &digest,
            Utc::now(),
            &binding,
        )?;
        assert_eq!(outcome, RegistrationOutcome::Created);
        id = task.id;
        let (duplicate, outcome) = store.register_bound_task(
            peer,
            session,
            request,
            "build",
            &digest,
            Utc::now(),
            &binding,
        )?;
        assert_eq!(outcome, RegistrationOutcome::Deduplicated);
        assert_eq!(duplicate.id, id);
        let legacy_request = RequestId::new();
        legacy_id = store
            .register_task(peer, session, legacy_request, "build", &digest, Utc::now())?
            .0
            .id;
        assert!(store
            .register_bound_task(
                peer,
                session,
                legacy_request,
                "build",
                &digest,
                Utc::now(),
                &binding
            )
            .is_err());
    }
    let store = TargetStore::open(&db)?;
    assert_eq!(store.get_task_binding(id)?, Some(binding.clone()));
    assert!(store.get_task_binding(legacy_id)?.is_none());
    let next = TaskBinding {
        grant_epoch: SessionId::new(),
        ..binding.clone()
    };
    assert_eq!(
        store
            .lookup_bound_request(peer, session, request, &digest, &next)
            .err()
            .ok_or("expected request conflict")?
            .code(),
        ErrorCode::RequestConflict
    );
    assert_eq!(
        store
            .lookup_bound_request(peer, SessionId::new(), request, &digest, &next)
            .err()
            .ok_or("expected request conflict")?
            .code(),
        ErrorCode::RequestConflict
    );
    let impostor = TaskBinding {
        peer_key_sha256: "b".repeat(64),
        ..binding
    };
    assert!(store
        .lookup_bound_request(peer, session, request, &digest, &impostor)
        .is_err());
    Ok(())
}

#[test]
fn v1_task_store_migrates_without_inventing_authentication() -> TestResult {
    let dir = TempDir::new()?;
    let path = dir.path().join("old.sqlite");
    let peer = DeviceId::new();
    let session = SessionId::new();
    let request = RequestId::new();
    let digest = compute_request_digest("legacy", &[]);
    let task = {
        let store = TargetStore::open(&path)?;
        store
            .register_task(peer, session, request, "legacy", &digest, Utc::now())?
            .0
    };
    // Recreate exact v1 shape on a synthetic database with existing task data.
    let connection = rusqlite::Connection::open(&path)?;
    connection.execute_batch("DROP TABLE task_execution_bindings; DROP INDEX idx_tasks_peer_request; DELETE FROM schema_migrations WHERE version=2;")?;
    drop(connection);
    let migrated = TargetStore::open(&path)?;
    assert_eq!(migrated.get_task(task.id)?.map(|t| t.id), Some(task.id));
    assert!(migrated.get_task_binding(task.id)?.is_none());
    let binding = devbridge_storage::TaskBinding {
        peer_key_sha256: "c".repeat(64),
        grant_epoch: SessionId::new(),
    };
    assert!(migrated
        .register_bound_task(
            peer,
            session,
            request,
            "legacy",
            &digest,
            Utc::now(),
            &binding
        )
        .is_err());
    Ok(())
}

#[test]
fn lost_receipt_lookup_matches_exact_request_and_authenticated_previous_grant() -> TestResult {
    use devbridge_storage::TaskBinding;
    let dir = TempDir::new()?;
    let store = TargetStore::open(&dir.path().join("receipt.sqlite"))?;
    let peer = DeviceId::new();
    let session = SessionId::new();
    let request = RequestId::new();
    let digest = compute_request_digest("build", &[]);
    let past = TaskBinding {
        peer_key_sha256: "e".repeat(64),
        grant_epoch: SessionId::new(),
    };
    let task = store
        .register_bound_task(peer, session, request, "build", &digest, Utc::now(), &past)?
        .0;
    let fresh = TaskBinding {
        grant_epoch: SessionId::new(),
        ..past.clone()
    };
    assert_eq!(
        store.find_historical_task_by_request(peer, request, &fresh)?,
        Some(task.id)
    );
    assert_eq!(
        store.find_historical_task_by_request(peer, request, &past)?,
        None
    );
    assert_eq!(
        store.find_historical_task_by_request(DeviceId::new(), request, &fresh)?,
        None
    );
    let spoof = TaskBinding {
        peer_key_sha256: "f".repeat(64),
        ..fresh.clone()
    };
    assert_eq!(
        store.find_historical_task_by_request(peer, request, &spoof)?,
        None
    );
    let legacy_req = RequestId::new();
    store.register_task(peer, session, legacy_req, "build", &digest, Utc::now())?;
    assert_eq!(
        store.find_historical_task_by_request(peer, legacy_req, &fresh)?,
        None
    );
    assert_eq!(
        store.find_historical_task_by_request(peer, RequestId::new(), &fresh)?,
        None
    );
    Ok(())
}

#[test]
fn indexed_output_preserves_legacy_bytes_and_uses_range_seek() -> TestResult {
    let dir = common::PrivateDir::new()?;
    let path = dir.path().join("private.sqlite");
    let now = Utc::now();
    let task = {
        let store = TargetStore::open_for_execution(&path)?;
        let task = store
            .register_task(
                DeviceId::new(),
                SessionId::new(),
                RequestId::new(),
                "logs",
                &compute_request_digest("logs", &[]),
                now,
            )?
            .0;
        // Deliberately inaccurate legacy event offsets must not change the
        // concatenated text contract or reorder stdout/stderr.
        store.append_event(task.id, "stdout", 400, "中", now)?;
        store.append_event(task.id, "stderr", 1, "😀", now)?;
        store.append_event(task.id, "state_changed", 0, "ignored", now)?;
        store.append_event(task.id, "stdout", 0, "文", now)?;
        store.append_event(task.id, "stdout", 0, "", now)?;
        store.append_event(task.id, "output_truncated", 10, "marker", now)?;
        task
    };
    let conn = rusqlite::Connection::open(&path)?;
    conn.execute_batch(
        "DROP TRIGGER task_output_end_after_insert;
        DROP INDEX idx_task_output_end; DROP INDEX idx_task_output_truncated;
        ALTER TABLE task_events DROP COLUMN output_end;
        DELETE FROM schema_migrations WHERE version=6;",
    )?;
    drop(conn);
    let inspect = TargetStore::open_for_inspection(&path)?;
    let old = inspect.read_output_page(task.id, 0, 100)?;
    assert_eq!(old.data, "中😀文");
    assert_eq!(old.total_bytes, 10);
    drop(inspect);
    let conn = rusqlite::Connection::open(&path)?;
    let version: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=6)",
        [],
        |r| r.get(0),
    )?;
    assert!(!version);
    drop(conn);
    let store = TargetStore::open(&path)?;
    assert_eq!(store.read_output_page(task.id, 0, 100)?, old);
    let page = store.read_output_page(task.id, 1, 1)?;
    assert_eq!(
        (page.offset, page.next_offset, page.data.as_str()),
        (3, 7, "😀")
    );
    let end = store.read_output_page(task.id, 9, 1)?;
    assert_eq!(
        (
            end.offset,
            end.next_offset,
            end.total_bytes,
            end.data.as_str()
        ),
        (10, 10, 10, "")
    );
    let beyond = store.read_output_page(task.id, u64::MAX, 16)?;
    assert_eq!(
        (beyond.offset, beyond.next_offset, beyond.total_bytes),
        (10, 10, 10)
    );
    // Legacy writers still omit the private index column; the trigger keeps
    // the index coherent atomically even after a binary rollback.
    let conn = rusqlite::Connection::open(&path)?;
    conn.execute(
        "INSERT INTO task_events(task_id,seq,kind,offset_bytes,payload,created_at)
        VALUES(?1,100,'stderr',0,'tail',?2)",
        rusqlite::params![task.id.to_string(), now.to_rfc3339()],
    )?;
    let page = store.read_output_page(task.id, 10, 100)?;
    assert_eq!((page.data.as_str(), page.total_bytes), ("tail", 14));
    let sql = "EXPLAIN QUERY PLAN SELECT payload,output_end FROM task_events
        WHERE task_id=?1 AND output_end IS NOT NULL AND output_end>?2 ORDER BY output_end,seq";
    let plan = conn
        .prepare(sql)?
        .query_map(rusqlite::params![task.id.to_string(), 10], |r| {
            r.get::<_, String>(3)
        })?
        .collect::<Result<Vec<_>, _>>()?
        .join(" ");
    assert!(
        plan.contains("idx_task_output_end") && plan.contains("output_end>?"),
        "{plan}"
    );
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    Ok(())
}

#[test]
fn task_event_cursor_migration_preserves_events_and_unique_lookup() -> TestResult {
    let dir = TempDir::new()?;
    let path = dir.path().join("target.sqlite");
    let now = Utc::now();
    let store = TargetStore::open(&path)?;
    let db = rusqlite::Connection::open(&path)?;
    let v11 = || {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=11)",
            [],
            |r| r.get::<_, bool>(0),
        )
    };
    let indexes = || {
        db.prepare("SELECT name FROM pragma_index_list('task_events') ORDER BY name")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()
    };
    assert!(v11()?, "fresh schema missing v11");
    let final_indexes = indexes()?;
    assert!(!final_indexes.iter().any(|x| x == "idx_task_events_cursor"));
    assert!(final_indexes
        .iter()
        .any(|x| x == "idx_task_process_started"));
    let (task, _) = store.register_task(
        DeviceId::new(),
        SessionId::new(),
        RequestId::new(),
        "fixture",
        &compute_request_digest("fixture", &[]),
        now,
    )?;
    store.append_event(task.id, "fixture", 0, "A", now)?;
    store.append_event(task.id, "fixture", 0, "B", now)?;
    let events = store.read_events_after(task.id, 0, 50)?;
    let cursor = events
        .iter()
        .find(|e| e.payload == "A")
        .ok_or("missing event A")?
        .seq;
    drop(store);

    // Recreate the previous schema including the redundant index, not just the version marker.
    db.execute_batch(
        "DELETE FROM schema_migrations WHERE version=11;
        CREATE INDEX idx_task_events_cursor ON task_events(task_id,seq);",
    )?;
    db.execute_batch(
        "CREATE TRIGGER fixture_interrupt BEFORE INSERT ON schema_migrations WHEN NEW.version=11
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )?;
    assert!(TargetStore::open(&path).is_err());
    assert!(!v11()?);
    assert!(indexes()?.iter().any(|x| x == "idx_task_events_cursor"));
    db.execute_batch("DROP TRIGGER fixture_interrupt")?;
    let upgraded = TargetStore::open(&path)?;
    assert!(v11()?);
    assert_eq!(indexes()?, final_indexes);
    let page = upgraded.read_events_after(task.id, cursor, 1)?;
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].payload, "B");
    let task_id = task.id.to_string();
    let plan: String = db.query_row("EXPLAIN QUERY PLAN SELECT seq, kind, offset_bytes, payload, created_at FROM task_events
        WHERE task_id=?1 AND seq>?2 AND (?4 OR kind NOT IN ('stdout','stderr')) ORDER BY seq LIMIT ?3",
        rusqlite::params![task_id, cursor, 1, false], |r| r.get(3))?;
    assert!(
        plan.contains("SEARCH") && plan.contains("sqlite_autoindex_task_events_"),
        "{plan}"
    );
    let err = db.execute("INSERT INTO task_events(task_id,seq,kind,payload,created_at) VALUES(?1,?2,'fixture','same-seq',datetime('now'))",
        rusqlite::params![task_id, cursor]).err().ok_or("task seq must remain unique")?;
    assert_eq!(
        err.sqlite_error().map(|e| e.extended_code),
        Some(rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
    );
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
        "ok"
    );
    Ok(())
}
