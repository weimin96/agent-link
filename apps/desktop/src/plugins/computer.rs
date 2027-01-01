//! Owner-only window selection. The remote protocol never accepts an app,
//! process, window, driver argument, raw AX token, title or content snapshot.
use super::super::{DesktopAppCore, PluginManager};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::super::{PluginId, Release};
use devbridge_application::computer::ScopedComputerProvider;
use devbridge_domain::RequestId;
use serde::Serialize;
#[cfg(any(
    test,
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", target_arch = "x86_64")
))]
use std::time::Duration;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use tauri::{State, WebviewWindow};
use tokio::sync::watch;
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
#[path = "computer/controls.rs"]
pub(super) mod controls;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "computer/native.rs"]
pub(super) mod native;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "computer/provider.rs"]
pub(super) mod provider;

#[cfg(any(test, all(target_os = "windows", target_arch = "x86_64")))]
#[cfg_attr(all(test, not(windows)), allow(dead_code))]
#[path = "computer/windows.rs"]
pub(super) mod windows;
#[cfg(any(test, all(target_os = "windows", target_arch = "x86_64")))]
#[cfg_attr(all(test, not(windows)), allow(dead_code))]
#[path = "computer/windows_cua_session.rs"]
mod windows_cua_session;

#[cfg(any(
    test,
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", target_arch = "x86_64")
))]
#[cfg_attr(all(target_os = "windows", not(test)), allow(dead_code))]
#[path = "computer/document_buttons.rs"]
mod document_buttons;
#[cfg(any(
    test,
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", target_arch = "x86_64")
))]
#[path = "computer/vision.rs"]
pub(super) mod vision;
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::plugins) struct SelectedWindow {
    pub(super) app: String,
    pub(super) pid: u32,
    pub(super) started_us: u64,
    pub(super) window_id: u32,
}
impl SelectedWindow {
    fn label(&self) -> String {
        let name = match self.app.as_str() {
            "com.apple.calculator" | "win.calculator" => "计算器",
            "com.apple.TextEdit" => "文本编辑（仅空白文本区）",
            "com.apple.Preview" => "预览（仅控件摘要）",
            "win.notepad" => "记事本（仅空白编辑区）",
            "win.paint" => "画图（仅控件摘要）",
            a if a.starts_with("win.structure.") || a.starts_with("mac.document.") => {
                return format!(
                    "{}（按窗口核验控件） · 窗口 {}",
                    a.strip_prefix("win.structure.")
                        .or_else(|| a.strip_prefix("mac.document."))
                        .unwrap_or(a),
                    self.window_id
                )
            }
            _ => "未核验应用",
        };
        format!("{name} · 窗口 {}", self.window_id)
    }
}
#[derive(Serialize)]
pub(crate) struct Candidate {
    candidate_id: RequestId,
    scope_label: String,
    expires_at_ms: i64,
}
#[derive(Serialize)]
pub(crate) struct Candidates {
    candidates: Vec<Candidate>,
    reason: Option<String>,
}
#[derive(Serialize)]
pub(crate) struct LocalSelection {
    scope_label: String,
    selected: bool,
}
#[derive(Default)]
struct Slots {
    generation: u64,
    choices: BTreeMap<RequestId, (SelectedWindow, Instant)>,
    armed: Option<(SelectedWindow, Instant)>,
    active: Option<(String, watch::Sender<bool>)>,
}
#[derive(Default)]
pub(crate) struct ComputerWindows {
    slots: Mutex<Slots>,
}
impl Drop for ComputerWindows {
    fn drop(&mut self) {
        self.clear();
    }
}
#[cfg(any(
    test,
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", target_arch = "x86_64")
))]
const LEASE: Duration = Duration::from_secs(60);
impl ComputerWindows {
    pub(crate) fn scope_label(&self) -> Option<String> {
        let s = self.slots.lock().ok()?;
        if let Some((w, expiry)) = &s.armed {
            if Instant::now() < *expiry {
                return Some(w.label());
            }
        }
        s.active
            .as_ref()
            .filter(|(_, tx)| tx.receiver_count() > 0 && !*tx.borrow())
            .map(|(label, _)| label.clone())
    }
    pub(crate) fn clear(&self) {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        slots.generation = slots.generation.wrapping_add(1);
        slots.choices.clear();
        slots.armed = None;
        if let Some((_, tx)) = slots.active.take() {
            tx.send_replace(true);
        }
    }
    fn reset_choices(&self) -> Result<u64, String> {
        let mut s = self.slots.lock().map_err(|_| "本机窗口选择不可用")?;
        if s.active
            .as_ref()
            .is_some_and(|(_, t)| t.receiver_count() > 0 && !*t.borrow())
        {
            return Err("请先停止上一次窗口协助".into());
        }
        s.generation = s.generation.wrapping_add(1);
        s.armed = None;
        s.choices.clear();
        Ok(s.generation)
    }
    #[cfg(any(
        test,
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    ))]
    fn publish(
        &self,
        generation: u64,
        windows: Vec<SelectedWindow>,
    ) -> Result<Vec<Candidate>, String> {
        let mut s = self.slots.lock().map_err(|_| "本机窗口选择不可用")?;
        if s.generation != generation {
            return Err("本次窗口选择已失效".into());
        }
        let now = Instant::now();
        let expires = chrono::Utc::now().timestamp_millis() + 60_000;
        Ok(windows
            .into_iter()
            .take(32)
            .map(|w| {
                let id = RequestId::new();
                let label = w.label();
                s.choices.insert(id, (w, now + LEASE));
                Candidate {
                    candidate_id: id,
                    scope_label: label,
                    expires_at_ms: expires,
                }
            })
            .collect())
    }
    #[cfg(any(
        test,
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    ))]
    fn choose(
        &self,
        id: RequestId,
        check: impl FnOnce(&SelectedWindow) -> bool,
    ) -> Result<String, String> {
        let (win, expires, generation) = {
            let mut s = self.slots.lock().map_err(|_| "本机窗口选择不可用")?;
            let (w, e) = s.choices.remove(&id).ok_or("窗口候选已失效，请重新选择")?;
            s.choices.clear();
            (w, e, s.generation)
        };
        if Instant::now() >= expires || !check(&win) {
            return Err("窗口已关闭、变化或超时，请重新选择".into());
        }
        let mut s = self.slots.lock().map_err(|_| "本机窗口选择不可用")?;
        if s.generation != generation || Instant::now() >= expires {
            return Err("窗口候选已失效，请重新选择".into());
        }
        let label = win.label();
        s.armed = Some((win, Instant::now() + LEASE));
        Ok(label)
    }
}
fn require_local(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        Err("只有本机主窗口可以选择协助范围".into())
    } else {
        Ok(())
    }
}
#[tauri::command]
pub(crate) async fn plugin_computer_candidates(
    window: WebviewWindow,
    core: State<'_, Arc<DesktopAppCore>>,
) -> Result<Candidates, String> {
    require_local(&window)?;
    let generation = core.plugins.computer_windows.reset_choices()?;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let report = super::super::plugin_preflight(core.clone(), PluginId::CuaDriver).await?;
        if !report.host_verified || !report.bounded_driver_verified || !report.cleanup_confirmed {
            return Err(report.reason.into());
        }
        native::check_host_signer()?;
        if report.accessibility != Some(true) {
            return Err("本机未授权辅助功能。请在系统设置 → 隐私与安全性 → 辅助功能中检查 AgentLink，再重试；不需要屏幕录制。".into());
        }
        let windows = tokio::task::spawn_blocking(native::candidates)
            .await
            .map_err(|_| "无法读取本机窗口编号")??;
        let candidates = core.plugins.computer_windows.publish(generation, windows)?;
        let reason = candidates
            .is_empty()
            .then(|| "没有支持的普通窗口。可选择已验证签名且具有原生控件的文档、图形或摄影应用；不支持终端、浏览器或系统授权窗口。".into());
        Ok(Candidates { candidates, reason })
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        let windows = windows::candidates().await?;
        let candidates = core.plugins.computer_windows.publish(generation, windows)?;
        let reason = candidates.is_empty().then(|| "未找到可核验的普通应用主窗口。请打开非管理员窗口后重试；浏览器、终端、系统授权窗口不可选。".into());
        Ok(Candidates { candidates, reason })
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )))]
    {
        let _ = generation;
        Err("本平台尚未完成电脑窗口协助验收".into())
    }
}
#[tauri::command]
pub(crate) async fn plugin_computer_select(
    window: WebviewWindow,
    core: State<'_, Arc<DesktopAppCore>>,
    candidate_id: RequestId,
) -> Result<LocalSelection, String> {
    require_local(&window)?;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let core = core.inner().clone();
        let label = tokio::task::spawn_blocking(move || {
            core.plugins
                .computer_windows
                .choose(candidate_id, native::check)
        })
        .await
        .map_err(|_| "窗口选择未确认")??;
        Ok(LocalSelection {
            selected: true,
            scope_label: label,
        })
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        let selected = {
            let slots = core
                .plugins
                .computer_windows
                .slots
                .lock()
                .map_err(|_| "窗口选择不可用")?;
            slots
                .choices
                .get(&candidate_id)
                .filter(|(_, e)| *e > Instant::now())
                .map(|(w, _)| w.clone())
                .ok_or("候选已失效")?
        };
        let valid = windows::check(&selected).await.is_ok();
        let label = core
            .plugins
            .computer_windows
            .choose(candidate_id, |w| valid && w == &selected)?;
        Ok(LocalSelection {
            selected: true,
            scope_label: label,
        })
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )))]
    {
        let _ = (core, candidate_id);
        Err("本平台不支持窗口协助".into())
    }
}
#[tauri::command]
pub(crate) fn plugin_computer_clear(
    window: WebviewWindow,
    core: State<'_, Arc<DesktopAppCore>>,
) -> Result<(), String> {
    require_local(&window)?;
    core.plugins.computer_windows.clear();
    Ok(())
}
impl PluginManager {
    pub(crate) async fn take_computer_provider(
        &self,
    ) -> Result<Option<Arc<dyn ScopedComputerProvider>>, String> {
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        ))]
        let (win, tx, rx) = {
            let mut s = self
                .computer_windows
                .slots
                .lock()
                .map_err(|_| "窗口授权不可用")?;
            let Some((w, e)) = s.armed.take() else {
                return Ok(None);
            };
            if Instant::now() >= e {
                return Ok(None);
            }
            let (tx, rx) = watch::channel(false);
            s.active = Some((w.label(), tx.clone()));
            (w, tx, rx)
        };
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            windows::check(&win).await?;
            let dir = self.root()?.join(super::super::PluginId::CuaDriver.key());
            let cua = tokio::task::spawn_blocking(move || {
                let state = super::super::read_state(&dir, super::super::PluginId::CuaDriver)?;
                if state.cleanup_pending || state.preflight_pending {
                    return Err("Windows CUA 上次清理未确认，请本机核实".to_owned());
                }
                Ok(state.current_version.map(|_| dir))
            })
            .await
            .map_err(|_| "无法读取 Windows CUA 状态")??;
            Ok(Some(Arc::new(windows::Provider::new(win, tx, rx, cua))))
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let root = self.root()?.to_owned();
            let data = tokio::task::spawn_blocking(move || {
                native::check_host_signer()?;
                if !native::check(&win) {
                    return Err("所选窗口已关闭或变化".to_owned());
                }
                let id = PluginId::CuaDriver;
                let dir = root.join(id.key());
                super::super::private_dir(&root, false)?;
                super::super::private_dir(&dir, false)?;
                let state = super::super::read_state(&dir, id)?;
                if state.cleanup_pending || state.preflight_pending {
                    return Err("Cua 清理状态未确认".to_owned());
                }
                let release = id.release(state.current_version.as_deref().ok_or("Cua 已卸载")?)?;
                let entry = super::super::checked_entry(&dir, release)?;
                super::super::verify_platform(&entry, release)?;
                Ok(provider::NativeProvider::new(
                    win, dir, entry, release, tx, rx,
                ))
            })
            .await
            .map_err(|_| "无法复核窗口与驱动")??;
            Ok(Some(Arc::new(data)))
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )))]
        {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> SelectedWindow {
        SelectedWindow {
            app: "TEST".into(),
            pid: 123,
            started_us: 100,
            window_id: 4,
        }
    }
    #[test]
    fn selections_are_single_use_and_stale_on_clear() -> Result<(), String> {
        let state = ComputerWindows::default();
        let gen = state.reset_choices()?;
        let choices = state.publish(gen, vec![fixture()])?;
        let token = choices[0].candidate_id;
        assert!(state.choose(token, |_| false).is_err());
        assert!(state.choose(token, |_| true).is_err());
        let gen = state.reset_choices()?;
        let old = state.publish(gen, vec![fixture()])?;
        state.clear();
        assert!(state.publish(gen, vec![fixture()]).is_err());
        assert!(state.choose(old[0].candidate_id, |_| true).is_err());
        let gen = state.reset_choices()?;
        let token = state.publish(gen, vec![fixture()])?[0].candidate_id;
        assert!(state.choose(token, |w| w.started_us == 100).is_ok());
        assert!(state.choose(token, |_| true).is_err());
        Ok(())
    }
}
