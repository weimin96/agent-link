//! Bounded data-only bundle. The bundle itself is an ordinary file on the network.
//! Extraction is a separate, explicit recipient-local action, never triggered by delivery.
pub mod delta;
#[cfg(test)]
mod delta_tests;
use crate::{
    scope::validate_segment, sensitive_path::is_sensitive_name, sha256_hex, FileScope,
    TransferManager, TransferOffer,
};
use devbridge_domain::{DomainError, ErrorCode, RequestId};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
};

const MAGIC: &[u8; 8] = b"DBBATCH1";
pub const MAX_MEMBERS: usize = 128;
pub const MAX_MEMBER_BYTES: usize = 64 * 1024;
const MAX_HEADER: usize = 48 * 1024;
const MAX_BODY: usize = 4 * 1024 * 1024;
fn invalid() -> DomainError {
    DomainError::invalid_argument("invalid small-file batch")
}
fn limit() -> DomainError {
    DomainError::new(ErrorCode::MessageTooLarge, "small-file batch exceeds limit")
}
fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "batch file state unavailable")
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub path: String,
    pub size: u32,
    pub sha256: String,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberState {
    New,
    Identical,
    Conflict,
    Installed,
    Failed,
    Unknown,
    NotAttempted,
}
#[derive(Clone, Serialize)]
pub struct MemberReceipt {
    #[serde(flatten)]
    pub member: Member,
    pub state: MemberState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorCode>,
}
#[derive(Serialize)]
pub struct Review {
    pub manifest_sha256: String,
    pub members: Vec<MemberReceipt>,
}
#[derive(Serialize)]
pub struct Receipt {
    pub manifest_sha256: String,
    pub complete: bool,
    pub members: Vec<MemberReceipt>,
}

