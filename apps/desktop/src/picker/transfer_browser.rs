//! Local main-window commands, deliberately absent from controller/shared/MCP routing.
use super::{pick_local_path, PickerGate, PickerKind};
use agentlink_files::local_browser::{LocalPage, TransferFolder};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::{State, WebviewWindow};
use uuid::Uuid;

#[derive(Default)]
pub struct FolderSelection(Mutex<Option<(Uuid, Arc<TransferFolder>)>>);
#[derive(Serialize)]
pub struct ChosenFolder {
    id: Uuid,
    path: String,
}
const RESELECT: &str = "本机目录已变更，请重新选择";
fn main_only(window: &WebviewWindow) -> Result<(), String> {
    let url = window.url().map_err(|_| "无法核验本机窗口")?;
    let app = matches!(
        (url.scheme(), url.host_str(), url.port()),
        ("tauri", Some("localhost"), None) | ("http" | "https", Some("tauri.localhost"), None)
    ) || cfg!(debug_assertions)
        && (url.scheme(), url.host_str(), url.port()) == ("http", Some("127.0.0.1"), Some(5173));
    if window.label() == "main" && app {
        Ok(())
    } else {
        Err("仅主窗口可以浏览本机目录".into())
    }
}
impl FolderSelection {
    fn get(&self, id: Uuid) -> Result<Arc<TransferFolder>, String> {
        self.0
            .lock()
            .map_err(|_| RESELECT)?
            .as_ref()
            .filter(|(k, _)| *k == id)
            .map(|(_, f)| f.clone())
            .ok_or_else(|| RESELECT.into())
    }
}
/// Open only the platform's Desktop known folder. No body is read and
/// no new scope is published if another explicit selection already won.
fn default_selection(
    folder: Option<PathBuf>,
    home: Option<&Path>,
    folders: &FolderSelection,
) -> Result<Option<ChosenFolder>, String> {
    let Some(folder) = folder else {
        return Ok(None);
    };
    if folders.0.lock().map_err(|_| RESELECT)?.is_some() {
        return Ok(None);
    }
    // A disabled/redirected known folder must not grant the entire profile or volume.
    let Some((home, desktop)) = home
        .and_then(|h| h.canonicalize().ok())
        .zip(folder.canonicalize().ok())
    else {
        return Ok(None);
    };
    if home.starts_with(&desktop) || desktop.parent().is_none() {
        return Ok(None);
    }
    let Ok(root) = TransferFolder::selected(&folder) else {
        return Ok(None);
    };
    let Some(path) = folder.to_str().map(str::to_owned) else {
        return Ok(None);
    };
    let mut selected = folders.0.lock().map_err(|_| RESELECT)?;
    if selected.is_some() {
        return Ok(None);
    }
    let id = Uuid::new_v4();
    *selected = Some((id, Arc::new(root)));
    Ok(Some(ChosenFolder { id, path }))
}

#[tauri::command]
pub fn default_transfer_folder(
    window: WebviewWindow,
    folders: State<'_, FolderSelection>,
) -> Result<Option<ChosenFolder>, String> {
    main_only(&window)?;
    default_selection(dirs::desktop_dir(), dirs::home_dir().as_deref(), &folders)
}

