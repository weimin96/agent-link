use agentlink_domain::{DeviceId, RequestId};
use agentlink_storage::{PullReceipt, TargetStore};

#[test]
fn pull_receipts_are_immutable_bounded_and_unknown_never_resumes(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pull.sqlite");
    let store = TargetStore::open(&path)?;
    let mut receipt = PullReceipt {
        transfer_id: RequestId::new(),
        peer_id: DeviceId::new(),
        peer_key_sha256: "a".repeat(64),
        remote_root: "PROJECT".into(),
        remote_path: "source.bin".into(),
        local_destination: dir.path().join("dest.bin").to_string_lossy().into_owned(),
        expected_size: 10,
        expected_sha256: "b".repeat(64),
        expires_at_epoch: chrono::Utc::now().timestamp() + 60,
    };
    store.register_pull_receipt(&receipt, 10)?;
    assert!(store.register_pull_receipt(&receipt, 10).is_err());
    let mut second = receipt.clone();
    second.transfer_id = RequestId::new();
    assert!(store.register_pull_receipt(&second, 10).is_err());
    assert_eq!(
        store.local_pull_receipt(receipt.transfer_id)?,
        Some(receipt.clone())
    );
    let mut changed = receipt.clone();
    changed.remote_path = "other.bin".into();
    assert!(store.finish_pull_receipt(&changed, true).is_err());
    store.mark_pull_unknown(&receipt)?;
    assert!(store.local_pull_receipt(receipt.transfer_id)?.is_none());
    let mut rows = store.local_pull_receipts()?;
    let row = rows.pop().ok_or("missing unknown receipt")?;
    assert_eq!(row.state, "unknown");
    assert!(store.register_pull_receipt(&second, 10).is_err());
    store.discard_pull_receipt(&row)?;
    assert!(store.local_pull_receipts()?.is_empty());
    store.register_pull_receipt(&second, 10)?;
    receipt.expected_size = 0;
    assert!(store.register_pull_receipt(&receipt, 10).is_err()); // original ID never re-used
    Ok(())
}

#[test]
fn owner_pause_and_cancellation_are_exact_durable_and_legacy_blocking(
) -> Result<(), Box<dyn std::error::Error>> {
    use agentlink_storage::OwnerTransferStopKind as Kind;
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("controlled-pull.sqlite");
    let receipt = PullReceipt {
        transfer_id: RequestId::new(),
        peer_id: DeviceId::new(),
        peer_key_sha256: "a".repeat(64),
        remote_root: "PROJECT".into(),
        remote_path: "source.bin".into(),
        local_destination: dir.path().join("dest.bin").to_string_lossy().into_owned(),
        expected_size: 10,
        expected_sha256: "b".repeat(64),
        expires_at_epoch: chrono::Utc::now().timestamp() + 600,
    };
    {
        let store = TargetStore::open_for_execution(&db)?;
        store.register_pull_receipt(&receipt, 10)?;
        store.begin_pull_owner_stop(&receipt, Kind::Pause, 4)?;
        assert!(store.local_pull_receipt(receipt.transfer_id)?.is_none());
        assert!(store
            .owner_paused_pull_receipt(receipt.transfer_id)?
            .is_none());
        assert!(store.activate_owner_paused_pull(&receipt, 4).is_err());
        assert!(store.finish_pull_receipt(&receipt, true).is_err());
        store.confirm_pull_owner_stop(&receipt, Kind::Pause, 4)?;
    }
    let store = TargetStore::open_for_execution(&db)?;
    let row = store
        .local_pull_receipts()?
        .pop()
        .ok_or("missing paused row")?;
    assert_eq!(row.state, "unknown");
    let (owner, stop) = store
        .owner_paused_pull_receipt(receipt.transfer_id)?
        .ok_or("missing exact pause")?;
    assert_eq!(owner, receipt);
    assert!(stop.confirmed);
    assert_eq!(stop.confirmed_offset, 4);
    assert!(store.activate_owner_paused_pull(&receipt, 5).is_err());
    store.activate_owner_paused_pull(&receipt, 4)?;
    assert_eq!(
        store.local_pull_receipt(receipt.transfer_id)?,
        Some(receipt.clone())
    );
    store.begin_pull_owner_stop(&receipt, Kind::Pause, 7)?;
    store.confirm_pull_owner_stop(&receipt, Kind::Pause, 7)?;
    store.begin_cancel_paused_pull(&receipt, 7)?;
    assert!(store
        .owner_paused_pull_receipt(receipt.transfer_id)?
        .is_none());
    assert!(store.activate_owner_paused_pull(&receipt, 7).is_err());
    store.confirm_pull_owner_stop(&receipt, Kind::Cancel, 7)?;
    assert!(store.local_pull_receipts()?.is_empty());
    assert!(store.local_pull_receipt(receipt.transfer_id)?.is_none());
    Ok(())
}
