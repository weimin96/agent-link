//! Bounded, reviewable changes against committed Git content, never against
//! an assumed working-tree state. A worktree is isolation of source changes,
//! not a process sandbox. The target owner must separately approve execution.
mod controller;
pub(crate) mod host;
mod manager;
use agentlink_domain::{DomainError, ErrorCode, RequestId};
use agentlink_files::FileScope;
pub use manager::{
    discard_local_change, local_change_receipts, review_digest, ChangePeer, ChangeSnapshot,
    ChangeWorkspaceManager, LocalChangeReceipt,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const MAX_TEXT_BYTES: usize = 24 * 1024;
pub use agentlink_protocol::{ChangePlan, ProposedFileChange};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedFile {
    pub path: String,
    pub before_utf8: Option<String>,
    pub before_sha256: Option<String>,
    pub after_utf8: Option<String>,
    pub after_sha256: Option<String>,
    pub before_mode: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeReview {
    pub change_id: RequestId,
    pub base_commit: String,
    pub plan_sha256: String,
    pub files: Vec<ReviewedFile>,
    pub validation_actions: Vec<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeOperation {
    Prepare,
    Recover,
    Validate,
    Apply,
    Restore,
    Discard,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingChangeApproval {
    pub peer: agentlink_domain::DeviceId,
    pub session: agentlink_domain::SessionId,
    pub operation: ChangeOperation,
    pub review_sha256: String,
    pub review: ChangeReview,
    pub validation: Option<agentlink_runtime::ActionDefinition>,
    pub workspace_path: PathBuf,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingChangeContext {
    pub peer: agentlink_domain::DeviceId,
    pub session: agentlink_domain::SessionId,
    pub context: agentlink_protocol::ChangeContextResponse,
}
fn invalid(message: &str) -> DomainError {
    DomainError::new(ErrorCode::InvalidArgument, message)
}
fn conflict(message: &str) -> DomainError {
    DomainError::new(ErrorCode::RequestConflict, message)
}
fn io_failure() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "local Git inspection failed")
}
fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
fn ascii_hex(s: &str) -> bool {
    s.bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn valid_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && ascii_hex(s)
}
fn git_command(root: &Path) -> Command {
    git_command_with(root, std::ffi::OsStr::new("git"))
}
pub(crate) fn git_command_with(root: &Path, executable: &std::ffi::OsStr) -> Command {
    let mut cmd = Command::new(executable);
    cmd.current_dir(root);
    // Never inherit caller-selected repository/index/config or external diff.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "core.autocrlf=false",
            "-c",
            "apply.ignoreWhitespace=no",
            "-c",
            "submodule.recurse=false",
        ]);
    #[cfg(unix)]
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "core.hooksPath=/dev/null"]);
    #[cfg(windows)]
    cmd.env("GIT_CONFIG_GLOBAL", "NUL")
        .args(["-c", "core.hooksPath=NUL"]);
    cmd
}
fn git(root: &Path, args: &[&str]) -> Result<Output, DomainError> {
    git_command(root)
        .args(args)
        .output()
        .map_err(|_| io_failure())
}
fn git_ok(root: &Path, args: &[&str]) -> Result<Vec<u8>, DomainError> {
    let result = git(root, args)?;
    if !result.status.success() {
        return Err(conflict("Git repository state or operation rejected"));
    }
    Ok(result.stdout)
}

