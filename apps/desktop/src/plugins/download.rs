//! Distribution host, redirect, transport-only fallback and transfer limits.
use super::catalog::{Release, Source, MAX_BYTES};
use super::{error, Result};
use crate::ipc::DesktopAppCore;
use agentlink_transport::update::release_client;
use std::path::Path;
use tokio::sync::watch;

pub(super) struct FetchError {
    pub(super) reason: String,
    pub(super) fallback: bool,
}
fn fatal(reason: impl Into<String>) -> FetchError {
    FetchError {
        reason: reason.into(),
        fallback: false,
    }
}
fn unavailable(reason: impl Into<String>) -> FetchError {
    FetchError {
        reason: reason.into(),
        fallback: true,
    }
}
pub(super) fn trusted_url(url: &reqwest::Url, source: Source, release: Release) -> bool {
    let hosts: &[&str] = match source {
        Source::Github => &["github.com", "release-assets.githubusercontent.com"],
        Source::Mirror => release.mirror.map_or(&[], |m| m.hosts),
        Source::Auto => &[],
    };
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.host_str().is_some_and(|h| hosts.contains(&h))
}
pub(super) fn cancelled(rx: &watch::Receiver<bool>) -> Result<()> {
    if *rx.borrow() {
        Err("安装已取消".into())
    } else {
        Ok(())
    }
}
pub(super) async fn fetch(
    core: &DesktopAppCore,
    release: Release,
    source: Source,
    path: &Path,
    rx: &mut watch::Receiver<bool>,
) -> std::result::Result<(), FetchError> {
    let policy = core
        .current_config()
        .map_err(|e| fatal(e.to_string()))?
        .network_policy;
    let client = release_client(policy).map_err(|e| fatal(e.to_string()))?;
    let raw = match source {
        Source::Github => release.github_url,
        Source::Mirror => {
            release
                .mirror
                .ok_or_else(|| fatal("当前插件未配置此下载源"))?
                .url
        }
        Source::Auto => return Err(fatal("无效下载源")),
    };
    core.plugins
        .progress("downloading", Some(source), 0, None)
        .map_err(fatal)?;
    let mut url = reqwest::Url::parse(raw).map_err(|_| fatal("无效下载源"))?;
    let mut redirects = 0;
    let mut response = loop {
        cancelled(rx).map_err(fatal)?;
        core.update_network_allowed()
            .map_err(|e| fatal(e.to_string()))?;
        if !trusted_url(&url, source, release) {
            return Err(fatal("未批准的下载跳转"));
        }
        let result = tokio::select! {
            _=rx.changed()=>return Err(fatal("安装已取消")),
            response=client.get(url.clone()).send()=>response,
        };
        let response = result.map_err(|e| {
            if e.is_timeout() {
                unavailable("下载源连接超时")
            } else {
                fatal("下载连接失败（可能涉及 TLS 或代理策略，未自动切源）")
            }
        })?;
        if response.status().is_redirection() {
            redirects += 1;
            if redirects > 3 {
                return Err(fatal("下载跳转次数超限"));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| fatal("下载跳转缺少目标"))?;
            url = url.join(location).map_err(|_| fatal("无效下载跳转"))?;
            continue;
        }
        if !response.status().is_success() {
            return Err(
                if matches!(response.status().as_u16(), 404 | 410 | 502 | 503 | 504) {
                    unavailable(format!("下载源不可用：HTTP {}", response.status().as_u16()))
                } else {
                    fatal(format!("下载源拒绝：HTTP {}", response.status().as_u16()))
                },
            );
        }
        break response;
    };
    let total = response.content_length();
    if total.is_some_and(|n| n > MAX_BYTES) {
        return Err(fatal("插件下载超限"));
    }
    let mut out = tokio::fs::File::create(path)
        .await
        .map_err(|e| fatal(error(e)))?;
    use tokio::io::AsyncWriteExt;
    let mut received = 0u64;
    loop {
        cancelled(rx).map_err(fatal)?;
        core.update_network_allowed()
            .map_err(|e| fatal(e.to_string()))?;
        let chunk = tokio::select! {
            _=rx.changed()=>return Err(fatal("安装已取消")),
            chunk=response.chunk()=>chunk,
        }
        .map_err(|e| {
            if e.is_timeout() {
                unavailable("下载超时")
            } else {
                fatal("下载数据中断")
            }
        })?;
        let Some(chunk) = chunk else {
            break;
        };
        received = received
            .checked_add(chunk.len() as u64)
            .filter(|n| *n <= MAX_BYTES)
            .ok_or_else(|| fatal("插件下载超限"))?;
        out.write_all(&chunk).await.map_err(|e| fatal(error(e)))?;
        core.plugins
            .progress("downloading", Some(source), received, total)
            .map_err(fatal)?;
    }
    out.sync_all().await.map_err(|e| fatal(error(e)))?;
    if total.is_some_and(|n| n != received) {
        return Err(fatal("下载量与响应声明不符"));
    }
    Ok(())
}
/// Domestic mirrors are the default only when their exact bytes are pinned.
/// Explicit selections never switch, and integrity/TLS/policy failures still
/// terminate instead of silently taking a different source.
pub(super) fn source_plan(source: Source, release: Release) -> (Source, Option<Source>) {
    match source {
        Source::Auto if release.mirror.is_some() => (Source::Mirror, Some(Source::Github)),
        Source::Auto => (Source::Github, None),
        explicit => (explicit, None),
    }
}
