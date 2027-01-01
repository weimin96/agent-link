//! Deterministic, bounded data-only directory streams. No shell, executable
//! metadata, links, compression, arbitrary extraction paths or overwrites.
use crate::{
    local_io::local_anchor,
    scope::validate_segment,
    sensitive_path::{ensure_shareable_path, is_sensitive_name},
    transfer_fs::{persistent_token, FileToken, RootDir, SafeDir},
};
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"AGLDIR01";
const HARD_ENTRIES: usize = 4096;
const HARD_DEPTH: usize = 32;
const HARD_HEADER: usize = 2 * 1024 * 1024;
const HARD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const PATH_BYTES: usize = 1024;
#[derive(Debug, Clone, Copy)]
pub struct DirectoryLimits {
    pub entries: usize,
    pub depth: usize,
    pub bytes: u64,
}
impl Default for DirectoryLimits {
    fn default() -> Self {
        Self {
            entries: HARD_ENTRIES,
            depth: 16,
            bytes: HARD_BYTES - 4 * 1024 * 1024,
        }
    }
}
impl DirectoryLimits {
    fn checked(self) -> Result<Self, DomainError> {
        if self.entries > 0
            && self.entries <= HARD_ENTRIES
            && self.depth > 0
            && self.depth <= HARD_DEPTH
            && self.bytes > 0
            && self.bytes <= HARD_BYTES - 4 * 1024 * 1024
        {
            Ok(self)
        } else {
            Err(limit())
        }
    }
}
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Directory,
    File,
}
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    kind: Kind,
    size: u64,
}
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DirectorySummary {
    pub files_count: u32,
    /// Includes the selected root directory itself, even if empty.
    pub directories_count: u32,
    pub content_bytes: u64,
    pub archive_bytes: u64,
    pub manifest_sha256: String,
}
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "directory contains inaccessible, sensitive, linked or unsafe entries",
    )
}
fn changed() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "source directory changed during preparation",
    )
}
fn limit() -> DomainError {
    DomainError::new(
        ErrorCode::MessageTooLarge,
        "directory exceeds transfer limits",
    )
}
fn malformed() -> DomainError {
    DomainError::invalid_argument("invalid directory archive")
}
fn io_error() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "directory stream I/O unavailable")
}
fn authorize_path(s: &str) -> Result<(), DomainError> {
    if s.len() > 255
        || s.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || s.chars()
            .any(|c| matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        || is_sensitive_name(s)
    {
        return Err(denied());
    }
    if matches!(
        s.split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase()
            .as_str(),
        "CONIN$"
            | "CONOUT$"
            | "CLOCK$"
            | "COM0"
            | "LPT0"
            | "COM¹"
            | "COM²"
            | "COM³"
            | "LPT¹"
            | "LPT²"
            | "LPT³"
    ) {
        return Err(denied());
    }
    validate_segment(s).map_err(|_| denied())
}
fn path_key(path: &str, limits: DirectoryLimits) -> Result<String, DomainError> {
    if path.is_empty() || path.len() > PATH_BYTES || path.split('/').count() > limits.depth {
        return Err(limit());
    }
    for part in path.split('/') {
        authorize_path(part)?;
    }
    Ok(path.to_lowercase())
}
fn validate_manifest(
    entries: &[Entry],
    header: &[u8],
    limits: DirectoryLimits,
) -> Result<DirectorySummary, DomainError> {
    let limits = limits.checked()?;
    if entries.len() > limits.entries || header.len() > HARD_HEADER {
        return Err(limit());
    }
    let mut files = 0;
    let mut dirs = 1;
    let mut total = 0u64;
    let mut names = BTreeMap::new();
    let mut exact = BTreeSet::new();
    let mut previous = None::<&str>;
    for entry in entries {
        let key = path_key(&entry.path, limits)?;
        if previous.is_some_and(|p| p >= entry.path.as_str())
            || names.insert(key, entry.kind).is_some()
        {
            return Err(malformed());
        }
        previous = Some(&entry.path);
        if let Some((parent, _)) = entry.path.rsplit_once('/') {
            if !exact.contains(parent) {
                return Err(malformed());
            }
        }
        match entry.kind {
            Kind::Directory => {
                if entry.size != 0 {
                    return Err(malformed());
                }
                dirs += 1;
                exact.insert(entry.path.as_str());
            }
            Kind::File => {
                files += 1;
                total = total.checked_add(entry.size).ok_or_else(limit)?;
                if total > limits.bytes {
                    return Err(limit());
                }
            }
        }
    }
    let archive_bytes = 12u64
        .checked_add(header.len() as u64)
        .and_then(|v| v.checked_add(total))
        .and_then(|v| v.checked_add(u64::from(files) * 32))
        .ok_or_else(limit)?;
    if archive_bytes > HARD_BYTES {
        return Err(limit());
    }
    Ok(DirectorySummary {
        files_count: files,
        directories_count: dirs,
        content_bytes: total,
        archive_bytes,
        manifest_sha256: hex::encode(Sha256::digest(header)),
    })
}
type DirId = (u64, u64, Option<u64>);
#[derive(Clone, Eq, PartialEq)]
struct SourceEntry {
    entry: Entry,
    identity: SourceIdentity,
}
#[derive(Clone, Eq, PartialEq)]
enum SourceIdentity {
    Directory(DirId),
    File(FileToken, std::time::SystemTime, i128),
}
fn stamp(file: &File) -> Result<SourceIdentity, DomainError> {
    let token = persistent_token(file)?.ok_or_else(denied)?;
    let modified = file
        .metadata()
        .and_then(|m| m.modified())
        .map_err(|_| denied())?;
    #[cfg(unix)]
    let change = {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata().map_err(|_| denied())?;
        i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec())
    };
    #[cfg(not(unix))]
    let change = 0;
    Ok(SourceIdentity::File(token, modified, change))
}
fn directory_at(root: &SafeDir, path: &str) -> Result<SafeDir, DomainError> {
    let mut parts = path.split('/');
    let first = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(malformed)?;
    let mut at = root.child_directory(OsStr::new(first))?;
    for part in parts {
        at = at.child_directory(OsStr::new(part))?;
    }
    Ok(at)
}
fn with_parent<T>(
    root: &SafeDir,
    path: &str,
    f: impl FnOnce(&SafeDir, &OsStr) -> Result<T, DomainError>,
) -> Result<T, DomainError> {
    if let Some((parent, name)) = path.rsplit_once('/') {
        let dir = directory_at(root, parent)?;
        f(&dir, OsStr::new(name))
    } else {
        f(root, OsStr::new(path))
    }
}
fn scan(
    root: &SafeDir,
    path: &Path,
    prefix: &str,
    limits: DirectoryLimits,
    output: &mut Vec<SourceEntry>,
    bytes: &mut u64,
    check: &mut impl FnMut() -> Result<(), DomainError>,
) -> Result<(), DomainError> {
    let mut children = Vec::new();
    for entry in root.entries()? {
        check()?;
        if output.len().saturating_add(children.len()) >= limits.entries {
            return Err(limit());
        }
        let entry = entry.map_err(|_| denied())?;
        let name = entry.file_name().into_string().map_err(|_| denied())?;
        authorize_path(&name)?;
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        path_key(&rel, limits)?;
        ensure_shareable_path(&path.join(&name))?;
        let kind = entry.file_type().map_err(|_| denied())?;
        if kind.is_dir() {
            children.push((name, rel, Kind::Directory));
        } else if kind.is_file() {
            children.push((name, rel, Kind::File));
        } else {
            return Err(denied());
        }
    }
    children.sort_unstable_by(|a, b| a.1.cmp(&b.1));
    for (name, rel, kind) in children {
        check()?;
        if output.len() >= limits.entries {
            return Err(limit());
        }
        match kind {
            Kind::Directory => {
                let child = root.child_directory(OsStr::new(&name))?;
                output.push(SourceEntry {
                    entry: Entry {
                        path: rel.clone(),
                        kind,
                        size: 0,
                    },
                    identity: SourceIdentity::Directory(child.directory_identity()?),
                });
                scan(
                    &child,
                    &path.join(&name),
                    &rel,
                    limits,
                    output,
                    bytes,
                    check,
                )?;
            }
            Kind::File => {
                let file = root
                    .open_existing(OsStr::new(&name), false)?
                    .ok_or_else(changed)?;
                let size = file.metadata().map_err(|_| denied())?.len();
                *bytes = bytes.checked_add(size).ok_or_else(limit)?;
                if *bytes > limits.bytes {
                    return Err(limit());
                }
                output.push(SourceEntry {
                    entry: Entry {
                        path: rel,
                        kind,
                        size,
                    },
                    identity: stamp(&file)?,
                });
            }
        }
    }
    Ok(())
}
fn open_source(path: &Path) -> Result<(RootDir, PathBuf, SafeDir), DomainError> {
    ensure_shareable_path(path)?;
    let (fs, path) = local_anchor(path)?;
    let parent = fs.parent(&path)?;
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(denied)?;
    authorize_path(name)?;
    let root = parent.child_directory(OsStr::new(name))?;
    Ok((fs, path, root))
}
fn read_payload(
    mut input: impl Read,
    size: u64,
    mut output: impl Write,
    check: &mut impl FnMut() -> Result<(), DomainError>,
) -> Result<[u8; 32], DomainError> {
    let mut hasher = Sha256::new();
    let mut left = size;
    let mut bytes = [0u8; 64 * 1024];
    while left > 0 {
        check()?;
        let n = left.min(bytes.len() as u64) as usize;
        input.read_exact(&mut bytes[..n]).map_err(|_| changed())?;
        output.write_all(&bytes[..n]).map_err(|_| io_error())?;
        hasher.update(&bytes[..n]);
        left -= n as u64;
    }
    Ok(hasher.finalize().into())
}
/// Stream one deterministic snapshot into an already owner-private regular file.
/// A successful result certifies all names, kinds and bytes were captured.
pub fn pack(
    source: &Path,
    output: &mut File,
    limits: DirectoryLimits,
    mut check: impl FnMut() -> Result<(), DomainError>,
) -> Result<DirectorySummary, DomainError> {
    let limits = limits.checked()?;
    crate::private_staging::verify_file(output)?;
    let (filesystem, path, root) = open_source(source)?;
    let identity = root.directory_identity()?;
    let mut collected = Vec::new();
    let mut bytes = 0;
    scan(
        &root,
        &path,
        "",
        limits,
        &mut collected,
        &mut bytes,
        &mut check,
    )?;
    collected.sort_unstable_by(|a, b| a.entry.path.cmp(&b.entry.path));
    let entries = collected
        .iter()
        .map(|e| e.entry.clone())
        .collect::<Vec<_>>();
    let header = serde_json::to_vec(&entries).map_err(|_| malformed())?;
    let summary = validate_manifest(&entries, &header, limits)?;
    output
        .set_len(0)
        .and_then(|()| output.seek(SeekFrom::Start(0)))
        .map_err(|_| io_error())?;
    output
        .write_all(MAGIC)
        .and_then(|()| output.write_all(&(header.len() as u32).to_be_bytes()))
        .and_then(|()| output.write_all(&header))
        .map_err(|_| io_error())?;
    for item in &collected {
        if item.entry.kind == Kind::Directory {
            continue;
        }
        with_parent(&root, &item.entry.path, |dir, name| {
            let mut f = dir.open_existing(name, false)?.ok_or_else(changed)?;
            if stamp(&f)? != item.identity
                || f.metadata().map_err(|_| changed())?.len() != item.entry.size
            {
                return Err(changed());
            }
            let hash = read_payload(&mut f, item.entry.size, &mut *output, &mut check)?;
            let mut extra = [0u8; 1];
            if f.read(&mut extra).map_err(|_| changed())? != 0 || stamp(&f)? != item.identity {
                return Err(changed());
            }
            output.write_all(&hash).map_err(|_| io_error())?;
            Ok(())
        })?;
    }
    let live = filesystem
        .parent(&path)?
        .child_directory(path.file_name().ok_or_else(denied)?)?;
    if live.directory_identity() != Ok(identity) {
        return Err(changed());
    }
    let mut fresh = Vec::new();
    let mut size = 0;
    scan(&live, &path, "", limits, &mut fresh, &mut size, &mut check)?;
    fresh.sort_unstable_by(|a, b| a.entry.path.cmp(&b.entry.path));
    if fresh != collected || size != bytes {
        return Err(changed());
    }
    check()?;
    output
        .sync_all()
        .and_then(|()| output.seek(SeekFrom::Start(0)))
        .map_err(|_| io_error())?;
    Ok(summary)
}
fn read_manifest(
    input: &mut File,
    limits: DirectoryLimits,
) -> Result<(Vec<Entry>, DirectorySummary), DomainError> {
    input.seek(SeekFrom::Start(0)).map_err(|_| malformed())?;
    let mut fixed = [0u8; 12];
    input.read_exact(&mut fixed).map_err(|_| malformed())?;
    if &fixed[..8] != MAGIC {
        return Err(malformed());
    }
    let count = u32::from_be_bytes(fixed[8..].try_into().map_err(|_| malformed())?) as usize;
    if count == 0 || count > HARD_HEADER {
        return Err(limit());
    }
    let mut header = vec![0; count];
    input.read_exact(&mut header).map_err(|_| malformed())?;
    let entries: Vec<Entry> = serde_json::from_slice(&header).map_err(|_| malformed())?;
    let summary = validate_manifest(&entries, &header, limits)?;
    // Exact deterministic encoding and length, no trailing hidden payload.
    if serde_json::to_vec(&entries).map_err(|_| malformed())? != header
        || input.metadata().map_err(|_| malformed())?.len() != summary.archive_bytes
    {
        return Err(malformed());
    }
    Ok((entries, summary))
}
pub fn inspect(input: &mut File, limits: DirectoryLimits) -> Result<DirectorySummary, DomainError> {
    read_manifest(input, limits).map(|(_, summary)| summary)
}

