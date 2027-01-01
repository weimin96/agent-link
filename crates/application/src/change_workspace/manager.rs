//! Real Git worktree construction and reviewed install/restore. All paths are
//! target-local; the remote plan cannot select the repository or workspace root.
use super::*;
use devbridge_domain::DeviceId;
use devbridge_files::{TransferManager, TransferOffer};
use devbridge_runtime::{ActionDefinition, ActionRegistry};
use devbridge_storage::{ChangeReceipt, ChangeState, StoredChange, TargetStore};
use std::{
    fs,
    io::{Read, Write},
    process::Stdio,
    sync::{Arc, Mutex},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangePeer {
    pub device: DeviceId,
    pub key_sha256: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSnapshot {
    pub change_id: RequestId,
    pub state: ChangeState,
    pub review_sha256: String,
    pub plan_sha256: String,
    pub base_commit: String,
    pub file_count: usize,
    pub validation_actions: Vec<String>,
    pub completed_validations: Vec<String>,
    #[serde(default)]
    pub validation_evidence: Vec<devbridge_protocol::ChangeValidationEvidence>,
    #[serde(default)]
    pub original_matches_review: Option<bool>,
    #[serde(default)]
    pub recovery_preflight: Option<devbridge_protocol::ChangeRecoveryPreflight>,
    #[serde(default)]
    pub application_recorded_at: Option<chrono::DateTime<chrono::Utc>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalChangeReceipt {
    #[serde(flatten)]
    pub snapshot: ChangeSnapshot,
    pub workspace_path: PathBuf,
}
pub fn local_change_receipts(
    project: &Path,
    db: &Path,
) -> Result<Vec<LocalChangeReceipt>, DomainError> {
    let scope = FileScope::new("PROJECT", project, None)?;
    let db = crate::local_resources::private_db_path(&scope, db)?;
    if !db.exists() {
        return Ok(Vec::new());
    }
    let store = Arc::new(TargetStore::open_for_inspection(&db)?);
    let rows = store.retained_changes()?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let manager = ChangeWorkspaceManager::new(
        project,
        db.parent().ok_or_else(io_failure)?,
        store.clone(),
        None,
    )?;
    rows.into_iter()
        .filter(|r| r.receipt.project_sha256 == manager.project_sha256)
        .map(|r| {
            let peer = ChangePeer {
                device: r.receipt.peer_id,
                key_sha256: r.receipt.peer_key_sha256,
            };
            let snapshot = manager.status(&peer, r.receipt.change_id, &r.receipt.review_sha256)?;
            Ok(LocalChangeReceipt {
                workspace_path: manager.planned_workspace(snapshot.change_id),
                snapshot,
            })
        })
        .collect()
}
pub fn discard_local_change(
    project: &Path,
    db: &Path,
    id: RequestId,
) -> Result<ChangeSnapshot, DomainError> {
    use devbridge_identity::{AuditEvent, AuditSink};
    let scope = FileScope::new("PROJECT", project, None)?;
    let db = crate::local_resources::private_db_path(&scope, db)?;
    if !db.exists() {
        return Err(denied());
    }
    let store = Arc::new(TargetStore::open_for_execution(&db)?);
    let manager = ChangeWorkspaceManager::new(
        project,
        db.parent().ok_or_else(io_failure)?,
        store.clone(),
        None,
    )?;
    let r = store.change_receipt(id)?.ok_or_else(denied)?;
    if r.receipt.project_sha256 != manager.project_sha256 {
        return Err(denied());
    }
    store.record(AuditEvent {
        event_id: devbridge_domain::MessageId::new().as_uuid(),
        actor: "local-owner".to_owned(),
        action: "change.local_discard".to_owned(),
        decision: "approved".to_owned(),
        result: format!("change={} review={}", id, r.receipt.review_sha256),
        at: chrono::Utc::now(),
    })?;
    manager.discard(
        &ChangePeer {
            device: r.receipt.peer_id,
            key_sha256: r.receipt.peer_key_sha256,
        },
        id,
        &r.receipt.review_sha256,
        || Ok(()),
    )
}
impl From<ChangeSnapshot> for devbridge_protocol::ChangeStatusResponse {
    fn from(s: ChangeSnapshot) -> Self {
        use devbridge_protocol::ChangeStatusState as W;
        let state = match s.state {
            ChangeState::Preparing => W::Preparing,
            ChangeState::Prepared => W::Prepared,
            ChangeState::Validating => W::Validating,
            ChangeState::Applying => W::Applying,
            ChangeState::Applied => W::Applied,
            ChangeState::Restoring => W::Restoring,
            ChangeState::Restored => W::Restored,
            ChangeState::Discarding => W::Discarding,
            ChangeState::Discarded => W::Discarded,
            ChangeState::Unknown => W::Unknown,
        };
        Self {
            change_id: s.change_id,
            baseline_scope_id: None,
            application_recorded_at: s.application_recorded_at,
            state,
            review_sha256: s.review_sha256,
            plan_sha256: s.plan_sha256,
            base_commit: s.base_commit,
            file_count: s.file_count,
            validation_actions: s.validation_actions,
            completed_validations: s.completed_validations,
            validation_evidence: Some(s.validation_evidence),
            original_matches_review: s.original_matches_review,
            recovery_preflight: s.recovery_preflight,
        }
    }
}
pub struct ChangeWorkspaceManager {
    project: PathBuf,
    project_sha256: String,
    private_parent: PathBuf,
    store: Arc<TargetStore>,
    registry: Option<Arc<ActionRegistry>>,
    gate: Mutex<()>,
}
fn unknown(message: &str) -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, message)
}
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "change not owned by this authenticated peer or review",
    )
}
fn review_json(review: &ChangeReview) -> Result<String, DomainError> {
    serde_json::to_string(review).map_err(|_| io_failure())
}
pub fn review_digest(review: &ChangeReview) -> Result<String, DomainError> {
    Ok(digest(review_json(review)?.as_bytes()))
}
fn private_directory(parent: &Path, name: &str) -> Result<PathBuf, DomainError> {
    if !cfg!(any(unix, windows)) {
        return Err(DomainError::new(
            ErrorCode::CapabilityUnavailable,
            "durable reviewed workspaces require verified local file identity",
        ));
    }
    let parent = parent.canonicalize().map_err(|_| io_failure())?;
    #[cfg(windows)]
    devbridge_storage::verify_private_directory(&parent)?;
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
        Err(_) => return Err(io_failure()),
    }
    let meta = fs::symlink_metadata(&path).map_err(|_| io_failure())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let parent_meta = fs::metadata(&parent).map_err(|_| io_failure())?;
        if meta.uid() != parent_meta.uid()
            || meta.mode() & 0o077 != 0
            || parent_meta.mode() & 0o022 != 0
        {
            return Err(denied());
        }
    }
    #[cfg(windows)]
    devbridge_storage::verify_private_directory(&path)?;
    if path.canonicalize().map_err(|_| io_failure())? != path {
        return Err(denied());
    }
    Ok(path)
}
fn check_git_helpers(root: &Path) -> Result<(), DomainError> {
    // An existing repository can configure arbitrary external clean/smudge
    // filters and text conversions. The remote plan must never invoke them.
    let result = git(
        root,
        &[
            "config",
            "--get-regexp",
            "^(filter\\.|diff\\..*\\.(command|textconv)$|remote\\..*\\.promisor$)",
        ],
    )?;
    if result.status.code() != Some(1) {
        return Err(conflict(
            "repository config contains external filters, diff helpers or partial-clone promises",
        ));
    }
    Ok(())
}
fn invalid_worktree_path() -> DomainError {
    conflict("Git reported an invalid independent worktree metadata path")
}
fn metadata_path(root: &Path, output: &[u8]) -> Result<PathBuf, DomainError> {
    // Git's legacy rev-parse commands return a single absolute or cwd-relative
    // pathname. Do not trim legitimate spaces or accept multiple output lines.
    let output = std::str::from_utf8(output).map_err(|_| invalid_worktree_path())?;
    let line = output
        .strip_suffix('\n')
        .ok_or_else(invalid_worktree_path)?;
    #[cfg(windows)]
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() || line.contains(['\n', '\r', '\0']) {
        return Err(invalid_worktree_path());
    }
    let path = Path::new(line);
    // Reject partially rooted Windows paths (e.g. C:dir) whose meaning
    // depends on process-global drive state rather than the Git invocation.
    if !path.is_absolute()
        && (path.has_root()
            || matches!(
                path.components().next(),
                Some(std::path::Component::Prefix(_))
            ))
    {
        return Err(invalid_worktree_path());
    }
    root.join(path)
        .canonicalize()
        .map_err(|_| invalid_worktree_path())
}
fn git_metadata_dir(root: &Path, option: &str) -> Result<PathBuf, DomainError> {
    let path = metadata_path(root, &git_ok(root, &["rev-parse", option])?)?;
    if !path.is_dir() {
        return Err(invalid_worktree_path());
    }
    Ok(path)
}
fn verify_worktree_repository(project: &Path, workspace: &Path) -> Result<(), DomainError> {
    let mismatch = || conflict("independent worktree no longer belongs to approved repository");
    // --path-format=absolute was introduced after Git 2.25. Query the
    // original options and compare canonical directory identities instead.
    let common = git_metadata_dir(project, "--git-common-dir")?;
    let workspace_common = git_metadata_dir(workspace, "--git-common-dir")?;
    let project_git_dir = git_metadata_dir(project, "--git-dir")?;
    let workspace_git_dir = git_metadata_dir(workspace, "--git-dir")?;
    let marker = workspace.join(".git");
    if common != workspace_common
        || workspace_git_dir == project_git_dir
        || workspace_git_dir.parent() != Some(common.join("worktrees").as_path())
        || !fs::symlink_metadata(&marker)
            .map_err(|_| mismatch())?
            .is_file()
    {
        return Err(mismatch());
    }
    // The linked worktree must also be registered to this exact checkout.
    // Merely pointing its .git file at a sibling's metadata shares the same
    // common directory and HEAD but would use the wrong index.
    let registration = workspace_git_dir.join("gitdir");
    if !fs::symlink_metadata(&registration)
        .map_err(|_| mismatch())?
        .is_file()
    {
        return Err(mismatch());
    }
    const MAX_PATH_RECORD: u64 = 128 * 1024;
    let mut record = Vec::new();
    fs::File::open(&registration)
        .map_err(|_| mismatch())?
        .take(MAX_PATH_RECORD + 1)
        .read_to_end(&mut record)
        .map_err(|_| mismatch())?;
    if record.len() as u64 > MAX_PATH_RECORD
        || metadata_path(&workspace_git_dir, &record)? != marker
    {
        return Err(mismatch());
    }
    Ok(())
}
fn read_working(
    scope: &FileScope,
    path: &str,
) -> Result<(Option<String>, Option<String>), DomainError> {
    let target = scope.resolve_safe(path, false)?;
    match fs::symlink_metadata(&target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(_) => return Err(io_failure()),
        Ok(_) => {}
    }
    let (_, file) = scope.open_read(path)?;
    let meta = file.metadata().map_err(|_| io_failure())?;
    if meta.len() > MAX_TEXT_BYTES as u64 {
        return Err(conflict("working file exceeds reviewed limit"));
    }
    let mode = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 != 0 {
                "100755"
            } else {
                "100644"
            }
        }
        #[cfg(not(unix))]
        {
            "100644"
        }
    };
    let mut bytes = Vec::new();
    file.take(MAX_TEXT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| io_failure())?;
    if bytes.len() > MAX_TEXT_BYTES {
        return Err(conflict("working file exceeds reviewed limit"));
    }
    Ok((Some(digest(&bytes)), Some(mode.to_owned())))
}
fn after_mode(f: &ReviewedFile) -> Option<&str> {
    f.after_sha256
        .as_ref()
        .map(|_| f.before_mode.as_deref().unwrap_or("100644"))
}
fn check_working(scope: &FileScope, review: &ChangeReview, after: bool) -> Result<(), DomainError> {
    for f in &review.files {
        let (sha, mode) = read_working(scope, &f.path)?;
        let (expected, expected_mode) = if after {
            (&f.after_sha256, after_mode(f))
        } else {
            (&f.before_sha256, f.before_mode.as_deref())
        };
        if &sha != expected || mode.as_deref() != expected_mode {
            return Err(conflict(
                "working file differs from reviewed version or mode",
            ));
        }
    }
    Ok(())
}
fn check_index(root: &Path, review: &ChangeReview) -> Result<(), DomainError> {
    let mut args = vec![
        "diff",
        "--cached",
        "--quiet",
        "--no-ext-diff",
        "--no-textconv",
        review.base_commit.as_str(),
        "--",
    ];
    args.extend(review.files.iter().map(|f| f.path.as_str()));
    if !git(root, &args)?.status.success() {
        return Err(conflict(
            "reviewed paths have user-staged or conflicting changes",
        ));
    }
    Ok(())
}
fn apply_patch(root: &Path, patch: &[u8], reverse: bool, check: bool) -> Result<(), DomainError> {
    let mut cmd = git_command(root);
    cmd.args(["apply", "--whitespace=nowarn", "--no-index"]);
    if reverse {
        cmd.arg("--reverse");
    }
    if check {
        cmd.arg("--check");
    }
    let mut child = cmd
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| io_failure())?;
    if child
        .stdin
        .take()
        .ok_or_else(io_failure)?
        .write_all(patch)
        .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io_failure());
    }
    if !child.wait().map_err(|_| io_failure())?.success() {
        return Err(conflict("Git refused the exact reviewed patch"));
    }
    Ok(())
}
impl ChangeWorkspaceManager {
    pub fn new(
        project: &Path,
        private_parent: &Path,
        store: Arc<TargetStore>,
        registry: Option<Arc<ActionRegistry>>,
    ) -> Result<Self, DomainError> {
        if !cfg!(any(unix, windows)) {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "reviewed workspaces require verified local identity",
            ));
        }
        let project = repo_root(project)?;
        let project_sha256 = digest(project.to_str().ok_or_else(io_failure)?.as_bytes());
        let parent = private_parent.canonicalize().map_err(|_| io_failure())?;
        if parent.starts_with(&project) {
            return Err(denied());
        }
        #[cfg(windows)]
        {
            devbridge_storage::verify_private_directory(&parent)?;
            for path in [&project, &parent] {
                if !FileScope::new("CHANGE", path, None)?.supports_durable_file_identity() {
                    return Err(DomainError::new(ErrorCode::CapabilityUnavailable, "Windows reviewed changes require verified local NTFS identity for project and private workspace"));
                }
            }
        }
        Ok(Self {
            project,
            project_sha256,
            private_parent: parent,
            store,
            registry,
            gate: Mutex::new(()),
        })
    }
    pub fn inspect_context(
        &self,
        request: &devbridge_protocol::ChangeContextRequest,
    ) -> Result<devbridge_protocol::ChangeContextResponse, DomainError> {
        inspect_change_context(&self.project, request)
    }
    pub fn audit_context(
        &self,
        pending: &super::PendingChangeContext,
        approved: bool,
    ) -> Result<(), DomainError> {
        use devbridge_identity::{AuditEvent, AuditSink};
        self.store.record(AuditEvent {
            event_id: devbridge_domain::MessageId::new().as_uuid(),
            actor: "local-owner".to_owned(),
            action: "change.context.read".to_owned(),
            decision: if approved {
                "approved"
            } else {
                "denied_or_expired"
            }
            .to_owned(),
            result: format!(
                "base={} paths={} session={} peer={}",
                pending.context.base_commit,
                pending.context.files.len(),
                pending.session,
                pending.peer
            ),
            at: chrono::Utc::now(),
        })
    }
    pub fn preview(&self, plan: &ChangePlan) -> Result<ChangeReview, DomainError> {
        let review = preview_change_plan(&self.project, plan)?;
        let mut names = BTreeSet::new();
        for action in &review.validation_actions {
            if !names.insert(action)
                || self
                    .registry
                    .as_ref()
                    .and_then(|r| r.resolve(action, &[]).ok())
                    .is_none()
            {
                return Err(invalid("unknown or duplicate validation action"));
            }
        }
        Ok(review)
    }
    pub fn planned_workspace(&self, id: RequestId) -> PathBuf {
        self.private_parent
            .join(format!("change-workspaces-{}", self.project_sha256))
            .join(id.to_string())
    }
    fn root(&self) -> Result<PathBuf, DomainError> {
        private_directory(
            &self.private_parent,
            &format!("change-workspaces-{}", self.project_sha256),
        )
    }
    fn workspace(&self, id: RequestId, base: &str) -> Result<PathBuf, DomainError> {
        let path = self.root()?.join(id.to_string());
        #[cfg(windows)]
        devbridge_storage::verify_private_directory(&path)?;
        if fs::symlink_metadata(&path)
            .map_err(|_| io_failure())?
            .file_type()
            .is_symlink()
            || repo_root(&path)? != path
            || git_text(&path, &["rev-parse", "HEAD"])? != base
        {
            return Err(conflict("independent worktree identity or base changed"));
        }
        verify_worktree_repository(&self.project, &path)?;
        if git(&path, &["symbolic-ref", "-q", "HEAD"])?.status.code() != Some(1) {
            return Err(conflict(
                "independent worktree no longer belongs to approved repository",
            ));
        }
        check_git_helpers(&path)?;
        Ok(path)
    }
    fn record(
        &self,
        peer: &ChangePeer,
        id: RequestId,
        review_sha: &str,
    ) -> Result<(StoredChange, ChangeReview), DomainError> {
        let saved = self.store.change_receipt(id)?.ok_or_else(denied)?;
        let r = &saved.receipt;
        if r.peer_id != peer.device
            || r.peer_key_sha256 != peer.key_sha256
            || r.project_sha256 != self.project_sha256
            || r.review_sha256 != review_sha
        {
            return Err(denied());
        }
        let review: ChangeReview =
            serde_json::from_str(&r.review_json).map_err(|_| unknown("private review corrupt"))?;
        if review.change_id != id || review_digest(&review)? != review_sha {
            return Err(unknown("private review binding changed"));
        }
        Ok((saved, review))
    }
    pub fn audit_approval(
        &self,
        pending: &super::PendingChangeApproval,
        approved: bool,
    ) -> Result<(), DomainError> {
        use devbridge_identity::{AuditEvent, AuditSink};
        let action_sha = pending
            .validation
            .as_ref()
            .map(|def| {
                serde_json::to_vec(def)
                    .map(|bytes| digest(&bytes))
                    .map_err(|_| io_failure())
            })
            .transpose()?;
        self.store.record(AuditEvent {
            event_id: devbridge_domain::MessageId::new().as_uuid(),
            actor: "local-owner".to_owned(),
            action: format!("change.{:?}", pending.operation).to_lowercase(),
            decision: if approved {
                "approved"
            } else {
                "denied_or_expired"
            }
            .to_owned(),
            result: format!(
                "change={} review={} session={} peer={} validated_definition_sha256={}",
                pending.review.change_id,
                pending.review_sha256,
                pending.session,
                pending.peer,
                action_sha.as_deref().unwrap_or("none")
            ),
            at: chrono::Utc::now(),
        })
    }
    pub fn recover_review(
        &self,
        peer: &ChangePeer,
        id: RequestId,
        plan_sha: &str,
    ) -> Result<(String, ChangeReview), DomainError> {
        let saved = self.store.change_receipt(id)?.ok_or_else(denied)?;
        let (saved, review) = self.record(peer, id, &saved.receipt.review_sha256)?;
        if review.plan_sha256 != plan_sha {
            return Err(denied());
        }
        Ok((saved.receipt.review_sha256, review))
    }
    pub fn validation_unknown(&self, saved: &StoredChange) -> Result<(), DomainError> {
        self.store.transition_change(saved, ChangeState::Unknown)
    }
    pub fn review(
        &self,
        peer: &ChangePeer,
        id: RequestId,
        review_sha: &str,
    ) -> Result<ChangeReview, DomainError> {
        Ok(self.record(peer, id, review_sha)?.1)
    }
    pub fn status(
        &self,
        peer: &ChangePeer,
        id: RequestId,
        review_sha: &str,
    ) -> Result<ChangeSnapshot, DomainError> {
        let (saved, review) = self.record(peer, id, review_sha)?;
        let validation_evidence = self.validation_evidence(peer, &saved, &review)?;
        let completed_validations = validation_evidence
            .iter()
            .filter(|proof| proof.matches_current_definition != Some(false))
            .map(|proof| proof.action_name.clone())
            .collect();
        let scope_key =
            || FileScope::new("PROJECT", &self.project, None)?.local_baseline_scope_key();
        let before = scope_key().ok();
        let (original_matches_review, recovery_preflight) = self.inspect_original(&saved, &review);
        let application_recorded_at =
            if let Some(key) = before.filter(|k| scope_key().ok().as_ref() == Some(k)) {
                self.store.application_recorded_at(&saved, &key)?
            } else {
                None
            };
        Ok(ChangeSnapshot {
            change_id: id,
            state: saved.state,
            review_sha256: review_sha.to_owned(),
            plan_sha256: review.plan_sha256,
            base_commit: review.base_commit,
            file_count: review.files.len(),
            validation_actions: review.validation_actions,
            completed_validations,
            validation_evidence,
            original_matches_review,
            recovery_preflight: Some(recovery_preflight),
            application_recorded_at,
        })
    }
    fn inspect_original(
        &self,
        saved: &StoredChange,
        review: &ChangeReview,
    ) -> (Option<bool>, devbridge_protocol::ChangeRecoveryPreflight) {
        use devbridge_protocol::ChangeRecoveryPreflight as P;
        let after = match saved.state {
            ChangeState::Applied => true,
            ChangeState::Prepared | ChangeState::Restored => false,
            _ => {
                return (
                    None,
                    if saved.state == ChangeState::Unknown {
                        P::Unknown
                    } else {
                        P::NotApplicable
                    },
                )
            }
        };
        let check = || {
            let scope = FileScope::new("PROJECT", &self.project, None)?;
            check_working(&scope, review, after)
        };
        let matches = match check() {
            Ok(()) => Some(true),
            Err(e) if e.code() == ErrorCode::RequestConflict => Some(false),
            Err(_) => None,
        };
        if !after {
            return (matches, P::NotApplicable);
        }
        if matches == Some(false) {
            return (matches, P::Blocked);
        }
        if matches.is_none() {
            return (matches, P::Unknown);
        }
        let preflight = || {
            if git_text(&self.project, &["rev-parse", "HEAD"])? != review.base_commit {
                return Err(conflict("original HEAD changed"));
            }
            check_git_helpers(&self.project)?;
            check_index(&self.project, review)?;
            let patch = saved
                .patch
                .as_deref()
                .ok_or_else(|| unknown("private recovery patch unavailable"))?;
            apply_patch(&self.project, patch, true, true)
        };
        (
            matches,
            match preflight() {
                Ok(()) => P::Ready,
                Err(e) if e.code() == ErrorCode::RequestConflict => P::Blocked,
                Err(_) => P::Unknown,
            },
        )
    }
    fn validation_evidence(
        &self,
        peer: &ChangePeer,
        saved: &StoredChange,
        review: &ChangeReview,
    ) -> Result<Vec<devbridge_protocol::ChangeValidationEvidence>, DomainError> {
        self.store
            .change_validation_evidence(&saved.receipt)?
            .into_iter()
            .map(|proof| {
                let expected = digest(
                    format!(
                        "task={} review={} action={} definition={} exit=0",
                        proof.task_id,
                        saved.receipt.review_sha256,
                        proof.action_name,
                        proof.definition_sha256
                    )
                    .as_bytes(),
                );
                if expected != proof.result_sha256
                    || !review.validation_actions.contains(&proof.action_name)
                {
                    return Err(unknown("validation receipt identity mismatch"));
                }
                let matches_current_definition = if saved.state == ChangeState::Prepared {
                    Some(
                        self.validation_definition(
                            peer,
                            review.change_id,
                            &saved.receipt.review_sha256,
                            &proof.action_name,
                        )
                        .and_then(|def| serde_json::to_vec(&def).map_err(|_| io_failure()))
                        .map(|encoded| digest(&encoded) == proof.definition_sha256)
                        .unwrap_or(false),
                    )
                } else {
                    None
                };
                Ok(devbridge_protocol::ChangeValidationEvidence {
                    action_name: proof.action_name,
                    task_id: proof.task_id,
                    definition_sha256: proof.definition_sha256,
                    result_sha256: proof.result_sha256,
                    verified_at: proof.verified_at,
                    matches_current_definition,
                })
            })
            .collect()
    }
    fn mark_unknown(&self, id: RequestId) {
        if let Ok(Some(saved)) = self.store.change_receipt(id) {
            let _ = self.store.transition_change(&saved, ChangeState::Unknown);
        }
    }
    /// Called only after target-owner approval; rechecks exact immutable review.
    pub fn prepare(
        &self,
        peer: &ChangePeer,
        plan: &ChangePlan,
        approved: &ChangeReview,
        authorize: impl Fn() -> Result<(), DomainError>,
    ) -> Result<ChangeSnapshot, DomainError> {
        let _lock = self
            .gate
            .lock()
            .map_err(|_| unknown("change operation lock unavailable"))?;
        let review = self.preview(plan)?;
        if &review != approved {
            return Err(conflict("review changed after approval"));
        }
        check_git_helpers(&self.project)?;
        authorize()?;
        let review_sha = review_digest(&review)?;
        let receipt = ChangeReceipt {
            change_id: plan.change_id,
            peer_id: peer.device,
            peer_key_sha256: peer.key_sha256.clone(),
            project_sha256: self.project_sha256.clone(),
            review_sha256: review_sha.clone(),
            review_json: review_json(&review)?,
        };
        let root = self.root()?;
        let workspace = root.join(plan.change_id.to_string());
        if fs::symlink_metadata(&workspace).is_ok() {
            return Err(conflict("change workspace already exists"));
        }
        self.store.register_change(&receipt)?;
        let result = (|| {
            authorize()?;
            let workspace_arg = git_path(&workspace)?;
            git_ok(
                &self.project,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "--detach",
                    &workspace_arg,
                    &review.base_commit,
                ],
            )?;
            let workspace = self.workspace(plan.change_id, &review.base_commit)?;
            let scope = FileScope::new("CHANGE", &workspace, None)?;
            check_working(&scope, &review, false)?;
            let manager =
                TransferManager::new(scope.clone(), devbridge_files::DEFAULT_MAX_TEMP_BYTES);
            for file in &review.files {
                authorize()?;
                if let Some(content) = &file.after_utf8 {
                    let offer = TransferOffer {
                        transfer_id: RequestId::new(),
                        relative_path: file.path.clone(),
                        expected_size: content.len() as u64,
                        expected_sha256: file.after_sha256.clone().ok_or_else(io_failure)?,
                    };
                    let preview = manager.offer(offer.clone())?;
                    if preview.existing_sha256 != file.before_sha256 {
                        let _ = manager.abort(offer.transfer_id);
                        return Err(conflict("reviewed worktree source changed"));
                    }
                    if !content.is_empty() {
                        manager.write_chunk(offer.transfer_id, 0, content.as_bytes())?;
                    }
                    manager.commit_checked(offer.transfer_id, &authorize)?;
                } else {
                    scope.remove_verified(
                        &file.path,
                        file.before_sha256.as_deref().ok_or_else(io_failure)?,
                        &authorize,
                    )?;
                }
            }
            check_working(&scope, &review, true)?;
            authorize()?;
            let mut args = vec!["add", "-A", "--"];
            args.extend(review.files.iter().map(|f| f.path.as_str()));
            git_ok(&workspace, &args)?;
            let paths = git_ok(
                &workspace,
                &["diff", "--cached", "--name-only", "-z", &review.base_commit],
            )?;
            let actual: BTreeSet<&str> = std::str::from_utf8(&paths)
                .map_err(|_| io_failure())?
                .split_terminator('\0')
                .collect();
            let requested: BTreeSet<&str> = review.files.iter().map(|f| f.path.as_str()).collect();
            if actual != requested {
                return Err(conflict(
                    "worktree staged paths differ from approved review",
                ));
            }
            // The index must contain exact literal approved bytes, not a filter-
            // or line-ending-transformed version of the proposed source.
            let tree = git_text(&workspace, &["write-tree"])?;
            for file in &review.files {
                let (text, mode) = committed_text(&workspace, &tree, &file.path)?;
                if text.as_ref().map(|s| digest(s.as_bytes())) != file.after_sha256
                    || mode.as_deref() != after_mode(file)
                {
                    return Err(conflict("Git staged content differs from approved bytes"));
                }
            }
            let patch = git_ok(
                &workspace,
                &[
                    "diff",
                    "--cached",
                    "--binary",
                    "--full-index",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    &review.base_commit,
                ],
            )?;
            authorize()?;
            self.store.finish_change_preparation(&receipt, &patch)?;
            Ok(())
        })();
        if let Err(e) = result {
            self.mark_unknown(plan.change_id);
            return Err(e);
        }
        self.status(peer, plan.change_id, &review_sha)
    }
    fn verify_workspace(
        &self,
        review: &ChangeReview,
        saved: &StoredChange,
    ) -> Result<PathBuf, DomainError> {
        let workspace = self.workspace(review.change_id, &review.base_commit)?;
        check_working(&FileScope::new("CHANGE", &workspace, None)?, review, true)?;
        let patch = git_ok(
            &workspace,
            &[
                "diff",
                "--cached",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                &review.base_commit,
            ],
        )?;
        if !git(
            &workspace,
            &["diff", "--quiet", "--no-ext-diff", "--no-textconv"],
        )?
        .status
        .success()
        {
            return Err(conflict(
                "validation modified tracked source outside the staged approved version",
            ));
        }
        if saved.patch.as_deref() != Some(&patch) {
            return Err(conflict("workspace patch differs from approved review"));
        }
        Ok(workspace)
    }
    pub fn validation_definition(
        &self,
        peer: &ChangePeer,
        id: RequestId,
        review_sha: &str,
        action: &str,
    ) -> Result<ActionDefinition, DomainError> {
        let (saved, review) = self.record(peer, id, review_sha)?;
        if saved.state != ChangeState::Prepared
            || !review.validation_actions.iter().any(|name| name == action)
        {
            return Err(conflict(
                "validation not in approved change plan or workspace not prepared",
            ));
        }
        let workspace = self.verify_workspace(&review, &saved)?;
        let (def, _) = self
            .registry
            .as_ref()
            .ok_or_else(denied)?
            .resolve(action, &[])?;
        if def.allow_extra_args || !def.is_high_privilege {
            return Err(denied());
        }
        let cwd = def
            .working_dir
            .as_deref()
            .ok_or_else(denied)?
            .strip_prefix(&self.project)
            .map_err(|_| denied())?;
        let mapped = workspace
            .join(cwd)
            .canonicalize()
            .map_err(|_| io_failure())?;
        if !mapped.starts_with(&workspace) || !mapped.is_dir() {
            return Err(denied());
        }
        let mut def = def.clone();
        def.working_dir = Some(mapped);
        // Use the worktree's copy of an explicitly configured project-local
        // executable. Arguments pointing explicitly at the original project
        // are not silently rewritten; the owner must configure relative paths.
        let original = self.project.to_str().ok_or_else(io_failure)?;
        if def.fixed_args.iter().any(|a| a.contains(original)) {
            return Err(conflict("validation action explicitly references the original project; configure relative arguments"));
        }
        if Path::new(&def.program).is_absolute() {
            if let Ok(relative) = Path::new(&def.program).strip_prefix(&self.project) {
                let mapped = workspace
                    .join(relative)
                    .canonicalize()
                    .map_err(|_| io_failure())?;
                if !mapped.starts_with(&workspace) || !mapped.is_file() {
                    return Err(denied());
                }
                def.program = mapped.to_str().ok_or_else(io_failure)?.to_owned();
            }
        }
        Ok(def)
    }
    /// State transitions precede actual local execution; a crash marks it Unknown.
    pub fn begin_validation(
        &self,
        peer: &ChangePeer,
        id: RequestId,
        review_sha: &str,
        action: &str,
        approved: &ActionDefinition,
        authorize: impl Fn() -> Result<(), DomainError>,
    ) -> Result<StoredChange, DomainError> {
        let _lock = self
            .gate
            .lock()
            .map_err(|_| unknown("change operation lock unavailable"))?;
        if &self.validation_definition(peer, id, review_sha, action)? != approved {
            return Err(conflict("validation definition changed after approval"));
        }
        authorize()?;
        let (saved, _) = self.record(peer, id, review_sha)?;
        self.store
            .transition_change(&saved, ChangeState::Validating)?;
        self.store
            .change_receipt(id)?
            .ok_or_else(|| unknown("validation state missing"))
    }
    pub fn finish_validation(
        &self,
        saved: &StoredChange,
        action: &str,
        evidence: Option<(devbridge_domain::TaskId, &str, &str)>,
    ) -> Result<(), DomainError> {
        let review: ChangeReview = serde_json::from_str(&saved.receipt.review_json)
            .map_err(|_| unknown("private review corrupt"))?;
        if let Err(err) = self.verify_workspace(&review, saved) {
            self.mark_unknown(review.change_id);
            return Err(err);
        }
        self.store.finish_change_validation(saved, action, evidence)
    }
    /// Explicit target owner cleanup. Only a verified prepared/restored
    /// workspace may be discarded; no original project file is touched.
    pub fn discard(
        &self,
        peer: &ChangePeer,
        id: RequestId,
        review_sha: &str,
        authorize: impl Fn() -> Result<(), DomainError>,
    ) -> Result<ChangeSnapshot, DomainError> {
        let _lock = self
            .gate
            .lock()
            .map_err(|_| unknown("change operation lock unavailable"))?;
        let (saved, review) = self.record(peer, id, review_sha)?;
        if !matches!(saved.state, ChangeState::Prepared | ChangeState::Restored) {
            return Err(conflict(
                "discard is allowed only for unapplied or restored workspaces",
            ));
        }
        let workspace = self.verify_workspace(&review, &saved)?;
        authorize()?;
        self.store
            .transition_change(&saved, ChangeState::Discarding)?;
        let result = (|| {
            authorize()?;
            let workspace_arg = git_path(&workspace)?;
            git_ok(
                &self.project,
                &["worktree", "remove", "--force", &workspace_arg],
            )?;
            if workspace.exists() {
                return Err(unknown("workspace cleanup not confirmed"));
            }
            let pending = self
                .store
                .change_receipt(id)?
                .ok_or_else(|| unknown("discard intent missing"))?;
            self.store
                .transition_change(&pending, ChangeState::Discarded)?;
            Ok(())
        })();
        if let Err(err) = result {
            self.mark_unknown(id);
            return Err(err);
        }
        self.status(peer, id, review_sha)
    }
    /// Windows cannot rely on POSIX mode bits or path-based patch installation.
    /// The reviewed Git patch still supplies the exact check and receipt; each
    /// installation goes through the same anchored, verified, exclusive file
    /// primitives as remote transfers, with the authorization fence repeated.
    #[cfg(windows)]
    fn apply_windows_review(
        &self,
        scope: &FileScope,
        review: &ChangeReview,
        reverse: bool,
        authorize: &impl Fn() -> Result<(), DomainError>,
    ) -> Result<(), DomainError> {
        let manager = TransferManager::new(scope.clone(), devbridge_files::DEFAULT_MAX_TEMP_BYTES);
        if !manager.supports_durable_resume() {
            return Err(conflict("Windows project transfer identity unavailable"));
        }
        for file in &review.files {
            let (existing, content, expected) = if reverse {
                (&file.after_sha256, &file.before_utf8, &file.before_sha256)
            } else {
                (&file.before_sha256, &file.after_utf8, &file.after_sha256)
            };
            let fence = || {
                authorize()?;
                check_index(&self.project, review)
            };
            fence()?;
            if let Some(content) = content {
                let offer = TransferOffer {
                    transfer_id: RequestId::new(),
                    relative_path: file.path.clone(),
                    expected_size: content.len() as u64,
                    expected_sha256: expected.clone().ok_or_else(io_failure)?,
                };
                let preview = manager.offer(offer.clone())?;
                if &preview.existing_sha256 != existing {
                    let _ = manager.abort(offer.transfer_id);
                    return Err(conflict(
                        "reviewed source changed during Windows installation",
                    ));
                }
                if !content.is_empty() {
                    manager.write_chunk(offer.transfer_id, 0, content.as_bytes())?;
                }
                manager.commit_checked(offer.transfer_id, fence)?;
            } else {
                scope.remove_verified(
                    &file.path,
                    existing.as_deref().ok_or_else(io_failure)?,
                    fence,
                )?;
            }
        }
        Ok(())
    }
    pub fn apply(
        &self,
        peer: &ChangePeer,
        id: RequestId,
        review_sha: &str,
        reverse: bool,
        authorize: impl Fn() -> Result<(), DomainError>,
    ) -> Result<ChangeSnapshot, DomainError> {
        let _lock = self
            .gate
            .lock()
            .map_err(|_| unknown("change operation lock unavailable"))?;
        let (saved, review) = self.record(peer, id, review_sha)?;
        let expected = if reverse {
            ChangeState::Applied
        } else {
            ChangeState::Prepared
        };
        if saved.state != expected {
            return Err(conflict("change state does not allow this operation"));
        }
        if git_text(&self.project, &["rev-parse", "HEAD"])? != review.base_commit {
            return Err(conflict("original repository HEAD changed"));
        }
        check_git_helpers(&self.project)?;
        check_index(&self.project, &review)?;
        let scope = FileScope::new("PROJECT", &self.project, None)?;
        check_working(&scope, &review, reverse)?;
        let application_scope = (!reverse)
            .then(|| scope.local_baseline_scope_key().ok())
            .flatten();
        if !reverse {
            self.verify_workspace(&review, &saved)?;
            let checks = self.validation_evidence(peer, &saved, &review)?;
            if review.validation_actions.iter().any(|a| {
                !checks.iter().any(|proof| {
                    &proof.action_name == a && proof.matches_current_definition == Some(true)
                })
            }) {
                return Err(conflict(
                    "approved validation actions have not all succeeded",
                ));
            }
        }
        let patch = saved
            .patch
            .as_deref()
            .ok_or_else(|| unknown("private change patch unavailable"))?;
        apply_patch(&self.project, patch, reverse, true)?;
        authorize()?;
        self.store.transition_change(
            &saved,
            if reverse {
                ChangeState::Restoring
            } else {
                ChangeState::Applying
            },
        )?;
        // Re-read immediately after durable intent; the original index and
        // unreviewed paths are never edited. Once apply starts, interruption
        // cannot be described as rollback or success until verification.
        let result = (|| {
            check_index(&self.project, &review)?;
            check_working(&scope, &review, reverse)?;
            authorize()?;
            #[cfg(not(windows))]
            apply_patch(&self.project, patch, reverse, false)?;
            #[cfg(windows)]
            self.apply_windows_review(&scope, &review, reverse, &authorize)?;
            check_working(&scope, &review, !reverse)?;
            for file in &review.files {
                scope.sync_verified(
                    &file.path,
                    if reverse {
                        file.before_sha256.as_deref()
                    } else {
                        file.after_sha256.as_deref()
                    },
                )?;
            }
            check_index(&self.project, &review)?;
            let pending = self
                .store
                .change_receipt(id)?
                .ok_or_else(|| unknown("change intent missing"))?;
            if let Some(scope_key) = application_scope.as_ref() {
                if scope.local_baseline_scope_key()? != *scope_key {
                    return Err(unknown("project identity changed during application"));
                }
                self.store.finish_change_application(&pending, scope_key)?;
            } else {
                self.store.transition_change(
                    &pending,
                    if reverse {
                        ChangeState::Restored
                    } else {
                        ChangeState::Applied
                    },
                )?;
            }

            Ok(())
        })();
        if let Err(e) = result {
            self.mark_unknown(id);
            return Err(e);
        }
        self.status(peer, id, review_sha)
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    #[test]
    fn successful_validation_proof_cannot_authorize_changed_action_definition() -> TestResult {
        use chrono::Utc;
        use devbridge_domain::{Capability, SessionId, TaskState};
        use devbridge_storage::{compute_request_digest, TaskBinding};
        let project = tempfile::tempdir()?;
        let private = crate::test_support::PrivateTempDir::new()?;
        let root = project.path().canonicalize()?;
        git_ok(&root, &["init", "-b", "main"])?;
        fs::write(root.join("a.txt"), "old\n")?;
        git_ok(&root, &["add", "."])?;
        git_ok(
            &root,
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
        let registry = |arg: &str| -> Arc<ActionRegistry> {
            let mut registry = ActionRegistry::default();
            registry.register(ActionDefinition {
                name: "build".into(),
                description: "fixture".into(),
                program: "git".into(),
                fixed_args: vec![arg.into()],
                allow_extra_args: false,
                required_capability: Capability::PredefinedAction,
                is_high_privilege: true,
                timeout_seconds: 10,
                working_dir: Some(root.clone()),
            });
            Arc::new(registry)
        };
        let store = Arc::new(TargetStore::open_for_execution(
            &private.path().join("state.sqlite"),
        )?);
        let peer = ChangePeer {
            device: DeviceId::new(),
            key_sha256: "a".repeat(64),
        };
        let plan = ChangePlan {
            change_id: RequestId::new(),
            base_commit: git_text(&root, &["rev-parse", "HEAD"])?,
            files: vec![ProposedFileChange {
                path: "a.txt".into(),
                before_sha256: Some(digest(b"old\n")),
                after_utf8: Some("new\n".into()),
            }],
            validation_actions: vec!["build".into()],
        };
        let mgr = ChangeWorkspaceManager::new(
            &root,
            private.path(),
            store.clone(),
            Some(registry("--version")),
        )?;
        let review = mgr.preview(&plan)?;
        let prepared = mgr.prepare(&peer, &plan, &review, || Ok(()))?;
        let definition =
            mgr.validation_definition(&peer, plan.change_id, &prepared.review_sha256, "build")?;
        let definition_sha = digest(&serde_json::to_vec(&definition)?);
        let request_digest = compute_request_digest(
            "change.validate",
            &[
                plan.change_id.to_string(),
                prepared.review_sha256.clone(),
                "build".into(),
            ],
        );
        let binding = TaskBinding {
            peer_key_sha256: peer.key_sha256.clone(),
            grant_epoch: SessionId::new(),
        };
        let (task, _) = store.register_bound_task(
            peer.device,
            SessionId::new(),
            RequestId::new(),
            "build",
            &request_digest,
            Utc::now(),
            &binding,
        )?;
        let saved = mgr.begin_validation(
            &peer,
            plan.change_id,
            &prepared.review_sha256,
            "build",
            &definition,
            || Ok(()),
        )?;
        let approved = store.approve_task(task.id, &request_digest, Utc::now())?;
        let running = store.claim_for_execution(task.id, approved.revision, Utc::now())?;
        // Synthetic storage fixture for successful target task. Independent
        // multi-process e2e-change exercises actual runtime execution.
        store.transition_state(
            task.id,
            running.revision,
            TaskState::Succeeded,
            Some(0),
            Utc::now(),
        )?;
        let proof = digest(
            format!(
                "task={} review={} action=build definition={} exit=0",
                task.id, prepared.review_sha256, definition_sha
            )
            .as_bytes(),
        );
        mgr.finish_validation(&saved, "build", Some((task.id, &definition_sha, &proof)))?;
        assert_eq!(
            mgr.status(&peer, plan.change_id, &prepared.review_sha256)?
                .completed_validations,
            vec!["build"]
        );
        drop(mgr);
        let mgr =
            ChangeWorkspaceManager::new(&root, private.path(), store, Some(registry("--help")))?;
        let stale = mgr.status(&peer, plan.change_id, &prepared.review_sha256)?;
        assert!(stale.completed_validations.is_empty());
        assert_eq!(
            stale.validation_evidence[0].matches_current_definition,
            Some(false)
        );
        assert!(mgr
            .apply(
                &peer,
                plan.change_id,
                &prepared.review_sha256,
                false,
                || Ok(())
            )
            .is_err());
        assert_eq!(fs::read_to_string(root.join("a.txt"))?, "old\n");
        Ok(())
    }

    #[test]
    fn independent_worktree_survives_restart_and_apply_restore_never_touch_unrelated_work(
    ) -> TestResult {
        let project = tempfile::tempdir()?;
        let private = crate::test_support::PrivateTempDir::new()?;
        let project_root = project.path().join("project with spaces");
        fs::create_dir(&project_root)?;
        let root = project_root.as_path();
        git_ok(root, &["init", "-b", "main"])?;
        for (name, content) in [
            ("a.txt", "original\n"),
            ("delete.txt", "delete me\n"),
            ("dirty.txt", "original dirty\n"),
        ] {
            fs::write(root.join(name), content)?;
        }
        git_ok(root, &["add", "."])?;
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
        fs::write(root.join("dirty.txt"), "staged user\n")?;
        git_ok(root, &["add", "dirty.txt"])?;
        fs::write(root.join("dirty.txt"), "working user\n")?;
        fs::write(root.join("a.txt"), "user touched\n")?;
        fs::write(root.join("untracked.txt"), "user untracked")?;
        let before_status = git_ok(root, &["status", "--porcelain=v1", "-z"])?;
        let before_index = git_ok(root, &["diff", "--cached", "--binary"])?;
        let before_diff = git_ok(root, &["diff", "--binary"])?;
        let plan = ChangePlan {
            change_id: RequestId::new(),
            base_commit: base,
            files: vec![
                ProposedFileChange {
                    path: "a.txt".into(),
                    before_sha256: Some(digest(b"original\n")),
                    after_utf8: Some("agent\n".into()),
                },
                ProposedFileChange {
                    path: "delete.txt".into(),
                    before_sha256: Some(digest(b"delete me\n")),
                    after_utf8: None,
                },
                ProposedFileChange {
                    path: "new.txt".into(),
                    before_sha256: None,
                    after_utf8: Some("new file\n".into()),
                },
            ],
            validation_actions: vec![],
        };
        let peer = ChangePeer {
            device: DeviceId::new(),
            key_sha256: "a".repeat(64),
        };
        let db = private.path().join("state.sqlite");
        let store = Arc::new(TargetStore::open_for_execution(&db)?);
        let mgr = ChangeWorkspaceManager::new(root, private.path(), store, None)?;
        let review = mgr.preview(&plan)?;
        let mut wrong = review.clone();
        wrong.files[0].after_utf8 = Some("changed after approval".into());
        assert!(mgr.prepare(&peer, &plan, &wrong, || Ok(())).is_err());
        let prepared = mgr.prepare(&peer, &plan, &review, || Ok(()))?;
        assert_eq!(prepared.state, ChangeState::Prepared);
        let isolated = mgr.workspace(plan.change_id, &review.base_commit)?;
        let common = git_metadata_dir(root, "--git-common-dir")?;
        assert_eq!(metadata_path(root, b".git\n")?, common);
        assert_eq!(metadata_path(root, b".git/../.git\n")?, common);
        #[cfg(windows)]
        assert_eq!(metadata_path(root, b".git\r\n")?, common);
        #[cfg(unix)]
        assert!(metadata_path(root, b".git\r\n").is_err());
        assert_eq!(git_metadata_dir(&isolated, "--git-common-dir")?, common);
        for invalid in [
            b"--path-format=absolute\n.git\n".as_slice(),
            b".git\n\n",
            b".git\0\n",
            b"\n",
            b".git",
        ] {
            assert!(metadata_path(root, invalid).is_err());
        }
        let unrelated = project.path().join("unrelated-repository");
        fs::create_dir(&unrelated)?;
        git_ok(&unrelated, &["init"])?;
        assert!(verify_worktree_repository(&unrelated, &isolated).is_err());
        // A separate worktree sharing this repository (and the exact HEAD)
        // is not this checkout's index, even if its .git marker is substituted.
        let sibling = mgr.root()?.join("other-worktree");
        git_ok(
            root,
            &[
                "worktree",
                "add",
                "--detach",
                &git_path(&sibling)?,
                &review.base_commit,
            ],
        )?;
        verify_worktree_repository(&sibling, &isolated)?;
        let marker = isolated.join(".git");
        let original_marker = fs::read(&marker)?;
        let workspace_git_dir = git_metadata_dir(&isolated, "--git-dir")?;
        let registration = workspace_git_dir.join("gitdir");
        let original_registration = fs::read(&registration)?;
        fs::write(&marker, fs::read(sibling.join(".git"))?)?;
        assert!(mgr.workspace(plan.change_id, &review.base_commit).is_err());
        fs::write(&marker, original_marker)?;
        fs::write(
            &registration,
            format!("{}\n", git_path(&sibling.join(".git"))?),
        )?;
        assert!(mgr.workspace(plan.change_id, &review.base_commit).is_err());
        fs::write(&registration, original_registration)?;
        git_ok(root, &["worktree", "remove", &git_path(&sibling)?])?;
        let head = workspace_git_dir.join("HEAD");
        let detached = fs::read(&head)?;
        git_ok(&isolated, &["symbolic-ref", "HEAD", "refs/heads/main"])?;
        assert_eq!(
            git_text(&isolated, &["rev-parse", "HEAD"])?,
            review.base_commit
        );
        assert!(mgr.workspace(plan.change_id, &review.base_commit).is_err());
        fs::write(&head, detached)?;
        assert_eq!(
            mgr.workspace(plan.change_id, &review.base_commit)?,
            isolated
        );
        assert_eq!(fs::read_to_string(isolated.join("a.txt"))?, "agent\n");
        assert!(!isolated.join("delete.txt").exists());
        assert_eq!(fs::read_to_string(isolated.join("new.txt"))?, "new file\n");
        assert_eq!(
            git_ok(root, &["status", "--porcelain=v1", "-z"])?,
            before_status
        );
        assert_eq!(
            git_ok(root, &["diff", "--cached", "--binary"])?,
            before_index
        );
        assert_eq!(git_ok(root, &["diff", "--binary"])?, before_diff);
        assert!(mgr
            .apply(
                &peer,
                plan.change_id,
                &prepared.review_sha256,
                false,
                || Ok(())
            )
            .is_err());
        assert_eq!(
            mgr.status(&peer, plan.change_id, &prepared.review_sha256)?
                .state,
            ChangeState::Prepared
        );
        assert!(mgr
            .status(
                &ChangePeer {
                    device: peer.device,
                    key_sha256: "b".repeat(64)
                },
                plan.change_id,
                &prepared.review_sha256
            )
            .is_err());
        drop(mgr);
        // Simulate local owner explicitly restoring only the conflicting test file.
        fs::write(root.join("a.txt"), "original\n")?;
        let mgr = ChangeWorkspaceManager::new(
            root,
            private.path(),
            Arc::new(TargetStore::open_for_execution(&db)?),
            None,
        )?;
        let applied = mgr.apply(
            &peer,
            plan.change_id,
            &prepared.review_sha256,
            false,
            || Ok(()),
        )?;
        assert_eq!(applied.state, ChangeState::Applied);
        assert_eq!(fs::read_to_string(root.join("a.txt"))?, "agent\n");
        assert!(!root.join("delete.txt").exists());
        assert_eq!(fs::read_to_string(root.join("new.txt"))?, "new file\n");
        assert_eq!(
            git_ok(root, &["diff", "--cached", "--binary"])?,
            before_index
        );
        assert_eq!(
            fs::read_to_string(root.join("dirty.txt"))?,
            "working user\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("untracked.txt"))?,
            "user untracked"
        );
        fs::write(root.join("new.txt"), "user edit after apply")?;
        assert!(mgr
            .apply(&peer, plan.change_id, &prepared.review_sha256, true, || Ok(
                ()
            ))
            .is_err());
        assert_eq!(
            fs::read_to_string(root.join("new.txt"))?,
            "user edit after apply"
        );
        fs::write(root.join("new.txt"), "new file\n")?;
        let restored = mgr.apply(&peer, plan.change_id, &prepared.review_sha256, true, || {
            Ok(())
        })?;
        assert_eq!(restored.state, ChangeState::Restored);
        assert_eq!(fs::read_to_string(root.join("a.txt"))?, "original\n");
        assert_eq!(fs::read_to_string(root.join("delete.txt"))?, "delete me\n");
        assert!(!root.join("new.txt").exists());
        assert_eq!(
            git_ok(root, &["diff", "--cached", "--binary"])?,
            before_index
        );
        assert_eq!(
            fs::read_to_string(root.join("dirty.txt"))?,
            "working user\n"
        );
        drop(mgr);
        let retained = local_change_receipts(root, &db)?;
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].snapshot.state, ChangeState::Restored);
        assert_eq!(
            discard_local_change(root, &db, plan.change_id)?.state,
            ChangeState::Discarded
        );
        assert!(local_change_receipts(root, &db)?.is_empty());
        assert!(!isolated.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn legacy_git_common_dir_output_allows_reviewed_lifecycle() -> TestResult {
        use std::{env, os::unix::fs::PermissionsExt, process::Command};
        // Model the older rev-parse behavior only. All actual repository,
        // staging, apply and restore commands still run through system Git.
        // A child test process keeps its PATH isolated from parallel tests.
        let original_path = env::var_os("PATH").ok_or("missing test PATH")?;
        let real_git = env::split_paths(&original_path)
            .map(|dir| dir.join("git"))
            .find(|candidate| candidate.is_file())
            .ok_or("missing system Git")?
            .canonicalize()?;
        let shim_dir = tempfile::tempdir()?;
        let shim = shim_dir.path().join("git");
        fs::write(
            &shim,
            r#"#!/bin/sh
previous=
for arg do
    if [ "$previous" = "rev-parse" ] && [ "$arg" = "--path-format=absolute" ]; then
        printf '%s\n' '--path-format=absolute'
        exec "$DEVBRIDGE_TEST_REAL_GIT" rev-parse --git-common-dir
    fi
    previous="$arg"
done
exec "$DEVBRIDGE_TEST_REAL_GIT" "$@"
"#,
        )?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
        let path = env::join_paths(
            std::iter::once(shim_dir.path().to_path_buf()).chain(env::split_paths(&original_path)),
        )?;
        let output = Command::new(env::current_exe()?)
            .env("PATH", path)
            .env("DEVBRIDGE_TEST_REAL_GIT", real_git)
            .args([
                "--exact",
                "change_workspace::manager::tests::independent_worktree_survives_restart_and_apply_restore_never_touch_unrelated_work",
                "--nocapture",
            ])
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
}
