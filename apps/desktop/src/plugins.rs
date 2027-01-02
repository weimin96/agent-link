//! Target-local owner managed, fixed-release optional plugins.
//! No remote command, arbitrary URL, global installer or PATH lookup.
//!
//! This facade exposes local IPC and inventory. `catalog` pins eligible releases;
//! `download` supplies untrusted bytes, `artifacts` verifies them, and only
//! `installation` may publish a version after `runtime_checks` completes.
//! Interrupted driver work stays blocked until `cua_recovery` can prove cleanup.
mod artifacts;
pub(crate) mod browser_selection;
mod catalog;
pub(crate) mod cua_preflight;
mod cua_recovery;
mod download;
mod installation;
mod runtime_checks;
mod state;
#[cfg(test)]
mod tests;
mod windows_browser_package;
mod windows_cua;

use crate::ipc::DesktopAppCore;
use agentlink_transport::NetworkPolicy;
use artifacts::verify_platform;
#[cfg(target_os = "macos")]
use catalog::CUA_ENTRY;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use catalog::CUA_RELEASES;
pub(crate) use catalog::{PluginId, Source};
use catalog::{Release, MAX_BYTES};
use installation::apply;
use runtime_checks::{managed_browser_available, probe_version};
use serde::{Deserialize, Serialize};
use state::{checked_entry, lock_dir, open_regular_file, private_dir, read_state, Installed};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::State;
use tokio::sync::watch;

type Result<T> = std::result::Result<T, String>;
fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Operation {
    Install,
    Enable,
    Disable,
    Update,
    Rollback,
    Uninstall,
    Recover,
}
#[derive(Clone, Serialize)]
pub(crate) struct Progress {
    phase: &'static str,
    source: Option<Source>,
    received: u64,
    total: Option<u64>,
}
#[derive(Serialize)]
struct Sources {
    github: bool,
    mirror: bool,
}
#[derive(Serialize)]
struct RemoteAccess {
    /// A compiled-in provider does not depend on an external plugin install.
    builtin: bool,
    status: &'static str,
    reason: &'static str,
    operations: Vec<&'static str>,
}
#[derive(Serialize)]
struct ComputerScope {
    selection_supported: bool,
    scope_label: Option<String>,
    reason: &'static str,
}
#[derive(Serialize)]
struct BrowserScope {
    selection_supported: bool,
    selected: bool,
}
#[derive(Serialize)]
pub(crate) struct PluginRow {
    id: PluginId,
    name: &'static str,
    capabilities: Vec<&'static str>,
    license: &'static str,
    current_version: Option<String>,
    available_version: Option<&'static str>,
    enabled: bool,
    sources: Sources,
    unavailable_reason: Option<&'static str>,
    previous_version: Option<String>,
    enable_unavailable_reason: Option<&'static str>,
    unsigned_package_confirmation: bool,
    health_error: Option<&'static str>,
    remote_access: RemoteAccess,
    computer_scope: Option<ComputerScope>,
    browser_scope: Option<BrowserScope>,
    last_source: Option<Source>,
    last_received: Option<u64>,
    cleanup_pending: bool,
    management_blocked: bool,
    progress: Option<Progress>,
}
struct Active {
    id: PluginId,
    cancel: watch::Sender<bool>,
    progress: Progress,
}
#[derive(Clone)]
pub(crate) struct PluginManager {
    pub(crate) computer_windows: Arc<cua_preflight::computer::ComputerWindows>,
    root: Option<PathBuf>,
    active: Arc<Mutex<Option<Active>>>,
    browser_epoch: watch::Sender<u64>,
    pub(crate) browser_page: watch::Sender<Option<agentlink_protocol::BrowserNavigationRequest>>,
}
struct Admission<'a> {
    manager: &'a PluginManager,
}
impl Drop for Admission<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.manager.active.lock() {
            *active = None;
        }
    }
}

