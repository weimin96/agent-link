use super::delta::*;
use crate::{sha256_hex, FileScope};
use std::{
    error::Error,
    fs::{self, File},
    path::Path,
};
type T = std::result::Result<(), Box<dyn Error>>;
fn fixture_io(_: std::io::Error) -> agentlink_domain::DomainError {
    agentlink_domain::DomainError::invalid_argument("fixture IO failed")
}
fn scope(p: &Path) -> Result<FileScope, agentlink_domain::DomainError> {
    FileScope::new("DELTA", p, None)
}
fn out(path: &Path) -> std::io::Result<File> {
    File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(path)
}
fn random(n: usize) -> Vec<u8> {
    let mut seed = 533u32;
    (0..n)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        })
        .collect()
}
#[test]
fn input_selection_bound_and_local_consent() -> T {
    let s = tempfile::tempdir()?;
    let d = tempfile::tempdir()?;
    let s = scope(s.path())?;
    let d = scope(d.path())?;
    for paths in [
        vec!["../a"],
        vec!["nested/.env"],
        vec!["a", "A"],
        vec!["a", "a/b"],
        vec!["p.dbanchor"],
        vec!["p.dbdelta"],
        vec![""],
        vec!["file.dbbasis"],
    ] {
        let paths = paths.into_iter().map(str::to_owned).collect::<Vec<_>>();
        assert!(basis(&d, &paths).is_err());
    }
    let names = vec!["file".into(), "notes".into()];
    let (b, _) = basis(&d, &names)?;
    assert!(pack(&s, &b, &names[..1], std::io::sink()).is_err());
    let sparse = File::create_new(s.canonical_root().join("file"))?;
    sparse.set_len(64 * 1024 * 1024 + 1)?;
    assert!(pack(&s, &b, &names, std::io::sink()).is_err());
    assert!(read_json::<Basis>(std::io::repeat(b' ').take(512 * 1024 + 1)).is_err());
    Ok(())
}
#[test]
fn changed_object_or_root_after_review_never_overwritten() -> T {
    let s = tempfile::tempdir()?;
    let d = tempfile::tempdir()?;
    let alt = tempfile::tempdir()?;
    let p = d.path().join("x");
    let names = vec!["x".into()];
    fs::write(&p, b"old")?;
    fs::write(s.path().join("x"), b"new")?;
    let (b, a) = basis(&scope(d.path())?, &names)?;
    let mut f = out(&s.path().join("package.dbdelta"))?;
    pack(&scope(s.path())?, &b, &names, &mut f)?;
    assert!(inspect(&scope(alt.path())?, &a, &mut f).is_err());
    let r = receive(&scope(d.path())?, &a, &mut f, |_| {
        fs::rename(&p, d.path().join("renamed")).map_err(fixture_io)?;
        fs::write(&p, b"old").map_err(fixture_io)?;
        Ok(true)
    })?;
    assert!(!r.complete);
    assert_eq!(r.applied[0].state, "failed");
    assert_eq!(fs::read(p)?, b"old");
    Ok(())
}
#[test]
fn late_new_destination_and_cancellation_do_not_overwrite() -> T {
    let s = tempfile::tempdir()?;
    let d = tempfile::tempdir()?;
    let names = vec!["new".into()];
    fs::write(s.path().join("new"), b"source")?;
    let (b, a) = basis(&scope(d.path())?, &names)?;
    let mut f = out(&s.path().join("p.dbdelta"))?;
    pack(&scope(s.path())?, &b, &names, &mut f)?;
    assert!(receive(&scope(d.path())?, &a, &mut f, |_| Ok(false)).is_err());
    assert!(!d.path().join("new").exists());
    let r = receive(&scope(d.path())?, &a, &mut f, |_| {
        fs::write(d.path().join("new"), b"local").map_err(fixture_io)?;
        Ok(true)
    })?;
    assert!(!r.complete);
    assert_eq!(fs::read(d.path().join("new"))?, b"local");
    Ok(())
}
use std::io::{Read, Seek, SeekFrom, Write};
#[test]
fn rejects_corrupt_payload_before_approval_and_preserves_base() -> T {
    let s = tempfile::tempdir()?;
    let d = tempfile::tempdir()?;
    let paths = vec!["v.bin".into()];
    let base = random(5 * 65536);
    let mut edited = base.clone();
    edited[65536 * 2] = 12;
    edited[65536 * 2 + 1] = 32;
    fs::write(d.path().join("v.bin"), &base)?;
    fs::write(s.path().join("v.bin"), &edited)?;
    let (b, a) = basis(&scope(d.path())?, &paths)?;
    let mut bytes = Vec::new();
    let r = pack(&scope(s.path())?, &b, &paths, &mut bytes)?;
    assert_eq!(r.members[0].mode, Mode::Blocks);
    let n = bytes.len();
    bytes[n - 1] ^= 1;
    let mut file = out(&s.path().join("p.dbdelta"))?;
    file.write_all(&bytes)?;
    let called = std::cell::Cell::new(false);
    assert!(receive(&scope(d.path())?, &a, &mut file, |_| {
        called.set(true);
        Ok(false)
    })
    .is_err());
    assert!(!called.get());
    assert_eq!(
        sha256_hex(&fs::read(d.path().join("v.bin"))?),
        sha256_hex(&base)
    );
    Ok(())
}
#[test]
fn conservative_repetitive_and_shifted_content_choose_full() -> T {
    let s = tempfile::tempdir()?;
    let d = tempfile::tempdir()?;
    let old = vec![b'a'; 3 * 65536];
    let mut changed = old.clone();
    changed[65536..2 * 65536].fill(b'z');
    let before = random(3 * 65536);
    let mut shifted = before.clone();
    shifted.rotate_left(1);
    for (name, a, b) in [("repeat.bin", old, changed), ("shift.bin", before, shifted)] {
        fs::write(d.path().join(name), a)?;
        fs::write(s.path().join(name), b)?;
    }
    let paths = vec!["repeat.bin".into(), "shift.bin".into()];
    let (b, a) = basis(&scope(d.path())?, &paths)?;
    let mut f = out(&s.path().join("p.dbdelta"))?;
    let r = pack(&scope(s.path())?, &b, &paths, &mut f)?;
    assert!(r.members.iter().all(|m| m.mode == Mode::Full));
    assert_eq!(r.payload_bytes, 6 * 65536);
    f.seek(SeekFrom::End(0))?;
    f.write_all(b"trailing")?;
    assert!(inspect(&scope(d.path())?, &a, &mut f).is_err());
    Ok(())
}
#[test]
fn mutation_after_first_commit_is_partial_and_reported() -> T {
    let s = tempfile::tempdir()?;
    let d = tempfile::tempdir()?;
    let paths = vec!["a".into(), "b".into(), "c".into()];
    for p in &paths {
        fs::write(s.path().join(p), b"source")?;
    }
    let (b, a) = basis(&scope(d.path())?, &paths)?;
    let mut f = out(&s.path().join("p.dbdelta"))?;
    pack(&scope(s.path())?, &b, &paths, &mut f)?;
    let r = receive(&scope(d.path())?, &a, &mut f, |_| {
        fs::write(d.path().join("b"), b"local").map_err(fixture_io)?;
        Ok(true)
    })?;
    assert!(!r.complete);
    assert_eq!(
        r.applied.iter().map(|x| x.state).collect::<Vec<_>>(),
        ["installed", "failed", "not_attempted"]
    );
    assert_eq!(fs::read(d.path().join("a"))?, b"source");
    assert_eq!(fs::read(d.path().join("b"))?, b"local");
    assert!(!d.path().join("c").exists());
    Ok(())
}
