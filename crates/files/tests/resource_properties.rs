//! Stateful properties over real disk-backed staging, not a second transfer implementation.
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_files::{sha256_hex, FileScope, TransferManager, TransferOffer};
use proptest::{
    prelude::*,
    test_runner::{FileFailurePersistence, RngSeed},
};
use std::cell::Cell;

#[derive(Debug, Clone, Copy)]
enum Step {
    Write(usize),
    WrongOffset(usize),
    Empty,
    TooLong(usize),
    RevokeBeforeWrite(usize),
    RevokeBeforeCheckpoint(usize),
    WrongId(usize),
    Reopen,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    prop::collection::vec(
        prop_oneof![
            4 => (1usize..96).prop_map(Step::Write),
            1 => (1usize..96).prop_map(Step::WrongOffset),
            1 => Just(Step::Empty),
            1 => (1usize..96).prop_map(Step::TooLong),
            1 => (1usize..96).prop_map(Step::RevokeBeforeWrite),
            1 => (1usize..96).prop_map(Step::RevokeBeforeCheckpoint),
            1 => (1usize..96).prop_map(Step::WrongId),
            1 => Just(Step::Reopen),
        ],
        1..14,
    )
}

fn refused() -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, "fixture revoked")
}

proptest! {
    // Fixed CI seed; the minimal failing input is persisted by proptest.
    #![proptest_config(ProptestConfig {
        cases: 36,
        rng_seed: RngSeed::Fixed(0xB1A7_2027),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn rejected_writes_and_revoked_suffixes_never_advance_the_durable_cursor(
        payload in prop::collection::vec(any::<u8>(), 192..512),
        steps in steps(),
    ) {
        let dir = tempfile::tempdir()?;
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let target = dir.path().join("payload.bin");
        let sentinel = dir.path().join("untouched.bin");
        std::fs::write(&sentinel, b"owner data")?;
        let mut manager = TransferManager::new(scope.clone(), 128 * 1024);
        let id = RequestId::new();
        let other = RequestId::new();
        let hash = sha256_hex(&payload);
        manager.offer(TransferOffer {
            transfer_id: id,
            relative_path: "payload.bin".into(),
            expected_size: payload.len() as u64,
            expected_sha256: hash.clone(),
        })?;

        // The oracle is the accumulated *successful* receipt prefix, checked
        // by rereading the staged checkpoint's exact bytes/hash after failures.
        let mut acknowledged = Vec::new();
        for step in steps {
            let offset = acknowledged.len();
            let remaining = payload.len() - offset;
            if remaining == 0 { break; }
            let receipt = match step {
                Step::Write(n) => {
                    let bytes = &payload[offset..offset+n.min(remaining)];
                    let (confirmed, _) = manager.write_chunk_checked(id, offset as u64, bytes, || Ok(()))?;
                    prop_assert_eq!(confirmed, (offset+bytes.len()) as u64);
                    acknowledged.extend_from_slice(bytes);
                    Some(true)
                }
                Step::WrongOffset(n) => Some(manager.write_chunk_checked(id, offset as u64 + 1, &payload[offset..offset+n.min(remaining)], || Ok(())).is_ok()),
                Step::Empty => Some(manager.write_chunk_checked(id, offset as u64, &[], || Ok(())).is_ok()),
                Step::TooLong(n) => Some(manager.write_chunk_checked(id, offset as u64, &vec![0; remaining+n], || Ok(())).is_ok()),
                Step::WrongId(n) => Some(manager.write_chunk_checked(other, offset as u64, &payload[offset..offset+n.min(remaining)], || Ok(())).is_ok()),
                Step::RevokeBeforeWrite(n) => Some(manager.write_chunk_checked(id, offset as u64, &payload[offset..offset+n.min(remaining)], || Err(refused())).is_ok()),
                Step::RevokeBeforeCheckpoint(n) => {
                    let checks = Cell::new(0);
                    // A distinctly bad suffix really reaches disk after sync,
                    // then loses authority before a checkpoint receipt.
                    let bytes: Vec<_> = payload[offset..offset+n.min(remaining)].iter().map(|b| !b).collect();
                    let result = manager.write_chunk_checked(id, offset as u64, &bytes, || {
                        checks.set(checks.get()+1);
                        if checks.get() >= 3 { Err(refused()) } else { Ok(()) }
                    });
                    prop_assert_eq!(result.err().map(|e|e.code()), Some(ErrorCode::PermissionDenied));
                    Some(false)
                }
                Step::Reopen => {
                    if manager.supports_durable_resume() {
                        drop(manager);
                        manager = TransferManager::new(scope.clone(), 128 * 1024);
                        prop_assert!(manager.supports_durable_resume());
                    }
                    None
                }
            };
            if !matches!(step, Step::Write(_)) {
                prop_assert_ne!(receipt, Some(true), "unexpected success for {:?}", step);
            }
            prop_assert_eq!(manager.confirmed_offset(id)?, acknowledged.len() as u64);
            let durable = manager.verified_checkpoint(id)?;
            prop_assert_eq!(durable.confirmed_offset, acknowledged.len() as u64);
            prop_assert_eq!(durable.prefix_sha256, sha256_hex(&acknowledged));
            prop_assert!(manager.confirmed_offset(other).is_err());
            prop_assert_eq!(std::fs::read(&sentinel)?, b"owner data");
            prop_assert!(!target.exists(), "no commit receipt exists yet");
        }
        if acknowledged.len() < payload.len() {
            let offset = acknowledged.len();
            manager.write_chunk(id, offset as u64, &payload[offset..])?;
        }
        prop_assert_eq!(manager.commit(id)?, hash);
        prop_assert_eq!(std::fs::read(target)?, payload);
        prop_assert!(manager.confirmed_offset(id).is_err());
        prop_assert!(manager.write_chunk(id, 0, b"stale").is_err());
    }

    #[test]
    fn rejected_commit_cannot_publish_or_resurrect_the_rejected_attempt(
        original in prop::collection::vec(any::<u8>(), 1..96),
        incoming in prop::collection::vec(any::<u8>(), 2..160),
        full in any::<bool>(),
        split in 0usize..512,
    ) {
        let dir = tempfile::tempdir()?;
        let manager = TransferManager::new(FileScope::new("PROJECT", dir.path(), None)?,128*1024);
        let target=dir.path().join("existing.bin");
        std::fs::write(&target,&original)?;
        let id=RequestId::new();
        manager.offer(TransferOffer { transfer_id:id, relative_path:"existing.bin".into(), expected_size:incoming.len() as u64, expected_sha256:sha256_hex(&incoming) })?;
        let end=if full {incoming.len()}else{1+split%(incoming.len()-1)};
        manager.write_chunk(id,0,&incoming[..end])?;
        let denied=if full { manager.commit_checked(id, ||Err(refused())) } else { manager.commit(id) };
        prop_assert_eq!(denied.err().map(|e|e.code()), Some(if full { ErrorCode::PermissionDenied } else { ErrorCode::RequestConflict }));
        prop_assert_eq!(std::fs::read(target)?,original);
        prop_assert!(manager.confirmed_offset(id).is_err());
        prop_assert!(manager.commit(id).is_err());
    }

    #[test]
    fn abort_discards_staging_without_overwriting_existing_owner_file(
        original in prop::collection::vec(any::<u8>(), 1..160),
        incoming in prop::collection::vec(any::<u8>(), 2..384),
        split in 0usize..512,
    ) {
        let dir = tempfile::tempdir()?;
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let target = dir.path().join("document.bin");
        std::fs::write(&target, &original)?;
        let manager = TransferManager::new(scope.clone(), 128 * 1024);
        let id = RequestId::new();
        let n = 1+split%(incoming.len()-1);
        manager.offer(TransferOffer { transfer_id:id, relative_path:"document.bin".into(), expected_size:incoming.len() as u64, expected_sha256:sha256_hex(&incoming) })?;
        manager.write_chunk(id, 0, &incoming[..n])?;
        manager.abort(id)?;
        drop(manager);
        let manager = TransferManager::new(scope, 128 * 1024);
        prop_assert!(manager.confirmed_offset(id).is_err());
        prop_assert!(manager.commit(id).is_err());
        prop_assert!(manager.write_chunk(id, n as u64, &incoming[n..]).is_err());
        prop_assert_eq!(std::fs::read(target)?, original);
    }
}