impl PluginManager {
    pub(crate) fn new(root: Option<PathBuf>) -> Self {
        Self {
            computer_windows: Default::default(),
            root,
            active: Arc::new(Mutex::new(None)),
            browser_epoch: watch::channel(0).0,
            browser_page: watch::channel(None).0,
        }
    }
    pub(crate) fn computer_scope_supported(&self) -> bool {
        cfg!(all(target_os = "windows", target_arch = "x86_64"))
            || (cfg!(all(target_os = "macos", target_arch = "aarch64"))
                && PluginId::CuaDriver.admitted())
    }
    fn admit(&self, id: PluginId) -> Result<(Admission<'_>, watch::Receiver<bool>)> {
        let mut active = self.active.lock().map_err(error)?;
        if active.is_some() {
            return Err("插件中心正在执行另一项操作".into());
        }
        let (cancel, rx) = watch::channel(false);
        *active = Some(Active {
            id,
            cancel,
            progress: Progress {
                phase: "preparing",
                source: None,
                received: 0,
                total: None,
            },
        });
        Ok((Admission { manager: self }, rx))
    }
    fn progress(
        &self,
        phase: &'static str,
        source: Option<Source>,
        received: u64,
        total: Option<u64>,
    ) -> Result<()> {
        let mut active = self.active.lock().map_err(error)?;
        if let Some(a) = active.as_mut() {
            a.progress = Progress {
                phase,
                source,
                received,
                total,
            };
        }
        Ok(())
    }
    fn root(&self) -> Result<&Path> {
        self.root
            .as_deref()
            .ok_or_else(|| "无法确定当前用户的私有插件目录".into())
    }
    fn row(&self, id: PluginId) -> Result<PluginRow> {
        let admitted = id.admitted() && self.root.is_some();
        let state = if admitted {
            read_state(&self.root()?.join(id.key()), id)?
        } else {
            Installed::default()
        };
        let builtin_browser =
            id == PluginId::AgentBrowser && cfg!(any(target_os = "macos", target_os = "windows"));
        let builtin_computer =
            id == PluginId::CuaDriver && cfg!(all(target_os = "windows", target_arch = "x86_64"));
        let unavailable_reason = if admitted {
            None
        } else if builtin_browser {
            Some("可选浏览器扩展尚未通过本平台安装验收；基础网页读取无需安装")
        } else if builtin_computer {
            None
        } else {
            Some("当前系统或架构尚未通过私有安装验收")
        };
        let health_error = if state.cleanup_pending {
            None
        } else if let Some(version) = state.current_version.as_deref() {
            let valid = id.release(version).and_then(|release| {
                let entry = checked_entry(&self.root()?.join(id.key()), release)?;
                let meta = open_regular_file(&entry)?.metadata().map_err(error)?;
                if meta.is_file()
                    && !meta.file_type().is_symlink()
                    && meta.len() > 0
                    && meta.len() <= MAX_BYTES
                    && (!id.unsigned_windows_browser()
                        || meta.len() == windows_browser_package::SIZE)
                {
                    Ok(())
                } else {
                    Err("invalid managed entry".into())
                }
            });
            valid
                .err()
                .map(|_| "受管插件入口缺失或目录不安全，请停用后重新安装")
        } else {
            None
        };
        let progress = self
            .active
            .lock()
            .map_err(error)?
            .as_ref()
            .filter(|a| a.id == id)
            .map(|a| a.progress.clone());
        let scope_label = if id == PluginId::CuaDriver {
            self.computer_windows.scope_label()
        } else {
            None
        };
        let picker_supported = id == PluginId::CuaDriver
            && self.computer_scope_supported()
            && (builtin_computer || state.current_version.is_some());
        let cleanup_blocked = state.cleanup_pending || state.preflight_pending;
        let plugin_blocked = !admitted || cleanup_blocked || health_error.is_some();
        let browser_plugin_ready = id == PluginId::AgentBrowser
            && state.enabled
            && !plugin_blocked
            && state.current_version.is_some()
            && managed_browser_available();
        let windows_cua_installed = builtin_computer && state.current_version.is_some();
        let computer_ready =
            picker_supported && !cleanup_blocked && health_error.is_none() && scope_label.is_some();
        let remote_access = if builtin_browser && !cleanup_blocked {
            RemoteAccess {
                builtin: true,
                status: "limited",
                reason: if browser_plugin_ready {
                    "基础网页读取及独立受管动态浏览器可申请；目标选定起始页、同源代理及浏览器原生沙箱，本机开启和选定同源范围后免逐次批准，不接管个人浏览器"
                } else {
                    "无需安装插件可申请静态网页读取及同源 GET；独立动态浏览器需启用受管 Agent Browser 和受支持的 Chrome/Edge"
                },
                operations: if browser_plugin_ready {
                    vec![
                        "读取当前已选网页",
                        "静态网页正文读取",
                        "同源链接",
                        "GET 搜索",
                        "受管动态网页识别",
                        "同源导航、点击及普通文本填写",
                        "关闭受管浏览器",
                        "受管浏览器工具检查",
                    ]
                } else {
                    vec![
                        "读取当前已选网页",
                        "静态网页正文读取",
                        "同源链接",
                        "GET 搜索",
                    ]
                },
            }
        } else if computer_ready {
            RemoteAccess {
                builtin: builtin_computer,
                status: "limited",
                reason: if windows_cua_installed {
                    "Windows Cua Driver：选定窗口结构及视觉操作由受限 CUA 服务提供；可核验的语义控件由 Windows UIA 执行。选窗及当前协助授权有效时免逐次批准。"
                } else if builtin_computer {
                    "Windows 原生窗口操作：仅限本机选择并核验的普通窗口；本机选窗即确认此范围，未开放全屏控制"
                } else {
                    "仅限本机选择且签名核验的窗口；已授权选窗范围内免逐次批准，截图需屏幕录制权限"
                },
                operations: {
                    let mut operations = vec![
                        "获准普通窗口结构检查",
                        "核验后的标签页切换、展开控件",
                        "核验后的翻页与缩放按钮",
                        "唯一空白文档普通文本输入",
                    ];
                    if state.current_version.is_some() {
                        operations.extend([
                            "选定窗口采集及确切截图分享",
                            "新鲜画面内点击、双击、滚动、普通文本与有限按键",
                        ]);
                    }
                    operations
                },
            }
        } else {
            RemoteAccess {
                builtin: builtin_browser || builtin_computer,
                status: "blocked",
                reason: if cleanup_blocked {
                    "上次操作的清理尚未确认；请先在本机核实"
                } else if windows_cua_installed {
                    "已安装 CUA；先在本机选择并批准窗口，窗口检查才会运行官方驱动"
                } else if builtin_computer {
                    "基础 UIA 无需安装 CUA；先在本机选窗。也可选装官方 CUA 做受限窗口检查"
                } else if id == PluginId::AgentBrowser {
                    "当前平台未启用可用的浏览器能力"
                } else {
                    "需要本机可信签名、辅助功能权限和一次性窗口选择；未授予远程桌面控制"
                },
                operations: vec![],
            }
        };
        let computer_scope = (id == PluginId::CuaDriver).then_some(ComputerScope {
            selection_supported: picker_supported,
            scope_label,
            reason: if windows_cua_installed {
                "已安装官方签名 CUA：仅操作本机选定窗口；已批准会话内选窗后免逐次批准；不截取未选窗口或接管整个桌面。"
            } else if builtin_computer {
                "原生模式无需下载；也可安装官方 CUA 进行受限窗口检查。选择已获支持的真实 Windows 普通窗口，60 秒内使用所选窗口。仅核验该窗口及其控件，不访问其他窗口"
            } else {
                "本机窗口选择仅对当前获准协助有效（60 秒内使用所选窗口）。系统辅助功能、视觉截图的屏幕录制权限及签名检查仍然有效。"
            },
        });
        let browser_scope = (id == PluginId::AgentBrowser).then(|| BrowserScope {
            selection_supported: admitted,
            selected: browser_plugin_ready && self.browser_page.borrow().is_some(),
        });
        Ok(PluginRow {
            id,
            name: if id == PluginId::AgentBrowser {
                "Agent Browser"
            } else if builtin_computer {
                "电脑操作（Windows UIA / Cua Driver）"
            } else {
                "Cua Driver"
            },
            capabilities: if id == PluginId::AgentBrowser {
                vec!["网页读取、链接与公开搜索", "已批准会话内受管同源浏览器"]
            } else {
                vec![
                    "本机精确窗口选择",
                    "窗口控件（逐次批准）",
                    "可选官方 CUA 窗口截图与视觉输入（逐次批准）",
                ]
            },
            license: if builtin_computer {
                "Windows UI Automation（系统内置） / 可选 Cua Driver（MIT）"
            } else {
                id.latest().license
            },
            current_version: state.current_version,
            available_version: admitted.then_some(id.latest().version),
            enabled: state.enabled,
            sources: Sources {
                github: admitted,
                mirror: admitted && id.latest().mirror.is_some(),
            },
            unavailable_reason,
            previous_version: state.previous_version,
            enable_unavailable_reason: (id == PluginId::CuaDriver)
                .then_some("电脑操作采用本机一次性窗口选择；不启用全局桌面控制。"),
            unsigned_package_confirmation: id.unsigned_windows_browser(),
            health_error,
            remote_access,
            computer_scope,
            browser_scope,
            last_source: state.last_source,
            last_received: state.last_received,
            cleanup_pending: state.cleanup_pending,
            management_blocked: state.preflight_pending && progress.is_none(),
            progress,
        })
    }
    /// Installation and enablement are local facts, not permission grants.
    /// CUA has no global enable switch: its enable state is the existing
    /// target-local selected-window scope. No scope is created by this check.
    pub(crate) fn approval_blocks(
        &self,
        requested: &std::collections::BTreeSet<agentlink_domain::Capability>,
    ) -> std::collections::BTreeMap<agentlink_domain::Capability, String> {
        use agentlink_domain::Capability;
        [
            (Capability::Browser, PluginId::AgentBrowser),
            (Capability::Computer, PluginId::CuaDriver),
        ]
        .into_iter()
        .filter(|(cap, _)| requested.contains(cap))
        .filter_map(|(cap, id)| {
            let reason = match self.row(id) {
                Err(_) => Some("unavailable"),
                Ok(row) if row.current_version.is_none() => Some("not_installed"),
                Ok(row)
                    if row.unavailable_reason.is_some()
                        || row.health_error.is_some()
                        || row.cleanup_pending
                        || row.management_blocked
                        || row.progress.is_some() =>
                {
                    Some("unavailable")
                }
                Ok(row) if id == PluginId::AgentBrowser && !row.enabled => Some("not_enabled"),
                Ok(_) if id == PluginId::AgentBrowser && !managed_browser_available() => {
                    Some("unavailable")
                }
                Ok(_) if id == PluginId::CuaDriver && !self.computer_scope_supported() => {
                    Some("unavailable")
                }
                Ok(row)
                    if id == PluginId::CuaDriver
                        && row
                            .computer_scope
                            .as_ref()
                            .and_then(|scope| scope.scope_label.as_ref())
                            .is_none() =>
                {
                    Some("window_not_selected")
                }
                Ok(_) => None,
            };
            reason.map(|reason| (cap, reason.to_owned()))
        })
        .collect()
    }
    pub(crate) fn busy(&self) -> bool {
        self.active.lock().map(|a| a.is_some()).unwrap_or(true)
    }
    pub(crate) fn cancel_all(&self) {
        if let Ok(active) = self.active.lock() {
            if let Some(a) = active.as_ref() {
                a.cancel.send_replace(true);
            }
        }
    }
    /// The host must still request exact target-owned browser authorization.
    /// This is availability only, not a grant.
    pub(crate) fn enabled_browser(&self) -> Result<Option<PathBuf>> {
        let Some((entry, release)) = Self::enabled_browser_entry(self.root()?)? else {
            return Ok(None);
        };
        verify_platform(&entry, release)?;
        Ok(Some(entry))
    }
    fn enabled_browser_entry(root: &Path) -> Result<Option<(PathBuf, Release)>> {
        let id = PluginId::AgentBrowser;
        if !id.admitted() {
            return Ok(None);
        }
        let dir = root.join(id.key());
        let state = read_state(&dir, id)?;
        if !state.enabled {
            return Ok(None);
        }
        let release = id.release(state.current_version.as_deref().ok_or("插件未安装")?)?;
        Ok(Some((checked_entry(&dir, release)?, release)))
    }
    /// The driver's lease is sampled before reading enabled state so a racing
    /// disable can never leave an issued lease usable.
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(windows, target_arch = "x86_64")
    ))]
    async fn browser_owner_driver(
        &self,
    ) -> std::result::Result<
        Option<std::sync::Arc<dyn agentlink_application::browser::ScopedBrowserNavigator>>,
        agentlink_domain::DomainError,
    > {
        let unavailable = || {
            agentlink_domain::DomainError::new(
                agentlink_domain::ErrorCode::CapabilityUnavailable,
                "target managed browser validation failed",
            )
        };
        // A disable can publish the epoch before persisting the disabled
        // flag. Sample the lease only while no admitted mutation is active.
        // A later disable invalidates this exact sample.
        let lease = {
            let active = self.active.lock().map_err(|_| unavailable())?;
            if active.is_some() {
                return Err(unavailable());
            }
            self.browser_epoch.subscribe()
        };
        let root = self.root().map_err(|_| unavailable())?.to_owned();
        let Some((path, _)) =
            tokio::task::spawn_blocking(move || Self::enabled_browser_entry(&root))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?
        else {
            return Ok(None);
        };
        let driver =
            agentlink_application::browser::managed::ManagedFormDriver::new(path, lease).await?;
        Ok(Some(std::sync::Arc::new(driver)))
    }
    fn cancel(&self, id: PluginId) -> Result<()> {
        let active = self.active.lock().map_err(error)?;
        if let Some(a) = active.as_ref().filter(|a| a.id == id) {
            a.cancel.send_replace(true);
        }
        Ok(())
    }
}

