//! Immutable local workflow templates. Neither the template nor its local digest
//! carries any remote capability. Every instantiation is a NEW unreviewed plan.
use super::{denied, private_subdir, safe_file};
use devbridge_domain::{DomainError, ErrorCode, RequestId};
use devbridge_protocol::{ActionSummary, WorkflowPlan, WorkflowStep};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const SCHEMA_VERSION: u32 = 1;
const MAX_RECORDS: usize = 256;
const MAX_BYTES: u64 = 64 * 1024;
const MAX_CHOICES: usize = 16;
const LOCK: &str = ".registry.lock";

fn unknown() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "local workflow template storage unavailable",
    )
}

fn invalid(reason: &str) -> DomainError {
    DomainError::invalid_argument(reason)
}

fn conflict(reason: &str) -> DomainError {
    DomainError::new(ErrorCode::RequestConflict, reason)
}

fn clean_label(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s == s.trim() && !s.chars().any(char::is_control)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitBounds {
    pub min_seconds: u64,
    pub max_seconds: u64,
    pub default_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTemplateStep {
    pub label: String,
    /// Exact registered action names. No interpolation, executable or argv.
    pub action_choices: Vec<String>,
    pub wait: WaitBounds,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTemplateDraft {
    pub title: String,
    pub steps: Vec<WorkflowTemplateStep>,
}

impl WorkflowTemplateDraft {
    fn validate(&self) -> Result<(), DomainError> {
        if !clean_label(&self.title, 256) || !(1..=8).contains(&self.steps.len()) {
            return Err(invalid("template requires a title and 1–8 steps"));
        }
        for step in &self.steps {
            let unique: BTreeSet<_> = step.action_choices.iter().collect();
            if !clean_label(&step.label, 256)
                || !(1..=MAX_CHOICES).contains(&step.action_choices.len())
                || unique.len() != step.action_choices.len()
                || step.action_choices.iter().any(|a| !clean_label(a, 128))
                || !(1..=3600).contains(&step.wait.min_seconds)
                || !(step.wait.min_seconds..=3600).contains(&step.wait.max_seconds)
                || !(step.wait.min_seconds..=step.wait.max_seconds)
                    .contains(&step.wait.default_seconds)
            {
                return Err(invalid(
                    "invalid template action choices, label or wait bounds",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTemplateRevision {
    pub schema_version: u32,
    pub template_id: RequestId,
    pub revision: u32,
    /// Hash of the typed immutable record, not its formatting or a signature.
    pub sha256: String,
    pub draft: WorkflowTemplateDraft,
}

impl WorkflowTemplateRevision {
    fn new(
        template_id: RequestId,
        revision: u32,
        draft: WorkflowTemplateDraft,
    ) -> Result<Self, DomainError> {
        let mut record = Self {
            schema_version: SCHEMA_VERSION,
            template_id,
            revision,
            sha256: String::new(),
            draft,
        };
        record.sha256 = record.digest()?;
        Ok(record)
    }

    fn digest(&self) -> Result<String, DomainError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(DomainError::new(
                ErrorCode::UnsupportedVersion,
                "unsupported workflow template schema",
            ));
        }
        if self.revision == 0 || self.revision as usize > MAX_RECORDS {
            return Err(invalid("invalid template revision"));
        }
        self.draft.validate()?;
        let bytes = serde_json::to_vec(&(
            self.schema_version,
            self.template_id,
            self.revision,
            &self.draft,
        ))
        .map_err(|_| unknown())?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    fn verify(&self, expected_sha256: &str) -> Result<(), DomainError> {
        if self.sha256 != self.digest()? || self.sha256 != expected_sha256 {
            return Err(conflict("template revision or digest changed"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTemplateSelection {
    /// Required if the step offers multiple choices.
    pub action_name: Option<String>,
    /// Defaults to the reviewed template bounds' default.
    pub wait_seconds: Option<u64>,
}

fn compile(
    record: WorkflowTemplateRevision,
    expected_sha256: &str,
    selections: Vec<WorkflowTemplateSelection>,
    current_actions: Vec<ActionSummary>,
) -> Result<WorkflowPlan, DomainError> {
    record.verify(expected_sha256)?;
    if selections.len() != record.draft.steps.len() {
        return Err(invalid(
            "selections must cover every template step exactly once",
        ));
    }
    // The caller obtains this list from the *current* target session. It is only
    // a compatibility check, not permission; the runtime still requires review.
    let registered: BTreeSet<_> = current_actions.iter().map(|a| a.name.as_str()).collect();
    let steps = record
        .draft
        .steps
        .into_iter()
        .zip(selections)
        .map(|(step, selection)| {
            let action = match selection.action_name {
                Some(name) => name,
                None if step.action_choices.len() == 1 => step.action_choices[0].clone(),
                None => return Err(invalid("choose a configured action for this step")),
            };
            if !step.action_choices.contains(&action) {
                return Err(invalid(
                    "action is outside this template's configured choices",
                ));
            }
            if !registered.contains(action.as_str()) {
                return Err(DomainError::new(
                    ErrorCode::CapabilityUnavailable,
                    "template action is not registered in the current target",
                ));
            }
            let wait_seconds = selection.wait_seconds.unwrap_or(step.wait.default_seconds);
            if !(step.wait.min_seconds..=step.wait.max_seconds).contains(&wait_seconds) {
                return Err(invalid("selected wait is outside template bounds"));
            }
            Ok(WorkflowStep {
                request_id: RequestId::new(),
                action_name: action,
                wait_seconds,
            })
        })
        .collect::<Result<Vec<_>, DomainError>>()?;
    let plan = WorkflowPlan {
        plan_id: RequestId::new(),
        title: record.draft.title,
        steps,
    };
    plan.digest()?;
    Ok(plan)
}

fn file_name(id: RequestId, revision: u32) -> String {
    format!("{id}-{revision}.json")
}

fn read_regular(path: &Path, directory: &fs::Metadata, write: bool) -> Result<File, DomainError> {
    let before = fs::symlink_metadata(path).map_err(|_| unknown())?;
    if !safe_file(&before, directory) {
        return Err(denied());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .open(path)
        .map_err(|_| unknown())?;
    let actual = file.metadata().map_err(|_| unknown())?;
    if !safe_file(&actual, directory) {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != actual.dev() || before.ino() != actual.ino() {
            return Err(denied());
        }
    }
    devbridge_storage::verify_private_file(&file)?;
    Ok(file)
}

struct Registry {
    directory: PathBuf,
    meta: fs::Metadata,
    lock: File,
    records: BTreeMap<(RequestId, u32), WorkflowTemplateRevision>,
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

impl Registry {
    fn open(parent: &Path) -> Result<Self, DomainError> {
        let directory = private_subdir(parent, "workflow-templates")?;
        devbridge_storage::verify_private_directory(&directory)?;
        let meta = fs::symlink_metadata(&directory).map_err(|_| denied())?;
        let path = directory.join(LOCK);
        // Atomic initialization avoids following links or partially initialized lockfiles.
        if !path.exists() {
            let tmp = tempfile::Builder::new()
                .prefix(".tmp-")
                .tempfile_in(&directory)
                .map_err(|_| unknown())?;
            devbridge_storage::verify_private_file(tmp.as_file())?;
            match tmp.persist_noclobber(&path) {
                Ok(_) => {}
                Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(unknown()),
            }
        }
        let lock = read_regular(&path, &meta, true)?;
        // Contending callers retry from a new revision; no unbounded blocking wait.
        lock.try_lock()
            .map_err(|_| conflict("template registry busy; retry"))?;
        let mut registry = Self {
            directory,
            meta,
            lock,
            records: BTreeMap::new(),
        };
        registry.scan()?;
        Ok(registry)
    }

    fn scan(&mut self) -> Result<(), DomainError> {
        for (index, item) in fs::read_dir(&self.directory)
            .map_err(|_| unknown())?
            .enumerate()
        {
            if index >= MAX_RECORDS + 16 {
                return Err(DomainError::new(
                    ErrorCode::RateLimited,
                    "template registry entry limit exceeded",
                ));
            }
            let item = item.map_err(|_| unknown())?;
            let name = item.file_name().into_string().map_err(|_| denied())?;
            if name == LOCK || name.starts_with(".tmp-") {
                // Incomplete atomic writes from a process crash are ignored,
                // but still count toward the bounded directory-scan budget.
                continue;
            }
            let path = item.path();
            let file = read_regular(&path, &self.meta, false)?;
            let mut bytes = Vec::new();
            file.take(MAX_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| unknown())?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(DomainError::new(
                    ErrorCode::MessageTooLarge,
                    "template record exceeds size limit",
                ));
            }
            let record: WorkflowTemplateRevision = serde_json::from_slice(&bytes)
                .map_err(|_| invalid("malformed workflow template record"))?;
            record.verify(&record.sha256)?;
            if name != file_name(record.template_id, record.revision)
                || self
                    .records
                    .insert((record.template_id, record.revision), record)
                    .is_some()
            {
                return Err(conflict("template record filename or identity mismatch"));
            }
            if self.records.len() > MAX_RECORDS {
                return Err(DomainError::new(
                    ErrorCode::RateLimited,
                    "template registry capacity exceeded",
                ));
            }
        }
        // Reject gaps instead of silently accepting a truncated earlier revision history.
        for &(id, rev) in self.records.keys() {
            if rev > 1 && !self.records.contains_key(&(id, rev - 1)) {
                return Err(conflict("template revision history has a gap"));
            }
        }
        Ok(())
    }

    fn latest(&self, id: RequestId) -> Option<&WorkflowTemplateRevision> {
        self.records
            .range((id, 1)..=(id, u32::MAX))
            .next_back()
            .map(|(_, record)| record)
    }

    fn get(&self, id: RequestId, revision: u32) -> Result<&WorkflowTemplateRevision, DomainError> {
        self.records
            .get(&(id, revision))
            .ok_or_else(|| invalid("template revision not found"))
    }

    fn save(
        &self,
        record: WorkflowTemplateRevision,
    ) -> Result<WorkflowTemplateRevision, DomainError> {
        if self.records.len() >= MAX_RECORDS {
            return Err(DomainError::new(
                ErrorCode::RateLimited,
                "template registry capacity exceeded",
            ));
        }
        record.verify(&record.sha256)?;
        let bytes = serde_json::to_vec(&record).map_err(|_| unknown())?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(DomainError::new(
                ErrorCode::MessageTooLarge,
                "template record exceeds size limit",
            ));
        }
        let mut tmp = tempfile::Builder::new()
            .prefix(".tmp-")
            .tempfile_in(&self.directory)
            .map_err(|_| unknown())?;
        devbridge_storage::verify_private_file(tmp.as_file())?;
        tmp.write_all(&bytes)
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(|_| unknown())?;
        let path = self
            .directory
            .join(file_name(record.template_id, record.revision));
        match tmp.persist_noclobber(path) {
            Ok(file) => {
                devbridge_storage::verify_private_file(&file)?;
                #[cfg(unix)]
                File::open(&self.directory)
                    .and_then(|dir| dir.sync_all())
                    .map_err(|_| unknown())?;
                Ok(record)
            }
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(conflict("template revision already exists"))
            }
            Err(_) => Err(unknown()),
        }
    }
}

/// Create a new local template with a random identity and revision 1.
pub async fn create_template(
    parent: PathBuf,
    draft: WorkflowTemplateDraft,
) -> Result<WorkflowTemplateRevision, DomainError> {
    tokio::task::spawn_blocking(move || {
        let record = WorkflowTemplateRevision::new(RequestId::new(), 1, draft)?;
        Registry::open(&parent)?.save(record)
    })
    .await
    .map_err(|_| unknown())?
}

/// Append a revision only when the caller's expected latest identity and digest
/// still match. Earlier revisions are never modified or overwritten.
pub async fn revise_template(
    parent: PathBuf,
    id: RequestId,
    expected_revision: u32,
    expected_sha256: String,
    draft: WorkflowTemplateDraft,
) -> Result<WorkflowTemplateRevision, DomainError> {
    tokio::task::spawn_blocking(move || {
        let registry = Registry::open(&parent)?;
        let latest = registry
            .latest(id)
            .ok_or_else(|| invalid("template not found"))?;
        if latest.revision != expected_revision {
            return Err(conflict("template has a newer revision"));
        }
        latest.verify(&expected_sha256)?;
        let next = latest
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("template revision overflow"))?;
        registry.save(WorkflowTemplateRevision::new(id, next, draft)?)
    })
    .await
    .map_err(|_| unknown())?
}

/// List the latest revision of each template; historical revisions are readable by number.
pub async fn list_templates(parent: PathBuf) -> Result<Vec<WorkflowTemplateRevision>, DomainError> {
    tokio::task::spawn_blocking(move || {
        let registry = Registry::open(&parent)?;
        let mut latest = BTreeMap::new();
        for record in registry.records.values() {
            latest.insert(record.template_id, record.clone());
        }
        Ok(latest.into_values().collect())
    })
    .await
    .map_err(|_| unknown())?
}

pub async fn read_template(
    parent: PathBuf,
    id: RequestId,
    revision: u32,
) -> Result<WorkflowTemplateRevision, DomainError> {
    tokio::task::spawn_blocking(move || Ok(Registry::open(&parent)?.get(id, revision)?.clone()))
        .await
        .map_err(|_| unknown())?
}

/// Instantiate the exact selected revision, never a silently upgraded revision.
/// A fresh plan and fresh step IDs still must pass normal target-side review.
pub async fn instantiate_template(
    parent: PathBuf,
    id: RequestId,
    revision: u32,
    expected_sha256: String,
    selections: Vec<WorkflowTemplateSelection>,
    current_actions: Vec<ActionSummary>,
) -> Result<WorkflowPlan, DomainError> {
    tokio::task::spawn_blocking(move || {
        let record = Registry::open(&parent)?.get(id, revision)?.clone();
        compile(record, &expected_sha256, selections, current_actions)
    })
    .await
    .map_err(|_| unknown())?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use devbridge_domain::{Capability, SessionId};
    use devbridge_runtime::{ActionDefinition, ActionRegistry};
    use devbridge_storage::TargetStore;
    use std::sync::Arc;

    fn draft() -> WorkflowTemplateDraft {
        WorkflowTemplateDraft {
            title: "构建验证".into(),
            steps: vec![
                WorkflowTemplateStep {
                    label: "编译".into(),
                    action_choices: vec!["build".into(), "build-release".into()],
                    wait: WaitBounds {
                        min_seconds: 3,
                        max_seconds: 60,
                        default_seconds: 30,
                    },
                },
                WorkflowTemplateStep {
                    label: "验证".into(),
                    action_choices: vec!["test".into()],
                    wait: WaitBounds {
                        min_seconds: 1,
                        max_seconds: 120,
                        default_seconds: 45,
                    },
                },
            ],
        }
    }

    fn actions() -> Vec<ActionSummary> {
        ["build", "test"]
            .into_iter()
            .map(|name| ActionSummary {
                name: name.to_owned(),
                description: "fixed".into(),
                required_capability: Capability::PredefinedAction,
                is_high_privilege: true,
                allow_extra_args: false,
            })
            .collect()
    }

    fn selections() -> Vec<WorkflowTemplateSelection> {
        vec![
            WorkflowTemplateSelection {
                action_name: Some("build".into()),
                wait_seconds: Some(60),
            },
            WorkflowTemplateSelection {
                action_name: None,
                wait_seconds: None,
            },
        ]
    }

    #[tokio::test]
    async fn persists_revisions_and_compiles_fresh_real_reviewable_plans(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().to_path_buf();
        let first = create_template(p.clone(), draft()).await?;
        assert_eq!(first.revision, 1);
        assert_eq!(read_template(p.clone(), first.template_id, 1).await?, first);
        let mut edit = draft();
        edit.title = "新版本".into();
        let second = revise_template(
            p.clone(),
            first.template_id,
            1,
            first.sha256.clone(),
            edit.clone(),
        )
        .await?;
        assert_eq!(second.revision, 2);
        assert_eq!(list_templates(p.clone()).await?, vec![second.clone()]);
        assert_eq!(read_template(p.clone(), first.template_id, 1).await?, first);
        assert!(revise_template(
            p.clone(),
            first.template_id,
            1,
            first.sha256.clone(),
            edit.clone()
        )
        .await
        .is_err());
        assert!(revise_template(
            p.clone(),
            second.template_id,
            2,
            first.sha256.clone(),
            edit.clone()
        )
        .await
        .is_err());

        let a = instantiate_template(
            p.clone(),
            first.template_id,
            1,
            first.sha256.clone(),
            selections(),
            actions(),
        )
        .await?;
        let b = instantiate_template(
            p.clone(),
            first.template_id,
            1,
            first.sha256.clone(),
            selections(),
            actions(),
        )
        .await?;
        assert_ne!(a.plan_id, b.plan_id);
        assert_ne!(a.digest()?, b.digest()?);
        assert_ne!(a.steps[0].request_id, b.steps[0].request_id);
        assert_ne!(a.steps[1].request_id, b.steps[1].request_id);
        assert_eq!(a.steps[0].wait_seconds, 60);
        assert_eq!(a.steps[1].wait_seconds, 45);
        assert_eq!(a.steps[1].action_name, "test");
        assert_eq!(a.title, draft().title);

        // Prove compatibility with the actual target review function and registry;
        // this does not grant permission or start any program.
        let mut registry = ActionRegistry::new();
        for action in actions() {
            registry.register(ActionDefinition {
                name: action.name,
                description: action.description,
                program: "git".into(),
                fixed_args: vec!["--version".into()],
                allow_extra_args: false,
                required_capability: action.required_capability,
                is_high_privilege: true,
                timeout_seconds: 3,
                working_dir: None,
            });
        }
        let store = Arc::new(TargetStore::open_for_execution(&p.join("tasks.sqlite"))?);
        let orch = crate::TaskOrchestrator::new(store, Arc::new(registry));
        let review = crate::workflow::WorkflowGrant::preview(&orch, SessionId::new(), a.clone())?;
        assert_eq!(review.receipt.plan_sha256, a.digest()?);
        assert_eq!(review.receipt.steps.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn invalid_selections_and_unregistered_choices_fail_closed(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let p = d.path().to_path_buf();
        let first = create_template(p.clone(), draft()).await?;
        let try_selection = |v: Vec<WorkflowTemplateSelection>, current: Vec<ActionSummary>| {
            instantiate_template(
                p.clone(),
                first.template_id,
                1,
                first.sha256.clone(),
                v,
                current,
            )
        };
        assert!(try_selection(vec![], actions()).await.is_err());
        let mut v = selections();
        v[0].action_name = Some("shell".into());
        assert!(try_selection(v, actions()).await.is_err());
        let mut v = selections();
        v[0].action_name = None;
        assert!(try_selection(v, actions()).await.is_err());
        let mut v = selections();
        v[0].wait_seconds = Some(61);
        assert!(try_selection(v, actions()).await.is_err());
        let mut v = selections();
        v[0].action_name = Some("build-release".into());
        assert!(try_selection(v, actions()).await.is_err());
        assert!(try_selection(selections(), vec![]).await.is_err());
        assert!(instantiate_template(
            p.clone(),
            first.template_id,
            1,
            "a".repeat(64),
            selections(),
            actions()
        )
        .await
        .is_err());

        let mut bad = draft();
        bad.steps[0].action_choices.push("build".into());
        assert!(create_template(p.clone(), bad).await.is_err());
        let mut bad = draft();
        bad.steps[0].wait.default_seconds = 5000;
        assert!(create_template(p.clone(), bad).await.is_err());

        let mut raw = serde_json::to_value(draft())?;
        raw["steps"][0]["argv"] = serde_json::json!(["--secret"]);
        assert!(serde_json::from_value::<WorkflowTemplateDraft>(raw).is_err());
        let mut raw = serde_json::to_value(first.clone())?;
        raw["grant"] = serde_json::json!("not-authority");
        assert!(serde_json::from_value::<WorkflowTemplateRevision>(raw).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn private_immutable_storage_detects_drift_corruption_and_untrusted_files(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = tempfile::tempdir()?;
        let p = d.path().to_path_buf();
        let r = create_template(p.clone(), draft()).await?;
        let path = p
            .join("workflow-templates")
            .join(file_name(r.template_id, 1));
        let original = fs::read(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(read_template(p.clone(), r.template_id, 1).await.is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let link = p.join("hardlink");
        fs::hard_link(&path, &link)?;
        assert!(list_templates(p.clone()).await.is_err());
        fs::remove_file(link)?;
        fs::write(&path, b"{}")?;
        assert!(list_templates(p.clone()).await.is_err());
        fs::write(&path, vec![b'x'; MAX_BYTES as usize + 1])?;
        assert!(list_templates(p.clone()).await.is_err());
        let mut raw = serde_json::from_slice::<serde_json::Value>(&original)?;
        raw["draft"]["title"] = serde_json::json!("changed");
        fs::write(&path, serde_json::to_vec(&raw)?)?;
        assert!(list_templates(p.clone()).await.is_err());
        fs::write(&path, original)?;
        let moved = p.join("moved");
        fs::rename(&path, &moved)?;
        symlink(moved, &path)?;
        assert!(list_templates(p.clone()).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn unknown_schema_gap_and_full_registry_fail() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let p = d.path().to_path_buf();
        let r = create_template(p.clone(), draft()).await?;
        let directory = p.join("workflow-templates");
        let path = directory.join(file_name(r.template_id, 1));
        let original = fs::read(&path)?;
        let mut raw = serde_json::from_slice::<serde_json::Value>(&original)?;
        raw["schema_version"] = serde_json::json!(2);
        fs::write(&path, serde_json::to_vec(&raw)?)?;
        assert!(list_templates(p.clone()).await.is_err());
        fs::write(&path, original)?;
        revise_template(p.clone(), r.template_id, 1, r.sha256, draft()).await?;
        fs::remove_file(path)?;
        assert!(list_templates(p.clone()).await.is_err());

        let other = tempfile::tempdir()?;
        let parent = other.path().to_path_buf();
        let mut registry = Registry::open(&parent)?;
        for _ in 0..MAX_RECORDS {
            let r = WorkflowTemplateRevision::new(RequestId::new(), 1, draft())?;
            let saved = registry.save(r)?;
            registry
                .records
                .insert((saved.template_id, saved.revision), saved);
        }
        drop(registry);
        assert_eq!(list_templates(parent.clone()).await?.len(), MAX_RECORDS);
        assert!(create_template(parent, draft()).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_edits_cannot_overwrite_and_scan_is_bounded(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let p = d.path().to_path_buf();
        let r = create_template(p.clone(), draft()).await?;
        let (a, b) = tokio::join!(
            revise_template(p.clone(), r.template_id, 1, r.sha256.clone(), draft()),
            revise_template(p.clone(), r.template_id, 1, r.sha256.clone(), draft())
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let current = read_template(p.clone(), r.template_id, 2).await?;
        assert_eq!(current, if let Ok(record) = a { record } else { b? });
        assert_eq!(read_template(p.clone(), r.template_id, 1).await?, r);

        let directory = p.join("workflow-templates");
        for index in 0..MAX_RECORDS + 16 {
            fs::write(directory.join(format!(".tmp-fixture-{index}")), [])?;
        }
        assert!(list_templates(p).await.is_err());
        Ok(())
    }
}
