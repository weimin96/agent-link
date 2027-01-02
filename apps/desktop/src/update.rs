//! Pinned release checks and owner-triggered download/installation; never exposes a renderer-controlled URL, key,
//! installer argument or unverified executable. The release embeds trust material.
use crate::ipc::DesktopAppCore;
use serde::Serialize;
use std::{
    fs::File,
    io::{Read, Seek},
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::{io::AsyncWriteExt, sync::Mutex};
use update_http::{
    header::{HeaderValue, ACCEPT},
    redirect::Policy,
    Url,
};
use uuid::Uuid;

const MAX_UPDATE_BYTES: usize = agentlink_transport::update::MAX_ARTIFACT_BYTES;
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

// Only the owner-reviewed public repository publishes official updates. A
// mirror is a transport fallback, never a trusted source of metadata/signatures.
const GITHUB_REPOSITORY: &str = "https://github.com/weimin96/agent-link";
const DOWNLOAD_MIRRORS: &[&str] = &[
    "https://api.gitproxy.dev/",
    "https://fastgit.cc/",
    "https://gh-proxy.com/",
];
const GITHUB_ASSET_HOSTS: &[&str] = &[
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

fn release_version(raw: &str) -> Result<semver::Version, String> {
    let v = semver::Version::parse(raw).map_err(|_| "升级版本无效".to_owned())?;
    if !v.pre.is_empty()
        || !v.build.is_empty()
        || v.to_string() != raw
        || [v.major, v.minor, v.patch]
            .into_iter()
            .any(|n| n > 999_999_999)
    {
        return Err("升级版本无效".into());
    }
    Ok(v)
}

fn release_url(version: &str, os: &str, arch: &str) -> Result<Url, String> {
    release_version(version)?;
    let suffix = match (os, arch) {
        ("macos", "aarch64") => "macos-arm64.app.tar.gz",
        ("windows", "x86_64") => "windows-x64-setup.exe",
        _ => return Err("此平台不支持桌面自动升级".into()),
    };
    https_url(&format!(
        "{GITHUB_REPOSITORY}/releases/download/v{version}/AgentLink-{version}-{suffix}"
    ))
}

fn trusted_release(download: &str, version: &str, os: &str, arch: &str) -> Result<Url, String> {
    let expected = release_url(version, os, arch)?;
    let actual = https_url(download)?;
    if actual != expected || download != expected.as_str() {
        return Err("升级制品不属于预设 GitHub 发行版本".into());
    }
    Ok(expected)
}

fn download_sources(canonical: &Url) -> Vec<Url> {
    std::iter::once(canonical.clone())
        .chain(
            DOWNLOAD_MIRRORS
                .iter()
                .filter_map(|prefix| Url::parse(&format!("{prefix}{canonical}")).ok()),
        )
        .collect()
}

fn approved_redirect(url: &Url) -> bool {
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    GITHUB_ASSET_HOSTS.contains(&host)
        || DOWNLOAD_MIRRORS.iter().any(|mirror| {
            Url::parse(mirror)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .as_deref()
                == Some(host)
        })
}

fn github_redirect_policy() -> Policy {
    Policy::custom(|attempt| {
        if attempt.previous().len() < 5 && approved_redirect(attempt.url()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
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
        trusted_release(
            update.download_url.as_str(),
            &update.version,
            std::env::consts::OS,
            std::env::consts::ARCH,
        )?;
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

fn update_client() -> update_http::ClientBuilder {
    // Tauri's check uses this same provider. Install it explicitly so this
    // client never depends on another request initializing process-wide TLS.
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Match the existing Tauri ring provider rather than introducing a
        // second cryptography backend solely for the download client.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    update_http::Client::builder()
        .user_agent(concat!("AgentLink/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
}

/// Preserve the Tauri updater's header, proxy and timeout semantics while
/// downloading directly into an owner-private file instead of its Vec API.
async fn stage_download(
    update: &Update,
    key: &str,
    mut report: impl FnMut(usize, Option<u64>),
) -> Result<File, String> {
    let canonical = trusted_release(
        update.download_url.as_str(),
        &update.version,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )?;
    // Never forward credentials, cookies or arbitrary feed headers to a proxy.
    // The official feed remains non-redirecting and supplies the exact signature.
    let mut client = update_client()
        .redirect(github_redirect_policy())
        .read_timeout(Duration::from_secs(20))
        .timeout(update.timeout.unwrap_or(Duration::from_secs(120)));
    if update.no_proxy {
        client = client.no_proxy();
    } else if let Some(proxy) = &update.proxy {
        client =
            client.proxy(update_http::Proxy::all(proxy.as_str()).map_err(|_| "升级代理配置无效")?);
    }
    let client = client.build().map_err(|_| "升级服务配置无效")?;
    for source in download_sources(&canonical) {
        report(0, None);
        let Ok(response) = client
            .get(source)
            .header(ACCEPT, HeaderValue::from_static("application/octet-stream"))
            .send()
            .await
        else {
            continue;
        };
        let Ok(file) = stage_response(response, MAX_UPDATE_BYTES, &mut report).await else {
            continue;
        };
        let key = key.to_owned();
        let signature = update.signature.clone();
        let version = update.version.clone();
        match tokio::task::spawn_blocking(move || stage_verified(file, &key, &signature, &version))
            .await
        {
            Ok(Ok(file)) => return Ok(file),
            Ok(Err(_)) => continue, // corrupt mirror content is never stored or executed
            Err(_) => return Err("无法验证升级包".into()),
        }
    }
    Err("所有 GitHub 下载源不可用或签名校验失败".into())
}

async fn stage_response(
    mut response: update_http::Response,
    limit: usize,
    mut report: impl FnMut(usize, Option<u64>),
) -> Result<File, String> {
    if !response.status().is_success() {
        return Err("下载安装包失败".into());
    }
    let total = response.content_length();
    if total.is_some_and(|n| n > limit as u64) {
        return Err("升级包超过 128 MiB 安全上限".into());
    }
    // Anonymous, owner-private, removed on last OS handle close even on
    // cancellation or failure. Each chunk is bounded before writing.
    let file = tempfile::tempfile().map_err(|_| "无法暂存升级包")?;
    let mut file = tokio::fs::File::from_std(file);
    let mut received = 0usize;
    while let Some(chunk) = response.chunk().await.map_err(|_| "下载安装包失败")? {
        received = received
            .checked_add(chunk.len())
            .filter(|&n| n <= limit)
            .ok_or("升级包超过 128 MiB 安全上限")?;
        file.write_all(&chunk).await.map_err(|_| "无法暂存升级包")?;
        report(received, total);
    }
    if total.is_some_and(|n| n != received as u64) {
        return Err("升级包下载长度不一致".into());
    }
    file.flush().await.map_err(|_| "无法暂存升级包")?;
    Ok(file.into_std().await)
}

fn stage_verified(
    mut file: File,
    key: &str,
    signature: &str,
    version: &str,
) -> Result<File, String> {
    file.rewind().map_err(|_| "无法读取暂存升级包")?;
    agentlink_transport::update::verify_signed_version_reader(key, signature, version, &mut file)
        .map_err(|e| e.to_string())?;
    Ok(file)
}

fn read_verified(
    mut file: File,
    key: &str,
    signature: &str,
    version: &str,
) -> Result<Vec<u8>, String> {
    file.rewind().map_err(|_| "无法读取暂存升级包")?;
    // Tauri currently requires an AsRef<[u8]> for install. Read precisely the
    // bounded file size once rather than repeatedly growing a large Vec.
    let len = file.metadata().map_err(|_| "无法读取暂存升级包")?.len();
    if len > MAX_UPDATE_BYTES as u64 {
        return Err("升级包超过安全上限".into());
    }
    let mut bytes = vec![0; len as usize];
    file.read_exact(&mut bytes)
        .map_err(|_| "无法读取暂存升级包")?;
    if file.read(&mut [0u8; 1]).map_err(|_| "无法读取暂存升级包")? != 0 {
        return Err("暂存升级包长度已变化".into());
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
    let key = PUBLIC_KEY.ok_or("升级签名公钥未配置")?;
    trusted_release(
        checked.update.download_url.as_str(),
        &checked.update.version,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )?;
    core.update_network_allowed().map_err(|e| e.to_string())?;
    if checked.staged.is_some() {
        return Ok(());
    }
    let progress_app = app.clone();
    let mut last_emit = None::<Instant>;
    let download = stage_download(&checked.update, key, move |received, total| {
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
    });
    tokio::pin!(download);
    // A changed offline policy cancels the in-flight network/file stage.
    // The anonymous file is dropped and never marked downloaded on failure.
    let file = loop {
        tokio::select! { biased;
            value = &mut download => break value?,
            _ = tokio::time::sleep(Duration::from_millis(300)) => core.update_network_allowed().map_err(|e| e.to_string())?,
        }
    };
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
    use std::io::Write;
    fn fixture_file(data: &[u8]) -> Result<File, String> {
        let mut file = tempfile::tempfile().map_err(|e| e.to_string())?;
        file.write_all(data).map_err(|e| e.to_string())?;
        Ok(file)
    }
    #[test]
    fn verified_stage_roundtrip_rejects_wrong_version_and_modified_bytes() -> Result<(), String> {
        // Public sample only; unchanged signed fixture from agentlink-transport.
        const KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDNGQTQ1MUUwRDFBRDk4MUIKUldRYm1LM1I0RkdrUDNIUmtoQkpiMnB3UzVBWjU0eG9qNmFkcUxBVHpNUm5KRytJaFc5YjdaSUIK";
        const SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRYm1LM1I0RkdrUHphWDczU1hzRlhnQ3FIWE1Pd01OR3NKWnYzMkozOC9FQjJwZDVhZjJPVk42QmY3U2EwUXJOUE1XejhPQVY1bS9WMitNVnRpMmw2UGtJc2hBUHNadndzPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4Mzc1NzQyCWZpbGU6Zml4dHVyZS5iaW4JdmVyc2lvbjowLjIuMApzYkdLQkxscDJVNkV4THFXc2k2dW5WSm51bGpVY3p6dUVaQVN1YUNTVFdwNVU4RG1GT1MwaitnU05tSXRId2M4bDV1eEE3bFpMWXVEOXQzcTYrcmhBQT09Cg==";
        const PAYLOAD: &[u8] = b"devbridge synthetic release payload v0.2.0";
        assert!(stage_verified(fixture_file(PAYLOAD)?, KEY, SIGNATURE, "0.2.1").is_err());
        let mut file = stage_verified(fixture_file(PAYLOAD)?, KEY, SIGNATURE, "0.2.0")?;
        let copy = file.try_clone().map_err(|e| e.to_string())?;
        assert_eq!(read_verified(copy, KEY, SIGNATURE, "0.2.0")?, PAYLOAD);
        file.rewind()
            .and_then(|_| file.write_all(b"changed"))
            .map_err(|e| e.to_string())?;
        assert!(read_verified(file, KEY, SIGNATURE, "0.2.0").is_err());
        assert!(stage_verified(fixture_file(b"not a release")?, KEY, SIGNATURE, "0.2.0").is_err());
        Ok(())
    }
    #[tokio::test]
    async fn download_response_stages_chunks_without_accepting_a_larger_or_incomplete_body(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn fixture_response(
            raw: &'static [u8],
        ) -> Result<update_http::Response, Box<dyn std::error::Error>> {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            tokio::spawn(async move {
                if let Ok((mut socket, _)) = listener.accept().await {
                    let mut request = [0u8; 1024];
                    let _ = socket.read(&mut request).await;
                    let _ = socket.write_all(raw).await;
                }
            });
            // This loopback fixture tests the file stage, not the production
            // admission path (which requires exact trusted HTTPS origin).
            Ok(update_client()
                .no_proxy()
                .build()?
                .get(format!("http://{addr}/synthetic"))
                .send()
                .await?)
        }
        let mut observed = Vec::new();
        let mut file = stage_response(
            fixture_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").await?,
            5,
            |n, total| observed.push((n, total)),
        ).await?;
        file.rewind()?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        assert_eq!(data, b"abcde");
        assert_eq!(observed.last(), Some(&(5, None)));
        for raw in [
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\nabcdef\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nabc"[..],
            &b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
        ] {
            assert!(stage_response(fixture_response(raw).await?, 5, |_,_| {}).await.is_err());
        }
        Ok(())
    }
    #[test]
    fn official_release_uses_exact_repository_version_and_platform() {
        let github = "https://github.com/weimin96/agent-link/releases/download/v0.2.2/AgentLink-0.2.2-macos-arm64.app.tar.gz";
        let canonical = trusted_release(github, "0.2.2", "macos", "aarch64").unwrap();
        assert_eq!(download_sources(&canonical).len(), 4);
        assert_eq!(download_sources(&canonical)[0].as_str(), github);
        assert!(trusted_release("https://github.com/weimin96/agent-link/releases/download/v0.2.2/AgentLink-0.2.2-windows-x64-setup.exe","0.2.2","windows","x86_64").is_ok());
        for url in [
            "http://github.com/weimin96/agent-link/releases/download/v0.2.2/AgentLink-0.2.2-macos-arm64.app.tar.gz",
            "https://evil.example.com/app",
            "https://dev.wiblog.cn/updates/app.tar.gz",
            "https://github.com/another/agent-link/releases/download/v0.2.2/AgentLink-0.2.2-macos-arm64.app.tar.gz",
            "https://github.com/weimin96/agent-link/releases/download/v0.2.1/AgentLink-0.2.1-macos-arm64.app.tar.gz",
        ] {
            assert!(trusted_release(url,"0.2.2","macos","aarch64").is_err());
        }
        assert!(trusted_release(
            &format!("{github}?redirect=evil"),
            "0.2.2",
            "macos",
            "aarch64"
        )
        .is_err());
        assert!(trusted_release(github, "0.2.2", "windows", "x86_64").is_err());
        assert!(release_url("0.2.2-alpha", "macos", "aarch64").is_err());
    }
    #[test]
    fn redirects_are_bounded_to_https_release_and_mirror_hosts() {
        for good in [
            "https://release-assets.githubusercontent.com/object?token=x",
            "https://api.gitproxy.dev/file",
            "https://fastgit.cc/file",
        ] {
            assert!(approved_redirect(&Url::parse(good).unwrap()));
        }
        for bad in [
            "http://release-assets.githubusercontent.com/file",
            "https://github.com.evil.test/file",
            "https://127.0.0.1/file",
            "https://github.com:8443/file",
            "https://secret@github.com/file",
            "https://github.com/file#fragment",
        ] {
            assert!(!approved_redirect(&Url::parse(bad).unwrap()));
        }
    }
}
