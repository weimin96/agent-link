//! Private, locked local installation state and durable publication primitives.
use super::catalog::{PluginId, Release, Source};
use super::{error, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Installed {
    pub(super) current_version: Option<String>,
    pub(super) previous_version: Option<String>,
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) last_source: Option<Source>,
    #[serde(default)]
    pub(super) last_received: Option<u64>,
    #[serde(default)]
    pub(super) cleanup_pending: bool,
    #[serde(default)]
    pub(super) preflight_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) preflight_scratch: Option<uuid::Uuid>,
}
// Reject unexpected root objects and writable-by-other-user directories.
#[cfg(unix)]
pub(super) fn effective_uid() -> Result<u32> {
    use std::os::unix::fs::MetadataExt;
    static UID: std::sync::OnceLock<Result<u32>> = std::sync::OnceLock::new();
    UID.get_or_init(|| {
        let probe = tempfile::tempdir().map_err(error)?;
        Ok(fs::metadata(probe.path()).map_err(error)?.uid())
    })
    .clone()
}
#[cfg(unix)]
pub(super) fn private_dir(path: &Path, create: bool) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if create && !path.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(error(e)),
        }
    }
    let meta = fs::symlink_metadata(path).map_err(error)?;
    if !meta.is_dir() || meta.file_type().is_symlink() || meta.mode() & 0o077 != 0 {
        return Err("插件目录不是私有目录，或存在链接".into());
    }
    if meta.uid() != effective_uid()? {
        return Err("插件目录不属于当前用户".into());
    }
    Ok(())
}
#[cfg(windows)]
pub(super) fn private_dir(path: &Path, create: bool) -> Result<()> {
    if create {
        agentlink_storage::ensure_private_directory(path).map_err(error)?;
    }
    agentlink_storage::verify_private_directory(path).map_err(error)
}
#[cfg(not(any(unix, windows)))]
pub(super) fn private_dir(_path: &Path, _create: bool) -> Result<()> {
    Err("当前平台私有目录尚未验收".into())
}
// Never rely on the launching shell's umask or repair an existing directory.
// On Windows, inherit the verified plugin parent's private ACL and recheck it.
pub(super) fn private_workspace(parent: &Path, prefix: &str) -> Result<tempfile::TempDir> {
    private_dir(parent, false)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir_in(parent).map_err(error)?;
    private_dir(dir.path(), false)?;
    Ok(dir)
}

pub(super) fn require_parent(root: &Path) -> Result<()> {
    let parent = root.parent().ok_or("无效的插件目录")?;
    let meta = fs::symlink_metadata(parent).map_err(error)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("应用数据目录不是普通目录".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o022 != 0 || meta.uid() != effective_uid()? {
            return Err("应用数据目录权限不安全".into());
        }
    }
    #[cfg(windows)]
    agentlink_storage::verify_private_directory(parent).map_err(error)?;
    Ok(())
}

pub(super) fn open_regular_file(path: &Path) -> Result<File> {
    let meta = fs::symlink_metadata(path).map_err(error)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err("插件文件不是普通文件".into());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000).share_mode(3); // OPEN_REPARSE_POINT, no share-delete
    }
    let file = opts.open(path).map_err(error)?;
    #[cfg(windows)]
    agentlink_storage::verify_private_file(&file).map_err(error)?;
    Ok(file)
}

pub(super) fn sync_directory(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir).and_then(|f| f.sync_all()).map_err(error)?;
    // Windows std::fs does not provide a directory flush. File data is
    // flushed before the atomic same-volume publication, and the private
    // directory is verified again; any missing file is rejected on reopen.
    #[cfg(windows)]
    agentlink_storage::verify_private_directory(dir).map_err(error)?;
    Ok(())
}
pub(super) fn read_state(dir: &Path, id: PluginId) -> Result<Installed> {
    // Status listing does not create a directory or make network requests.
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Installed::default()),
        Err(e) => return Err(error(e)),
        Ok(_) => {}
    }
    let parent = dir.parent().ok_or("无效插件目录")?;
    require_parent(parent)?;
    private_dir(parent, false)?;
    private_dir(dir, false)?;
    let file = dir.join("state.json");
    let meta = match fs::symlink_metadata(&file) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Installed::default()),
        Err(e) => return Err(error(e)),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 4096 {
        return Err("插件状态文件不安全".into());
    }
    let mut data = Vec::new();
    open_regular_file(&file)?
        .take(4097)
        .read_to_end(&mut data)
        .map_err(error)?;
    if data.len() > 4096 {
        return Err("插件状态文件过大".into());
    }
    let state: Installed = serde_json::from_slice(&data).map_err(error)?;
    // Never resolve path components from unauthenticated disk metadata.
    if state
        .current_version
        .as_deref()
        .is_some_and(|v| id.release(v).is_err())
        || state
            .previous_version
            .as_deref()
            .is_some_and(|v| id.release(v).is_err())
        || (state.enabled && (state.current_version.is_none() || state.cleanup_pending))
        || (!state.preflight_pending && state.preflight_scratch.is_some())
        || (state.previous_version.is_some() && state.previous_version == state.current_version)
    {
        return Err("插件版本未在当前受信记录中".into());
    }
    Ok(state)
}
pub(super) fn save_state(dir: &Path, state: &Installed) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(error)?;
    #[cfg(windows)]
    agentlink_storage::verify_private_file(tmp.as_file()).map_err(error)?;
    serde_json::to_writer(tmp.as_file_mut(), state).map_err(error)?;
    tmp.as_file().sync_all().map_err(error)?;
    tmp.persist(dir.join("state.json")).map_err(error)?;
    sync_directory(dir)?;
    Ok(())
}
pub(super) fn version_path(dir: &Path, release: Release) -> PathBuf {
    dir.join("versions")
        .join(release.version)
        .join(release.platform)
}
pub(super) fn checked_entry(dir: &Path, release: Release) -> Result<PathBuf> {
    let versions = dir.join("versions");
    private_dir(&versions, false)?;
    private_dir(&versions.join(release.version), false)?;
    let target = version_path(dir, release);
    private_dir(&target, false)?;
    Ok(target.join(release.entry))
}
pub(super) fn ensure_layout(dir: &Path) -> Result<()> {
    let root = dir.parent().ok_or("无效插件目录")?;
    #[cfg(windows)]
    {
        let parent = root.parent().ok_or("无效的插件目录")?;
        private_dir(parent, true)?;
    }
    require_parent(root)?;
    private_dir(root, true)?;
    private_dir(dir, true)
}
pub(super) fn lock_dir(dir: &Path) -> Result<File> {
    let lock = dir.join("operation.lock");
    if fs::symlink_metadata(&lock).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return Err("插件锁文件不安全".into());
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000).share_mode(3);
    }
    let file = options.open(lock).map_err(error)?;
    #[cfg(windows)]
    agentlink_storage::verify_private_file(&file).map_err(error)?;
    file.try_lock()
        .map_err(|_| "另一桌面实例正在管理插件".to_owned())?;
    Ok(file)
}
