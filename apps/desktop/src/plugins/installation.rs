//! Lock-bound lifecycle transactions for install, update, rollback, removal and local recovery.
use super::artifacts::unpack_release;
use super::catalog::{PluginId, Source};
use super::download::{cancelled, fetch, source_plan};
use super::runtime_checks::{managed_browser_available, probe_version};
use super::state::{
    checked_entry, ensure_layout, lock_dir, private_dir, private_workspace, read_state, save_state,
    sync_directory, version_path, Installed,
};
use super::{cua_recovery, error, Operation, PluginRow, Result};
use crate::ipc::DesktopAppCore;
use std::{fs, path::Path};
use tokio::sync::watch;

pub(super) async fn install(
    core: &DesktopAppCore,
    dir: &Path,
    id: PluginId,
    source: Source,
    rx: &mut watch::Receiver<bool>,
    prior: &Installed,
) -> Result<()> {
    let release = id.latest();
    let staging = private_workspace(dir, "staging-")?;
    let package = staging.path().join("download");
    let (first, fallback) = source_plan(source, release);
    let selected = match fetch(core, release, first, &package, rx).await {
        Ok(()) => first,
        Err(e) if e.fallback && fallback.is_some() => {
            let next = fallback.ok_or("无可用备用源")?;
            fetch(core, release, next, &package, rx)
                .await
                .map_err(|e| e.reason)?;
            next
        }
        Err(e) => return Err(e.reason),
    };
    StagedDownload { staging, selected }
        .verify_and_commit(core, dir, id, rx, prior)
        .await
}

// The staged bytes have no authority until validation and the native probe
// succeed. Owning the TempDir also cleans up every pre-publication error.
struct StagedDownload {
    staging: tempfile::TempDir,
    selected: Source,
}

impl StagedDownload {
    async fn verify_and_commit(
        self,
        core: &DesktopAppCore,
        dir: &Path,
        id: PluginId,
        rx: &watch::Receiver<bool>,
        prior: &Installed,
    ) -> Result<()> {
        let Self { staging, selected } = self;
        let release = id.latest();
        let package = staging.path().join("download");
        core.plugins.progress(
            "verifying",
            Some(selected),
            fs::metadata(&package).map_err(error)?.len(),
            None,
        )?;
        cancelled(rx)?;
        let content = staging.path().join("content");
        private_dir(&content, true)?;
        let entry = content.join(release.entry);
        let received = fs::metadata(&package).map_err(error)?.len();
        let content_copy = content.clone();
        tokio::task::spawn_blocking(move || {
            unpack_release(&package, &content_copy, id, release, selected)
        })
        .await
        .map_err(error)??;
        cancelled(rx)?;
        core.update_network_allowed().map_err(error)?;
        let isolated = private_workspace(staging.path(), "probe-")?;
        probe_version(&entry, isolated.path(), id, release).await?;
        cancelled(rx)?;
        core.update_network_allowed().map_err(error)?;
        let versions = dir.join("versions");
        private_dir(&versions, true)?;
        let version = versions.join(release.version);
        private_dir(&version, true)?;
        let dest = version_path(dir, release);
        if dest.exists() {
            private_dir(&dest, false)?;
            probe_version(&dest.join(release.entry), isolated.path(), id, release).await?;
        } else {
            fs::rename(&content, &dest).map_err(error)?;
            sync_directory(&version)?;
        }
        save_state(
            dir,
            &Installed {
                current_version: Some(release.version.to_owned()),
                previous_version: prior.current_version.clone(),
                enabled: false,
                last_source: Some(selected),
                last_received: Some(received),
                cleanup_pending: false,
                preflight_pending: false,
                preflight_scratch: None,
            },
        )
    }
}