enum Owned {
    Directory(String, DirId),
    File(String, FileToken),
}
fn cleanup(
    parent: &SafeDir,
    stage_name: &OsStr,
    id: DirId,
    owned: &[Owned],
) -> Result<(), DomainError> {
    let stage = parent.child_directory(stage_name)?;
    if stage.directory_identity()? != id {
        return Err(denied());
    }
    for item in owned.iter().rev() {
        match item {
            Owned::Directory(path, identity) => with_parent(&stage, path, |dir, name| {
                dir.remove_empty_directory(name, *identity)
            })?,
            Owned::File(path, token) => with_parent(&stage, path, |dir, name| {
                let file = dir.open_existing(name, false)?.ok_or_else(denied)?;
                if persistent_token(&file)?.as_ref() != Some(token) {
                    return Err(denied());
                }
                dir.remove_owned(name, &file)
            })?,
        }
    }
    drop(stage);
    parent.remove_empty_directory(stage_name, id)?;
    parent.sync()
}
fn verify_materialized(
    root: &SafeDir,
    owned: &[Owned],
    digests: &BTreeMap<String, (u64, [u8; 32])>,
    check: &mut impl FnMut() -> Result<(), DomainError>,
) -> Result<(), DomainError> {
    let mut children: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for item in owned {
        let path = match item {
            Owned::Directory(p, _) | Owned::File(p, _) => p,
        };
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
        children
            .entry(parent.to_owned())
            .or_default()
            .insert(name.to_owned());
        if matches!(item, Owned::Directory(..)) {
            children.entry(path.clone()).or_default();
        }
    }
    children.entry(String::new()).or_default();
    for (path, expected) in children {
        check()?;
        let list = |dir: &SafeDir| -> Result<(), DomainError> {
            let mut names = BTreeSet::new();
            for entry in dir.entries()? {
                if names.len() >= expected.len() {
                    return Err(changed());
                }
                names.insert(
                    entry
                        .map_err(|_| changed())?
                        .file_name()
                        .into_string()
                        .map_err(|_| changed())?,
                );
            }
            if names != expected {
                return Err(changed());
            }
            Ok(())
        };
        if path.is_empty() {
            list(root)?;
        } else {
            list(&directory_at(root, &path)?)?;
        }
    }
    for item in owned {
        check()?;
        match item {
            Owned::Directory(path, id) => {
                if directory_at(root, path)?.directory_identity()? != *id {
                    return Err(changed());
                }
            }
            Owned::File(path, token) => with_parent(root, path, |dir, name| {
                let file = dir.open_existing(name, false)?.ok_or_else(changed)?;
                let (size, expected) = digests.get(path).ok_or_else(changed)?;
                if persistent_token(&file)?.as_ref() != Some(token)
                    || file.metadata().map_err(|_| changed())?.len() != *size
                {
                    return Err(changed());
                }
                if read_payload(&file, *size, std::io::sink(), check)? != *expected {
                    return Err(changed());
                }
                dir.ensure(name, &file)
            })?,
        }
    }
    Ok(())
}
/// Verify every member and publish a new directory atomically/no-clobber under
/// an anchored destination parent. An unknown outcome is never a success.
pub fn publish(
    input: &mut File,
    destination: &Path,
    limits: DirectoryLimits,
    check: impl FnMut() -> Result<(), DomainError>,
) -> Result<DirectorySummary, DomainError> {
    publish_bound(input, destination, limits, None, check)
}
pub(crate) fn publish_bound(
    input: &mut File,
    destination: &Path,
    limits: DirectoryLimits,
    expected_parent: Option<DirId>,
    mut check: impl FnMut() -> Result<(), DomainError>,
) -> Result<DirectorySummary, DomainError> {
    let (entries, summary) = read_manifest(input, limits)?;
    ensure_shareable_path(destination)?;
    let (filesystem, path) = local_anchor(destination)?;
    let parent = filesystem.parent(&path)?;
    if let Some(expected) = expected_parent {
        if parent.directory_identity()? != expected {
            return Err(denied());
        }
    }
    let target = path.file_name().ok_or_else(denied)?;
    authorize_path(target.to_str().ok_or_else(denied)?)?;
    parent.directory_entry_absent(target)?;
    check()?;
    let stage_name = OsString::from(format!(".agentlink-dir-stage-{}", RequestId::new()));
    let stage = parent.create_directory(&stage_name)?;
    let identity = stage.directory_identity()?;
    let mut owned = Vec::new();
    let mut digests = BTreeMap::new();
    let result = (|| {
        stage.verify_private_directory()?;
        for entry in entries {
            check()?;
            with_parent(&stage, &entry.path, |dir, name| {
                match entry.kind {
                    Kind::Directory => {
                        let created = dir.create_directory(name)?;
                        owned.push(Owned::Directory(
                            entry.path.clone(),
                            created.directory_identity()?,
                        ));
                        created.sync()?;
                    }
                    Kind::File => {
                        let mut file = dir.create(name)?;
                        owned.push(Owned::File(
                            entry.path.clone(),
                            persistent_token(&file)?.ok_or_else(denied)?,
                        ));
                        let actual = read_payload(&mut *input, entry.size, &mut file, &mut check)?;
                        let mut expected = [0u8; 32];
                        input.read_exact(&mut expected).map_err(|_| malformed())?;
                        if actual != expected {
                            return Err(malformed());
                        }
                        file.sync_all().map_err(|_| io_error())?;
                        dir.ensure(name, &file)?;
                        digests.insert(entry.path.clone(), (entry.size, actual));
                    }
                }
                dir.sync()
            })?;
        }
        verify_materialized(&stage, &owned, &digests, &mut check)?;
        stage.sync()?;
        check()?;
        let live = filesystem.parent(&path)?;
        if live.directory_identity()? != parent.directory_identity()?
            || live.child_directory(&stage_name)?.directory_identity()? != identity
        {
            return Err(denied());
        }
        parent.directory_entry_absent(target)?;
        Ok(())
    })();
    drop(stage);
    if let Err(e) = result {
        if cleanup(&parent, &stage_name, identity, &owned).is_err() {
            return Err(io_error());
        }
        return Err(e);
    }
    if let Err(e) = check() {
        if cleanup(&parent, &stage_name, identity, &owned).is_err() {
            return Err(io_error());
        }
        return Err(e);
    }
    if let Err(e) = parent.move_exclusive(&stage_name, target) {
        if cleanup(&parent, &stage_name, identity, &owned).is_err() {
            return Err(io_error());
        }
        return Err(e);
    }
    // Verify actual entry after publication. The destination must never be
    // deleted as "rollback" if an acknowledgement or final verification fails.
    let published = parent.child_directory(target).map_err(|_| io_error())?;
    if published.directory_identity() != Ok(identity)
        || verify_materialized(&published, &owned, &digests, &mut || Ok(())).is_err()
        || parent.sync().is_err()
    {
        return Err(io_error());
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Result<(tempfile::TempDir, PathBuf, PathBuf), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let src = root.path().join("source");
        std::fs::create_dir(&src)?;
        std::fs::create_dir(src.join("sub"))?;
        std::fs::create_dir(src.join("sub/empty"))?;
        std::fs::write(src.join("a.txt"), b"hello directory")?;
        std::fs::write(src.join(".ordinary"), b"ordinary hidden")?;
        std::fs::write(src.join("sub/数据.txt"), b"nested contents")?;
        let dest = root.path().join("destination");
        Ok((root, src, dest))
    }
    #[test]
    fn streams_deterministic_tree_and_publishes_empty_dirs_exclusively(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (root, src, dest) = fixture()?;
        let mut a = crate::private_staging::create_file(&root.path().join("first.bundle"))?;
        let mut b = crate::private_staging::create_file(&root.path().join("second.bundle"))?;
        let limits = DirectoryLimits::default();
        let summary = pack(&src, &mut a, limits, || Ok(()))?;
        assert_eq!(summary.files_count, 3);
        assert_eq!(summary.directories_count, 3);
        assert_eq!(summary, pack(&src, &mut b, limits, || Ok(()))?);
        assert_eq!(
            crate::scope::sha256_reader(&a)?,
            crate::scope::sha256_reader(&b)?
        );
        assert_eq!(summary, publish(&mut a, &dest, limits, || Ok(()))?);
        assert_eq!(std::fs::read(dest.join("a.txt"))?, b"hello directory");
        assert_eq!(
            std::fs::read(dest.join("sub/数据.txt"))?,
            b"nested contents"
        );
        assert!(dest.join("sub/empty").is_dir());
        assert_eq!(std::fs::read(dest.join(".ordinary"))?, b"ordinary hidden");
        let e = publish(&mut a, &dest, limits, || Ok(())).unwrap_err();
        assert_eq!(e.code(), ErrorCode::RequestConflict);
        assert_eq!(std::fs::read(dest.join("a.txt"))?, b"hello directory");
        Ok(())
    }
    #[test]
    fn rejects_hidden_sensitive_tree_and_budget_before_publish(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (root, src, dest) = fixture()?;
        let mut a = crate::private_staging::create_file(&root.path().join("first.bundle"))?;
        assert_eq!(
            pack(
                &src,
                &mut a,
                DirectoryLimits {
                    entries: 2,
                    ..DirectoryLimits::default()
                },
                || Ok(())
            )
            .unwrap_err()
            .code(),
            ErrorCode::MessageTooLarge
        );
        std::fs::write(src.join(".env"), b"not shareable")?;
        assert_eq!(
            pack(&src, &mut a, DirectoryLimits::default(), || Ok(()))
                .unwrap_err()
                .code(),
            ErrorCode::PermissionDenied
        );
        assert!(!dest.exists());
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn rejects_symlink_and_hardlink_members_without_reading_outside(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (root, src, _) = fixture()?;
        let outside = root.path().join("outside.txt");
        std::fs::write(&outside, b"private")?;
        let mut a = crate::private_staging::create_file(&root.path().join("first.bundle"))?;
        std::os::unix::fs::symlink(&outside, src.join("link"))?;
        assert!(pack(&src, &mut a, DirectoryLimits::default(), || Ok(())).is_err());
        std::fs::remove_file(src.join("link"))?;
        std::fs::hard_link(&outside, src.join("link"))?;
        assert!(pack(&src, &mut a, DirectoryLimits::default(), || Ok(())).is_err());
        assert_eq!(std::fs::read(outside)?, b"private");
        Ok(())
    }
    #[test]
    fn malformed_payload_and_cancel_preserve_existing_and_no_partial_tree(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (root, src, dest) = fixture()?;
        let mut a = crate::private_staging::create_file(&root.path().join("first.bundle"))?;
        let summary = pack(&src, &mut a, DirectoryLimits::default(), || Ok(()))?;
        a.seek(SeekFrom::End(-1))?;
        a.write_all(&[0xff])?;
        assert!(publish(&mut a, &dest, DirectoryLimits::default(), || Ok(())).is_err());
        assert!(!dest.exists());
        assert_eq!(std::fs::read_dir(root.path())?.count(), 2);
        pack(&src, &mut a, DirectoryLimits::default(), || Ok(()))?;
        let mut calls = 0;
        assert!(publish(&mut a, &dest, DirectoryLimits::default(), || {
            calls += 1;
            if calls > 3 {
                Err(DomainError::new(
                    ErrorCode::SessionRevoked,
                    "fixture cancelled",
                ))
            } else {
                Ok(())
            }
        })
        .is_err());
        assert!(!dest.exists());
        assert_eq!(std::fs::read_dir(root.path())?.count(), 2);
        std::fs::write(&dest, b"keep ordinary file")?;
        assert_eq!(
            publish(&mut a, &dest, DirectoryLimits::default(), || Ok(()))
                .unwrap_err()
                .code(),
            ErrorCode::RequestConflict
        );
        assert_eq!(std::fs::read(dest)?, b"keep ordinary file");
        assert!(summary.archive_bytes > summary.content_bytes);
        Ok(())
    }
    #[test]
    fn rejects_untrusted_manifest_paths_and_aliases() {
        let limits = DirectoryLimits::default();
        for paths in [
            ["../escape", "z"],
            ["a", "A"],
            ["a", "a/b"],
            [".ssh", "a"],
            ["x:stream", "z"],
        ] {
            let entries = paths
                .iter()
                .map(|s| Entry {
                    path: s.to_string(),
                    kind: Kind::File,
                    size: 0,
                })
                .collect::<Vec<_>>();
            let mut entries = entries;
            entries.sort_by(|a, b| a.path.cmp(&b.path));
            let header = serde_json::to_vec(&entries).unwrap_or_default();
            assert!(validate_manifest(&entries, &header, limits).is_err());
        }
    }
}

const SPOOL_PREFIX: &str = ".agentlink-dir-spool-";
const SPOOL_FILE: &str = "snapshot";
const MAX_SPOOLS: usize = 256;
static SPOOL_ADMISSION: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn spool_name(key: &str) -> Result<OsString, DomainError> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(denied());
    }
    Ok(OsString::from(format!("{SPOOL_PREFIX}{key}")))
}
fn compare_existing_snapshot(
    source: &Path,
    input: &mut File,
    limits: DirectoryLimits,
    check: &mut impl FnMut() -> Result<(), DomainError>,
) -> Result<DirectorySummary, DomainError> {
    let (entries, summary) = read_manifest(input, limits)?;
    let (filesystem, path, root) = open_source(source)?;
    let id = root.directory_identity()?;
    let mut collected = Vec::new();
    let mut bytes = 0;
    scan(&root, &path, "", limits, &mut collected, &mut bytes, check)?;
    collected.sort_unstable_by(|a, b| a.entry.path.cmp(&b.entry.path));
    if collected.iter().map(|e| &e.entry).ne(entries.iter()) {
        return Err(changed());
    }
    for item in &collected {
        if item.entry.kind == Kind::Directory {
            continue;
        }
        let archive_hash = read_payload(&mut *input, item.entry.size, std::io::sink(), check)?;
        let mut expected = [0; 32];
        input.read_exact(&mut expected).map_err(|_| malformed())?;
        if archive_hash != expected {
            return Err(malformed());
        }
        with_parent(&root, &item.entry.path, |dir, name| {
            let file = dir.open_existing(name, false)?.ok_or_else(changed)?;
            if stamp(&file)? != item.identity
                || file.metadata().map_err(|_| changed())?.len() != item.entry.size
            {
                return Err(changed());
            }
            if read_payload(&file, item.entry.size, std::io::sink(), check)? != expected
                || stamp(&file)? != item.identity
            {
                return Err(changed());
            }
            Ok(())
        })?;
    }
    let live = filesystem
        .parent(&path)?
        .child_directory(path.file_name().ok_or_else(denied)?)?;
    if live.directory_identity()? != id {
        return Err(changed());
    }
    let mut fresh = Vec::new();
    let mut size = 0;
    scan(&live, &path, "", limits, &mut fresh, &mut size, check)?;
    fresh.sort_unstable_by(|a, b| a.entry.path.cmp(&b.entry.path));
    if fresh != collected {
        return Err(changed());
    }
    input.seek(SeekFrom::Start(0)).map_err(|_| io_error())?;
    Ok(summary)
}
/// Owner-side deterministic spool. Only a privately validated archive bound
/// to the exact caller-supplied source/peer/destination key can be resumed.
pub fn prepare_spool(
    parent_path: &Path,
    key: &str,
    source: &Path,
    limits: DirectoryLimits,
    mut check: impl FnMut() -> Result<(), DomainError>,
) -> Result<(PathBuf, DirectorySummary), DomainError> {
    let _admission = SPOOL_ADMISSION.lock().map_err(|_| io_error())?;
    let name = spool_name(key)?;
    let (filesystem, parent_path) = crate::local_io::private_spool_anchor(parent_path)?;
    let parent = filesystem.parent(&parent_path.join("entry"))?;
    parent.verify_spool_parent()?;
    let path = parent_path.join(&name).join(SPOOL_FILE);
    check()?;
    match parent.directory_entry_absent(&name) {
        Err(e) if e.code() == ErrorCode::RequestConflict => {
            let stage = parent.child_directory(&name)?;
            stage.verify_private_directory()?;
            let mut file = stage
                .open_existing(OsStr::new(SPOOL_FILE), false)?
                .ok_or_else(changed)?;
            crate::private_staging::verify_file(&file)?;
            let summary = compare_existing_snapshot(source, &mut file, limits, &mut check)?;
            return Ok((path, summary));
        }
        Err(e) => return Err(e),
        Ok(()) => {}
    }
    let mut count = 0usize;
    let mut bytes = 0u64;
    for entry in parent.entries()? {
        check()?;
        let e = entry.map_err(|_| denied())?;
        let Ok(n) = e.file_name().into_string() else {
            continue;
        };
        if !n.starts_with(SPOOL_PREFIX) {
            continue;
        }
        count += 1;
        if count >= MAX_SPOOLS {
            return Err(limit());
        }
        let d = parent.child_directory(OsStr::new(&n))?;
        d.verify_private_directory()?;
        let f = d
            .open_existing(OsStr::new(SPOOL_FILE), false)?
            .ok_or_else(io_error)?;
        crate::private_staging::verify_file(&f)?;
        bytes = bytes
            .checked_add(f.metadata().map_err(|_| io_error())?.len())
            .ok_or_else(limit)?;
        if bytes >= HARD_BYTES {
            return Err(limit());
        }
    }
    // Reserve the full configured bounded artifact before creating any file.
    if bytes
        .saturating_add(limits.bytes)
        .saturating_add(4 * 1024 * 1024)
        > HARD_BYTES
    {
        return Err(limit());
    }
    let stage = parent.create_directory(&name)?;
    let identity = stage.directory_identity()?;
    let prepared = (|| {
        stage.verify_private_directory()?;
        let mut archive = stage.create(OsStr::new(SPOOL_FILE))?;
        let result = pack(source, &mut archive, limits, &mut check);
        if result.is_err() {
            let _ = stage.remove_owned(OsStr::new(SPOOL_FILE), &archive);
        }
        let summary = result?;
        stage.sync()?;
        parent.sync()?;
        Ok(summary)
    })();
    drop(stage);
    match prepared {
        Ok(summary) => Ok((path, summary)),
        Err(e) => {
            if parent.remove_empty_directory(&name, identity).is_err() {
                Err(io_error())
            } else {
                Err(e)
            }
        }
    }
}
/// Remove only the exact retained owner-private archive proven by the
/// successful/cancelled receipt; never remove the original directory.
pub fn retire_spool(path: &Path, expected_sha: &str) -> Result<(), DomainError> {
    if path.file_name() != Some(OsStr::new(SPOOL_FILE)) {
        return Err(denied());
    }
    let stage_path = path.parent().ok_or_else(denied)?;
    let name = stage_path.file_name().ok_or_else(denied)?;
    let n = name.to_str().ok_or_else(denied)?;
    spool_name(n.strip_prefix(SPOOL_PREFIX).ok_or_else(denied)?)?;
    let (filesystem, path) = crate::local_io::private_spool_anchor(path)?;
    let stage_path = path.parent().ok_or_else(denied)?;
    let parent = filesystem.parent(stage_path)?;
    parent.verify_spool_parent()?;
    let stage = parent.child_directory(name)?;
    stage.verify_private_directory()?;
    let identity = stage.directory_identity()?;
    let file = stage
        .open_existing(OsStr::new(SPOOL_FILE), false)?
        .ok_or_else(denied)?;
    crate::private_staging::verify_file(&file)?;
    if crate::scope::sha256_reader(&file)?.1 != expected_sha {
        return Err(changed());
    }
    stage.remove_owned(OsStr::new(SPOOL_FILE), &file)?;
    drop(file);
    drop(stage);
    parent.remove_empty_directory(name, identity)?;
    parent.sync()
}