/// Git for Windows is a POSIX-emulation program and cannot open Rust's
/// `\\?\` verbatim paths passed as arguments (`//?/C:/...`). Directory
/// arguments are converted back to plain DOS/UNC form; `current_dir` keeps
/// using the original path.
#[cfg(windows)]
fn git_path(path: &Path) -> Result<String, DomainError> {
    let raw = path.to_str().ok_or_else(io_failure)?;
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        Ok(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        Ok(rest.to_owned())
    } else {
        Ok(raw.to_owned())
    }
}
#[cfg(not(windows))]
fn git_path(path: &Path) -> Result<String, DomainError> {
    path.to_str().map(str::to_owned).ok_or_else(io_failure)
}
fn git_text(root: &Path, args: &[&str]) -> Result<String, DomainError> {
    let raw = git_ok(root, args)?;
    Ok(String::from_utf8(raw)
        .map_err(|_| io_failure())?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}
fn repo_root(root: &Path) -> Result<PathBuf, DomainError> {
    let root = root.canonicalize().map_err(|_| io_failure())?;
    let declared = PathBuf::from(git_text(&root, &["rev-parse", "--show-toplevel"])?)
        .canonicalize()
        .map_err(|_| io_failure())?;
    if root != declared {
        return Err(conflict("shared project must be the Git worktree root"));
    }
    Ok(root)
}
fn committed_text(
    root: &Path,
    base: &str,
    path: &str,
) -> Result<(Option<String>, Option<String>), DomainError> {
    let raw = git_ok(root, &["ls-tree", "-z", "--full-tree", base, "--", path])?;
    if raw.is_empty() {
        return Ok((None, None));
    }
    let row = raw.strip_suffix(&[0]).ok_or_else(io_failure)?;
    if row.contains(&0) {
        return Err(conflict("change path is not one regular tracked file"));
    }
    let row = std::str::from_utf8(row).map_err(|_| io_failure())?;
    let (meta, name) = row.split_once('\t').ok_or_else(io_failure)?;
    let mut values = meta.split(' ');
    let mode = values.next().ok_or_else(io_failure)?;
    let kind = values.next().ok_or_else(io_failure)?;
    let oid = values.next().ok_or_else(io_failure)?;
    if name != path
        || kind != "blob"
        || !matches!(mode, "100644" | "100755")
        || !valid_oid(oid)
        || values.next().is_some()
    {
        return Err(conflict("change source is not a regular tracked file"));
    }
    let size: usize = git_text(root, &["cat-file", "-s", oid])?
        .parse()
        .map_err(|_| io_failure())?;
    if size > MAX_TEXT_BYTES {
        return Err(invalid("committed file exceeds review limit"));
    }
    let bytes = git_ok(root, &["cat-file", "blob", oid])?;
    if bytes.len() != size || bytes.contains(&0) {
        return Err(conflict("committed source is not bounded UTF-8 text"));
    }
    let text = String::from_utf8(bytes).map_err(|_| conflict("committed source is not UTF-8"))?;
    Ok((Some(text), Some(mode.to_owned())))
}
pub fn inspect_change_context(
    project: &Path,
    request: &agentlink_protocol::ChangeContextRequest,
) -> Result<agentlink_protocol::ChangeContextResponse, DomainError> {
    request.validate()?;
    let root = repo_root(project)?;
    let scope = FileScope::new("PROJECT", &root, None)?;
    let base_commit = git_text(&root, &["rev-parse", "HEAD"])?;
    let mut files = Vec::new();
    let mut bytes = 0usize;
    for path in &request.paths {
        scope.resolve_safe(path, false)?;
        let (text, mode) = committed_text(&root, &base_commit, path)?;
        bytes = bytes.saturating_add(text.as_ref().map_or(0, String::len));
        if bytes > MAX_TEXT_BYTES {
            return Err(invalid("committed context exceeds text budget"));
        }
        files.push(agentlink_protocol::ChangeContextFile {
            path: path.clone(),
            sha256: text.as_ref().map(|s| digest(s.as_bytes())),
            utf8: text,
            mode,
        });
    }
    let context = agentlink_protocol::ChangeContextResponse { base_commit, files };
    if serde_json::to_vec(&context)
        .map_err(|_| io_failure())?
        .len()
        > 40 * 1024
    {
        return Err(invalid("encoded committed context exceeds frame budget"));
    }
    Ok(context)
}
/// Read-only, bounded evaluation of the exact committed version. The current
/// user's modified/staged files are deliberately not used as approval evidence.
pub fn preview_change_plan(project: &Path, plan: &ChangePlan) -> Result<ChangeReview, DomainError> {
    let plan_sha256 = plan.validated_digest()?;
    let root = repo_root(project)?;
    if git_text(&root, &["rev-parse", "HEAD"])? != plan.base_commit {
        return Err(conflict(
            "requested change base differs from current project HEAD",
        ));
    }
    let scope = FileScope::new("PROJECT", &root, None)?;
    let mut files = Vec::with_capacity(plan.files.len());
    let mut review_bytes = 0usize;
    for proposed in &plan.files {
        // Existing FileScope enforces sensitive-name, traversal, symlink,
        // reparse/hardlink and root boundaries, including current worktree paths.
        scope.resolve_safe(&proposed.path, false)?;
        let (before, mode) = committed_text(&root, &plan.base_commit, &proposed.path)?;
        #[cfg(windows)]
        if mode.as_deref() == Some("100755") {
            return Err(conflict("Windows reviewed changes do not modify tracked executable mode; use a 100644 regular text file"));
        }
        let before_sha256 = before.as_ref().map(|s| digest(s.as_bytes()));
        let after_sha256 = proposed.after_utf8.as_ref().map(|s| digest(s.as_bytes()));
        if before_sha256 != proposed.before_sha256 || before_sha256 == after_sha256 {
            return Err(conflict(
                "change original digest does not match base or change is empty",
            ));
        }
        review_bytes = review_bytes
            .saturating_add(before.as_ref().map_or(0, String::len))
            .saturating_add(proposed.after_utf8.as_ref().map_or(0, String::len));
        if review_bytes > MAX_TEXT_BYTES {
            return Err(invalid("review content exceeds bounded preview limit"));
        }
        files.push(ReviewedFile {
            path: proposed.path.clone(),
            before_utf8: before,
            before_sha256,
            after_utf8: proposed.after_utf8.clone(),
            after_sha256,
            before_mode: mode,
        });
    }
    let review = ChangeReview {
        change_id: plan.change_id,
        base_commit: plan.base_commit.clone(),
        plan_sha256,
        files,
        validation_actions: plan.validation_actions.clone(),
    };
    if serde_json::to_vec(&review).map_err(|_| io_failure())?.len() > 48 * 1024 {
        return Err(invalid("encoded change review exceeds safe preview frame"));
    }
    Ok(review)
}

#[cfg(test)]
mod tests {
    use super::*;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    #[test]
    fn preview_uses_committed_content_not_users_dirty_or_staged_content() -> TestResult {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        git_ok(root, &["init", "-b", "main"])?;
        std::fs::write(root.join("source.txt"), "original\n")?;
        git_ok(root, &["add", "source.txt"])?;
        git_ok(
            root,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "fixture",
            ],
        )?;
        let base = git_text(root, &["rev-parse", "HEAD"])?;
        std::fs::write(root.join("source.txt"), "user staged\n")?;
        git_ok(root, &["add", "source.txt"])?;
        std::fs::write(root.join("source.txt"), "user working\n")?;
        std::fs::write(root.join("untracked.txt"), "untouched")?;
        let state = git_ok(root, &["status", "--porcelain=v1", "-z"])?;
        let index = git_ok(root, &["diff", "--cached", "--binary"])?;
        let working = git_ok(root, &["diff", "--binary"])?;
        let plan = ChangePlan {
            change_id: RequestId::new(),
            base_commit: base,
            files: vec![
                ProposedFileChange {
                    path: "source.txt".into(),
                    before_sha256: Some(digest(b"original\n")),
                    after_utf8: Some("agent proposed\n".into()),
                },
                ProposedFileChange {
                    path: "new.txt".into(),
                    before_sha256: None,
                    after_utf8: Some("new file".into()),
                },
            ],
            validation_actions: vec!["build-check".into()],
        };
        let review = preview_change_plan(root, &plan)?;
        assert_eq!(review.files[0].before_utf8.as_deref(), Some("original\n"));
        assert_eq!(
            review.files[0].after_utf8.as_deref(),
            Some("agent proposed\n")
        );
        assert_eq!(review.files[1].before_utf8, None);
        assert_eq!(review.plan_sha256, plan.validated_digest()?);
        assert_eq!(git_ok(root, &["status", "--porcelain=v1", "-z"])?, state);
        assert_eq!(git_ok(root, &["diff", "--cached", "--binary"])?, index);
        assert_eq!(git_ok(root, &["diff", "--binary"])?, working);
        assert_eq!(
            std::fs::read_to_string(root.join("untracked.txt"))?,
            "untouched"
        );
        let mut wrong = plan.clone();
        wrong.files[0].before_sha256 = Some(digest(b"user working\n"));
        assert!(preview_change_plan(root, &wrong).is_err());
        wrong = plan.clone();
        wrong.files[1].path = "../outside".into();
        assert!(preview_change_plan(root, &wrong).is_err());
        wrong = plan.clone();
        wrong.files[1].path = "SOURCE.txt".into();
        assert!(preview_change_plan(root, &wrong).is_err());
        wrong = plan.clone();
        wrong.files[1].path = ".git/config".into();
        assert!(preview_change_plan(root, &wrong).is_err());
        Ok(())
    }
}
