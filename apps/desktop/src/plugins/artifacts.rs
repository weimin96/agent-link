//! Bounded extraction and pinned artifact verification; never executes downloaded content.
use super::catalog::{PluginId, Release, Source, CUA_ENTRY, MAX_BYTES};
use super::state::open_regular_file;
use super::{error, windows_browser_package, windows_cua, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Component, Path},
};

pub(super) fn verify_hash(file: &Path, expected: &str) -> Result<()> {
    let meta = fs::symlink_metadata(file).map_err(error)?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_BYTES {
        return Err("插件文件格式或大小不符合要求".into());
    }
    let mut f = open_regular_file(file)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(error)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    if format!("{:x}", hasher.finalize()) != expected {
        return Err("插件 SHA-256 校验失败".into());
    }
    Ok(())
}
pub(super) fn valid_archive_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|p| matches!(p, Component::Normal(_)))
        && !path.to_string_lossy().contains(['\\', ':'])
}
pub(super) fn extract_mirror(archive: &Path, entry: &Path, release: Release) -> Result<()> {
    let mirror = release.mirror.ok_or("未配置镜像")?;
    let npm_entry = mirror.npm_entry.ok_or("无效 npm 插件格式")?;
    verify_hash(archive, mirror.sha)?;
    unpack_entry(archive, entry, npm_entry)?;
    verify_platform(entry, release)
}
pub(super) fn unpack_entry(archive: &Path, entry: &Path, expected: &str) -> Result<()> {
    let file = File::open(archive).map_err(error)?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut total = 0u64;
    let mut found = false;
    let mut count = 0usize;
    for item in tar.entries().map_err(error)? {
        let mut item = item.map_err(error)?;
        count += 1;
        let path = item.path().map_err(error)?.to_path_buf();
        let kind = item.header().entry_type();
        total = total.checked_add(item.size()).ok_or("解包大小超限")?;
        if count > 1024
            || total > MAX_BYTES
            || !valid_archive_path(&path)
            || (!kind.is_file() && !kind.is_dir())
        {
            return Err("插件压缩包存在不安全路径、链接或超限内容".into());
        }
        if path == Path::new(expected) {
            if found || !kind.is_file() {
                return Err("插件入口重复或类型错误".into());
            }
            let mut out = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(entry)
                .map_err(error)?;
            std::io::copy(&mut item, &mut out).map_err(error)?;
            out.sync_all().map_err(error)?;
            found = true;
        }
    }
    if !found {
        return Err("插件包缺少预期入口".into());
    }
    Ok(())
}
fn extract_cua(archive: &Path, content: &Path, release: Release) -> Result<()> {
    const FILES: &[&str] = &[
        "LICENSE",
        "THIRD_PARTY_NOTICES.md",
        "CuaDriver.app/Contents/CodeResources",
        "CuaDriver.app/Contents/Info.plist",
        CUA_ENTRY,
        "CuaDriver.app/Contents/Helpers/cua-launch-helper",
        "CuaDriver.app/Contents/Resources/AppIcon.icns",
        "CuaDriver.app/Contents/_CodeSignature/CodeResources",
    ];
    verify_hash(archive, release.github_sha)?;
    let cua_root = format!("cua-driver-rs-{}-darwin-arm64-cli", release.version);
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(
        File::open(archive).map_err(error)?,
    ));
    let mut found = std::collections::BTreeSet::new();
    let mut total = 0u64;
    let mut count = 0;
    for item in tar.entries().map_err(error)? {
        let mut item = item.map_err(error)?;
        count += 1;
        let path = item.path().map_err(error)?.to_path_buf();
        total = total.checked_add(item.size()).ok_or("解包大小超限")?;
        if count > 64 || total > MAX_BYTES || !valid_archive_path(&path) {
            return Err("Cua 压缩包不安全".into());
        }
        let rel = path.strip_prefix(&cua_root).map_err(|_| "Cua 包目录不符")?;
        let kind = item.header().entry_type();
        if kind.is_dir() {
            if !rel.as_os_str().is_empty() && !FILES.iter().any(|f| Path::new(f).starts_with(rel)) {
                return Err("Cua 包存在非预期目录".into());
            }
            continue;
        }
        let name = rel.to_str().ok_or("Cua 文件名不合法")?;
        if !kind.is_file() || !FILES.contains(&name) || !found.insert(name.to_owned()) {
            return Err("Cua 包存在非预期文件、链接或重复入口".into());
        }
        let dest = content.join(rel);
        let parent = dest.parent().ok_or("无效 Cua 路径")?;
        fs::create_dir_all(parent).map_err(error)?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&dest)
            .map_err(error)?;
        std::io::copy(&mut item, &mut file).map_err(error)?;
        file.sync_all().map_err(error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let executable =
                name == CUA_ENTRY || name == "CuaDriver.app/Contents/Helpers/cua-launch-helper";
            fs::set_permissions(
                &dest,
                fs::Permissions::from_mode(if executable { 0o700 } else { 0o600 }),
            )
            .map_err(error)?;
        }
    }
    if found.len() != FILES.len() {
        return Err("Cua 签名应用包文件不完整".into());
    }
    verify_platform(&content.join(CUA_ENTRY), release)
}
pub(super) fn verify_platform(file: &Path, release: Release) -> Result<()> {
    if release.platform == "windows-x86_64" && release.entry == windows_cua::ENTRY {
        return windows_cua::verify_files(file);
    }
    if release.platform == "windows-x86_64" && release.entry == windows_browser_package::ENTRY {
        let opened = open_regular_file(file)?;
        let size = opened.metadata().map_err(error)?.len();
        if size != windows_browser_package::SIZE {
            return Err("插件大小与内置版本记录不符".into());
        }
        windows_browser_package::verify_unsigned_amd64(opened, size).map_err(error)?;
        return verify_hash(file, release.entry_sha);
    }
    let mut header = [0u8; 8];
    File::open(file)
        .and_then(|mut f| f.read_exact(&mut header))
        .map_err(error)?;
    if header != [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01] {
        return Err("插件不是 macOS ARM64 原生入口".into());
    }
    verify_hash(file, release.entry_sha)
}
pub(super) fn unpack_release(
    package: &Path,
    content: &Path,
    id: PluginId,
    release: Release,
    source: Source,
) -> Result<()> {
    let entry = content.join(release.entry);
    match source {
        Source::Mirror => {
            let mirror = release.mirror.ok_or("未配置镜像")?;
            if mirror.npm_entry.is_some() {
                if id != PluginId::AgentBrowser {
                    return Err("无效 npm 插件格式".into());
                }
                return extract_mirror(package, &entry, release);
            }
            if mirror.sha != release.github_sha {
                return Err("镜像与官方原包摘要不符".into());
            }
        }
        Source::Github => {}
        Source::Auto => return Err("无效下载源".into()),
    }
    match id {
        PluginId::AgentBrowser => {
            verify_hash(package, release.github_sha)?;
            fs::rename(package, &entry).map_err(error)?;
            verify_platform(&entry, release)
        }
        PluginId::CuaDriver if release.platform == "windows-x86_64" => {
            windows_cua::extract(package, content)
        }
        PluginId::CuaDriver => extract_cua(package, content, release),
    }
}