/// The sole archive opener for directory upload receipts. Ordinary local
/// upload APIs continue to reject all protected spool/profile paths.
pub fn open_verified_spool(
    path: &Path,
    journal_parent: &Path,
) -> Result<(File, u64, String, PathBuf), DomainError> {
    if path.file_name() != Some(OsStr::new(SPOOL_FILE)) {
        return Err(denied());
    }
    let (root, parent_path) = crate::local_io::private_spool_anchor(journal_parent)?;
    let (_, candidate) = crate::local_io::private_spool_anchor(path)?;
    let stage_path = candidate.parent().ok_or_else(denied)?;
    if stage_path.parent() != Some(parent_path.as_path()) {
        return Err(denied());
    }
    let name = stage_path.file_name().ok_or_else(denied)?;
    let n = name.to_str().ok_or_else(denied)?;
    spool_name(n.strip_prefix(SPOOL_PREFIX).ok_or_else(denied)?)?;
    let parent = root.parent(&parent_path.join("entry"))?;
    parent.verify_spool_parent()?;
    let stage = parent.child_directory(name)?;
    stage.verify_private_directory()?;
    let mut file = stage
        .open_existing(OsStr::new(SPOOL_FILE), false)?
        .ok_or_else(denied)?;
    crate::private_staging::verify_file(&file)?;
    let summary = inspect(&mut file, DirectoryLimits::default())?;
    file.seek(SeekFrom::Start(0)).map_err(|_| io_error())?;
    let (size, sha) = crate::scope::sha256_reader(&file)?;
    if size != summary.archive_bytes {
        return Err(changed());
    }
    file.seek(SeekFrom::Start(0)).map_err(|_| io_error())?;
    Ok((file, size, sha, candidate))
}

