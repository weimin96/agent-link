//! Transient target-local document selection. Never authorizes network access.
use super::DesktopAppCore;
use devbridge_protocol::BrowserNavigationRequest;
use serde::Serialize;
use std::sync::Arc;
use tauri::{State, WebviewWindow};
use tokio::sync::watch;

#[derive(Serialize)]
pub(crate) struct Selection {
    selected: bool,
    url: Option<String>,
}
fn local(window: &WebviewWindow) -> Result<(), String> {
    let url = window.url().map_err(|_| "无法核验本机窗口")?;
    let app = matches!(
        (url.scheme(), url.host_str(), url.port()),
        ("tauri", Some("localhost"), None) | ("http" | "https", Some("tauri.localhost"), None)
    ) || cfg!(debug_assertions)
        && (url.scheme(), url.host_str(), url.port()) == ("http", Some("127.0.0.1"), Some(5173));
    if window.label() == "main" && app {
        Ok(())
    } else {
        Err("只有本机 AgentLink 主窗口能管理网页范围".into())
    }
}
type Slot = watch::Sender<Option<BrowserNavigationRequest>>;
fn status(slot: &Slot) -> Selection {
    let url = slot.borrow().as_ref().map(|v| v.url.clone());
    Selection {
        selected: url.is_some(),
        url,
    }
}
fn set(slot: &Slot, url: Option<String>) -> Result<Selection, String> {
    let selected = url.map(|url| {let request=BrowserNavigationRequest{url}; request.validate().map_err(|_|"请输入规范 HTTPS 地址或 127.0.0.1 显式非默认端口的 HTTP 地址；不接受凭据、查询或片段。")?; Ok::<_,String>(request)}).transpose()?;
    slot.send_replace(selected);
    Ok(status(slot))
}
#[tauri::command]
pub(crate) fn plugin_browser_selection(
    window: WebviewWindow,
    core: State<'_, Arc<DesktopAppCore>>,
) -> Result<Selection, String> {
    local(&window)?;
    Ok(status(&core.plugins.browser_page))
}
#[tauri::command]
pub(crate) fn plugin_browser_select(
    window: WebviewWindow,
    core: State<'_, Arc<DesktopAppCore>>,
    url: String,
) -> Result<Selection, String> {
    local(&window)?;
    // Selection and disable must not interleave: a scope saved after disable
    // would silently return on the next enable. Native operation admission
    // shares this lock across cloned PluginManager factories.
    let active = core.plugins.active.lock().map_err(super::error)?;
    if active.is_some() {
        return Err("插件中心正在执行另一项操作".into());
    }
    let id = super::PluginId::AgentBrowser;
    if !id.admitted() || !super::read_state(&core.plugins.root()?.join(id.key()), id)?.enabled {
        return Err("请先开启浏览器插件".into());
    }
    set(&core.plugins.browser_page, Some(url))
}
#[tauri::command]
pub(crate) fn plugin_browser_clear(
    window: WebviewWindow,
    core: State<'_, Arc<DesktopAppCore>>,
) -> Result<Selection, String> {
    local(&window)?;
    set(&core.plugins.browser_page, None)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_selection_is_local_transient_and_change_notifies_the_host(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (slot, mut rx) = watch::channel(None);
        assert!(!status(&slot).selected);
        let page = "http://127.0.0.1:6789/project";
        assert_eq!(
            set(&slot, Some(page.to_string()))?.url.as_deref(),
            Some(page)
        );
        assert!(rx.has_changed()?);
        rx.borrow_and_update();
        for bad in [
            "file:///Users/me/secret",
            "https://example.org/?token=private",
            "http://192.0.2.55:80/",
        ] {
            assert!(set(&slot, Some(bad.into())).is_err());
            assert!(!rx.has_changed()?);
        }
        assert!(!set(&slot, None)?.selected);
        assert!(rx.has_changed()?);
        Ok(())
    }
}
