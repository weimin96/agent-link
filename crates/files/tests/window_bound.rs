use devbridge_domain::RequestId;
use devbridge_files::{sha256_hex, FileScope, TransferManager, TransferOffer};
#[test]
fn negotiated_durable_window_has_a_hard_sixteen_frame_bound(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let mgr = TransferManager::new(
        FileScope::new("PROJECT", root.path(), None)?,
        2 * 1024 * 1024,
    );
    let id = RequestId::new();
    let bytes = vec![42; 16 * 44 * 1024];
    mgr.offer(TransferOffer {
        transfer_id: id,
        relative_path: "window.bin".into(),
        expected_size: bytes.len() as u64,
        expected_sha256: sha256_hex(&bytes),
    })?;
    assert!(mgr
        .write_chunk_checked(id, 0, &vec![42; bytes.len() + 1], || Ok(()))
        .is_err());
    assert_eq!(
        mgr.write_chunk_checked(id, 0, &bytes, || Ok(()))?.0,
        bytes.len() as u64
    );
    mgr.commit(id)?;
    Ok(())
}
