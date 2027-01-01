//! Pinned release checks and owner-triggered download/installation; never exposes a renderer-controlled URL, key,
//! installer argument or unverified executable. The release embeds trust material.
use crate::ipc::DesktopAppCore;
use serde::Serialize;
use std::{
    fs::File,
    io::{Read, Seek, Write},
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::{oneshot, Mutex};
use update_http::{redirect::Policy, Url};
use uuid::Uuid;

const MAX_UPDATE_BYTES: usize = 128 * 1024 * 1024;
const ENDPOINT: Option<&str> = option_env!("AGENTLINK_UPDATE_ENDPOINT");
const PUBLIC_KEY: Option<&str> = option_env!("AGENTLINK_UPDATE_PUBLIC_KEY");

#[derive(Default)]
pub struct UpdateState(Mutex<Option<CheckedUpdate>>);
struct CheckedUpdate {
    token: Uuid,
    update: Update,
    staged: Option<File>,
}

#[derive(Serialize)]
pub struct UpdateCheck {
    pub status: &'static str,
    pub current_version: String,
    pub channel: &'static str,
    pub latest_version: Option<String>,
    pub notes: Option<String>,
    pub token: Option<Uuid>,
    pub downloaded: bool,
}

fn https_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "升级地址格式无效".to_owned())?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("升级必须使用可信 HTTPS 地址".into());
    }
    Ok(url)
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn trusted_release(endpoint: &str, download: &str) -> Result<(), String> {
    let feed = https_url(endpoint)?;
    let artifact = https_url(download)?;
    if !same_origin(&feed, &artifact) {
        return Err("升级制品不属于预设发布服务".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    core: State<'_, Arc<DesktopAppCore>>,
    state: State<'_, UpdateState>,
) -> Result<UpdateCheck, String> {
    let mut slot = state.0.try_lock().map_err(|_| "升级检查或安装正在进行")?;

    let mut result = UpdateCheck {
        status: "not_configured",
        current_version: app.package_info().version.to_string(),
        channel: agentlink_transport::update::expected_channel(),
        latest_version: None,
        notes: None,
        token: None,
        downloaded: false,
    };
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        return Ok(result);
    }
    let (Some(endpoint), Some(key)) = (
        ENDPOINT.filter(|s| !s.trim().is_empty()),
        PUBLIC_KEY.filter(|s| !s.trim().is_empty()),
    ) else {
        return Ok(result);
    };
    core.update_network_allowed().map_err(|e| e.to_string())?;
    // A renderer reload or concurrent settings check must not discard a verified package.
    if let Some(checked) = slot.as_ref().filter(|item| item.staged.is_some()) {
        describe_available(&mut result, checked);
        return Ok(result);
    }
    let url = https_url(endpoint)?;
    let updater = app
        .updater_builder()
        .pubkey(key)
        .endpoints(vec![url])
        .map_err(|_| "升级服务配置无效")?
        // The updater follows native/environment proxy configuration, no
        // redirect-based bypass or TLS downgrade.
        .configure_client(|client| {
            client
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(10))
        })
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "升级服务配置无效")?;
    let update = tokio::time::timeout(Duration::from_secs(20), updater.check())
        .await
        .map_err(|_| "升级检查超时")?
        .map_err(|_| "无法检查升级，请确认网络或发布服务配置")?;
    core.update_network_allowed().map_err(|e| e.to_string())?;
    if let Some(update) = update {
        trusted_release(endpoint, update.download_url.as_str())?;
        agentlink_transport::update::validate_channel(
            update.raw_json["channel"].as_str().unwrap_or_default(),
        )
        .map_err(|e| e.to_string())?;
        let checked = CheckedUpdate {
            token: Uuid::new_v4(),
            update,
            staged: None,
        };
        describe_available(&mut result, &checked);
        *slot = Some(checked);
    } else {
        *slot = None;
        result.status = "up_to_date";
    }
    Ok(result)
}

