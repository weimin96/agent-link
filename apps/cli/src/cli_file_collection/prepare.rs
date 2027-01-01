use super::{invalid, journal, local_name, unavailable};
use devbridge_cli::batch_send::output_private_file;
use devbridge_domain::{DomainError, ErrorCode, RequestId};
use devbridge_files::{
    batch::{validate_paths, Batch, MAX_MEMBERS},
    FileScope,
};
use serde::{
    de::{Error as _, SeqAccess, Visitor},
    Deserializer as _,
};
use serde_json::{json, Value};
use std::{fmt, fs, io::Read, path::Path};

const MAX_PATHS: usize = 16_384;
const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
const MAX_CONTENT: u64 = 128 * 1024 * 1024;
const MAX_PAGES: u32 = 1024;
fn limit() -> DomainError {
    DomainError::new(ErrorCode::MessageTooLarge, "collection limit exceeded")
}
struct Selection;
impl<'de> Visitor<'de> for Selection {
    type Value = Vec<String>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a bounded array of relative paths")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut paths = Vec::new();
        while let Some(path) = seq.next_element::<String>()? {
            if paths.len() >= MAX_PATHS || path.len() > 512 {
                return Err(A::Error::custom("collection selection exceeds limit"));
            }
            paths.push(path);
        }
        Ok(paths)
    }
}
fn selected(manifest: &Path) -> Result<Vec<String>, DomainError> {
    let parent = manifest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file = manifest
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(invalid)?;
    let (_, f) = FileScope::new("MANIFEST", parent, None)?.open_read(file)?;
    let mut bytes = Vec::new();
    f.take(MAX_MANIFEST + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.len() as u64 > MAX_MANIFEST {
        return Err(limit());
    }
    let mut de = serde_json::Deserializer::from_slice(&bytes);
    let names = de.deserialize_seq(Selection).map_err(|_| invalid())?;
    de.end().map_err(|_| invalid())?;
    if names.is_empty() {
        return Err(invalid());
    }
    validate_paths(names.iter().map(String::as_str))?;
    Ok(names)
}
struct Builder<'a> {
    scope: &'a FileScope,
    dir: &'a Path,
    db: &'a rusqlite::Transaction<'a>,
    pages: u32,
    bytes: u64,
}
impl Builder<'_> {
    fn append(&mut self, slice: &[String]) -> Result<(), DomainError> {
        let batch = match Batch::pack(self.scope, slice) {
            Ok(batch) => batch,
            Err(e) if e.code() == ErrorCode::MessageTooLarge && slice.len() > 1 => {
                let (a, b) = slice.split_at(slice.len() / 2);
                self.append(a)?;
                return self.append(b);
            }
            Err(e) => return Err(e),
        };
        let n = batch.members().len();
        let bytes = batch
            .members()
            .iter()
            .map(|m| u64::from(m.size))
            .sum::<u64>();
        self.bytes += bytes;
        self.pages += 1;
        if self.bytes > MAX_CONTENT || self.pages > MAX_PAGES {
            return Err(limit());
        }
        output_private_file(&batch, &self.dir.join(local_name(self.pages)))?;
        self.db
            .execute(
                "INSERT INTO pages(n,manifest,members,bytes) VALUES (?,?,?,?)",
                rusqlite::params![self.pages, batch.manifest_sha256(), n as i64, bytes as i64],
            )
            .map_err(|_| unavailable())?;
        Ok(())
    }
}
pub(super) fn build(source: &Path, manifest: &Path, work: &Path) -> Result<Value, DomainError> {
    let paths = selected(manifest)?;
    let scope = FileScope::new("SOURCE", source, None)?;
    let original = scope.local_baseline_scope_key()?;
    let work = fs::canonicalize(work).map_err(|_| unavailable())?;
    let temp = devbridge_files::private_staging::create_dir(&work, "devbridge-queue-")?;
    let dir = temp.path();
    let guard = devbridge_files::private_staging::verify_dir(dir)?;
    let id = RequestId::new();
    let mut conn = journal::create(dir, id)?;
    let tx = conn.transaction().map_err(|_| unavailable())?;
    let mut writer = Builder {
        scope: &scope,
        dir,
        db: &tx,
        pages: 0,
        bytes: 0,
    };
    for group in paths.chunks(MAX_MEMBERS) {
        writer.append(group)?
    }
    if original != scope.local_baseline_scope_key()? {
        return Err(super::conflict());
    }
    tx.execute("UPDATE collection SET ready=1", [])
        .map_err(|_| unavailable())?;
    tx.commit().map_err(|_| unavailable())?;
    let summary = journal::summary(&conn)?;
    drop(conn);
    #[cfg(unix)]
    {
        fs::File::open(dir)
            .and_then(|f| f.sync_all())
            .map_err(|_| unavailable())?;
        if let Some(parent) = dir.parent() {
            fs::File::open(parent)
                .and_then(|f| f.sync_all())
                .map_err(|_| unavailable())?
        }
    }
    drop(guard);
    Ok(json!({"queue":temp.keep(),"summary":summary,"member_import_verified":false}))
}
