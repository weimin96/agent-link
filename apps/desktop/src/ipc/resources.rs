//! Owner-local sharing paths. The default folder is deliberately separate from
//! device credentials, plugin binaries, configuration, and private receipts.
use super::*;

pub(super) struct SharingPaths {
    workspace: Option<PathBuf>,
    reserved: Vec<PathBuf>,
}

fn safe_dir(path: &Path) -> Result<(), DomainError> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| DomainError::invalid_argument("本机共享目录不可用"))?;
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse = false;
    if !meta.is_dir() || meta.file_type().is_symlink() || reparse {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "本机共享目录不能指向符号链接或重解析点",
        ));
    }
    Ok(())
}
fn normalized(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}
impl SharingPaths {
    pub(super) fn production(
        data: &Path,
        paths: &agentlink_identity::local_paths::LocalPaths,
    ) -> Self {
        let mut reserved = paths.protected.clone();
        reserved.push(normalized(data));
        Self {
            workspace: Some(paths.workspace.clone()),
            reserved,
        }
    }
    /// Injected development/test directory owns only its own dedicated share
    /// sibling subtree. Never reach out to a real user home from fixtures.
    pub(super) fn isolated(data: &Path) -> Self {
        let data = normalized(data);
        Self {
            workspace: Some(data.join("workspace")),
            reserved: vec![data],
        }
    }
    fn prepare_workspace(&self) -> Result<PathBuf, DomainError> {
        let workspace = self.workspace.as_ref().ok_or_else(|| {
            DomainError::invalid_argument("未找到本机用户目录，请手动选择共享文件夹")
        })?;
        let parent = workspace
            .parent()
            .ok_or_else(|| DomainError::invalid_argument("默认共享目录无有效父目录"))?;
        match std::fs::symlink_metadata(parent) {
            Ok(_) => safe_dir(parent)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                agentlink_storage::ensure_private_directory(parent)?;
            }
            Err(_) => {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "无法核实默认共享目录父目录",
                ))
            }
        }
        let expected = parent
            .canonicalize()
            .map_err(|_| DomainError::invalid_argument("无法解析默认共享目录"))?
            .join("workspace");
        if &expected != workspace {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "默认共享目录父目录已改变",
            ));
        }
        let actual = agentlink_storage::ensure_private_directory(workspace)?;
        safe_dir(workspace)?;
        if actual != expected
            || workspace
                .canonicalize()
                .map_err(|_| DomainError::invalid_argument("无法解析默认共享目录"))?
                != expected
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "默认共享目录路径已改变",
            ));
        }
        Ok(actual)
    }
    fn resolve(&self, input: Option<&Path>) -> Result<PathBuf, DomainError> {
        let root = match input {
            None => self.prepare_workspace()?,
            Some(path) if self.workspace.as_deref() == Some(path) => self.prepare_workspace()?,
            Some(path) => {
                if !path.is_absolute() {
                    return Err(DomainError::invalid_argument(
                        "请选择本机共享文件夹的绝对路径",
                    ));
                }
                let root = path
                    .canonicalize()
                    .map_err(|_| DomainError::invalid_argument("project folder does not exist"))?;
                if self
                    .workspace
                    .as_ref()
                    .is_some_and(|ws| path.starts_with(ws) && !root.starts_with(ws))
                {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "共享目录不能通过链接离开默认工作目录",
                    ));
                }
                root
            }
        };
        let mut allowed_parent = None;
        if self
            .workspace
            .as_ref()
            .is_some_and(|ws| root.starts_with(ws))
        {
            let workspace = self.prepare_workspace()?;
            if !root.starts_with(&workspace) {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "默认共享目录不可用",
                ));
            }
            allowed_parent = workspace.parent().map(Path::to_path_buf);
        }
        for path in &self.reserved {
            let protected = normalized(path);
            if allowed_parent.as_ref() == Some(&protected) {
                continue;
            }
            if protected.starts_with(&root)
                || root.starts_with(&protected)
                || input.is_some_and(|p| p.starts_with(path))
            {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "project must not include desktop private data",
                ));
            }
        }
        Ok(root)
    }
}

