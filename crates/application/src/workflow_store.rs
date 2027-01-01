//! Local, owner-private journal discovery. A filename or header is a locator,
//! never evidence of an executed operation or authority over a remote session.
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_protocol::WorkflowPlan;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub mod templates;

const MAX_ENTRIES: usize = 100;
const MAX_SCAN: usize = 4096;
const MAX_HEADER: u64 = 64 * 1024;

fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "workflow directory is not owner-private",
    )
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "local workflow journal storage unavailable",
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowJournalEntry {
    pub journal: PathBuf,
    pub plan_id: RequestId,
    pub title: Option<String>,
    pub modified_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowJournalList {
    pub entries: Vec<WorkflowJournalEntry>,
    pub truncated: bool,
}

fn private_dir(parent: &Path) -> Result<PathBuf, DomainError> {
    private_subdir(parent, "workflow-journals")
}

fn private_subdir(parent: &Path, name: &str) -> Result<PathBuf, DomainError> {
    let parent = parent.canonicalize().map_err(|_| unavailable())?;
    let meta = fs::symlink_metadata(&parent).map_err(|_| denied())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o022 != 0 {
            return Err(denied());
        }
    }
    #[cfg(windows)]
    agentlink_storage::verify_private_directory(&parent)?;
    #[cfg(not(any(unix, windows)))]
    return Err(DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "private journal storage unsupported",
    ));

    let path = parent.join(name);
    #[cfg(unix)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(not(unix))]
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(unavailable()),
    }
    let child = fs::symlink_metadata(&path).map_err(|_| denied())?;
    if !child.is_dir() || child.file_type().is_symlink() {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if child.uid() != meta.uid() || child.mode() & 0o077 != 0 {
            return Err(denied());
        }
    }
    #[cfg(any(unix, windows))]
    agentlink_storage::verify_private_directory(&path)?;
    if path.canonicalize().map_err(|_| denied())? != path {
        return Err(denied());
    }
    Ok(path)
}

fn allocate(parent: &Path, plan_id: RequestId) -> Result<PathBuf, DomainError> {
    let path = private_dir(parent)?.join(format!("{plan_id}.jsonl"));
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(path),
        Err(_) => Err(unavailable()),
        Ok(_) => Err(DomainError::new(
            ErrorCode::RequestConflict,
            "workflow journal already exists; select a new plan",
        )),
    }
}

fn safe_file(meta: &fs::Metadata, _directory: &fs::Metadata) -> bool {
    if !meta.is_file() || meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == _directory.uid() && meta.nlink() == 1 && meta.mode() & 0o077 == 0
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Windows parent was independently ACL-verified; never follow reparse points.
        meta.file_attributes() & 0x400 == 0
    }
    #[cfg(not(any(unix, windows)))]
    false
}

fn open_managed(path: &Path, directory: &fs::Metadata) -> Option<File> {
    let before = fs::symlink_metadata(path).ok()?;
    if !safe_file(&before, directory) {
        return None;
    }
    let file = File::open(path).ok()?;
    let actual = file.metadata().ok()?;
    #[cfg(any(unix, windows))]
    agentlink_storage::verify_private_file(&file).ok()?;
    if !safe_file(&actual, directory) {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != actual.dev() || before.ino() != actual.ino() {
            return None;
        }
    }
    Some(file)
}

fn header_title(path: &Path, plan_id: RequestId, directory: &fs::Metadata) -> Option<String> {
    let file = open_managed(path, directory)?;
    let mut line = String::new();
    BufReader::new(file)
        .take(MAX_HEADER + 1)
        .read_line(&mut line)
        .ok()?;
    if line.len() as u64 > MAX_HEADER || !line.ends_with('\n') {
        return None;
    }
    let header: serde_json::Value = serde_json::from_str(&line).ok()?;
    if header["state"] != "review_pending" {
        return None;
    }
    let plan: WorkflowPlan = serde_json::from_value(header.get("plan")?.clone()).ok()?;
    if plan.plan_id != plan_id || header["plan_sha256"].as_str()? != plan.digest().ok()? {
        return None;
    }
    // A header only supplies display metadata. Full validation happens in
    // inspect_journal and handoff; this is not a completion certificate.
    Some(plan.title)
}

