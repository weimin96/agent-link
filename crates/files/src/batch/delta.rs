//! Explicit two-party file comparison. Only digests for the selected paths leave the recipient.
//! The local anchor and the fresh target-local approval are separate from the transport grant.
use super::validate_paths;
use crate::{
    sha256_hex,
    transfer_fs::{persistent_token, same_file, FileToken},
    FileScope, TransferManager, TransferOffer, DEFAULT_MAX_TEMP_BYTES,
};
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

const BLOCK: u64 = 64 * 1024;
const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;
const MAX_HEADER: usize = 512 * 1024;
const MAGIC: &[u8; 8] = b"DBDELTA1";

pub const MAX_PACKAGE_BYTES: u64 = MAX_TOTAL + MAX_HEADER as u64 + 12;
/// Check only the format marker for package-only transport; not a member integrity check.
pub fn has_package_prefix(mut input: impl Read) -> Result<bool> {
    let mut prefix = [0; 12];
    input.read_exact(&mut prefix).map_err(|_| invalid())?;
    let len = u32::from_be_bytes(prefix[8..12].try_into().map_err(|_| invalid())?) as usize;
    Ok(&prefix[..8] == MAGIC && (1..=MAX_HEADER).contains(&len))
}
/// Independently hash an opened package without accepting unbounded data.
pub fn matches_package(input: impl Read, size: u64, digest: &str) -> Result<bool> {
    if size > MAX_PACKAGE_BYTES || !hash_ok(digest) {
        return Err(invalid());
    }
    let actual = crate::scope::sha256_reader(input.take(size + 1))?;
    Ok(actual.0 == size && actual.1 == digest)
}
type Result<T> = std::result::Result<T, DomainError>;
fn invalid() -> DomainError {
    DomainError::invalid_argument("invalid or unsupported delta manifest")
}
fn limit() -> DomainError {
    DomainError::new(ErrorCode::MessageTooLarge, "delta selection exceeds bounds")
}
fn ioerr() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "delta file operation failed")
}
fn changed() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "selected file or root changed; create a fresh basis and review again",
    )
}
fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "delta file state unconfirmed; inspect before retrying",
    )
}
fn hash_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}
fn json<T: Serialize>(v: &T) -> Result<Vec<u8>> {
    let data = serde_json::to_vec(v).map_err(|_| invalid())?;
    if data.len() > MAX_HEADER {
        Err(limit())
    } else {
        Ok(data)
    }
}
pub fn read_json<T: serde::de::DeserializeOwned>(input: impl Read) -> Result<T> {
    let mut data = Vec::new();
    input
        .take((MAX_HEADER + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| ioerr())?;
    if data.len() > MAX_HEADER {
        return Err(limit());
    }
    serde_json::from_slice(&data).map_err(|_| invalid())
}
fn selection<'a>(paths: impl Iterator<Item = &'a str> + Clone, len: usize) -> Result<()> {
    if !(1..=128).contains(&len) {
        return Err(limit());
    }
    validate_paths(paths.clone())?;
    for p in paths {
        let p = p.to_lowercase();
        if [".dbbasis", ".dbanchor", ".dbdelta"]
            .iter()
            .any(|suffix| p.ends_with(suffix))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    size: u64,
    sha256: String,
    blocks: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseEntry {
    path: String,
    base: Option<Snapshot>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Basis {
    version: u8,
    selection_id: String,
    entries: Vec<BaseEntry>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalAnchor {
    scope: String,
    basis: Basis,
    identities: Vec<Option<FileToken>>,
}
impl Basis {
    fn validate(&self) -> Result<()> {
        if self.version != 1 || RequestId::parse(&self.selection_id).is_err() {
            return Err(invalid());
        }
        selection(
            self.entries.iter().map(|e| e.path.as_str()),
            self.entries.len(),
        )?;
        let mut total = 0;
        for b in self.entries.iter().filter_map(|e| e.base.as_ref()) {
            if b.size > MAX_FILE
                || b.blocks.len() as u64 != b.size.div_ceil(BLOCK)
                || !hash_ok(&b.sha256)
                || b.blocks.iter().any(|h| !hash_ok(h))
            {
                return Err(invalid());
            }
            total += b.size;
        }
        if total > MAX_TOTAL {
            return Err(limit());
        }
        Ok(())
    }
    fn digest(&self) -> Result<String> {
        Ok(sha256_hex(&json(self)?))
    }
}
fn opened(scope: &FileScope, path: &str) -> Result<Option<File>> {
    let resolved = scope.resolve_safe(path, false)?;
    match std::fs::symlink_metadata(&resolved) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ioerr()),
        Ok(metadata) if !metadata.is_file() => Err(invalid()),
        Ok(_) => Ok(Some(scope.open_read(path)?.1)),
    }
}
fn scan(file: &mut File, budget: u64, sample: bool) -> Result<(Snapshot, bool)> {
    let size = file.metadata().map_err(|_| ioerr())?.len();
    if size > MAX_FILE || size > budget {
        return Err(limit());
    }
    file.seek(SeekFrom::Start(0)).map_err(|_| ioerr())?;
    let mut whole = Sha256::new();
    let mut blocks = Vec::new();
    let mut buf = vec![0; BLOCK as usize];
    let count = size.div_ceil(BLOCK);
    let mut samples = 0usize;
    let mut repetitive = 0usize;
    for i in 0..count {
        let n = (size - i * BLOCK).min(BLOCK) as usize;
        file.read_exact(&mut buf[..n]).map_err(|_| changed())?;
        // Only a conservative proxy, not a claim of measured on-wire compression:
        // at most 3 × 4 KiB from the ongoing source scan. Repetitive samples favor
        // the existing full-file path with ordinary transport compression.
        if sample && [0, count / 2, count.saturating_sub(1)].contains(&i) && n >= 512 {
            let slice = &buf[..n.min(4096)];
            let symbols: std::collections::BTreeSet<_> = slice.as_chunks::<16>().0.iter().collect();
            samples += 1;
            if symbols.len() * 8 <= slice.len() / 16 {
                repetitive += 1
            }
        }
        whole.update(&buf[..n]);
        blocks.push(sha256_hex(&buf[..n]));
    }
    let mut tail = [0];
    if file.read(&mut tail).map_err(|_| ioerr())? != 0 {
        return Err(changed());
    }
    Ok((
        Snapshot {
            size,
            sha256: hex::encode(whole.finalize()),
            blocks,
        },
        samples > 0 && samples == repetitive,
    ))
}
/// No recursive enumeration; an absent exact filename is a selected new destination.
pub fn basis(scope: &FileScope, paths: &[String]) -> Result<(Basis, LocalAnchor)> {
    selection(paths.iter().map(String::as_str), paths.len())?;
    if !scope.supports_durable_file_identity() {
        return Err(unknown());
    }
    let local = scope.local_baseline_scope_key()?;
    let mut entries = Vec::new();
    let mut identities = Vec::new();
    let mut total = 0;
    for path in paths {
        let (base, token) = if let Some(mut f) = opened(scope, path)? {
            let (snapshot, _) = scan(&mut f, MAX_TOTAL - total, false)?;
            total += snapshot.size;
            if !same_file(&f, &scope.open_read(path)?.1)? {
                return Err(changed());
            }
            (
                Some(snapshot),
                Some(persistent_token(&f)?.ok_or_else(unknown)?),
            )
        } else {
            (None, None)
        };
        entries.push(BaseEntry {
            path: path.clone(),
            base,
        });
        identities.push(token);
    }
    if local != scope.local_baseline_scope_key()? {
        return Err(changed());
    }
    let basis = Basis {
        version: 1,
        selection_id: RequestId::new().to_string(),
        entries,
    };
    let anchor = LocalAnchor {
        scope: local,
        basis: basis.clone(),
        identities,
    };
    json(&anchor)?;
    Ok((basis, anchor))
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Identical,
    New,
    Full,
    Blocks,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    path: String,
    size: u64,
    sha256: String,
    mode: Mode,
    reused: Vec<u16>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    basis_sha256: String,
    members: Vec<Member>,
}
#[derive(Clone, Serialize)]
pub struct Item {
    pub path: String,
    pub mode: Mode,
    pub size: u64,
    pub sha256: String,
    pub old_sha256: Option<String>,
    pub payload_bytes: u64,
    pub reused_bytes: u64,
}
#[derive(Serialize)]
pub struct Review {
    pub manifest_sha256: String,
    pub payload_bytes: u64,
    pub reused_bytes: u64,
    pub skipped_bytes: u64,
    pub package_bytes: u64,
    pub members: Vec<Item>,
}
fn block_len(size: u64, i: u64) -> u64 {
    (size - i * BLOCK).min(BLOCK)
}
impl Header {
    fn review(&self, basis: &Basis) -> Result<Review> {
        basis.validate()?;
        if self.basis_sha256 != basis.digest()? || self.members.len() != basis.entries.len() {
            return Err(changed());
        }
        let encoded = json(self)?;
        let mut r = Review {
            manifest_sha256: sha256_hex(&encoded),
            payload_bytes: 0,
            reused_bytes: 0,
            skipped_bytes: 0,
            package_bytes: 12 + encoded.len() as u64,
            members: Vec::new(),
        };
        let mut total = 0;
        for (m, b) in self.members.iter().zip(&basis.entries) {
            if m.path != b.path || m.size > MAX_FILE || !hash_ok(&m.sha256) {
                return Err(invalid());
            }
            total += m.size;
            if total > MAX_TOTAL {
                return Err(limit());
            }
            let old = b.base.as_ref();
            let same = old.is_some_and(|o| o.sha256 == m.sha256 && o.size == m.size);
            let legal = match m.mode {
                Mode::New => old.is_none(),
                Mode::Identical => same,
                Mode::Full | Mode::Blocks => old.is_some() && !same,
            };
            if !legal || (m.mode == Mode::Blocks) == m.reused.is_empty() {
                return Err(invalid());
            }
            let mut reused = 0;
            let mut last = None;
            for &n in &m.reused {
                let i = u64::from(n);
                let o = old.ok_or_else(invalid)?;
                if last.is_some_and(|p| n <= p)
                    || i >= m.size.div_ceil(BLOCK)
                    || i >= o.blocks.len() as u64
                    || block_len(o.size, i) != block_len(m.size, i)
                {
                    return Err(invalid());
                }
                last = Some(n);
                reused += block_len(m.size, i);
            }
            let payload = if same {
                r.skipped_bytes += m.size;
                0
            } else {
                m.size - reused
            };
            r.payload_bytes += payload;
            r.package_bytes += payload;
            r.reused_bytes += reused;
            r.members.push(Item {
                path: m.path.clone(),
                mode: m.mode,
                size: m.size,
                sha256: m.sha256.clone(),
                old_sha256: old.map(|s| s.sha256.clone()),
                payload_bytes: payload,
                reused_bytes: reused,
            });
        }
        Ok(r)
    }
}
/// Produce a data-only envelope, streaming literal bytes in path/offset order. Fixed aligned
/// reuse is optional and selected only if it saves a block and at least an eighth of the file.
pub fn pack(
    scope: &FileScope,
    basis: &Basis,
    selected: &[String],
    mut output: impl Write,
) -> Result<Review> {
    basis.validate()?;
    selection(selected.iter().map(String::as_str), selected.len())?;
    if selected.len() != basis.entries.len()
        || basis.entries.iter().any(|b| !selected.contains(&b.path))
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "local file selection must match the recipient basis exactly",
        ));
    }
    let key = scope.local_baseline_scope_key()?;
    let mut members = Vec::new();
    let mut snapshots = Vec::new();
    let mut total = 0;
    for b in &basis.entries {
        let mut f = scope.open_read(&b.path)?.1;
        let token = persistent_token(&f)?.ok_or_else(unknown)?;
        let (s, repetitive) = scan(&mut f, MAX_TOTAL - total, true)?;
        total += s.size;
        let mut reused = Vec::new();
        let mode = if let Some(old) = &b.base {
            if old.sha256 == s.sha256 && old.size == s.size {
                Mode::Identical
            } else {
                let mut saved = 0;
                for (i, (new, old)) in s.blocks.iter().zip(&old.blocks).enumerate() {
                    if new == old {
                        reused.push(i as u16);
                        saved += block_len(s.size, i as u64)
                    }
                }
                if !repetitive
                    && saved >= BLOCK
                    && saved >= s.size.div_ceil(8)
                    && saved > 128 + 8 * reused.len() as u64
                {
                    Mode::Blocks
                } else {
                    reused.clear();
                    Mode::Full
                }
            }
        } else {
            Mode::New
        };
        members.push(Member {
            path: b.path.clone(),
            size: s.size,
            sha256: s.sha256.clone(),
            mode,
            reused,
        });
        snapshots.push((s, token));
    }
    let header = Header {
        basis_sha256: basis.digest()?,
        members,
    };
    let review = header.review(basis)?;
    let raw = json(&header)?;
    output
        .write_all(MAGIC)
        .and_then(|()| output.write_all(&(raw.len() as u32).to_be_bytes()))
        .and_then(|()| output.write_all(&raw))
        .map_err(|_| ioerr())?;
    let mut buf = vec![0; BLOCK as usize];
    for (m, (s, token)) in header.members.iter().zip(snapshots) {
        let mut f = scope.open_read(&m.path)?.1;
        if persistent_token(&f)?.as_ref() != Some(&token) {
            return Err(changed());
        }
        for (i, digest) in s.blocks.iter().enumerate() {
            let data = &mut buf[..block_len(s.size, i as u64) as usize];
            f.read_exact(data).map_err(|_| changed())?;
            if sha256_hex(data) != *digest {
                return Err(changed());
            }
            if m.mode != Mode::Identical && m.reused.binary_search(&(i as u16)).is_err() {
                output.write_all(data).map_err(|_| ioerr())?
            }
        }
        if f.metadata().map_err(|_| ioerr())?.len() != s.size
            || !same_file(&f, &scope.open_read(&m.path)?.1)?
        {
            return Err(changed());
        }
    }
    if scope.local_baseline_scope_key()? != key {
        return Err(changed());
    }
    Ok(review)
}

