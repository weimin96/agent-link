use agentlink_domain::{ErrorCode, RequestId};
use agentlink_files::scope::sha256_hex;
use agentlink_files::{FileScope, TransferManager, TransferOffer};
use std::fs;
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn c01_scope_blocks_traversal_symlinks_reserved_names_ads_and_sensitive_files() -> TestResult {
    let outer = TempDir::new()?;
    let root = outer.path().join("project");
    fs::create_dir(&root)?;
    fs::write(root.join("README.md"), b"hello")?;
    fs::write(root.join(".env"), b"SECRET=123")?;
    fs::write(root.join("private.pem"), b"KEY")?;
    fs::create_dir(root.join(".git"))?;
    fs::write(root.join(".git").join("config"), b"synthetic git metadata")?;
    fs::create_dir(root.join(".ssh"))?;
    fs::write(root.join(".ssh").join("config"), b"protected metadata")?;
    fs::write(root.join(".devbridge-meta-test.json"), b"internal metadata")?;
    fs::write(outer.path().join("outside.txt"), b"outside")?;

    #[cfg(unix)]
    std::os::unix::fs::symlink(outer.path().join("outside.txt"), root.join("escape_link"))?;

    let scope = FileScope::new("PROJECT", &root, None)?;

    // 列表应只包含 README.md，自动过滤 .env / private.pem / escape_link
    let entries = scope.list_dir(".")?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].relative_path, "README.md");

    // 路径穿越、绝对路径、敏感文件、Windows 保留名、ADS、符号链接均被拒绝
    for bad in [
        "../outside.txt",
        "/etc/passwd",
        ".env",
        ".git/config",
        "private.pem",
        ".ssh/config",
        ".devbridge-meta-test.json",
        "CON",
        "nul.txt",
        "report.txt:secret_stream",
        "escape_link",
    ] {
        let err = scope.read_file(bad).err();
        assert!(
            matches!(
                err.as_ref().map(|e| e.code()),
                Some(ErrorCode::PermissionDenied | ErrorCode::InvalidArgument)
            ),
            "expected rejection for path '{bad}', got {err:?}"
        );
    }

    assert!(scope.resolve_safe(".devbridge-part-forged", false).is_err());
    assert!(scope.resolve_safe("report. ", false).is_err());
    assert!(scope.resolve_safe("report.", false).is_err());
    let (bytes, _sha) = scope.read_file("README.md")?;
    assert_eq!(bytes, b"hello");
    Ok(())
}

