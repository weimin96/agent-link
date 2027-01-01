//! Native local selection only; no path is opened, written or sent by this command.
pub mod transfer_browser;
use serde::Deserialize;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
pub struct PickerGate(Arc<AtomicBool>);
struct PickerLease(Arc<AtomicBool>);
impl Drop for PickerLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PickerKind {
    File,
    Directory,
    NewFile,
}
fn validate_selection(path: &Path, kind: PickerKind) -> Result<String, String> {
    if !path.is_absolute() {
        return Err("请选择本机绝对路径".into());
    }
    match kind {
        PickerKind::File if !path.is_file() => return Err("所选文件已不存在".into()),
        PickerKind::Directory if !path.is_dir() => return Err("所选文件夹已不存在".into()),
        PickerKind::NewFile => {
            match std::fs::symlink_metadata(path) {
                Ok(_) => return Err("请选择不存在的新文件，不能覆盖已有文件".into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("无法核实保存路径".into()),
            }
            if !path.parent().is_some_and(Path::is_dir) || path.file_name().is_none() {
                return Err("请选择存在的父目录和新文件名".into());
            }
        }
        _ => {}
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "路径不是有效 UTF-8".into())
}

#[tauri::command]
pub async fn pick_local_path(
    window: WebviewWindow,
    gate: State<'_, PickerGate>,
    kind: PickerKind,
) -> Result<Option<String>, String> {
    if window.label() != "main" {
        return Err("仅主窗口可以选择本机路径".into());
    }
    if gate
        .0
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("已有本机选择窗口打开".into());
    }
    let lease = PickerLease(gate.0.clone());
    let (tx, rx) = tokio::sync::oneshot::channel();
    let dialog = window.dialog().file().set_parent(&window);
    let callback = move |choice| {
        let _lease = lease;
        let _ = tx.send(choice);
    };
    match kind {
        PickerKind::File => dialog.set_title("选择本机文件").pick_file(callback),
        PickerKind::Directory => dialog
            .set_title("选择本机文件夹")
            .set_can_create_directories(false)
            .pick_folder(callback),
        PickerKind::NewFile => dialog
            .set_title("选择保存位置（不能覆盖已有文件）")
            .save_file(callback),
    }
    let selected = rx.await.map_err(|_| "本机选择未确认")?;
    let Some(selected) = selected else {
        return Ok(None);
    };
    let path = selected.into_path().map_err(|_| "仅支持本机文件路径")?;
    validate_selection(&path, kind).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_is_local_absolute_and_never_overwrites() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let existing = dir.path().join("existing.txt");
        std::fs::write(&existing, "before")?;
        assert!(validate_selection(Path::new("relative.txt"), PickerKind::NewFile).is_err());
        assert!(validate_selection(&existing, PickerKind::NewFile).is_err());
        #[cfg(unix)]
        {
            let broken = dir.path().join("broken-link");
            std::os::unix::fs::symlink(dir.path().join("missing-target"), &broken)?;
            assert!(validate_selection(&broken, PickerKind::NewFile).is_err());
        }
        assert!(validate_selection(dir.path(), PickerKind::Directory).is_ok());
        assert!(validate_selection(&existing, PickerKind::File).is_ok());
        assert!(
            validate_selection(&dir.path().join("missing").join("out"), PickerKind::NewFile)
                .is_err()
        );
        assert!(validate_selection(&dir.path().join("new.txt"), PickerKind::NewFile).is_ok());
        assert!(!dir.path().join("new.txt").exists());
        assert_eq!(std::fs::read_to_string(existing)?, "before");
        Ok(())
    }
}