pub(super) async fn apply(
    core: &DesktopAppCore,
    id: PluginId,
    operation: Operation,
    source: Option<Source>,
) -> Result<PluginRow> {
    if !id.admitted() {
        return Err("当前插件或平台尚未通过验收".into());
    }
    let (guard, mut rx) = core.plugins.admit(id)?;
    if id == PluginId::CuaDriver
        && matches!(
            operation,
            Operation::Disable | Operation::Update | Operation::Rollback | Operation::Uninstall
        )
    {
        core.plugins.computer_windows.clear();
    }
    let dir = core.plugins.root()?.join(id.key());
    ensure_layout(&dir)?;
    let _file_lock = lock_dir(&dir)?;
    let mut state = read_state(&dir, id)?;
    if matches!(operation, Operation::Recover) && id == PluginId::CuaDriver {
        cua_recovery::recover(&dir, &mut state).await?;
        core.plugins.computer_windows.clear();
        drop(guard);
        return core.plugins.row(id);
    }
    if state.preflight_pending {
        return Err("上次驱动检查未完成。请在本机插件中心核实并恢复。".into());
    }
    // The process-exclusive lock above proves no install owns these managed
    // staging directories. Reap only our private named directories.
    for entry in fs::read_dir(&dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("staging-"))
        {
            private_dir(&entry.path(), false)?;
            fs::remove_dir_all(entry.path()).map_err(error)?;
        }
    }
    if state.cleanup_pending && !matches!(operation, Operation::Uninstall) {
        return Err("上次卸载未完成，请重试卸载".into());
    }
    match operation {
        Operation::Install if state.current_version.is_none() => {
            install(
                core,
                &dir,
                id,
                source.unwrap_or(Source::Auto),
                &mut rx,
                &state,
            )
            .await?
        }
        Operation::Install => return Err("插件已安装".into()),
        Operation::Recover => return Err("此插件不支持驱动检查恢复".into()),
        Operation::Enable if id == PluginId::CuaDriver => {
            return Err("Cua Driver 不启用全局控制，请先由本机选择并核验本次窗口范围".into())
        }
        Operation::Enable if state.current_version.is_some() && !state.enabled => {
            let release = id.release(state.current_version.as_deref().ok_or("插件未安装")?)?;
            let entry = checked_entry(&dir, release)?;
            let isolated = private_workspace(&dir, "probe-")?;
            probe_version(&entry, isolated.path(), id, release).await?;
            cancelled(&rx)?;
            // Do not silently download Chromium. Find a preinstalled managed-compatible browser.
            if !managed_browser_available() {
                return Err("缺少兼容的 Chrome、Edge 或 Chromium 浏览器；请由本机用户安装".into());
            }
            state.enabled = true;
            save_state(&dir, &state)?;
            if core.plugins.enabled_browser()?.is_none() {
                return Err("无法确认浏览器插件已启用".into());
            }
        }
        Operation::Enable => return Err("插件尚未安装或已经启用".into()),
        Operation::Disable => {
            if id == PluginId::AgentBrowser {
                core.plugins
                    .browser_epoch
                    .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
                // Disabling invalidates both the live driver and the transient
                // owner-selected origin. Re-enable requires fresh local scope.
                core.plugins.browser_page.send_replace(None);
            }
            state.enabled = false;
            save_state(&dir, &state)?;
        }
        Operation::Update => {
            if state.enabled {
                return Err("请先停用插件".into());
            }
            let installed = state.current_version.as_deref().ok_or("插件未安装")?;
            if installed == id.latest().version {
                return Err("当前没有其他已验证版本".into());
            }
            install(
                core,
                &dir,
                id,
                source.unwrap_or(Source::Auto),
                &mut rx,
                &state,
            )
            .await?;
        }
        Operation::Rollback => {
            if state.enabled {
                return Err("请先停用插件".into());
            }
            let release = id.release(
                state
                    .previous_version
                    .as_deref()
                    .ok_or("没有已验证的回退版本")?,
            )?;
            let entry = checked_entry(&dir, release)?;
            let isolated = private_workspace(&dir, "probe-")?;
            probe_version(&entry, isolated.path(), id, release).await?;
            cancelled(&rx)?;
            std::mem::swap(&mut state.current_version, &mut state.previous_version);
            save_state(&dir, &state)?;
        }
        Operation::Uninstall => {
            if state.enabled {
                return Err("请先停用插件".into());
            }
            // Only managed executable versions are removed, never the user's
            // browser, downloads, global tools or configuration.
            let versions = dir.join("versions");
            if versions.exists() {
                private_dir(&versions, false)?;
            }
            state.cleanup_pending = true;
            save_state(&dir, &state)?;
            if versions.exists() {
                fs::remove_dir_all(&versions).map_err(error)?;
            }
            save_state(&dir, &Installed::default())?;
        }
    }
    drop(guard);
    core.plugins.row(id)
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod transaction_tests {
    use super::*;

    fn fixture(root: &Path) -> Result<DesktopAppCore> {
        DesktopAppCore::with_store_and_dir(
            crate::ipc::SameUserIpcGuard::with_owner("plugin-transaction-test"),
            root.join("desktop"),
            &devbridge_identity::MemoryCredentialStore::new(),
        )
        .map_err(error)
    }

    #[tokio::test]
    async fn invalid_staged_bytes_never_replace_prior_state_or_version() -> Result<()> {
        let temp = tempfile::tempdir().map_err(error)?;
        let core = fixture(temp.path())?;
        let id = PluginId::CuaDriver;
        let dir = core.plugins.root()?.join(id.key());
        ensure_layout(&dir)?;
        let (_guard, rx) = core.plugins.admit(id)?;
        let _lock = lock_dir(&dir)?;
        let prior = Installed {
            current_version: Some(id.latest().version.into()),
            ..Installed::default()
        };
        save_state(&dir, &prior)?;
        let before = fs::read(dir.join("state.json")).map_err(error)?;
        let staging = private_workspace(&dir, "staging-")?;
        let scratch = staging.path().to_owned();
        fs::write(scratch.join("download"), b"not an official release").map_err(error)?;
        let err = StagedDownload {
            staging,
            selected: Source::Mirror,
        }
        .verify_and_commit(&core, &dir, id, &rx, &prior)
        .await;
        assert_eq!(
            err.as_ref().map_err(String::as_str),
            Err("插件 SHA-256 校验失败")
        );
        assert_eq!(fs::read(dir.join("state.json")).map_err(error)?, before);
        assert!(!dir.join("versions").exists());
        assert!(!scratch.exists());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "offline native Mac install transaction: explicitly supply cached official CUA archive"]
    async fn native_staged_archive_is_published_disabled_after_verification() -> Result<()> {
        let official =
            std::env::var_os("DEVBRIDGE_TEST_CUA_ARCHIVE").ok_or("missing native fixture")?;
        let temp = tempfile::tempdir().map_err(error)?;
        let core = fixture(temp.path())?;
        let id = PluginId::CuaDriver;
        let dir = core.plugins.root()?.join(id.key());
        ensure_layout(&dir)?;
        let (_guard, rx) = core.plugins.admit(id)?;
        let _lock = lock_dir(&dir)?;
        let prior = read_state(&dir, id)?;
        assert!(prior.current_version.is_none());
        let staging = private_workspace(&dir, "staging-")?;
        let bytes = fs::copy(official, staging.path().join("download")).map_err(error)?;
        StagedDownload {
            staging,
            selected: Source::Mirror,
        }
        .verify_and_commit(&core, &dir, id, &rx, &prior)
        .await?;
        let installed = read_state(&dir, id)?;
        assert_eq!(
            installed.current_version.as_deref(),
            Some(id.latest().version)
        );
        assert_eq!(installed.last_received, Some(bytes));
        assert!(matches!(installed.last_source, Some(Source::Mirror)));
        assert!(!installed.enabled && !installed.preflight_pending);
        assert!(checked_entry(&dir, id.latest())?.is_file());
        Ok(())
    }
}