#[cfg(test)]
mod spool_tests {
    use super::*;
    #[test]
    fn actual_private_profile_and_resume_snapshot_never_open_via_regular_file_api(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let profile = root.path().join(".agentlink");
        std::fs::create_dir(&profile)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o755))?;
        }
        let src = root.path().join("folder");
        std::fs::create_dir(&src)?;
        std::fs::create_dir(src.join("empty"))?;
        std::fs::write(src.join("file.txt"), b"snapshot")?;
        let key = "a".repeat(64);
        let limits = DirectoryLimits {
            bytes: 1024 * 1024,
            ..Default::default()
        };
        let (path, summary) = prepare_spool(&profile, &key, &src, limits, || Ok(()))?;
        assert!(crate::local_io::open_upload_identified(&path).is_err());
        let (mut raw, size, sha, resolved) = open_verified_spool(&path, &profile)?;
        assert_eq!(size, summary.archive_bytes);
        assert_eq!(resolved, path);
        assert_eq!(
            prepare_spool(&profile, &key, &src, limits, || Ok(()))?,
            (path.clone(), summary)
        );
        std::fs::write(src.join("file.txt"), b"changed")?;
        assert!(prepare_spool(&profile, &key, &src, limits, || Ok(())).is_err());
        let dest = root.path().join("published");
        publish(&mut raw, &dest, limits, || Ok(()))?;
        assert_eq!(std::fs::read(dest.join("file.txt"))?, b"snapshot");
        assert!(dest.join("empty").is_dir());
        drop(raw);
        retire_spool(&path, &sha)?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn directory_stream_resumes_durable_record_before_single_tree_commit(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("source");
        std::fs::create_dir(&source)?;
        std::fs::create_dir(source.join("empty"))?;
        std::fs::write(source.join("payload"), vec![42; 10000])?;
        let mut archive = crate::private_staging::create_file(&temp.path().join("archive"))?;
        pack(&source, &mut archive, Default::default(), || Ok(()))?;
        let mut bytes = Vec::new();
        archive.read_to_end(&mut bytes)?;
        let target = temp.path().join("target");
        std::fs::create_dir(&target)?;
        let scope = crate::FileScope::new("PROJECT", &target, None)?;
        let id = RequestId::new();
        let offer = crate::TransferOffer {
            transfer_id: id,
            relative_path: "folder".into(),
            expected_size: bytes.len() as u64,
            expected_sha256: crate::sha256_hex(&bytes),
        };
        let mgr = crate::TransferManager::new(scope.clone(), 1024 * 1024);
        if !mgr.supports_durable_resume() {
            return Ok(());
        }
        mgr.offer_directory(offer.clone())?;
        let half = bytes.len() / 2;
        mgr.write_chunk(id, 0, &bytes[..half])?;
        assert!(!target.join("folder").exists());
        drop(mgr);
        let resumed = crate::TransferManager::new(scope, 1024 * 1024);
        assert!(resumed.is_directory_transfer(id)?);
        assert_eq!(
            resumed.verified_checkpoint(id)?.confirmed_offset,
            half as u64
        );
        resumed.write_chunk(id, half as u64, &bytes[half..])?;
        assert_eq!(resumed.commit(id)?, offer.expected_sha256);
        assert_eq!(
            std::fs::read(target.join("folder/payload"))?,
            vec![42; 10000]
        );
        assert!(target.join("folder/empty").is_dir());
        assert_eq!(std::fs::read_dir(&target)?.count(), 1);
        Ok(())
    }
}
