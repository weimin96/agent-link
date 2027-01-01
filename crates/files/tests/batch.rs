use agentlink_files::{
    batch::{Batch, MemberState},
    FileScope,
};
use std::io::Cursor;
use tempfile::tempdir;

#[test]
fn manifest_approval_is_exact_and_never_replaces_changed_files(
) -> Result<(), Box<dyn std::error::Error>> {
    let src = tempdir()?;
    let dst = tempdir()?;
    let source = FileScope::new("SOURCE", src.path(), None)?;
    let target = FileScope::new("TARGET", dst.path(), None)?;
    for (name, value) in [("a.txt", "alpha"), ("b.txt", "beta"), ("中文.txt", "same")] {
        std::fs::write(src.path().join(name), value)?;
    }
    std::fs::write(dst.path().join("中文.txt"), "same")?;
    let paths = ["a.txt", "b.txt", "中文.txt"].map(str::to_string);
    let batch = Batch::pack(&source, &paths)?;
    let mut data = vec![];
    batch.write(&mut data)?;
    let batch = Batch::read(Cursor::new(&data))?;
    assert!(batch.receive(&target, |_| Ok(false)).is_err());
    assert!(!dst.path().join("a.txt").exists());
    let receipt = batch.receive(&target, |preview| {
        assert_eq!(preview.members.len(), 3);
        assert_eq!(preview.members[2].state, MemberState::Identical);
        std::fs::write(dst.path().join("b.txt"), "concurrent edit")
            .map_err(|_| agentlink_domain::DomainError::invalid_argument("fixture"))?;
        Ok(true)
    })?;
    assert!(!receipt.complete);
    assert_eq!(receipt.members[0].state, MemberState::Installed);
    assert_eq!(receipt.members[1].state, MemberState::Conflict);
    assert_eq!(receipt.members[2].state, MemberState::NotAttempted);
    assert_eq!(std::fs::read(dst.path().join("b.txt"))?, b"concurrent edit");
    std::fs::remove_file(dst.path().join("b.txt"))?;
    let retry = batch.receive(&target, |_| Ok(true))?;
    assert!(retry.complete);
    assert_eq!(retry.members[0].state, MemberState::Identical);
    assert_eq!(retry.members[1].state, MemberState::Installed);
    assert_eq!(retry.members[2].state, MemberState::Identical);
    let last = data.len() - 1;
    data[last] ^= 1;
    assert!(Batch::read(Cursor::new(&data)).is_err());
    Ok(())
}

#[test]
fn rejects_ambiguous_names_hidden_members_and_invalid_payloads_before_writes(
) -> Result<(), Box<dyn std::error::Error>> {
    use agentlink_files::batch::{MAX_MEMBERS, MAX_MEMBER_BYTES};
    let src = tempdir()?;
    let scope = FileScope::new("scope", src.path(), None)?;
    std::fs::write(src.path().join("safe.txt"), b"x")?;
    let forged = |names: &[&str], data: &[u8]| {
        let header=serde_json::to_vec(&names.iter().map(|p| serde_json::json!({"path":p,"size":1,"sha256":agentlink_files::sha256_hex(b"x")})).collect::<Vec<_>>())?;
        let mut result = b"DBBATCH1".to_vec();
        result.extend_from_slice(&(header.len() as u32).to_be_bytes());
        result.extend_from_slice(&header);
        result.extend_from_slice(data);
        Ok::<_, serde_json::Error>(result)
    };
    for name in [
        "../safe.txt",
        "/safe.txt",
        "dir/.env",
        "dir/credentials",
        "safe.txt:stream",
        "foo/./x",
        "foo//x",
        "CON.txt",
        "COM¹.txt",
        "a\\b",
        "h\u{202e}txt",
        "dir/trailing.",
    ] {
        assert!(
            Batch::read(&forged(&[name], b"x")?[..]).is_err(),
            "{name:?}"
        );
    }
    for names in [
        vec!["A.txt", "a.txt"],
        vec!["file", "file/x"],
        vec!["a/b", "a"],
    ] {
        assert!(Batch::read(&forged(&names, b"xx")?[..]).is_err());
    }
    for payload in [b"".as_slice(), b"xy", b"y"] {
        assert!(Batch::read(&forged(&["safe.txt"], payload)?[..]).is_err());
    }
    std::fs::write(
        src.path().join("large.txt"),
        vec![b'x'; MAX_MEMBER_BYTES + 1],
    )?;
    assert!(Batch::pack(&scope, &["large.txt".to_string()]).is_err());
    assert!(Batch::pack(&scope, &vec!["safe.txt".to_string(); MAX_MEMBERS + 1]).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn destination_link_and_hardlink_are_not_followed() -> Result<(), Box<dyn std::error::Error>> {
    let src = tempdir()?;
    let dst = tempdir()?;
    let outside = tempdir()?;
    std::fs::write(src.path().join("a.txt"), b"incoming")?;
    std::fs::write(outside.path().join("other.txt"), b"original")?;
    let batch = Batch::pack(&FileScope::new("src", src.path(), None)?, &["a.txt".into()])?;
    let scope = FileScope::new("dst", dst.path(), None)?;
    let dest = dst.path().join("a.txt");
    let external = outside.path().join("other.txt");
    std::os::unix::fs::symlink(&external, &dest)?;
    assert!(batch.receive(&scope, |_| Ok(true)).is_err());
    std::fs::remove_file(&dest)?;
    std::fs::hard_link(&external, &dest)?;
    assert!(batch.receive(&scope, |_| Ok(true)).is_err());
    assert_eq!(std::fs::read(external)?, b"original");
    Ok(())
}

#[test]
fn preexisting_conflict_blocks_whole_import_and_empty_files_are_verified(
) -> Result<(), Box<dyn std::error::Error>> {
    let src = tempdir()?;
    let dst = tempdir()?;
    let source = FileScope::new("S", src.path(), None)?;
    let target = FileScope::new("T", dst.path(), None)?;
    std::fs::write(src.path().join("empty.txt"), b"")?;
    std::fs::write(src.path().join("other.txt"), b"new")?;
    std::fs::write(dst.path().join("other.txt"), b"old")?;
    let batch = Batch::pack(&source, &["empty.txt".into(), "other.txt".into()])?;
    let mut asked = false;
    let blocked = batch.receive(&target, |_| {
        asked = true;
        Ok(true)
    })?;
    assert!(!asked && !blocked.complete);
    assert_eq!(blocked.members[0].state, MemberState::NotAttempted);
    assert_eq!(blocked.members[1].state, MemberState::Conflict);
    assert!(!dst.path().join("empty.txt").exists());
    std::fs::remove_file(dst.path().join("other.txt"))?;
    let result = batch.receive(&target, |_| Ok(true))?;
    assert!(result.complete);
    assert_eq!(std::fs::metadata(dst.path().join("empty.txt"))?.len(), 0);
    Ok(())
}