fn describe_available(result: &mut UpdateCheck, checked: &CheckedUpdate) {
    result.status = "available";
    result.latest_version = Some(checked.update.version.clone());
    result.notes = checked
        .update
        .body
        .as_ref()
        .map(|notes| notes.chars().take(4000).collect());
    result.token = Some(checked.token);
    result.downloaded = checked.staged.is_some();
}

fn stage_verified(
    bytes: Vec<u8>,
    key: &str,
    signature: &str,
    version: &str,
) -> Result<File, String> {
    if bytes.len() > MAX_UPDATE_BYTES {
        return Err("升级包超过安全上限".into());
    }
    agentlink_transport::update::verify_signed_version(key, signature, version, &bytes)
        .map_err(|e| e.to_string())?;
    // Anonymous, owner-private, removed by the OS on close (also on crash).
    let mut file = tempfile::tempfile().map_err(|_| "无法暂存升级包")?;
    file.write_all(&bytes).map_err(|_| "无法暂存升级包")?;
    Ok(file)
}

fn read_verified(
    mut file: File,
    key: &str,
    signature: &str,
    version: &str,
) -> Result<Vec<u8>, String> {
    file.rewind().map_err(|_| "无法读取暂存升级包")?;
    let mut bytes = Vec::new();
    file.take(MAX_UPDATE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取暂存升级包")?;
    if bytes.len() > MAX_UPDATE_BYTES {
        return Err("升级包超过安全上限".into());
    }
    // Reverify the exact bytes immediately before handing them to the installer.
    agentlink_transport::update::verify_signed_version(key, signature, version, &bytes)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

#[tauri::command]
pub async fn download_update(
    app: AppHandle,
    core: State<'_, Arc<DesktopAppCore>>,
    state: State<'_, UpdateState>,
    token: Uuid,
) -> Result<(), String> {
    let mut slot = state.0.try_lock().map_err(|_| "升级检查或安装正在进行")?;
    let checked = slot
        .as_mut()
        .filter(|checked| checked.token == token)
        .ok_or("升级信息已失效，请重新检查")?;
    let endpoint = ENDPOINT.ok_or("升级服务未配置")?;
    trusted_release(endpoint, checked.update.download_url.as_str())?;
    core.update_network_allowed().map_err(|e| e.to_string())?;
    if checked.staged.is_some() {
        return Ok(());
    }
    let (limit_tx, mut limit_rx) = oneshot::channel();
    let mut limit_tx = Some(limit_tx);
    let mut received = 0usize;
    let progress_app = app.clone();
    let mut last_emit = None::<Instant>;
    let download = checked.update.download(
        move |chunk, total| {
            received = received.saturating_add(chunk);
            if received > MAX_UPDATE_BYTES || total.is_some_and(|n| n > MAX_UPDATE_BYTES as u64) {
                if let Some(sender) = limit_tx.take() {
                    let _ = sender.send(());
                }
            }
            let now = Instant::now();
            if last_emit.is_some_and(|last| now.duration_since(last) < Duration::from_millis(100))
                && total != Some(received as u64)
            {
                return;
            }
            last_emit = Some(now);
            let _ = progress_app.emit_to(
                "main",
                "desktop-update-progress",
                serde_json::json!({"token": token, "received": received, "total": total}),
            );
        },
        || {},
    );
    tokio::pin!(download);
    // A changed offline policy aborts the download without installing. The
    // byte limit also prevents a stale/malicious feed exhausting memory.
    let bytes = loop {
        tokio::select! { biased;
            Ok(()) = &mut limit_rx => return Err("升级包超过 128 MiB 安全上限".into()),
            value = &mut download => break value.map_err(|_| "下载安装包失败或签名验证失败")?,
            _ = tokio::time::sleep(Duration::from_millis(300)) => core.update_network_allowed().map_err(|e| e.to_string())?,
        }
    };
    let key = PUBLIC_KEY.ok_or("升级签名公钥未配置")?;
    let signature = checked.update.signature.clone();
    let version = checked.update.version.clone();
    let file =
        tokio::task::spawn_blocking(move || stage_verified(bytes, key, &signature, &version))
            .await
            .map_err(|_| "无法暂存升级包")??;
    core.update_network_allowed().map_err(|e| e.to_string())?;
    checked.staged = Some(file);
    Ok(())
}

#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    core: State<'_, Arc<DesktopAppCore>>,
    state: State<'_, UpdateState>,
    token: Uuid,
) -> Result<(), String> {
    let slot = state.0.try_lock().map_err(|_| "升级检查或安装正在进行")?;
    let checked = slot
        .as_ref()
        .filter(|item| item.token == token)
        .ok_or("升级信息已失效，请重新检查")?;
    let file = checked
        .staged
        .as_ref()
        .ok_or("请先下载更新")?
        .try_clone()
        .map_err(|_| "无法读取暂存升级包")?;
    let permit = core.begin_update().map_err(|e| e.to_string())?;
    let key = PUBLIC_KEY.ok_or("升级签名公钥未配置")?;
    let signature = checked.update.signature.clone();
    let version = checked.update.version.clone();
    let bytes = tokio::task::spawn_blocking(move || read_verified(file, key, &signature, &version))
        .await
        .map_err(|_| "无法读取暂存升级包")??;
    permit
        .prepare_idle_core()
        .await
        .map_err(|e| format!("共享核心尚未安全退出：{e}"))?;
    permit.recheck().map_err(|e| e.to_string())?;
    let update = checked.update.clone();
    tokio::task::spawn_blocking(move || update.install(bytes))
        .await
        .map_err(|_| "安装升级失败，未确认新版本已启动")?
        .map_err(|_| "安装升级失败，未确认新版本已启动")?;
    permit.restart_pending();
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verified_stage_roundtrip_rejects_wrong_version_and_modified_bytes() -> Result<(), String> {
        // Public sample only; unchanged signed fixture from agentlink-transport.
        const KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDNGQTQ1MUUwRDFBRDk4MUIKUldRYm1LM1I0RkdrUDNIUmtoQkpiMnB3UzVBWjU0eG9qNmFkcUxBVHpNUm5KRytJaFc5YjdaSUIK";
        const SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRYm1LM1I0RkdrUHphWDczU1hzRlhnQ3FIWE1Pd01OR3NKWnYzMkozOC9FQjJwZDVhZjJPVk42QmY3U2EwUXJOUE1XejhPQVY1bS9WMitNVnRpMmw2UGtJc2hBUHNadndzPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4Mzc1NzQyCWZpbGU6Zml4dHVyZS5iaW4JdmVyc2lvbjowLjIuMApzYkdLQkxscDJVNkV4THFXc2k2dW5WSm51bGpVY3p6dUVaQVN1YUNTVFdwNVU4RG1GT1MwaitnU05tSXRId2M4bDV1eEE3bFpMWXVEOXQzcTYrcmhBQT09Cg==";
        const PAYLOAD: &[u8] = b"devbridge synthetic release payload v0.2.0";
        assert!(stage_verified(PAYLOAD.to_vec(), KEY, SIGNATURE, "0.2.1").is_err());
        let mut file = stage_verified(PAYLOAD.to_vec(), KEY, SIGNATURE, "0.2.0")?;
        let copy = file.try_clone().map_err(|e| e.to_string())?;
        assert_eq!(read_verified(copy, KEY, SIGNATURE, "0.2.0")?, PAYLOAD);
        file.rewind()
            .and_then(|_| file.write_all(b"changed"))
            .map_err(|e| e.to_string())?;
        assert!(read_verified(file, KEY, SIGNATURE, "0.2.0").is_err());
        assert!(stage_verified(b"not a release".to_vec(), KEY, SIGNATURE, "0.2.0").is_err());
        Ok(())
    }
    #[test]
    fn release_url_must_keep_https_and_exact_origin() {
        let feed = "https://updates.example.com/latest.json";
        assert!(trusted_release(feed, "https://updates.example.com/v2/app.tar.gz").is_ok());
        for url in [
            "http://updates.example.com/app",
            "https://evil.example.com/app",
            "https://updates.example.com:8443/app",
            "https://user@updates.example.com/app",
            "https://updates.example.com/app#x",
        ] {
            assert!(trusted_release(feed, url).is_err());
        }
    }
}