impl LocalAnchor {
    fn validate(&self, scope: &FileScope) -> Result<()> {
        self.basis.validate()?;
        if !scope.supports_durable_file_identity() {
            return Err(unknown());
        }
        if self.scope != scope.local_baseline_scope_key()?
            || self.identities.len() != self.basis.entries.len()
            || self
                .identities
                .iter()
                .zip(&self.basis.entries)
                .any(|(t, b)| t.is_some() != b.base.is_some())
        {
            return Err(changed());
        }
        Ok(())
    }
    fn base(&self, scope: &FileScope, index: usize) -> Result<Option<File>> {
        let b = &self.basis.entries[index];
        let f = opened(scope, &b.path)?;
        if let (Some(expected), Some(file)) = (&b.base, f.as_ref()) {
            if persistent_token(file)? != self.identities[index]
                || file.metadata().map_err(|_| ioerr())?.len() != expected.size
            {
                return Err(changed());
            }
            let digest = crate::scope::sha256_reader(file.take(expected.size + 1))?;
            if digest != (expected.size, expected.sha256.clone()) {
                return Err(changed());
            }
        } else if b.base.is_some() != f.is_some() {
            return Err(changed());
        }
        Ok(f)
    }
}
struct Envelope {
    header: Header,
    start: u64,
    review: Review,
}
fn envelope(source: &mut File, anchor: &LocalAnchor) -> Result<Envelope> {
    source.seek(SeekFrom::Start(0)).map_err(|_| ioerr())?;
    let mut prefix = [0; 12];
    source.read_exact(&mut prefix).map_err(|_| invalid())?;
    if &prefix[..8] != MAGIC {
        return Err(invalid());
    }
    let len = u32::from_be_bytes(prefix[8..].try_into().map_err(|_| invalid())?) as usize;
    if !(1..=MAX_HEADER).contains(&len) {
        return Err(limit());
    }
    let mut raw = vec![0; len];
    source.read_exact(&mut raw).map_err(|_| invalid())?;
    let header: Header = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    // Require the canonical bound representation so package-size and manifest receipts are exact.
    if json(&header)? != raw {
        return Err(invalid());
    }
    let review = header.review(&anchor.basis)?;
    if source.metadata().map_err(|_| ioerr())?.len() != review.package_bytes {
        return Err(invalid());
    }
    Ok(Envelope {
        header,
        start: 12 + len as u64,
        review,
    })
}
/// Verify each reused block's actual bytes at the moment they enter staging.
fn reconstruct(
    source: &mut File,
    m: &Member,
    b: &BaseEntry,
    base: &mut Option<File>,
    mut emit: impl FnMut(u64, &[u8]) -> Result<()>,
) -> Result<()> {
    if m.mode == Mode::Identical {
        return Ok(());
    }
    let mut hash = Sha256::new();
    let mut buf = vec![0; BLOCK as usize];
    for i in 0..m.size.div_ceil(BLOCK) {
        let offset = i * BLOCK;
        let data = &mut buf[..block_len(m.size, i) as usize];
        if m.reused.binary_search(&(i as u16)).is_ok() {
            let file = base.as_mut().ok_or_else(changed)?;
            file.seek(SeekFrom::Start(offset))
                .and_then(|_| file.read_exact(data))
                .map_err(|_| changed())?;
            if b.base
                .as_ref()
                .and_then(|s| s.blocks.get(i as usize))
                .is_none_or(|h| *h != sha256_hex(data))
            {
                return Err(changed());
            }
        } else {
            source.read_exact(data).map_err(|_| invalid())?
        }
        hash.update(&*data);
        emit(offset, data)?;
    }
    if hex::encode(hash.finalize()) != m.sha256 {
        return Err(invalid());
    }
    Ok(())
}
fn preflight(scope: &FileScope, anchor: &LocalAnchor, source: &mut File) -> Result<Envelope> {
    anchor.validate(scope)?;
    let env = envelope(source, anchor)?;
    for (i, (m, b)) in env
        .header
        .members
        .iter()
        .zip(&anchor.basis.entries)
        .enumerate()
    {
        let mut f = anchor.base(scope, i)?;
        reconstruct(source, m, b, &mut f, |_, _| Ok(()))?;
    }
    anchor.validate(scope)?;
    Ok(env)
}
pub fn inspect(scope: &FileScope, anchor: &LocalAnchor, source: &mut File) -> Result<Review> {
    Ok(preflight(scope, anchor, source)?.review)
}
#[derive(Serialize)]
pub struct Applied {
    pub path: String,
    pub state: &'static str,
    pub transfer_id: Option<RequestId>,
    pub error: Option<ErrorCode>,
}
#[derive(Serialize)]
pub struct Receipt {
    pub complete: bool,
    pub review: Review,
    pub applied: Vec<Applied>,
}
pub fn receive(
    scope: &FileScope,
    anchor: &LocalAnchor,
    source: &mut File,
    approve: impl FnOnce(&Review) -> Result<bool>,
) -> Result<Receipt> {
    let env = preflight(scope, anchor, source)?;
    if !approve(&env.review)? {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "local delta import not approved",
        ));
    }
    anchor.validate(scope)?;
    source
        .seek(SeekFrom::Start(env.start))
        .map_err(|_| ioerr())?;
    let manager = TransferManager::new(scope.clone(), DEFAULT_MAX_TEMP_BYTES);
    let mut complete = true;
    let mut applied = Vec::new();
    for (i, m) in env.header.members.iter().enumerate() {
        let mut result = Applied {
            path: m.path.clone(),
            state: "not_attempted",
            transfer_id: None,
            error: None,
        };
        if complete {
            let apply = (|| {
                let check = || {
                    if scope.local_baseline_scope_key()? != anchor.scope {
                        Err(changed())
                    } else {
                        Ok(())
                    }
                };
                check()?;
                let mut base = anchor.base(scope, i)?;
                let b = &anchor.basis.entries[i];
                if m.mode == Mode::Identical {
                    if !same_file(
                        base.as_ref().ok_or_else(changed)?,
                        &scope.open_read(&m.path)?.1,
                    )? {
                        return Err(changed());
                    }
                    return Ok("skipped");
                }
                let id = RequestId::new();
                result.transfer_id = Some(id);
                let preview = manager.offer(TransferOffer {
                    transfer_id: id,
                    relative_path: m.path.clone(),
                    expected_size: m.size,
                    expected_sha256: m.sha256.clone(),
                })?;
                let prepare = (|| {
                    if preview.existing_sha256.as_ref() != b.base.as_ref().map(|s| &s.sha256) {
                        return Err(changed());
                    }
                    reconstruct(source, m, b, &mut base, |offset, data| {
                        manager.write_chunk(id, offset, data)?;
                        Ok(())
                    })?;
                    check()
                })();
                if let Err(err) = prepare {
                    manager.abort(id).map_err(|_| unknown())?;
                    return Err(err);
                }
                // ProtectedInstall checks the approved open file across its no-clobber move and rehash.
                if manager.commit_pinned(id, base.as_ref(), check)? != m.sha256 {
                    return Err(unknown());
                }
                Ok("installed")
            })();
            match apply {
                Ok(state) => result.state = state,
                Err(err) => {
                    result.state = if err.code() == ErrorCode::StateUnknown {
                        "unknown"
                    } else {
                        "failed"
                    };
                    result.error = Some(err.code());
                    complete = false;
                }
            }
        }
        applied.push(result);
    }
    Ok(Receipt {
        complete,
        review: env.review,
        applied,
    })
}