fn list(parent: &Path) -> Result<WorkflowJournalList, DomainError> {
    let dir = private_dir(parent)?;
    let directory = fs::symlink_metadata(&dir).map_err(|_| unavailable())?;
    let read = fs::read_dir(dir).map_err(|_| unavailable())?;
    let mut rows = Vec::new();
    let mut truncated = false;
    for (idx, entry) in read.enumerate() {
        if idx >= MAX_SCAN {
            truncated = true;
            break;
        }
        let entry = entry.map_err(|_| unavailable())?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(plan_id) = RequestId::parse(stem) else {
            continue;
        };
        let meta = fs::symlink_metadata(&path).map_err(|_| unavailable())?;
        if !safe_file(&meta, &directory) {
            continue;
        }
        rows.push(WorkflowJournalEntry {
            journal: path,
            plan_id,
            title: None,
            modified_ms: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| u64::try_from(d.as_millis()).ok()),
        });
    }
    rows.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.plan_id.cmp(&b.plan_id))
    });
    if rows.len() > MAX_ENTRIES {
        truncated = true;
        rows.truncate(MAX_ENTRIES);
    }
    for row in &mut rows {
        row.title = header_title(&row.journal, row.plan_id, &directory);
    }
    Ok(WorkflowJournalList {
        entries: rows,
        truncated,
    })
}

/// Resolve only an exact plan ID in the endpoint's existing private journal
/// directory. Read from the same descriptor whose owner/type was checked.
pub(crate) fn read_case_journal(
    parent: &Path,
    plan: RequestId,
) -> Result<(PathBuf, String), DomainError> {
    let dir = parent.join("workflow-journals");
    for p in [parent, dir.as_path()] {
        if !fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            return Err(unavailable());
        }
        agentlink_storage::verify_private_directory(p)?;
    }
    let path = dir.join(format!("{plan}.jsonl"));
    let f =
        open_managed(&path, &fs::metadata(&dir).map_err(|_| unavailable())?).ok_or_else(denied)?;
    const MAX: u64 = 1024 * 1024;
    if f.metadata().map_err(|_| unavailable())?.len() > MAX {
        return Err(unavailable());
    }
    let mut raw = String::new();
    f.take(MAX + 1)
        .read_to_string(&mut raw)
        .map_err(|_| unavailable())?;
    if raw.len() as u64 > MAX {
        return Err(unavailable());
    }
    Ok((path, raw))
}

// This module never performs fs operations on the async executor.
pub async fn allocate_journal(parent: PathBuf, plan_id: RequestId) -> Result<PathBuf, DomainError> {
    tokio::task::spawn_blocking(move || allocate(&parent, plan_id))
        .await
        .map_err(|_| unavailable())?
}
pub async fn list_journals(parent: PathBuf) -> Result<WorkflowJournalList, DomainError> {
    tokio::task::spawn_blocking(move || list(&parent))
        .await
        .map_err(|_| unavailable())?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    #[tokio::test]
    async fn managed_journal_is_unique_private_and_listed_without_claiming_completion(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let plan_id = RequestId::new();
        let path = allocate_journal(dir.path().to_path_buf(), plan_id).await?;
        assert!(!path.exists());
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        let plan = WorkflowPlan {
            plan_id,
            title: "test".into(),
            steps: vec![agentlink_protocol::WorkflowStep {
                request_id: RequestId::new(),
                action_name: "build".into(),
                wait_seconds: 1,
            }],
        };
        writeln!(
            file,
            "{}",
            serde_json::json!({"state":"review_pending","plan":plan,"plan_sha256":plan.digest()?})
        )?;
        file.sync_all()?;
        let rows = list_journals(dir.path().to_path_buf()).await?;
        assert_eq!(rows.entries.len(), 1);
        assert_eq!(rows.entries[0].title.as_deref(), Some("test"));
        assert!(allocate_journal(dir.path().to_path_buf(), plan_id)
            .await
            .is_err());
        let invalid = path
            .parent()
            .ok_or("missing parent")?
            .join(format!("{}.jsonl", RequestId::new()));
        std::os::unix::fs::symlink(&path, &invalid)?;
        assert_eq!(
            list_journals(dir.path().to_path_buf()).await?.entries.len(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn managed_directory_symlink_or_nonprivate_rejected(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let path = dir.path().join("workflow-journals");
        std::os::unix::fs::symlink(other.path(), &path)?;
        assert!(allocate_journal(dir.path().to_path_buf(), RequestId::new())
            .await
            .is_err());
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        assert!(list_journals(dir.path().to_path_buf()).await.is_err());
        Ok(())
    }
}
