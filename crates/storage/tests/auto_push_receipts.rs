use agentlink_domain::{DeviceId, ErrorCode, RequestId};
use agentlink_storage::{AutoPushReceipt, AutoPushState as State, TargetStore};
use std::path::Path;
fn receipt(path: &Path) -> AutoPushReceipt {
    AutoPushReceipt {
        transfer_id: RequestId::new(),
        peer_id: DeviceId::new(),
        peer_key_sha256: "a".repeat(64),
        remote_root: "PROJECT".into(),
        remote_path: "folder/report.bin".into(),
        local_source: path.to_string_lossy().to_string(),
        size_bytes: 40,
        sha256: "b".repeat(64),
        expires_at_epoch: chrono::Utc::now().timestamp() + 3600,
    }
}
#[test]
fn only_exact_staged_identity_can_resume_and_unknown_commit_cannot_replay(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let db = tmp.path().join("receipts.sqlite");
    let original = receipt(&tmp.path().join("source.bin"));
    {
        let store = TargetStore::open_for_execution(&db)?;
        assert!(store.match_auto_push(&original)?.is_none());
        store.reserve_auto_push(&original)?;
        assert_eq!(
            store.match_auto_push(&original).err().map(|e| e.code()),
            Some(ErrorCode::StateUnknown)
        );
        assert!(
            TargetStore::open_for_execution(&db).is_err(),
            "another owner must not race selection"
        );
        store.transition_auto_push(&original, State::Prepared, State::Staged)?;
    }
    let store = TargetStore::open_for_execution(&db)?;
    let mut same = original.clone();
    same.transfer_id = RequestId::new();
    assert_eq!(
        store
            .match_auto_push(&same)?
            .ok_or("missing old identity")?
            .transfer_id,
        original.transfer_id
    );
    let mut wrong = same.clone();
    wrong.sha256 = "c".repeat(64);
    assert_eq!(
        store.match_auto_push(&wrong).err().map(|e| e.code()),
        Some(ErrorCode::RequestConflict)
    );
    wrong = same.clone();
    wrong.peer_key_sha256 = "c".repeat(64);
    assert!(store.match_auto_push(&wrong).is_err());
    wrong = same.clone();
    wrong.local_source = tmp.path().join("other.bin").to_string_lossy().to_string();
    assert!(store.match_auto_push(&wrong).is_err());
    wrong = same.clone();
    wrong.remote_path = "folder/REPORT.BIN".into();
    assert!(
        store.match_auto_push(&wrong).is_err(),
        "case alias must not bypass original receipt"
    );
    store.transition_auto_push(&original, State::Staged, State::Committing)?;
    assert_eq!(
        store.match_auto_push(&same).err().map(|e| e.code()),
        Some(ErrorCode::StateUnknown)
    );
    assert!(store.reserve_auto_push(&same).is_err());
    drop(store);
    let store = TargetStore::open_for_execution(&db)?;
    assert_eq!(
        store.match_auto_push(&same).err().map(|e| e.code()),
        Some(ErrorCode::StateUnknown)
    );
    store.transition_auto_push(&original, State::Committing, State::Committed)?;
    assert!(store.match_auto_push(&same)?.is_none());
    store.reserve_auto_push(&same)?;
    store.transition_auto_push(&same, State::Prepared, State::Aborted)?;
    assert!(store.match_auto_push(&same)?.is_none());
    Ok(())
}

#[test]
fn owner_stop_prevents_automatic_replay_until_exact_confirmed_continuation(
) -> Result<(), Box<dyn std::error::Error>> {
    use agentlink_storage::OwnerTransferStopKind as Kind;
    let tmp = tempfile::tempdir()?;
    let db = tmp.path().join("controlled.sqlite");
    let original = receipt(&tmp.path().join("source.bin"));
    {
        let store = TargetStore::open_for_execution(&db)?;
        store.reserve_auto_push(&original)?;
        store.transition_auto_push(&original, State::Prepared, State::Staged)?;
        store.begin_auto_push_owner_stop(&original, Kind::Pause, 17)?;
        assert!(store.match_auto_push(&original).is_err());
        assert!(store
            .match_auto_push_for_resume(&original, original.transfer_id)
            .is_err());
        assert!(!store.local_auto_push_stops()?[0].1.confirmed);
        assert!(store
            .confirm_auto_push_owner_stop(&original, Kind::Cancel, 17)
            .is_err());
        store.confirm_auto_push_owner_stop(&original, Kind::Pause, 17)?;
        assert!(store.match_auto_push(&original).is_err());
        assert!(store
            .match_auto_push_for_resume(&original, RequestId::new())
            .is_err());
        assert!(store
            .transition_auto_push(&original, State::Prepared, State::Staged)
            .is_err());
    }
    let store = TargetStore::open_for_execution(&db)?;
    let (matched, stop) = store.match_auto_push_for_resume(&original, original.transfer_id)?;
    assert_eq!(matched.transfer_id, original.transfer_id);
    let stop = stop.ok_or("missing owner pause")?;
    assert!(stop.confirmed);
    assert_eq!(stop.confirmed_offset, 17);
    assert!(store.activate_owner_paused_push(&original, 18).is_err());
    store.activate_owner_paused_push(&original, 17)?;
    assert!(store.local_auto_push_stops()?.is_empty());
    store.begin_auto_push_owner_stop(&original, Kind::Pause, 25)?;
    store.confirm_auto_push_owner_stop(&original, Kind::Pause, 25)?;
    store.cancel_owner_paused_push(&original, 25)?;
    assert!(store.match_auto_push(&original)?.is_none());
    assert!(store
        .match_auto_push_for_resume(&original, original.transfer_id)
        .is_err());
    let stops = store.local_auto_push_stops()?;
    assert_eq!(stops[0].1.kind, Kind::Cancel);
    assert!(stops[0].1.confirmed);
    // Another exact task, rather than an implicit replay of the cancelled one.
    let mut next = original.clone();
    next.transfer_id = RequestId::new();
    store.reserve_auto_push(&next)?;
    store.transition_auto_push(&next, State::Prepared, State::Staged)?;
    store.begin_auto_push_owner_stop(&next, Kind::Cancel, 3)?;
    assert!(store
        .match_auto_push_for_resume(&next, next.transfer_id)
        .is_err());
    store.confirm_auto_push_owner_stop(&next, Kind::Cancel, 3)?;
    assert!(store.match_auto_push(&next)?.is_none());
    Ok(())
}
