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
