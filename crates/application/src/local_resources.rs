//! Shared local resource configuration; no remote-provided execution definitions.
use crate::{HostServices, TaskOrchestrator};
use devbridge_domain::{Capability, DomainError, ErrorCode};
use devbridge_files::{FileScope, TransferManager, DEFAULT_MAX_TEMP_BYTES};
use devbridge_runtime::{ActionDefinition, ActionRegistry};
use devbridge_storage::TargetStore;
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LocalHostResources {
    pub project_root: Option<PathBuf>,
    pub allow_file_write: bool,
    #[serde(default)]
    pub allow_full_terminal: bool,
    #[serde(default)]
    pub terminal_db: Option<PathBuf>,
    pub actions_file: Option<PathBuf>,
    pub task_db: Option<PathBuf>,
    #[serde(default)]
    pub transfer_db: Option<PathBuf>,
}

type LoadedResources = (
    HostServices,
    Option<Arc<ActionRegistry>>,
    BTreeSet<Capability>,
);

pub fn load_local_host_resources(
    resources: LocalHostResources,
) -> Result<LoadedResources, DomainError> {
    prepare(resources, true)
}
/// Saving configuration must not acquire a task worker lease or rewrite recovery state.
pub fn validate_local_host_resources(resources: LocalHostResources) -> Result<(), DomainError> {
    prepare(resources, false).map(|_| ())
}
fn prepare(resources: LocalHostResources, activate: bool) -> Result<LoadedResources, DomainError> {
    if (resources.project_root.is_none()
        && (resources.allow_file_write
            || resources.allow_full_terminal
            || resources.terminal_db.is_some()
            || resources.actions_file.is_some()
            || resources.task_db.is_some()
            || resources.transfer_db.is_some()))
        || resources.actions_file.is_some() != resources.task_db.is_some()
        || (resources.transfer_db.is_some() && !resources.allow_file_write)
        || (resources.terminal_db.is_some() && !resources.allow_full_terminal)
    {
        return Err(DomainError::invalid_argument(
            "project root and paired local actions/database paths required",
        ));
    }
    let mut caps = BTreeSet::from([Capability::Diagnostics]);
    let mut services = HostServices::default();
    let mut registry = None;
    if let Some(root) = resources.project_root {
        let scope = Arc::new(FileScope::new("PROJECT", &root, None)?);
        let private_transfer_db = resources
            .transfer_db
            .as_ref()
            .map(|p| private_db_path(&scope, p))
            .transpose()?;
        let terminal_db = if resources.allow_full_terminal {
            let path = resources
                .terminal_db
                .as_ref()
                .or(resources.task_db.as_ref())
                .or(resources.transfer_db.as_ref())
                .ok_or_else(|| {
                    DomainError::invalid_argument(
                        "full terminal requires a private terminal/task/transfer audit database",
                    )
                })?;
            Some(private_db_path(&scope, path)?)
        } else {
            None
        };
        let mut task_store_path = None;
        caps.insert(Capability::FileRead);
        if resources.allow_full_terminal {
            let terminal = devbridge_runtime::TerminalConfig::for_project(scope.canonical_root())?;
            caps.insert(Capability::FullTerminal);
            if activate {
                services.terminal_config = Some(terminal);
            }
        }
        if resources.allow_file_write {
            caps.insert(Capability::FileWrite);
            if activate {
                services.transfer_manager = Some(Arc::new(TransferManager::new(
                    (*scope).clone(),
                    DEFAULT_MAX_TEMP_BYTES,
                )));
            }
        }
        let durable_file_transfers = services
            .transfer_manager
            .as_ref()
            .is_some_and(|mgr| mgr.supports_durable_resume());
        if let (Some(actions_path), Some(db)) = (resources.actions_file, resources.task_db) {
            let meta = std::fs::metadata(&actions_path)
                .map_err(|_| DomainError::invalid_argument("cannot open local actions file"))?;
            if !meta.is_file() || meta.len() > 1024 * 1024 {
                return Err(DomainError::invalid_argument(
                    "actions file must be a regular JSON file no larger than 1 MiB",
                ));
            }
            let defs: Vec<ActionDefinition> = serde_json::from_slice(
                &std::fs::read(&actions_path)
                    .map_err(|_| DomainError::invalid_argument("cannot read actions file"))?,
            )
            .map_err(|_| DomainError::invalid_argument("invalid local actions JSON"))?;
            if defs.is_empty() || defs.len() > 128 {
                return Err(DomainError::invalid_argument("configure 1 to 128 actions"));
            }
            let mut configured = ActionRegistry::new();
            let mut names = BTreeSet::new();
            for mut def in defs {
                if def.name.is_empty()
                    || def.name.len() > 128
                    || def.name.chars().any(char::is_control)
                    || !names.insert(def.name.clone())
                    || def.program.is_empty()
                    || def.program.contains('\0')
                    || def.required_capability != Capability::PredefinedAction
                    || !def.is_high_privilege
                    || def.allow_extra_args
                    || !(1..=3600).contains(&def.timeout_seconds)
                    || def.fixed_args.iter().any(|arg| arg.contains('\0'))
                {
                    return Err(DomainError::invalid_argument("actions must be unique, fixed-argument, high-privilege predefined actions with bounded timeout"));
                }
                let cwd = def
                    .working_dir
                    .as_ref()
                    .map(|p| {
                        if p.is_absolute() {
                            p.clone()
                        } else {
                            scope.canonical_root().join(p)
                        }
                    })
                    .unwrap_or_else(|| scope.canonical_root().to_path_buf());
                let cwd = cwd.canonicalize().map_err(|_| {
                    DomainError::invalid_argument("action working directory does not exist")
                })?;
                if !cwd.is_dir() || !cwd.starts_with(scope.canonical_root()) {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "action working directory must be inside selected project",
                    ));
                }
                def.working_dir = Some(cwd);
                configured.register(def);
            }
            let db = private_db_path(&scope, &db)?;
            let configured = Arc::new(configured);
            if activate {
                let store = Arc::new(TargetStore::open_for_execution(&db)?);
                if durable_file_transfers
                    && resources.allow_file_write
                    && private_transfer_db.as_ref().is_none_or(|p| p == &db)
                {
                    services.transfer_journal = Some(store.clone());
                }
                services.task_orchestrator = Some(Arc::new(TaskOrchestrator::new(
                    store,
                    Arc::clone(&configured),
                )));
            }
            task_store_path = Some(db);
            registry = Some(configured);
            caps.insert(Capability::PredefinedAction);
        }
        let change_parent = private_transfer_db
            .as_ref()
            .or(task_store_path.as_ref())
            .and_then(|p| p.parent())
            .map(|p| p.to_owned());
        if durable_file_transfers
            && activate
            && resources.allow_file_write
            && services.transfer_journal.is_none()
        {
            if let Some(db) = private_transfer_db.as_ref() {
                if task_store_path.as_ref() != Some(db) {
                    services.transfer_journal =
                        Some(Arc::new(TargetStore::open_for_execution(db)?));
                }
            }
        }
        if activate {
            if let Some(path) = terminal_db.as_ref() {
                services.terminal_audit = Some(if task_store_path.as_ref() == Some(path) {
                    services
                        .task_orchestrator
                        .as_ref()
                        .ok_or_else(|| {
                            DomainError::new(
                                ErrorCode::StateUnknown,
                                "terminal audit store missing",
                            )
                        })?
                        .store()
                        .clone()
                } else if private_transfer_db.as_ref() == Some(path)
                    && services.transfer_journal.is_some()
                {
                    services
                        .transfer_journal
                        .as_ref()
                        .ok_or_else(|| {
                            DomainError::new(
                                ErrorCode::StateUnknown,
                                "terminal audit store missing",
                            )
                        })?
                        .clone()
                } else {
                    Arc::new(TargetStore::open_for_execution(path)?)
                });
            }
        }
        if let (Some(mgr), Some(journal)) = (&services.transfer_manager, &services.transfer_journal)
        {
            let (removed, preserved) = crate::local_transfers::cleanup_expired(mgr, journal)?;
            if removed + preserved > 0 {
                eprintln!("过期文件断点：已清理 {removed}，保留待本机核实 {preserved}");
            }
        }
        if let (Some(journal), Some(parent)) = (&services.transfer_journal, change_parent) {
            // Non-Git shared directories retain their ordinary file capabilities.
            if let Ok(changes) = crate::change_workspace::ChangeWorkspaceManager::new(
                scope.canonical_root(),
                &parent,
                journal.clone(),
                registry.clone(),
            ) {
                services.change_workspaces = Some(Arc::new(changes));
            }
        }
        services.file_scope = Some(scope);
    }
    Ok((services, registry, caps))
}

pub(crate) fn private_db_path(
    scope: &FileScope,
    path: &std::path::Path,
) -> Result<PathBuf, DomainError> {
    let db = std::path::absolute(path)
        .map_err(|_| DomainError::invalid_argument("cannot resolve private database path"))?;
    let parent = db
        .parent()
        .ok_or_else(|| DomainError::invalid_argument("private database parent missing"))?
        .canonicalize()
        .map_err(|_| DomainError::invalid_argument("private database parent must exist"))?;
    let name = db
        .file_name()
        .ok_or_else(|| DomainError::invalid_argument("private database filename missing"))?;
    let resolved = parent.join(name);
    if parent.starts_with(scope.canonical_root())
        || resolved.exists()
            && resolved
                .canonicalize()
                .map_err(|_| DomainError::invalid_argument("cannot resolve private database"))?
                .starts_with(scope.canonical_root())
    {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "private database must be outside the authorized project root",
        ));
    }
    Ok(resolved)
}
