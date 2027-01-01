use devbridge_domain::{DeviceId, RequestId};
use devbridge_storage::{ChangeReceipt, ChangeState, TargetStore};
use sha2::{Digest, Sha256};

mod common;
#[test]
fn interrupted_change_intents_are_unknown_not_replayed_and_receipts_are_bound(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = common::PrivateDir::new()?;
    let path = root.path().join("change.sqlite");
    let mut receipt = ChangeReceipt {
        change_id: RequestId::new(),
        peer_id: DeviceId::new(),
        peer_key_sha256: "a".repeat(64),
        project_sha256: "b".repeat(64),
        review_sha256: hex::encode(Sha256::digest(b"{}")),
        review_json: "{}".into(),
    };
    let store = TargetStore::open_for_execution(&path)?;
    store.register_change(&receipt)?;
    assert!(store.register_change(&receipt).is_err());
    let mut altered = receipt.clone();
    altered.review_json = "changed".into();
    assert!(store.finish_change_preparation(&altered, b"patch").is_err());
    drop(store);
    let store = TargetStore::open_for_execution(&path)?;
    let state = store
        .change_receipt(receipt.change_id)?
        .ok_or("missing receipt")?;
    assert_eq!(state.state, ChangeState::Unknown);
    assert!(store.finish_change_preparation(&receipt, b"patch").is_err());
    receipt.change_id = RequestId::new();
    store.register_change(&receipt)?;
    store.finish_change_preparation(&receipt, b"patch")?;
    let prepared = store
        .change_receipt(receipt.change_id)?
        .ok_or("missing prepared")?;
    store.transition_change(&prepared, ChangeState::Applying)?;
    assert!(store
        .transition_change(&prepared, ChangeState::Validating)
        .is_err()); // stale CAS
    drop(store);
    let reopened = TargetStore::open_for_execution(&path)?;
    assert_eq!(
        reopened
            .change_receipt(receipt.change_id)?
            .ok_or("missing apply")?
            .state,
        ChangeState::Unknown
    );
    Ok(())
}

#[test]
fn validation_evidence_is_bound_to_successful_approved_change_task_and_survives_restart(
) -> Result<(), Box<dyn std::error::Error>> {
    use chrono::Utc;
    use devbridge_domain::{SessionId, TaskId, TaskState};
    use devbridge_storage::{compute_request_digest, TaskBinding};
    let root = common::PrivateDir::new()?;
    let path = root.path().join("proof.sqlite");
    let receipt = ChangeReceipt {
        change_id: RequestId::new(),
        peer_id: DeviceId::new(),
        peer_key_sha256: "a".repeat(64),
        project_sha256: "b".repeat(64),
        review_sha256: hex::encode(Sha256::digest(b"{}")),
        review_json: "{}".into(),
    };
    let store = TargetStore::open_for_execution(&path)?;
    store.register_change(&receipt)?;
    store.finish_change_preparation(&receipt, b"patch")?;
    let prepared = store.change_receipt(receipt.change_id)?.ok_or("missing")?;
    store.transition_change(&prepared, ChangeState::Validating)?;
    let validating = store
        .change_receipt(receipt.change_id)?
        .ok_or("missing validating")?;
    let action = "build-check";
    let def = "c".repeat(64);
    let proof = |task: TaskId| {
        hex::encode(Sha256::digest(
            format!(
                "task={} review={} action={} definition={} exit=0",
                task, receipt.review_sha256, action, def
            )
            .as_bytes(),
        ))
    };
    let fake = TaskId::new();
    assert!(store
        .finish_change_validation(&validating, action, Some((fake, &def, &proof(fake))))
        .is_err());
    assert_eq!(
        store
            .change_receipt(receipt.change_id)?
            .ok_or("missing")?
            .state,
        ChangeState::Validating
    );
    let digest = compute_request_digest(
        "change.validate",
        &[
            receipt.change_id.to_string(),
            receipt.review_sha256.clone(),
            action.into(),
        ],
    );
    let session = SessionId::new();
    let binding = TaskBinding {
        peer_key_sha256: receipt.peer_key_sha256.clone(),
        grant_epoch: SessionId::new(),
    };
    let (task, _) = store.register_bound_task(
        receipt.peer_id,
        session,
        RequestId::new(),
        action,
        &digest,
        Utc::now(),
        &binding,
    )?;
    let approved = store.approve_task(task.id, &digest, Utc::now())?;
    let running = store.claim_for_execution(task.id, approved.revision, Utc::now())?;
    assert!(store
        .finish_change_validation(&validating, action, Some((task.id, &def, &proof(task.id))))
        .is_err());
    store.transition_state(
        task.id,
        running.revision,
        TaskState::Succeeded,
        Some(0),
        Utc::now(),
    )?;
    assert!(store
        .finish_change_validation(&validating, action, Some((task.id, &def, &"d".repeat(64))))
        .is_err());
    store.finish_change_validation(&validating, action, Some((task.id, &def, &proof(task.id))))?;
    let evidence = store.change_validation_evidence(&receipt)?;
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].task_id, task.id);
    drop(store);
    let reopened = TargetStore::open_for_execution(&path)?;
    assert_eq!(reopened.change_validation_evidence(&receipt)?, evidence);
    let prepared = reopened
        .change_receipt(receipt.change_id)?
        .ok_or("missing")?;
    reopened.transition_change(&prepared, ChangeState::Validating)?;
    let validating = reopened
        .change_receipt(receipt.change_id)?
        .ok_or("missing validation")?;
    reopened.finish_change_validation(&validating, action, None)?;
    assert!(reopened.change_validation_evidence(&receipt)?.is_empty());
    drop(reopened);
    // v6 persisted only an opaque result hash. Migration retains it but
    // cannot fabricate the task or previously configured definition.
    let conn = rusqlite::Connection::open(&path)?;
    conn.execute_batch(
        "DROP TABLE change_check_evidence; DELETE FROM schema_migrations WHERE version=7;",
    )?;
    conn.execute(
        "INSERT INTO change_checks(change_id,action_name,result_sha256) VALUES(?1,?2,?3)",
        rusqlite::params![receipt.change_id.to_string(), action, "d".repeat(64)],
    )?;
    drop(conn);
    let migrated = TargetStore::open_for_execution(&path)?;
    assert_eq!(
        migrated.change_validations(receipt.change_id)?,
        vec![action]
    );
    assert!(migrated.change_validation_evidence(&receipt)?.is_empty());
    Ok(())
}
