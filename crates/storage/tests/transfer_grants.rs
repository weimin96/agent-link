use devbridge_domain::{DeviceId, RequestId, SessionId};
use devbridge_storage::{TargetStore, TaskBinding, TransferGrant, TransferGrantState};

mod common;

#[test]
fn transfer_grant_is_private_exact_and_adoption_is_cas() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("target.sqlite");
    let peer = DeviceId::new();
    let old = TaskBinding {
        peer_key_sha256: "a".repeat(64),
        grant_epoch: SessionId::new(),
    };
    let fresh = TaskBinding {
        grant_epoch: SessionId::new(),
        ..old.clone()
    };
    let grant = TransferGrant {
        transfer_id: RequestId::new(),
        peer_id: peer,
        binding: old.clone(),
        root_sha256: "b".repeat(64),
        root_id: "PROJECT".to_owned(),
        relative_path: "fixture.bin".to_owned(),
        expected_size: 9,
        expected_sha256: "c".repeat(64),
        existing_sha256: None,
        state: TransferGrantState::Staged,
        revision: 1,
        expires_at_epoch: chrono::Utc::now().timestamp() + 24 * 60 * 60,
    };
    {
        let store = TargetStore::open(&db)?;
        store.register_transfer_grant(&grant)?;
        assert!(store.register_transfer_grant(&grant).is_err());
    }
    let store = TargetStore::open(&db)?;
    let spoof = TaskBinding {
        peer_key_sha256: "d".repeat(64),
        ..fresh.clone()
    };
    assert!(store
        .lookup_resume_grant(grant.transfer_id, peer, &spoof, &grant.root_sha256)?
        .is_none());
    assert!(store
        .lookup_resume_grant(
            grant.transfer_id,
            DeviceId::new(),
            &fresh,
            &grant.root_sha256
        )?
        .is_none());
    assert!(store
        .lookup_resume_grant(grant.transfer_id, peer, &fresh, &"e".repeat(64))?
        .is_none());
    assert!(store
        .lookup_resume_grant(grant.transfer_id, peer, &old, &grant.root_sha256)?
        .is_none());
    let saved = store
        .lookup_resume_grant(grant.transfer_id, peer, &fresh, &grant.root_sha256)?
        .ok_or("missing grant")?;
    assert_eq!(saved, grant);
    let adopted = store.adopt_transfer_grant(&saved, &fresh)?;
    assert_eq!(adopted.binding, fresh);
    assert!(store.adopt_transfer_grant(&saved, &fresh).is_err());
    store.transition_transfer_grant(&adopted, TransferGrantState::Committed)?;
    let newer = TaskBinding {
        grant_epoch: SessionId::new(),
        ..fresh
    };
    assert!(store
        .lookup_resume_grant(grant.transfer_id, peer, &newer, &grant.root_sha256)?
        .is_none());
    Ok(())
}

#[test]
fn v2_inspection_never_migrates_and_v3_upgrade_keeps_task_records(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = common::PrivateDir::new()?;
    let db = dir.path().join("private.sqlite");
    let task = {
        let store = TargetStore::open_for_execution(&db)?;
        let digest = devbridge_storage::compute_request_digest("fixture", &[]);
        store
            .register_task(
                DeviceId::new(),
                SessionId::new(),
                RequestId::new(),
                "fixture",
                &digest,
                chrono::Utc::now(),
            )?
            .0
    };
    let conn = rusqlite::Connection::open(&db)?;
    conn.execute_batch(
        "DROP TABLE transfer_grants; DELETE FROM schema_migrations WHERE version=3;",
    )?;
    drop(conn);
    let inspect = TargetStore::open_for_inspection(&db)?;
    assert!(inspect.local_transfer_grants(&"a".repeat(64))?.is_empty());
    drop(inspect);
    let conn = rusqlite::Connection::open(&db)?;
    let v3: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=3)",
        [],
        |r| r.get(0),
    )?;
    assert!(!v3);
    drop(conn);
    let migrated = TargetStore::open(&db)?;
    assert_eq!(migrated.get_task(task.id)?.map(|t| t.id), Some(task.id));
    assert!(migrated.local_transfer_grants(&"a".repeat(64))?.is_empty());
    Ok(())
}