#[test]
fn c02_c03_chunked_resume_empty_chinese_path_conflict_and_abort_preserve_original() -> TestResult {
    let dir = TempDir::new()?;
    let scope = FileScope::new("PROJECT", dir.path(), None)?;
    let mgr = TransferManager::new(scope.clone(), 16 * 1024);

    // 1. 中文路径 + 分块暂停恢复 -> 逐字节一致
    let payload = "第一段中文内容\n第二段DevBridge断点续传验证\n".repeat(40);
    let bytes = payload.as_bytes();
    let expected_sha = sha256_hex(bytes);
    let tx_id = RequestId::new();

    let preview = mgr.offer(TransferOffer {
        transfer_id: tx_id,
        relative_path: "中文报告.txt".to_owned(),
        expected_size: u64::try_from(bytes.len())?,
        expected_sha256: expected_sha.clone(),
    })?;
    assert!(!preview.target_exists);

    let mid = bytes.len() / 2;
    let offset1 = mgr.write_chunk(tx_id, 0, &bytes[..mid])?;
    assert_eq!(offset1, u64::try_from(mid)?);

    // 模拟暂停后查询游标恢复写入剩余部分
    let resume_from = mgr.confirmed_offset(tx_id)?;
    let offset2 = mgr.write_chunk(tx_id, resume_from, &bytes[mid..])?;
    assert_eq!(offset2, u64::try_from(bytes.len())?);

    let committed_sha = mgr.commit(tx_id)?;
    assert_eq!(committed_sha, expected_sha);
    let (read_back, _) = scope.read_file("中文报告.txt")?;
    assert_eq!(read_back, bytes);

    // 2. 空文件传输（T06）
    let empty_id = RequestId::new();
    mgr.offer(TransferOffer {
        transfer_id: empty_id,
        relative_path: "empty.txt".to_owned(),
        expected_size: 0,
        expected_sha256: sha256_hex(b""),
    })?;
    mgr.commit(empty_id)?;
    assert_eq!(scope.read_file("empty.txt")?.0, b"");

    // 3. 并发修改冲突保护：预览后目标被修改，commit 必须拒绝且保留修改后的原件
    let conflict_id = RequestId::new();
    let new_data = b"incoming-overwrite";
    let preview2 = mgr.offer(TransferOffer {
        transfer_id: conflict_id,
        relative_path: "中文报告.txt".to_owned(),
        expected_size: u64::try_from(new_data.len())?,
        expected_sha256: sha256_hex(new_data),
    })?;
    assert!(preview2.target_exists);
    mgr.write_chunk(conflict_id, 0, new_data)?;

    // 目标文件在 commit 前被本地并发修改
    fs::write(dir.path().join("中文报告.txt"), b"locally-edited-v2")?;
    let err = mgr.commit(conflict_id).err();
    assert_eq!(err.map(|e| e.code()), Some(ErrorCode::RequestConflict));
    assert_eq!(
        fs::read(dir.path().join("中文报告.txt"))?,
        b"locally-edited-v2",
        "original file must remain untouched on conflict"
    );

    // 4. 源文件变化 / 校验不匹配 -> 失败且不损坏原件
    let mismatch_id = RequestId::new();
    mgr.offer(TransferOffer {
        transfer_id: mismatch_id,
        relative_path: "中文报告.txt".to_owned(),
        expected_size: 5,
        expected_sha256: sha256_hex(b"aaaaa"),
    })?;
    mgr.write_chunk(mismatch_id, 0, b"bbbbb")?;
    let mismatch_err = mgr.commit(mismatch_id).err();
    assert_eq!(
        mismatch_err.map(|e| e.code()),
        Some(ErrorCode::RequestConflict)
    );
    assert_eq!(
        fs::read(dir.path().join("中文报告.txt"))?,
        b"locally-edited-v2"
    );

    // 5. 超过临时文件配额 -> MessageTooLarge
    let huge_id = RequestId::new();
    let quota_err = mgr
        .offer(TransferOffer {
            transfer_id: huge_id,
            relative_path: "too_big.bin".to_owned(),
            expected_size: 32 * 1024,
            expected_sha256: sha256_hex(b""),
        })
        .err();
    assert_eq!(
        quota_err.map(|e| e.code()),
        Some(ErrorCode::MessageTooLarge)
    );

    // 6. 取消传输清理临时文件
    let abort_id = RequestId::new();
    mgr.offer(TransferOffer {
        transfer_id: abort_id,
        relative_path: "aborted.txt".to_owned(),
        expected_size: 10,
        expected_sha256: sha256_hex(b"0123456789"),
    })?;
    mgr.write_chunk(abort_id, 0, b"01234")?;
    mgr.abort(abort_id)?;
    assert!(!dir.path().join("aborted.txt").exists());
    assert!(!dir
        .path()
        .join(format!(".devbridge-part-{abort_id}"))
        .exists());
    assert!(!dir
        .path()
        .join(format!(".devbridge-meta-{abort_id}.json"))
        .exists());
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn phase3_transfer_resumes_after_manager_restart() -> TestResult {
    let dir = TempDir::new()?;
    let data = b"chunk-one-persisted|chunk-two-after-restart!";
    let expected_sha = sha256_hex(data);
    let tx_id = RequestId::new();
    let mid = 19usize;

    {
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let mgr1 = TransferManager::new(scope, 1024 * 1024);
        mgr1.offer(TransferOffer {
            transfer_id: tx_id,
            relative_path: "resumed.bin".to_owned(),
            expected_size: u64::try_from(data.len())?,
            expected_sha256: expected_sha.clone(),
        })?;
        let off = mgr1.write_chunk(tx_id, 0, &data[..mid])?;
        assert_eq!(off, u64::try_from(mid)?);
        // Loss of authorization after data sync must leave the previous
        // checkpoint authoritative, including after reopening the manager.
        let calls = std::cell::Cell::new(0_u8);
        let error = mgr1
            .write_chunk_checked(tx_id, off, &data[mid..], || {
                calls.set(calls.get() + 1);
                if calls.get() == 3 {
                    Err(agentlink_domain::DomainError::new(
                        ErrorCode::SessionRevoked,
                        "synthetic revoke before checkpoint",
                    ))
                } else {
                    Ok(())
                }
            })
            .err()
            .ok_or("revoked window unexpectedly received an ACK")?;
        assert_eq!(error.code(), ErrorCode::SessionRevoked);
        assert_eq!(mgr1.confirmed_offset(tx_id)?, off);
    }

    {
        let scope = FileScope::new("PROJECT", dir.path(), None)?;
        let mgr2 = TransferManager::new(scope.clone(), 1024 * 1024);
        let resumed_offset = mgr2.confirmed_offset(tx_id)?;
        assert_eq!(resumed_offset, u64::try_from(mid)?);
        mgr2.write_chunk(tx_id, resumed_offset, &data[mid..])?;
        let committed = mgr2.commit(tx_id)?;
        assert_eq!(committed, expected_sha);
        assert_eq!(scope.read_file("resumed.bin")?.0, data);
        assert!(!dir
            .path()
            .join(format!(".devbridge-meta-{tx_id}.json"))
            .exists());
    }
    Ok(())
}

#[test]
fn forged_recovery_metadata_cannot_reference_or_remove_files_outside_scope() -> TestResult {
    let root = TempDir::new()?;
    let outside = TempDir::new()?;
    let sentinel = outside.path().join("synthetic-sentinel");
    std::fs::write(&sentinel, b"do not touch")?;
    let id = RequestId::new();
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    {
        let manager = TransferManager::new(scope.clone(), 8192);
        manager.offer(TransferOffer {
            transfer_id: id,
            relative_path: "report.txt".into(),
            expected_size: 4,
            expected_sha256: sha256_hex(b"abcd"),
        })?;
        manager.write_chunk(id, 0, b"ab")?;
    }
    let meta = root.path().join(format!(".devbridge-meta-{id}.json"));
    let mut payload: serde_json::Value = serde_json::from_slice(&std::fs::read(&meta)?)?;
    payload["temp_path"] = serde_json::json!(sentinel);
    payload["meta_path"] = serde_json::json!(sentinel);
    std::fs::write(&meta, serde_json::to_vec(&payload)?)?;
    let manager = TransferManager::new(scope, 8192);
    assert!(manager.confirmed_offset(id).is_err());
    manager.abort(id)?;
    assert_eq!(std::fs::read(&sentinel)?, b"do not touch");
    assert!(
        meta.exists(),
        "invalid recovery metadata is preserved for owner review, not deleted"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn replacing_active_part_with_link_never_writes_or_removes_outside_file() -> TestResult {
    let root = TempDir::new()?;
    let outside = TempDir::new()?;
    let sentinel = outside.path().join("synthetic-sentinel");
    std::fs::write(&sentinel, b"safe")?;
    for hardlink in [false, true] {
        let scope = FileScope::new("PROJECT", root.path(), None)?;
        let mgr = TransferManager::new(scope, 8192);
        let id = RequestId::new();
        mgr.offer(TransferOffer {
            transfer_id: id,
            relative_path: "report.txt".into(),
            expected_size: 4,
            expected_sha256: sha256_hex(b"abcd"),
        })?;
        mgr.write_chunk(id, 0, b"ab")?;
        let part = root.path().join(format!(".devbridge-part-{id}"));
        std::fs::remove_file(&part)?;
        if hardlink {
            std::fs::hard_link(&sentinel, &part)?;
        } else {
            std::os::unix::fs::symlink(&sentinel, &part)?;
        }
        assert!(mgr.write_chunk(id, 2, b"cd").is_err());
        assert!(mgr.commit(id).is_err());
        let _ = mgr.abort(id);
        assert_eq!(std::fs::read(&sentinel)?, b"safe");
        assert!(
            std::fs::symlink_metadata(&part).is_ok(),
            "unowned replacement should not be deleted"
        );
        assert!(!root.path().join("report.txt").exists());
    }
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn restart_rejects_modified_confirmed_prefix_and_recovers_only_durable_suffix() -> TestResult {
    use std::io::Write;
    let root = TempDir::new()?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    for tamper in [true, false] {
        let id = RequestId::new();
        {
            let mgr = TransferManager::new(scope.clone(), 8192);
            mgr.offer(TransferOffer {
                transfer_id: id,
                relative_path: format!("{id}.txt"),
                expected_size: 6,
                expected_sha256: sha256_hex(b"abcdef"),
            })?;
            mgr.write_chunk(id, 0, b"abc")?;
            assert_eq!(
                mgr.verified_checkpoint(id)?.prefix_sha256,
                sha256_hex(b"abc")
            );
        }
        let part = root.path().join(format!(".devbridge-part-{id}"));
        if tamper {
            std::fs::write(&part, b"XYZ")?;
        } else {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&part)?
                .write_all(b"zz")?;
        }
        let mgr = TransferManager::new(scope.clone(), 8192);
        if tamper {
            assert!(mgr.verified_checkpoint(id).is_err());
            assert!(part.exists());
        } else {
            let checkpoint = mgr.verified_checkpoint(id)?;
            assert_eq!(checkpoint.confirmed_offset, 3);
            assert_eq!(checkpoint.prefix_sha256, sha256_hex(b"abc"));
            mgr.write_chunk(id, 3, b"def")?;
            assert_eq!(mgr.commit(id)?, sha256_hex(b"abcdef"));
            assert_eq!(scope.read_file(&format!("{id}.txt"))?.0, b"abcdef");
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn changed_parent_or_replaced_metadata_never_modifies_outside_files() -> TestResult {
    let root = TempDir::new()?;
    let outside = TempDir::new()?;
    std::fs::create_dir(root.path().join("project"))?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    let mgr = TransferManager::new(scope, 8192);
    let id = RequestId::new();
    mgr.offer(TransferOffer {
        transfer_id: id,
        relative_path: "project/report.txt".into(),
        expected_size: 4,
        expected_sha256: sha256_hex(b"abcd"),
    })?;
    mgr.write_chunk(id, 0, b"ab")?;
    std::fs::rename(root.path().join("project"), outside.path().join("moved"))?;
    let sentinel = outside.path().join(format!(".devbridge-part-{id}"));
    std::fs::write(&sentinel, b"safe")?;
    std::os::unix::fs::symlink(outside.path(), root.path().join("project"))?;
    assert!(mgr.write_chunk(id, 2, b"cd").is_err());
    assert!(mgr.commit(id).is_err());
    assert!(mgr.abort(id).is_err());
    assert_eq!(std::fs::read(&sentinel)?, b"safe");
    assert_eq!(
        std::fs::read(
            outside
                .path()
                .join("moved")
                .join(format!(".devbridge-part-{id}"))
        )?,
        b"ab"
    );
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn recovery_quota_is_reserved_and_ambiguous_scope_is_fail_closed() -> TestResult {
    let root = TempDir::new()?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    let id = RequestId::new();
    let second = RequestId::new();
    let offer = |id| TransferOffer {
        transfer_id: id,
        relative_path: format!("{id}.bin"),
        expected_size: 800,
        expected_sha256: sha256_hex(&vec![0; 800]),
    };
    {
        let mgr = TransferManager::new(scope.clone(), 4096);
        mgr.offer(offer(id))?;
        mgr.offer(offer(second))?;
    }
    let mgr = TransferManager::new(scope, 1024);
    assert!(mgr.confirmed_offset(id).is_err());
    assert!(mgr.confirmed_offset(second).is_err());
    assert!(mgr.offer(offer(RequestId::new())).is_err());
    assert!(root.path().join(format!(".devbridge-part-{id}")).exists());
    assert!(root
        .path()
        .join(format!(".devbridge-part-{second}"))
        .exists());
    Ok(())
}

#[cfg(not(any(unix, windows)))]
#[test]
fn unverified_platform_restart_identity_does_not_silently_resume() -> TestResult {
    let root = TempDir::new()?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    let id = RequestId::new();
    {
        let mgr = TransferManager::new(scope.clone(), 8192);
        mgr.offer(TransferOffer {
            transfer_id: id,
            relative_path: "file.bin".into(),
            expected_size: 4,
            expected_sha256: sha256_hex(b"abcd"),
        })?;
        mgr.write_chunk(id, 0, b"ab")?;
    }
    let mgr = TransferManager::new(scope, 8192);
    assert!(mgr.confirmed_offset(id).is_err());
    assert!(root.path().join(format!(".devbridge-part-{id}")).exists());
    Ok(())
}

#[test]
fn orphan_parts_count_against_quota_and_are_not_removed() -> TestResult {
    let root = TempDir::new()?;
    let orphan = root
        .path()
        .join(format!(".devbridge-part-{}", RequestId::new()));
    std::fs::write(&orphan, vec![0u8; 800])?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    let mgr = TransferManager::new(scope, 1024);
    assert!(mgr
        .offer(TransferOffer {
            transfer_id: RequestId::new(),
            relative_path: "new.bin".into(),
            expected_size: 300,
            expected_sha256: sha256_hex(&vec![1; 300])
        })
        .is_err());
    assert_eq!(std::fs::metadata(&orphan)?.len(), 800);
    assert!(!root.path().join("new.bin").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn real_metadata_write_failure_never_acknowledges_chunk_and_restart_uses_old_receipt() -> TestResult
{
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new()?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    let id = RequestId::new();
    {
        let mgr = TransferManager::new(scope.clone(), 8192);
        mgr.offer(TransferOffer {
            transfer_id: id,
            relative_path: "receipt.bin".into(),
            expected_size: 6,
            expected_sha256: sha256_hex(b"abcdef"),
        })?;
        assert_eq!(mgr.write_chunk(id, 0, b"abc")?, 3);
        drop(mgr);
        // Synthetic on-disk v2 record: older staged transfers must retain the
        // proven atomic metadata fallback, rather than being silently lost.
        let path = root.path().join(format!(".devbridge-meta-{id}.json"));
        let mut record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        record["format_version"] = serde_json::json!(2);
        record["confirmed_offset"] = serde_json::json!(3);
        record["prefix_sha256"] = serde_json::json!(sha256_hex(b"abc"));
        record["state"] = serde_json::json!("in_progress");
        record["progress_path"] = serde_json::Value::Null;
        record["progress_token"] = serde_json::Value::Null;
        std::fs::write(path, serde_json::to_vec(&record)?)?;
        std::fs::remove_file(root.path().join(format!(".devbridge-meta-{id}.progress")))?;
        let mgr = TransferManager::new(scope.clone(), 8192);
        assert_eq!(mgr.verified_checkpoint(id)?.confirmed_offset, 3);
        let test_dir = root.path();
        let prior = std::fs::metadata(test_dir)?.permissions();
        std::fs::set_permissions(test_dir, std::fs::Permissions::from_mode(0o500))?;
        let result = mgr.write_chunk(id, 3, b"def");
        std::fs::set_permissions(test_dir, prior)?;
        // This fixture requires a non-root process: an administrator could
        // override the mode, so skip asserting a simulated failure as evidence.
        if result.is_ok() {
            return Err("fixture could not inject a permission failure".into());
        }
        assert_eq!(
            result.err().map(|e| e.code()),
            Some(ErrorCode::StateUnknown)
        );
        assert!(mgr.confirmed_offset(id).is_err());
        assert!(!test_dir.join("receipt.bin").exists());
    }
    let mgr = TransferManager::new(scope.clone(), 8192);
    let checkpoint = mgr.verified_checkpoint(id)?;
    assert_eq!(checkpoint.confirmed_offset, 3);
    assert_eq!(checkpoint.prefix_sha256, sha256_hex(b"abc"));
    assert_eq!(mgr.write_chunk(id, 3, b"def")?, 6);
    assert_eq!(mgr.commit(id)?, sha256_hex(b"abcdef"));
    assert_eq!(scope.read_file("receipt.bin")?.0, b"abcdef");
    Ok(())
}

#[test]
fn revocation_at_install_boundary_never_replaces_destination() -> TestResult {
    let root = TempDir::new()?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    std::fs::write(root.path().join("target.txt"), b"original")?;
    let mgr = TransferManager::new(scope, 8192);
    let id = RequestId::new();
    mgr.offer(TransferOffer {
        transfer_id: id,
        relative_path: "target.txt".into(),
        expected_size: 3,
        expected_sha256: sha256_hex(b"new"),
    })?;
    mgr.write_chunk(id, 0, b"new")?;
    let error = mgr
        .commit_checked(id, || {
            Err(agentlink_domain::DomainError::new(
                ErrorCode::SessionRevoked,
                "fixture late revoke",
            ))
        })
        .err()
        .ok_or("revoked install was accepted")?;
    assert_eq!(error.code(), ErrorCode::SessionRevoked);
    assert_eq!(std::fs::read(root.path().join("target.txt"))?, b"original");
    assert!(!root.path().join(format!(".devbridge-part-{id}")).exists());
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn v3_torn_newest_receipt_uses_previous_prefix_without_rewriting_immutable_metadata() -> TestResult
{
    use std::io::{Seek, SeekFrom, Write};
    let dir = TempDir::new()?;
    let scope = FileScope::new("PROJECT", dir.path(), None)?;
    let id = RequestId::new();
    let meta = dir.path().join(format!(".devbridge-meta-{id}.json"));
    let progress = dir.path().join(format!(".devbridge-meta-{id}.progress"));
    let immutable;
    {
        let mgr = TransferManager::new(scope.clone(), 8192);
        mgr.offer(TransferOffer {
            transfer_id: id,
            relative_path: "result.txt".into(),
            expected_size: 9,
            expected_sha256: sha256_hex(b"abcdefghi"),
        })?;
        immutable = std::fs::read(&meta)?;
        mgr.write_chunk(id, 0, b"abc")?;
        mgr.write_chunk(id, 3, b"def")?;
        assert_eq!(std::fs::read(&meta)?, immutable);
        assert_eq!(std::fs::metadata(&progress)?.len(), 160);
    }
    // Generation two occupies slot zero; simulated torn write invalidates it.
    let mut file = std::fs::OpenOptions::new().write(true).open(&progress)?;
    file.seek(SeekFrom::Start(30))?;
    file.write_all(&[0x99; 8])?;
    file.sync_all()?;
    drop(file);
    let mgr = TransferManager::new(scope.clone(), 8192);
    let checkpoint = mgr.verified_checkpoint(id)?;
    assert_eq!(checkpoint.confirmed_offset, 3);
    assert_eq!(checkpoint.prefix_sha256, sha256_hex(b"abc"));
    mgr.write_chunk(id, 3, b"defghi")?;
    assert_eq!(mgr.commit(id)?, sha256_hex(b"abcdefghi"));
    assert_eq!(scope.read_file("result.txt")?.0, b"abcdefghi");
    assert!(!meta.exists() && !progress.exists());
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_ntfs_durable_prefix_rejects_replaced_and_hardlinked_artifacts() -> TestResult {
    let root = TempDir::new()?;
    let outside = TempDir::new()?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    let sentinel = outside.path().join("sentinel.bin");
    std::fs::write(&sentinel, b"abc")?;
    let id = RequestId::new();
    let part = root.path().join(format!(".devbridge-part-{id}"));
    {
        let mgr = TransferManager::new(scope.clone(), 8192);
        assert!(
            mgr.supports_durable_resume(),
            "Windows acceptance requires a verified local NTFS temp directory"
        );
        mgr.offer(TransferOffer {
            transfer_id: id,
            relative_path: "result.bin".into(),
            expected_size: 6,
            expected_sha256: sha256_hex(b"abcdef"),
        })?;
        mgr.write_chunk(id, 0, b"abc")?;
    }
    // A different file with the same bytes is not the original durable object.
    std::fs::rename(&part, root.path().join("held-original.bin"))?;
    std::fs::write(&part, b"abc")?;
    let mgr = TransferManager::new(scope.clone(), 8192);
    assert!(mgr.verified_checkpoint(id).is_err());
    drop(mgr);
    std::fs::remove_file(&part)?;
    std::fs::hard_link(&sentinel, &part)?;
    let mgr = TransferManager::new(scope, 8192);
    assert!(mgr.verified_checkpoint(id).is_err());
    assert!(mgr.commit(id).is_err());
    assert_eq!(std::fs::read(&sentinel)?, b"abc");
    assert!(!root.path().join("result.bin").exists());
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn destination_appearing_at_install_boundary_is_never_overwritten() -> TestResult {
    let root = TempDir::new()?;
    let scope = FileScope::new("PROJECT", root.path(), None)?;
    let mgr = TransferManager::new(scope, 8192);
    let id = RequestId::new();
    let destination = root.path().join("race.txt");
    mgr.offer(TransferOffer {
        transfer_id: id,
        relative_path: "race.txt".into(),
        expected_size: 3,
        expected_sha256: sha256_hex(b"new"),
    })?;
    mgr.write_chunk(id, 0, b"new")?;
    let result = mgr.commit_checked(id, || {
        std::fs::write(&destination, b"other editor").map_err(|_| {
            agentlink_domain::DomainError::new(ErrorCode::InternalError, "fixture write failed")
        })?;
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read(&destination)?, b"other editor");
    Ok(())
}

#[test]
fn bounded_listing_reports_io_omissions_but_not_policy_filters(
) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    std::fs::write(temp.path().join("visible.txt"), "ok")?;
    std::fs::write(temp.path().join(".env"), "synthetic")?;
    let scope = FileScope::new("PROJECT", temp.path(), None)?;
    let (entries, partial) = scope.list_snapshot(".", || Ok(()))?;
    assert_eq!(entries.len(), 1);
    assert!(!partial);
    // APFS rejects non-UTF-8 names at creation. A real disappearance after
    // enumeration but before descriptor-relative metadata exercises partial there.
    #[cfg(unix)]
    {
        std::fs::remove_file(temp.path().join(".env"))?;
        let removed = std::cell::Cell::new(false);
        let (entries, partial) = scope.list_snapshot(".", || {
            if !removed.replace(true) {
                std::fs::remove_file(temp.path().join("visible.txt")).map_err(|_| {
                    agentlink_domain::DomainError::invalid_argument("fixture removal failed")
                })?;
            }
            Ok(())
        })?;
        assert!(entries.is_empty() && partial);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStringExt;
        std::fs::write(
            temp.path().join(std::ffi::OsString::from_vec(vec![0xff])),
            "",
        )?;
        let (entries, partial) = scope.list_snapshot(".", || Ok(()))?;
        assert!(entries.is_empty());
        assert!(partial);
    }
    Ok(())
}

fn stage_replacement(
    mgr: &TransferManager,
    path: &str,
) -> Result<RequestId, agentlink_domain::DomainError> {
    let id = RequestId::new();
    mgr.offer(TransferOffer {
        transfer_id: id,
        relative_path: path.into(),
        expected_size: 3,
        expected_sha256: sha256_hex(b"new"),
    })?;
    mgr.write_chunk(id, 0, b"new")?;
    Ok(id)
}

#[test]
fn overwrite_preserves_edits_at_final_authorization() -> TestResult {
    let d = TempDir::new()?;
    let target = d.path().join("report");
    fs::write(&target, b"approved original")?;
    let scope = FileScope::new("P", d.path(), None)?;
    let mgr = TransferManager::new(scope, 8192);
    let id = stage_replacement(&mgr, "report")?;
    let err = mgr
        .commit_checked(id, || {
            fs::write(&target, b"other editor").map_err(|_| {
                agentlink_domain::DomainError::new(ErrorCode::InternalError, "fixture save failed")
            })?;
            Ok(())
        })
        .err()
        .ok_or("must not overwrite local edit")?;
    assert_eq!(err.code(), ErrorCode::RequestConflict);
    assert_eq!(fs::read(&target)?, b"other editor");
    Ok(())
}

#[cfg(unix)]
#[test]
fn overwrite_preserves_ordinary_mode_only_and_new_files_stay_private() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let d = TempDir::new()?;
    let target = d.path().join("build.sh");
    fs::write(&target, b"approved original")?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o4755))?;
    let mgr = TransferManager::new(FileScope::new("P", d.path(), None)?, 8192);
    let id = stage_replacement(&mgr, "build.sh")?;
    mgr.commit(id)?;
    assert_eq!(fs::read(&target)?, b"new");
    assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o7777, 0o755);
    let script = b"#!/bin/sh\nprintf devbridge-mode-ok";
    let script_id = RequestId::new();
    mgr.offer(TransferOffer {
        transfer_id: script_id,
        relative_path: "build.sh".into(),
        expected_size: script.len() as u64,
        expected_sha256: sha256_hex(script),
    })?;
    mgr.write_chunk(script_id, 0, script)?;
    mgr.commit(script_id)?;
    let executed = std::process::Command::new(&target).output()?;
    assert!(executed.status.success());
    assert_eq!(executed.stdout, b"devbridge-mode-ok");
    mgr.commit(stage_replacement(&mgr, "created.sh")?)?;
    assert_eq!(
        fs::metadata(d.path().join("created.sh"))?
            .permissions()
            .mode()
            & 0o7777,
        0o600
    );
    Ok(())
}

#[test]
fn conflicting_third_writer_keeps_name_and_displaced_original_survives_restart() -> TestResult {
    use std::io::Write;
    let d = TempDir::new()?;
    let target = d.path().join("report");
    fs::write(&target, b"original")?;
    let mut live_editor = fs::OpenOptions::new().append(true).open(&target)?;
    let scope = FileScope::new("P", d.path(), None)?;
    let mgr = TransferManager::new(scope.clone(), 8192);
    let id = stage_replacement(&mgr, "report")?;
    let backup = d.path().join(format!(".devbridge-meta-{id}.original"));
    let mut fence = 0;
    let err = mgr
        .commit_checked(id, || {
            fence += 1;
            if fence == 2 {
                fs::write(&target, b"published by another editor").map_err(|_| {
                    agentlink_domain::DomainError::new(
                        ErrorCode::InternalError,
                        "fixture editor failed",
                    )
                })?;
            }
            Ok(())
        })
        .err()
        .ok_or("cannot install or restore over the third writer")?;
    assert_eq!(err.code(), ErrorCode::StateUnknown);
    live_editor.write_all(b"-late-write")?;
    live_editor.sync_all()?;
    assert_eq!(fs::read(&target)?, b"published by another editor");
    assert_eq!(fs::read(&backup)?, b"original-late-write");
    assert!(scope
        .read_file(&format!(".devbridge-meta-{id}.original"))
        .is_err());
    drop(mgr);
    let restarted = TransferManager::new(scope, 8192);
    assert!(restarted.commit(id).is_err());
    restarted.abort(id)?;
    assert_eq!(fs::read(&target)?, b"published by another editor");
    assert_eq!(fs::read(&backup)?, b"original-late-write");
    Ok(())
}

#[test]
fn successful_replace_retains_live_editor_inode_and_honors_recovery_quota() -> TestResult {
    use std::io::Write;
    let d = TempDir::new()?;
    let target = d.path().join("report");
    fs::write(&target, vec![b'o'; 1023])?;
    let mut live_editor = fs::OpenOptions::new().append(true).open(&target)?;
    let scope = FileScope::new("P", d.path(), None)?;
    let mgr = TransferManager::new(scope.clone(), 1024);
    let id = stage_replacement(&mgr, "report")?;
    mgr.commit(id)?;
    live_editor.write_all(b"x")?;
    live_editor.sync_all()?;
    let backup = d.path().join(format!(".devbridge-meta-{id}.original"));
    assert_eq!(fs::read(&backup)?.last(), Some(&b'x'));
    assert_eq!(fs::read(&target)?, b"new");
    drop(mgr);
    let reopened = TransferManager::new(scope, 1024);
    let second = stage_replacement(&reopened, "report")?;
    assert_eq!(
        reopened
            .commit(second)
            .err()
            .ok_or("must not silently expire backups")?
            .code(),
        ErrorCode::MessageTooLarge
    );
    assert_eq!(fs::read(&target)?, b"new");
    assert_eq!(fs::read(&backup)?.len(), 1024);
    Ok(())
}

#[cfg(unix)]
#[test]
fn disk_denies_publish_and_rollback_owner_can_recover_original_without_replay() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let d = TempDir::new()?;
    let path = d.path().join("report");
    fs::write(&path, b"owner content")?;
    let scope = FileScope::new("P", d.path(), None)?;
    let mgr = TransferManager::new(scope.clone(), 8192);
    let id = stage_replacement(&mgr, "report")?;
    let original_permissions = fs::metadata(d.path())?.permissions();
    let mut fence = 0;
    let result = mgr.commit_checked(id, || {
        fence += 1;
        if fence == 2 {
            fs::set_permissions(d.path(), fs::Permissions::from_mode(0o500)).map_err(|_| {
                agentlink_domain::DomainError::new(ErrorCode::InternalError, "fixture chmod failed")
            })?;
        }
        Ok(())
    });
    fs::set_permissions(d.path(), original_permissions)?;
    // uid 0 bypasses a real non-writable directory; this fixture then cannot induce EACCES.
    if result.is_ok()
        && fs::metadata(&path).is_ok_and(|m| {
            use std::os::unix::fs::MetadataExt;
            m.uid() == 0
        })
    {
        return Ok(());
    }
    assert_eq!(
        result.err().ok_or("non-writable directory")?.code(),
        ErrorCode::StateUnknown
    );
    assert!(!path.exists());
    let saved = d.path().join(format!(".devbridge-meta-{id}.original"));
    assert_eq!(fs::read(&saved)?, b"owner content");
    drop(mgr);
    assert!(TransferManager::new(scope, 8192).commit(id).is_err());
    fs::rename(saved, &path)?;
    assert_eq!(fs::read(path)?, b"owner content");
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn mac_acl_that_cannot_be_preserved_denies_replace_and_restores_original() -> TestResult {
    let d = TempDir::new()?;
    let target = d.path().join("protected");
    fs::write(&target, b"protected")?;
    assert!(std::process::Command::new("/bin/chmod")
        .args(["+a", "everyone deny write"])
        .arg(&target)
        .status()?
        .success());
    let mgr = TransferManager::new(FileScope::new("P", d.path(), None)?, 8192);
    let id = stage_replacement(&mgr, "protected")?;
    assert_eq!(
        mgr.commit(id)
            .err()
            .ok_or("must not drop original ACL")?
            .code(),
        ErrorCode::PermissionDenied
    );
    assert_eq!(fs::read(&target)?, b"protected");
    assert!(std::process::Command::new("/bin/chmod")
        .arg("-N")
        .arg(target)
        .status()?
        .success());
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_rejects_acl_drift_without_replacing_the_protected_file() -> TestResult {
    use windows_permissions::{
        constants::{SeObjectType, SecurityInformation},
        utilities::current_process_sid,
        wrappers::{
            ConvertSidToStringSid, ConvertStringSecurityDescriptorToSecurityDescriptor,
            SetNamedSecurityInfo,
        },
    };
    let d = TempDir::new()?;
    let target = d.path().join("protected");
    fs::write(&target, b"private")?;
    let sid = current_process_sid()?;
    let owner = ConvertSidToStringSid(&sid)?;
    let descriptor = ConvertStringSecurityDescriptorToSecurityDescriptor(&format!(
        "D:P(A;;FA;;;{})",
        owner.to_str().ok_or("SID encoding")?
    ))?;
    SetNamedSecurityInfo(
        target.as_os_str(),
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
        None,
        None,
        descriptor.dacl(),
        None,
    )?;
    let mgr = TransferManager::new(FileScope::new("P", d.path(), None)?, 8192);
    let id = stage_replacement(&mgr, "protected")?;
    assert_eq!(
        mgr.commit(id)
            .err()
            .ok_or("must preserve access policy")?
            .code(),
        ErrorCode::PermissionDenied
    );
    assert_eq!(fs::read(target)?, b"private");
    Ok(())
}
