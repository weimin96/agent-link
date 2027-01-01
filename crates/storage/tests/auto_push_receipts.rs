use devbridge_domain::{DeviceId, ErrorCode, RequestId};
use devbridge_storage::{AutoPushReceipt, AutoPushState as State, TargetStore};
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