#[tauri::command]
pub async fn choose_transfer_folder(
    window: WebviewWindow,
    gate: State<'_, PickerGate>,
    folders: State<'_, FolderSelection>,
) -> Result<Option<ChosenFolder>, String> {
    main_only(&window)?;
    let Some(path) = pick_local_path(window, gate, PickerKind::Directory).await? else {
        return Ok(None);
    };
    let selected = path.clone();
    let root = tokio::task::spawn_blocking(move || TransferFolder::selected(selected.as_ref()))
        .await
        .map_err(|_| RESELECT)?
        .map_err(|_| RESELECT)?;
    let id = Uuid::new_v4();
    *folders.0.lock().map_err(|_| RESELECT)? = Some((id, Arc::new(root)));
    Ok(Some(ChosenFolder { id, path }))
}
#[tauri::command]
pub async fn list_transfer_folder(
    window: WebviewWindow,
    folders: State<'_, FolderSelection>,
    id: Uuid,
    relative: String,
) -> Result<LocalPage, String> {
    main_only(&window)?;
    let root = folders.get(id)?;
    let page = tokio::task::spawn_blocking(move || root.list(&relative))
        .await
        .map_err(|_| RESELECT)?
        .map_err(|_| RESELECT)?;
    folders.get(id)?;
    Ok(page)
}
#[tauri::command]
pub async fn resolve_transfer_file(
    window: WebviewWindow,
    folders: State<'_, FolderSelection>,
    id: Uuid,
    relative: String,
    new_file: bool,
) -> Result<String, String> {
    main_only(&window)?;
    let root = folders.get(id)?;
    let path = tokio::task::spawn_blocking(move || root.selection(&relative, new_file))
        .await
        .map_err(|_| RESELECT)?
        .map_err(|e| {
            if e.code() == agentlink_domain::ErrorCode::RequestConflict {
                "本机已有同名文件，请选择其他本机目录"
            } else {
                RESELECT
            }
        })?;
    folders.get(id)?;
    path.into_os_string()
        .into_string()
        .map_err(|_| RESELECT.into())
}
/// The only renderer entry point for directory transfers: resolve an exact
/// selected local scope and explicit session before handing off to the same
/// owner-local transfer coordinator used by files.
#[tauri::command]
pub async fn directory_transfer(
    window: WebviewWindow,
    core: State<'_, Arc<crate::ipc::DesktopAppCore>>,
    folders: State<'_, FolderSelection>,
    target: crate::ipc::WorkspaceTarget,
    folder_id: Uuid,
    local_relative: String,
    remote: String,
    direction: String,
) -> Result<serde_json::Value, String> {
    main_only(&window)?;
    let pull = match direction.as_str() {
        "pull" => true,
        "push" => false,
        _ => return Err("不支持的传输方向".into()),
    };
    let root = folders.get(folder_id)?;
    let relative = local_relative.clone();
    let local = tokio::task::spawn_blocking(move || root.directory_selection(&relative, pull))
        .await
        .map_err(|_| RESELECT)?
        .map_err(|e| {
            if e.code() == agentlink_domain::ErrorCode::RequestConflict {
                "已有同名目标，请选择其他目录".to_owned()
            } else {
                e.to_string()
            }
        })?;
    folders.get(folder_id)?;
    use agentlink_session_core::shared_daemon::SharedWorkspaceOperation as Op;
    let operation = if pull {
        Op::PullDirectoryAuto {
            local,
            remote: remote.clone(),
            local_relative: local_relative.clone(),
        }
    } else {
        Op::PushDirectoryAuto {
            local,
            remote: remote.clone(),
            local_relative: local_relative.clone(),
        }
    };
    let mut result = core
        .workspace(core.owner_user(), target, operation)
        .await
        .map_err(|e| e.to_string())?;
    let map = result.as_object_mut().ok_or("无法确认目录传输结果")?;
    if map.get("entry_kind").and_then(serde_json::Value::as_str) != Some("directory")
        || map.get("relative_path").and_then(serde_json::Value::as_str) != Some(remote.as_str())
    {
        return Err("无法确认目录传输结果".into());
    }
    map.insert(
        "local_relative".to_owned(),
        serde_json::json!(local_relative),
    );
    Ok(result)
}

#[tauri::command]
pub fn close_transfer_folder(
    window: WebviewWindow,
    folders: State<'_, FolderSelection>,
    id: Uuid,
) -> Result<(), String> {
    main_only(&window)?;
    let mut stored = folders.0.lock().map_err(|_| RESELECT)?;
    if stored.as_ref().is_some_and(|(key, _)| *key == id) {
        *stored = None
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_scope_is_metadata_only_and_does_not_replace_explicit_selection(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let fixture = tempfile::tempdir()?;
        let desktop = fixture.path().join("Desktop");
        std::fs::create_dir(&desktop)?;
        std::fs::write(desktop.join("fixture.txt"), b"metadata only")?;
        std::fs::write(desktop.join(".env"), b"fixture hidden")?;
        let folders = FolderSelection::default();
        assert!(default_selection(
            Some(fixture.path().join("missing")),
            Some(fixture.path()),
            &folders
        )?
        .is_none());
        assert!(
            default_selection(Some(fixture.path().into()), Some(fixture.path()), &folders)?
                .is_none()
        );
        let chosen = default_selection(Some(desktop.clone()), Some(fixture.path()), &folders)?
            .ok_or("default folder")?;
        assert_eq!(PathBuf::from(chosen.path), desktop);
        let listing = folders.get(chosen.id)?.list("")?;
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "fixture.txt");
        assert_eq!(listing.entries[0].size_bytes, 13);
        assert!(default_selection(Some(desktop), Some(fixture.path()), &folders)?.is_none());
        assert!(folders
            .get(chosen.id)?
            .selection("../escape", false)
            .is_err());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn isolated_home_resolves_its_own_desktop_not_the_user_desktop(
    ) -> Result<(), Box<dyn std::error::Error>> {
        const CHILD: &str = "AGENTLINK_DEFAULT_FOLDER_FIXTURE_HOME";
        if let Some(home) = std::env::var_os(CHILD) {
            let expected = PathBuf::from(home).join("Desktop");
            assert_eq!(dirs::desktop_dir(), Some(expected.clone()));
            let folders = FolderSelection::default();
            assert!(
                default_selection(dirs::desktop_dir(), dirs::home_dir().as_deref(), &folders)?
                    .is_none()
            );
            assert!(!expected.exists());
            std::fs::create_dir(&expected)?;
            let chosen =
                default_selection(dirs::desktop_dir(), dirs::home_dir().as_deref(), &folders)?
                    .ok_or("fixture desktop missing")?;
            assert_eq!(PathBuf::from(chosen.path), expected);
            assert_eq!(folders.get(chosen.id)?.list("")?.entries.len(), 0);
            return Ok(());
        }
        let fixture = tempfile::tempdir()?;
        std::fs::write(fixture.path().join("not-on-desktop.txt"), b"outside")?;
        let result = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "picker::transfer_browser::tests::isolated_home_resolves_its_own_desktop_not_the_user_desktop","--nocapture"])
            .env("HOME", fixture.path())
            .env(CHILD, fixture.path())
            .output()?;
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{:?}",
            result
        );
        Ok(())
    }
}
