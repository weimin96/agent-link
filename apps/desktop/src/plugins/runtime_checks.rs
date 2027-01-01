//! Bounded local executable, signature and version probes. Never grants remote access.
use super::artifacts::verify_platform;
use super::catalog::{PluginId, Release};
use super::state::private_dir;
use super::{error, windows_cua, Result};
#[cfg(unix)]
use std::fs;
use std::{path::Path, time::Duration};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) fn managed_browser_available() -> bool {
    [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
    .iter()
    .any(|p| Path::new(p).is_file())
}
#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) fn managed_browser_available() -> bool {
    agentlink_application::browser::managed::browser_available()
}
#[cfg(not(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(windows, target_arch = "x86_64")
)))]
pub(super) fn managed_browser_available() -> bool {
    false
}
pub(super) async fn probe_version(
    file: &Path,
    isolated: &Path,
    id: PluginId,
    release: Release,
) -> Result<()> {
    if release.platform == "windows-x86_64" && id == PluginId::CuaDriver {
        return windows_cua::probe(file, isolated).await;
    }
    verify_platform(file, release)?;
    if release.platform == "windows-x86_64" && id.unsigned_windows_browser() {
        // The caller must have received the explicit local unsigned-package
        // confirmation. This is a version-only process, not a browser launch.
        private_dir(isolated, false)?;
        let system_root = std::env::var_os("SystemRoot")
            .filter(|v| Path::new(v).is_absolute())
            .ok_or("无法确定 Windows 系统目录")?;
        let mut cmd = tokio::process::Command::new(file);
        cmd.arg("--version")
            .env_clear()
            .env("SystemRoot", system_root)
            .current_dir(isolated)
            .kill_on_drop(true);
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
        ] {
            cmd.env(key, isolated);
        }
        use std::process::Stdio;
        use tokio::io::AsyncReadExt;
        cmd.stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped());
        let mut child = cmd.spawn().map_err(error)?;
        let mut output = Vec::new();
        let probe = async {
            child
                .stdout
                .take()
                .ok_or("版本探测缺少输出管道")?
                .take(257)
                .read_to_end(&mut output)
                .await
                .map_err(error)?;
            if output.len() > 256 {
                return Err("版本探测输出超限".to_owned());
            }
            child.wait().await.map_err(error)
        };
        let status = match tokio::time::timeout(Duration::from_secs(10), probe).await {
            Ok(Ok(status)) => status,
            result => {
                // The pinned --version exits before creating any browser or
                // daemon. Confirm direct-process termination on error; never
                // kill other processes by executable name.
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(3), child.kill()).await,
                    Ok(Ok(()))
                ) {
                    return Err("Windows 插件版本探测清理未确认；未安装或启用".into());
                }
                return Err(match result {
                    Ok(Err(e)) => e,
                    _ => "Windows 插件版本探测超时".into(),
                });
            }
        };
        if !status.success()
            || String::from_utf8_lossy(&output).trim()
                != format!("{} {}", id.key(), release.version)
        {
            return Err("Windows 插件版本探测失败；未启用远程浏览器".into());
        }
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).map_err(error)?;
    }
    let mut signer = tokio::process::Command::new("/usr/bin/codesign");
    signer.args(["--verify", "--strict"]);
    match id {
        PluginId::AgentBrowser => {
            signer.arg(file);
        }
        PluginId::CuaDriver => {
            let bundle = file.ancestors().nth(3).ok_or("Cua 应用包结构不完整")?;
            signer.args(["--deep", "-R=identifier \"com.trycua.driver\" and anchor apple generic and certificate leaf[subject.OU] = \"YCK386LBJ7\""]).arg(bundle);
        }
    }
    let signature =
        tokio::time::timeout(Duration::from_secs(10), signer.kill_on_drop(true).output())
            .await
            .map_err(|_| "签名验证超时")?
            .map_err(error)?;
    if !signature.status.success() {
        return Err("macOS 插件签名验证失败".into());
    }
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(file)
            .arg("--version")
            .env_clear()
            .env("HOME", isolated)
            .env("TMPDIR", isolated)
            .current_dir(isolated)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "版本探测超时")?
    .map_err(error)?;
    if !output.status.success()
        || String::from_utf8_lossy(&output.stdout).trim()
            != format!("{} {}", id.key(), release.version)
    {
        return Err("插件版本探测失败".into());
    }
    Ok(())
}