/// Desktop-only factory: current installed/enable state and the epoch lease
/// must both be valid before the application may auto-authorize its scope.
#[async_trait::async_trait]
impl agentlink_application::browser::OwnerBrowserDriverFactory for PluginManager {
    async fn acquire(
        &self,
    ) -> std::result::Result<
        Option<std::sync::Arc<dyn agentlink_application::browser::ScopedBrowserNavigator>>,
        agentlink_domain::DomainError,
    > {
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(windows, target_arch = "x86_64")
        ))]
        {
            self.browser_owner_driver().await
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(windows, target_arch = "x86_64")
        )))]
        {
            Ok(None)
        }
    }
}

#[async_trait::async_trait]
impl agentlink_application::computer::OwnerComputerDriverFactory for PluginManager {
    async fn acquire(
        &self,
    ) -> std::result::Result<
        Option<std::sync::Arc<dyn agentlink_application::computer::ScopedComputerProvider>>,
        agentlink_domain::DomainError,
    > {
        self.take_computer_provider().await.map_err(|_| {
            agentlink_domain::DomainError::new(
                agentlink_domain::ErrorCode::CapabilityUnavailable,
                "target selected window validation failed",
            )
        })
    }
}

#[tauri::command]
pub(crate) fn plugin_list(core: State<'_, Arc<DesktopAppCore>>) -> Result<Vec<PluginRow>> {
    [PluginId::AgentBrowser, PluginId::CuaDriver]
        .into_iter()
        .map(|id| core.plugins.row(id))
        .collect()
}
#[tauri::command]
pub(crate) async fn plugin_change(
    core: State<'_, Arc<DesktopAppCore>>,
    id: PluginId,
    operation: Operation,
    source: Option<Source>,
    unsigned_package_confirmed: Option<bool>,
) -> Result<PluginRow> {
    if id.unsigned_windows_browser()
        && matches!(
            operation,
            Operation::Install | Operation::Update | Operation::Rollback
        )
        && unsigned_package_confirmed != Some(true)
    {
        return Err(
            "须在本机明确确认官方固定版本无嵌入 Authenticode 签名，并同意仅运行版本检查".into(),
        );
    }
    if matches!(operation, Operation::Install | Operation::Update)
        && matches!(
            core.current_config().map_err(error)?.network_policy,
            NetworkPolicy::Offline | NetworkPolicy::RelayOnly
        )
    {
        return Err("当前网络策略禁止插件下载".into());
    }
    let result = apply(&core, id, operation, source).await;
    let action = format!("plugin.{}.{:?}", id.key(), operation).to_lowercase();
    let mut decision = source
        .map(|s| format!("{s:?}").to_lowercase())
        .unwrap_or_else(|| "local".to_owned());
    if id.unsigned_windows_browser() && unsigned_package_confirmed == Some(true) {
        decision.push_str(";unsigned-package-confirmed");
    }
    let _ = core.audit_sink().record(agentlink_identity::AuditEvent {
        event_id: uuid::Uuid::new_v4(),
        actor: "local-owner".into(),
        action,
        decision,
        result: if result.is_ok() {
            "ok".into()
        } else {
            "failed".into()
        },
        at: chrono::Utc::now(),
    });
    result
}
/// A separate local-only diagnostic, never enabling or granting desktop input.
/// Hold both the in-process admission and exclusive filesystem lock until the
/// exact driver and private query process have been reaped by the preflight.
#[tauri::command]
pub(crate) async fn plugin_preflight(
    core: State<'_, Arc<DesktopAppCore>>,
    id: PluginId,
) -> Result<cua_preflight::CuaPreflight> {
    if id != PluginId::CuaDriver || !id.admitted() {
        return Err("此平台或插件尚不支持宿主检查".into());
    }
    let (_admission, rx) = core.plugins.admit(id)?;
    let dir = core.plugins.root()?.join(id.key());
    private_dir(core.plugins.root()?, false)?;
    private_dir(&dir, false)?;
    let _file_lock = lock_dir(&dir)?;
    let mut state = read_state(&dir, id)?;
    if state.preflight_pending {
        return Err("上次 Cua 检查清理未确认，禁止启动新检测".into());
    }
    if state.cleanup_pending {
        return Err("上次卸载未完成，请重试卸载".into());
    }
    if state.enabled {
        return Err("请先停用插件再检查宿主权限".into());
    }
    let release = id.release(
        state
            .current_version
            .as_deref()
            .ok_or("请先安装 Cua Driver")?,
    )?;
    let entry = checked_entry(&dir, release)?;
    core.plugins.progress("preflight", None, 0, None)?;
    // A crash/uncertain reap must survive application restart. Never start
    // a diagnostic before its durable cleanup obligation is recorded.
    let (scratch_id, mut isolated) = cua_recovery::prepare(&dir)?;
    cua_recovery::arm(&dir, &mut state, scratch_id, &mut isolated)?;
    let result = if release.platform == "windows-x86_64" {
        let probe = probe_version(&entry, isolated.path(), id, release).await;
        let clean = !probe.as_ref().is_err_and(|s| s.contains("清理未确认"));
        cua_preflight::CuaPreflight {
            status: if probe.is_ok() {
                "verified-binary"
            } else {
                "failed"
            },
            reason: if probe.is_ok() {
                "Windows 已验证两个官方文件的签名和 CUA 版本；尚未读取窗口或执行输入。真正的窗口限制在逐次批准后核验。"
            } else {
                "Windows CUA 签名或原生版本未通过；未将其它后端替代为 CUA。"
            },
            host_verified: false,
            bounded_driver_verified: false,
            accessibility: None,
            screen_recording: None,
            capture_verified: false,
            cleanup_confirmed: clean,
        }
    } else {
        cua_preflight::run(&entry, release, isolated.path(), rx).await
    };
    if result.cleanup_confirmed {
        cua_recovery::finish(&dir, &mut state, isolated)?;
    }
    let _ = core.audit_sink().record(agentlink_identity::AuditEvent {
        event_id: uuid::Uuid::new_v4(),
        actor: "local-owner".into(),
        action: "plugin.cua-driver.preflight".into(),
        decision: "read-only".into(),
        result: result.status.into(),
        at: chrono::Utc::now(),
    });
    Ok(result)
}
#[tauri::command]
pub(crate) fn plugin_cancel(core: State<'_, Arc<DesktopAppCore>>, id: PluginId) -> Result<()> {
    core.plugins.cancel(id)
}