fn journal_exists(path: &Path) -> Result<bool, DomainError> {
    let mut found = false;
    for suffix in ["", ".execution.lock", "-wal", "-shm", "-journal"] {
        let mut file = path.as_os_str().to_os_string();
        file.push(suffix);
        match std::fs::symlink_metadata(PathBuf::from(file)) {
            Ok(_) => found = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    "cannot determine existing desktop audit data; refusing to reset or move it",
                ))
            }
        }
    }
    Ok(found)
}
fn retained_journal(
    path: Option<&PathBuf>,
    data: &Path,
    names: &[&str],
) -> Result<Option<PathBuf>, DomainError> {
    let Some(path) = path else { return Ok(None) };
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Ok(None);
    };
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    let parent = normalized(parent);
    if !names.contains(&name) || (parent != data && parent != data.join("owner-audit")) {
        return Ok(None);
    }
    let path = parent.join(name);
    if !journal_exists(&path)? {
        return Ok(None);
    };
    if parent != data {
        agentlink_storage::verify_private_directory(&parent)?;
    }
    #[cfg(windows)]
    agentlink_storage::verify_private_directory(&parent)?;
    Ok(Some(path))
}

impl DesktopAppCore {
    pub(super) fn validate_resources(
        &self,
        mut resources: LocalHostResources,
    ) -> Result<LocalHostResources, DomainError> {
        let root = self
            .sharing_paths
            .resolve(resources.project_root.as_deref())?;
        let data = self
            .data_dir
            .canonicalize()
            .map_err(|_| DomainError::invalid_argument("desktop data directory unavailable"))?;
        let mut legacy = false;
        for name in ["tasks.sqlite", "transfers.sqlite", "terminals.sqlite"] {
            legacy |= journal_exists(&data.join(name))?;
        }
        let audit_dir = if legacy {
            #[cfg(windows)]
            agentlink_storage::verify_private_directory(&data).map_err(|_|DomainError::new(ErrorCode::PermissionDenied,"existing desktop audit directory is not owner-private; preserve the database and correct its ACL locally"))?;
            data.clone()
        } else {
            agentlink_storage::ensure_private_directory(&data.join("owner-audit"))?
        };

        // Old configured actions shared tasks.sqlite with transfer/terminal
        // receipts. Preserve an existing trusted journal and all of its sidecars.
        let previous_transfer = retained_journal(
            resources.transfer_db.as_ref(),
            &data,
            &["tasks.sqlite", "transfers.sqlite"],
        )?;
        let previous_transfer = match previous_transfer {
            Some(path) => Some(path),
            None => retained_journal(resources.task_db.as_ref(), &data, &["tasks.sqlite"])?,
        };
        let previous_terminal = retained_journal(
            resources.terminal_db.as_ref(),
            &data,
            &["tasks.sqlite", "transfers.sqlite", "terminals.sqlite"],
        )?;
        let previous_terminal = match previous_terminal {
            Some(path) => Some(path),
            None => retained_journal(resources.task_db.as_ref(), &data, &["tasks.sqlite"])?
                .or(previous_transfer.clone()),
        };
        resources.allow_file_write = true;
        resources.allow_full_terminal = true;
        resources.project_root = Some(root.clone());
        // Only isolated debug integration tests can inject a fixed synthetic
        // action registry, to exercise the controller against a CLI-like host.
        // No Tauri command, launch option or production configuration enables this.
        #[cfg(debug_assertions)]
        if self.fixture_actions.load(Ordering::Acquire) {
            if let Some(actions) = &resources.actions_file {
                let actions = actions
                    .canonicalize()
                    .map_err(|_| DomainError::invalid_argument("actions file does not exist"))?;
                if actions.starts_with(&root) {
                    return Err(DomainError::new(
                        ErrorCode::PermissionDenied,
                        "local action manifest must be outside shared project",
                    ));
                }
                resources.actions_file = Some(actions);
                resources.task_db = Some(audit_dir.join("tasks.sqlite"));
                resources.transfer_db = resources.task_db.clone();
                resources.terminal_db = resources.task_db.clone();
                return Ok(resources);
            }
        }
        resources.actions_file = None;
        resources.task_db = None;
        resources.transfer_db =
            Some(previous_transfer.unwrap_or_else(|| audit_dir.join("transfers.sqlite")));
        resources.terminal_db =
            Some(previous_terminal.unwrap_or_else(|| audit_dir.join("terminals.sqlite")));
        Ok(resources)
    }
    /// Create the new default or normalize previously saved local settings at
    /// startup. An unavailable folder is recoverable in Settings, but never
    /// falls back to a wider folder or a stale grant.
    pub(super) fn initialize_sharing(&self) -> Result<(), DomainError> {
        let mut cfg = self
            .config
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "config lock poisoned"))?;
        let mut next = cfg.clone();
        match self.validate_resources(cfg.resources.clone()) {
            Ok(resources) => next.resources = resources,
            Err(error) => {
                // Preserve legacy receipt pointers even if the configured root
                // needs owner repair before those journals can be accessed.
                if next.resources.transfer_db.is_none() {
                    next.resources.transfer_db = next.resources.task_db.clone();
                }
                if next.resources.terminal_db.is_none() {
                    next.resources.terminal_db = next
                        .resources
                        .task_db
                        .clone()
                        .or(next.resources.transfer_db.clone());
                }
                next.resources.actions_file = None;
                next.resources.task_db = None;
                next.resources.allow_file_write = false;
                next.resources.allow_full_terminal = false;
                if let Ok(mut slot) = self.connection_error.lock() {
                    *slot = Some(error.to_string());
                }
            }
        }
        if next != *cfg {
            // Never automatically overwrite a previously unreadable or corrupt
            // configuration. Its original content remains available for recovery.
            let can_persist = match std::fs::read_to_string(self.data_dir.join(CONFIG_FILE_NAME)) {
                Ok(raw) => serde_json::from_str::<DesktopConfig>(&raw).is_ok(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Err(_) => false,
            };
            if can_persist {
                save_config_atomic(&self.data_dir, &next)?;
            }
            *cfg = next;
        }
        Ok(())
    }

    pub(super) fn local_receipt_paths(
        &self,
        caller: &str,
    ) -> Result<Option<(PathBuf, PathBuf)>, DomainError> {
        self.guard.verify_caller(caller)?;
        if self
            .host_revoke_tx
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "connection lock poisoned"))?
            .is_some()
            || self
                .active_session
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "session lock poisoned"))?
                .is_some()
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "stop active collaboration before managing retained files",
            ));
        }
        let res = self.validate_resources(self.current_config()?.resources)?;
        Ok(res.project_root.zip(res.transfer_db))
    }
    pub fn configure_resources(
        &self,
        caller: &str,
        resources: LocalHostResources,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        let busy = self
            .host_revoke_tx
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "connection lock poisoned"))?;
        if busy.is_some()
            || self
                .active_session
                .lock()
                .map_err(|_| DomainError::new(ErrorCode::InternalError, "session lock poisoned"))?
                .is_some()
        {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "stop connection before changing resources",
            ));
        }
        let mut cfg = self
            .config
            .lock()
            .map_err(|_| DomainError::new(ErrorCode::InternalError, "config lock poisoned"))?;
        let mut requested = cfg.resources.clone();
        requested.project_root = resources.project_root.clone();
        #[cfg(debug_assertions)]
        if self.fixture_actions.load(Ordering::Acquire) {
            requested.actions_file = resources.actions_file.clone();
        }
        // Owner may choose only the folder. Neither a caller-supplied audit path
        // nor a legacy manifest can configure a desktop execution registry.
        let resources = self.validate_resources(requested)?;
        agentlink_application::validate_local_host_resources(resources.clone())?;
        let mut next = cfg.clone();
        next.resources = resources;
        if next != *cfg {
            save_config_atomic(&self.data_dir, &next)?;
            *cfg = next;
        }
        if let Ok(mut error) = self.connection_error.lock() {
            *error = None;
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn configure_predefined_actions_fixture(
        &self,
        caller: &str,
        resources: LocalHostResources,
    ) -> Result<(), DomainError> {
        self.guard.verify_caller(caller)?;
        // Isolated constructor only; an installed/dev GUI cannot enable the test path.
        if self.shared_daemon_spawn_allowed {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "test action fixture unavailable in desktop entrypoint",
            ));
        }
        self.fixture_actions.store(true, Ordering::Release);
        self.configure_resources(caller, resources)
    }
}