pub struct Batch {
    members: Vec<Member>,
    body: Vec<u8>,
    manifest_sha256: String,
}
fn path_key(path: &str) -> Result<String, DomainError> {
    if path.len() > 512 {
        return Err(limit());
    }
    for part in path.split('/') {
        if part.starts_with('.')
            || part.len() > 200
            || is_sensitive_name(part)
            || !part
                .chars()
                .all(|c| (c.is_alphabetic() || c.is_ascii_digit()) || " _-+.()[]@#,".contains(c))
        {
            return Err(invalid());
        }
        validate_segment(part)?;
    }
    Ok(path.to_lowercase())
}
/// Validate a whole selection, including cross-page aliases and file/directory collisions.
pub fn validate_paths<'a>(paths: impl Iterator<Item = &'a str>) -> Result<(), DomainError> {
    let mut seen = BTreeSet::new();
    let mut directories = BTreeSet::new();
    for p in paths {
        let key = path_key(p)?;
        if directories.contains(&key) || !seen.insert(key.clone()) {
            return Err(invalid());
        }
        for (n, _) in key.match_indices('/') {
            let parent = &key[..n];
            if seen.contains(parent) {
                return Err(invalid());
            }
            directories.insert(parent.to_owned());
        }
    }
    Ok(())
}
impl Batch {
    pub fn pack(scope: &FileScope, paths: &[String]) -> Result<Self, DomainError> {
        if paths.is_empty() || paths.len() > MAX_MEMBERS {
            return Err(limit());
        }
        validate_paths(paths.iter().map(String::as_str))?;
        let mut members = Vec::new();
        let mut body = Vec::new();
        for path in paths {
            let (_, mut file) = scope.open_read(path)?;
            let at = body.len();
            let cap = MAX_MEMBER_BYTES.min(MAX_BODY - at);
            (&mut file)
                .take(cap as u64 + 1)
                .read_to_end(&mut body)
                .map_err(|_| unavailable())?;
            let content = &body[at..];
            if content.len() > cap {
                return Err(limit());
            }
            let digest = sha256_hex(content);
            let (_, verified) = scope.open_read(path)?;
            if !crate::transfer_fs::same_file(&file, &verified)?
                || crate::scope::sha256_reader(verified.take(content.len() as u64 + 1))?
                    != (content.len() as u64, digest.clone())
            {
                return Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "source changed while packing",
                ));
            }
            members.push(Member {
                path: path.clone(),
                size: content.len() as u32,
                sha256: digest,
            });
        }
        let header = serde_json::to_vec(&members).map_err(|_| invalid())?;
        if header.len() > MAX_HEADER {
            return Err(limit());
        }
        Ok(Self {
            members,
            body,
            manifest_sha256: sha256_hex(&header),
        })
    }
    pub fn write(&self, mut out: impl Write) -> Result<(), DomainError> {
        let h = serde_json::to_vec(&self.members).map_err(|_| invalid())?;
        out.write_all(MAGIC)
            .and_then(|()| out.write_all(&(h.len() as u32).to_be_bytes()))
            .and_then(|()| out.write_all(&h))
            .and_then(|()| out.write_all(&self.body))
            .map_err(|_| unavailable())
    }
    pub fn read(mut source: impl Read) -> Result<Self, DomainError> {
        let mut fixed = [0u8; 12];
        source.read_exact(&mut fixed).map_err(|_| invalid())?;
        if &fixed[..8] != MAGIC {
            return Err(invalid());
        }
        let len = u32::from_be_bytes(fixed[8..].try_into().map_err(|_| invalid())?) as usize;
        if !(1..=MAX_HEADER).contains(&len) {
            return Err(limit());
        }
        let mut header = vec![0; len];
        source.read_exact(&mut header).map_err(|_| invalid())?;
        let members: Vec<Member> = serde_json::from_slice(&header).map_err(|_| invalid())?;
        if members.is_empty() || members.len() > MAX_MEMBERS {
            return Err(limit());
        }
        validate_paths(members.iter().map(|m| m.path.as_str()))?;
        let mut total = 0;
        for m in &members {
            if m.size as usize > MAX_MEMBER_BYTES
                || m.sha256.len() != 64
                || !m
                    .sha256
                    .bytes()
                    .all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
            {
                return Err(invalid());
            }
            total += m.size as usize;
            if total > MAX_BODY {
                return Err(limit());
            }
        }
        let mut body = Vec::with_capacity(total);
        source
            .take(total as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|_| invalid())?;
        if body.len() != total {
            return Err(invalid());
        }
        let mut at = 0;
        for m in &members {
            let end = at + m.size as usize;
            if sha256_hex(&body[at..end]) != m.sha256 {
                return Err(invalid());
            }
            at = end;
        }
        let canonical = serde_json::to_vec(&members).map_err(|_| invalid())?;
        Ok(Self {
            members,
            body,
            manifest_sha256: sha256_hex(&canonical),
        })
    }
    pub fn members(&self) -> &[Member] {
        &self.members
    }
    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }
    pub fn review(&self, scope: &FileScope) -> Result<Review, DomainError> {
        let mut entries = Vec::new();
        for m in &self.members {
            entries.push(MemberReceipt {
                member: m.clone(),
                state: inspect(scope, m)?,
                error: None,
            });
        }
        Ok(Review {
            manifest_sha256: self.manifest_sha256.clone(),
            members: entries,
        })
    }
    pub fn receive(
        &self,
        scope: &FileScope,
        approve: impl FnOnce(&Review) -> Result<bool, DomainError>,
    ) -> Result<Receipt, DomainError> {
        let scope_key = scope.local_baseline_scope_key()?;
        let review = self.review(scope)?;
        let mut entries = review.members.clone();
        if entries.iter().any(|e| e.state == MemberState::Conflict) {
            for e in &mut entries {
                if e.state != MemberState::Conflict {
                    e.state = MemberState::NotAttempted;
                }
            }
            return Ok(Receipt {
                manifest_sha256: review.manifest_sha256,
                complete: false,
                members: entries,
            });
        }
        if !approve(&review)? {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "batch import not approved",
            ));
        }
        let manager = TransferManager::new(scope.clone(), MAX_BODY as u64);
        let mut at = 0;
        let mut complete = true;
        for entry in &mut entries {
            let m = &entry.member;
            let end = at + m.size as usize;
            if !complete {
                entry.state = MemberState::NotAttempted;
            } else {
                let apply = || -> Result<MemberState, DomainError> {
                    if scope.local_baseline_scope_key()? != scope_key {
                        return Err(unavailable());
                    }
                    let now = inspect(scope, m)?;
                    if now != entry.state {
                        return Ok(MemberState::Conflict);
                    }
                    if now == MemberState::Identical {
                        return Ok(now);
                    }
                    install_new(&manager, m, &self.body[at..end])?;
                    Ok(MemberState::Installed)
                };
                match apply() {
                    Ok(s) => entry.state = s,
                    Err(e) => {
                        entry.error = Some(e.code());
                        entry.state = if e.code() == ErrorCode::StateUnknown {
                            MemberState::Unknown
                        } else {
                            MemberState::Failed
                        };
                    }
                }
                complete = matches!(entry.state, MemberState::Installed | MemberState::Identical);
            }
            at = end;
        }
        Ok(Receipt {
            manifest_sha256: review.manifest_sha256,
            complete,
            members: entries,
        })
    }
}
fn inspect(scope: &FileScope, m: &Member) -> Result<MemberState, DomainError> {
    let path = scope.resolve_safe(&m.path, false)?;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(MemberState::New),
        Err(_) => return Err(unavailable()),
        Ok(meta) if !meta.is_file() || meta.len() != u64::from(m.size) => {
            return Ok(MemberState::Conflict)
        }
        Ok(_) => {}
    }
    let (_, f) = scope.open_read(&m.path)?;
    let (size, hash) = crate::scope::sha256_reader(f.take(u64::from(m.size) + 1))?;
    Ok(if size == u64::from(m.size) && hash == m.sha256 {
        MemberState::Identical
    } else {
        MemberState::Conflict
    })
}
fn install_new(manager: &TransferManager, m: &Member, data: &[u8]) -> Result<(), DomainError> {
    let id = RequestId::new();
    let offer = manager.offer(TransferOffer {
        transfer_id: id,
        relative_path: m.path.clone(),
        expected_size: u64::from(m.size),
        expected_sha256: m.sha256.clone(),
    })?;
    // offer snapshots the destination a second time; never promote a new-file
    // decision into the overwrite path, even if the destination races into place.
    if offer.target_exists {
        manager.abort(id)?;
        return Err(DomainError::new(
            ErrorCode::RequestConflict,
            "batch destination appeared",
        ));
    }
    if !data.is_empty() {
        if let Err(err) = manager.write_chunk(id, 0, data) {
            manager.abort(id)?;
            return Err(err);
        }
    }
    let installed = manager.commit(id)?;
    if installed != m.sha256 {
        return Err(unavailable());
    }
    Ok(())
}
