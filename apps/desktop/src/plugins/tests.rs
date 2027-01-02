//! Cross-module catalog, installation, recovery and platform contracts.
use super::artifacts::{
    extract_mirror, unpack_entry, unpack_release, valid_archive_path, verify_hash,
};
use super::catalog::{
    BROWSER_RELEASES, CUA_RELEASES, WINDOWS_BROWSER_RELEASES, WINDOWS_CUA_RELEASES,
};
use super::download::{source_plan, trusted_url};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::installation::install;
#[cfg(unix)]
use super::state::{ensure_layout, save_state};
use super::*;
#[cfg(unix)]
use std::fs;
use std::fs::File;

#[test]
fn only_explicit_https_distribution_hosts() -> Result<()> {
    for url in [
        "http://github.com/x",
        "https://github.com.evil.test/x",
        "https://user@github.com/x",
        "https://github.com:444/x",
        "https://registry.npmmirror.com/x",
    ] {
        assert!(!trusted_url(
            &reqwest::Url::parse(url).map_err(error)?,
            Source::Github,
            BROWSER_RELEASES[0]
        ));
    }
    assert!(trusted_url(
        &reqwest::Url::parse(PluginId::AgentBrowser.latest().github_url).map_err(error)?,
        Source::Github,
        BROWSER_RELEASES[0]
    ));
    assert!(trusted_url(
        &reqwest::Url::parse("https://cdn.npmmirror.com/x").map_err(error)?,
        Source::Mirror,
        BROWSER_RELEASES[0]
    ));
    assert!(!valid_archive_path(Path::new("../bad")));
    assert!(!valid_archive_path(Path::new("/bad")));
    assert!(!valid_archive_path(Path::new("C:\\bad")));
    assert!(valid_archive_path(Path::new("package/bin/agent-browser")));
    Ok(())
}
#[test]
fn automatic_source_prefers_the_verified_domestic_mirror() {
    for release in [
        BROWSER_RELEASES[0],
        WINDOWS_BROWSER_RELEASES[0],
        CUA_RELEASES[0],
        WINDOWS_CUA_RELEASES[0],
    ] {
        assert_eq!(
            source_plan(Source::Auto, release),
            (Source::Mirror, Some(Source::Github))
        );
        assert_eq!(source_plan(Source::Mirror, release), (Source::Mirror, None));
        assert_eq!(source_plan(Source::Github, release), (Source::Github, None));
        assert!(release.mirror.is_some());
    }
}

#[test]
#[ignore = "explicit local fixture: archived npm mirror files previously retrieved and independently hashed; never executes binaries"]
fn verified_agent_browser_mirror_archives_are_the_exact_upstream_entries() -> Result<()> {
    let root = std::env::var_os("AGENTLINK_AGENT_BROWSER_MIRROR_FIXTURES")
        .ok_or("缺少已核验镜像包目录")?;
    let root = PathBuf::from(root);
    let temp = tempfile::tempdir().map_err(error)?;
    for (release, name) in [
        (BROWSER_RELEASES[0], "cli-darwin-arm64-0.45.1.tgz"),
        (WINDOWS_BROWSER_RELEASES[0], "cli-win32-x64-msvc-0.45.1.tgz"),
    ] {
        let output = temp.path().join(release.entry);
        extract_mirror(&root.join(name), &output, release)?;
        verify_platform(&output, release)?;
    }
    Ok(())
}

#[test]
fn static_cua_mirror_only_accepts_its_own_origin_and_official_hash() -> Result<()> {
    for release in [CUA_RELEASES[0], WINDOWS_CUA_RELEASES[0]] {
        let mirror = release.mirror.ok_or("缺少 CUA 镜像")?;
        assert_eq!(mirror.sha, release.github_sha);
        assert!(mirror.npm_entry.is_none());
        assert!(trusted_url(
            &reqwest::Url::parse(mirror.url).map_err(error)?,
            Source::Mirror,
            release
        ));
        assert!(!trusted_url(
            &reqwest::Url::parse("https://cdn.npmmirror.com/plugin").map_err(error)?,
            Source::Mirror,
            release
        ));
        assert!(!trusted_url(
            &reqwest::Url::parse("https://dev.wiblog.cn.evil.test/plugin").map_err(error)?,
            Source::Mirror,
            release
        ));
        assert!(!trusted_url(
            &reqwest::Url::parse(mirror.url).map_err(error)?,
            Source::Mirror,
            BROWSER_RELEASES[0]
        ));
    }
    Ok(())
}

/// Both archives must first have been independently fetched from the
/// actual mirror. The Mac test also performs the normal native signature
/// and version-only probe, isolated from existing plugin state.
#[tokio::test]
#[ignore = "independently downloaded actual website CUA archives; isolated signature/version probe on Mac only"]
async fn verified_cua_original_mirror_archives_match_and_unpack() -> Result<()> {
    let root =
        PathBuf::from(std::env::var_os("AGENTLINK_CUA_MIRROR_FIXTURES").ok_or("缺少独立回读原包")?);
    // Use the supplied owner-private fixture root for the extraction as
    // well; Windows package validation rejects shared writable ancestors
    // even on a Mac fixture (e.g. the POSIX /tmp tree).
    let workspace = tempfile::tempdir_in(&root).map_err(error)?;
    for (release, name) in [
        (
            CUA_RELEASES[0],
            "cua-driver-rs-0.87.0-darwin-arm64-cli.tar.gz",
        ),
        (
            WINDOWS_CUA_RELEASES[0],
            "cua-driver-rs-0.87.0-windows-x86_64-cli.zip",
        ),
    ] {
        let content = workspace.path().join(release.platform);
        private_dir(&content, true)?;
        unpack_release(
            &root.join(name),
            &content,
            PluginId::CuaDriver,
            release,
            Source::Mirror,
        )?;
        verify_platform(&content.join(release.entry), release)?;
        assert!(content.join("LICENSE").is_file());
        assert!(content.join("THIRD_PARTY_NOTICES.md").is_file());
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if release.platform == "darwin-aarch64" {
            let isolated = tempfile::tempdir_in(workspace.path()).map_err(error)?;
            probe_version(
                &content.join(release.entry),
                isolated.path(),
                PluginId::CuaDriver,
                release,
            )
            .await?;
        }
    }
    Ok(())
}
#[test]
#[cfg(unix)]
fn local_state_is_private_atomic_and_serialized() -> Result<()> {
    let temp = tempfile::tempdir().map_err(error)?;
    let dir = temp.path().join("plugins").join("agent-browser");
    assert!(read_state(&dir, PluginId::AgentBrowser)?
        .current_version
        .is_none());
    ensure_layout(&dir)?;
    let lock = lock_dir(&dir)?;
    assert!(lock_dir(&dir).is_err());
    save_state(
        &dir,
        &Installed {
            enabled: false,
            current_version: Some(PluginId::AgentBrowser.latest().version.into()),
            previous_version: None,
            ..Installed::default()
        },
    )?;
    assert_eq!(
        read_state(&dir, PluginId::AgentBrowser)?
            .current_version
            .as_deref(),
        Some(PluginId::AgentBrowser.latest().version)
    );
    drop(lock);
    assert!(lock_dir(&dir).is_ok());
    let other = temp.path().join("external");
    fs::create_dir(&other).map_err(error)?;
    std::os::unix::fs::symlink(other, dir.join("unsafe")).map_err(error)?;
    assert!(private_dir(&dir.join("unsafe"), false).is_err());
    Ok(())
}
#[test]
fn invalid_archive_and_bad_digest_are_rejected() -> Result<()> {
    let temp = tempfile::tempdir().map_err(error)?;
    let archive = temp.path().join("bad.tar.gz");
    let output = temp.path().join("entry");
    let f = File::create(&archive).map_err(error)?;
    let enc = flate2::write::GzEncoder::new(f, flate2::Compression::default());
    let mut builder = tar::Builder::new(enc);
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header
        .set_path("package/bin/agent-browser")
        .map_err(error)?;
    header.set_link_name("/tmp/external").map_err(error)?;
    header.set_size(0);
    header.set_mode(0o777);
    header.set_cksum();
    builder.append(&header, std::io::empty()).map_err(error)?;
    builder
        .into_inner()
        .map_err(error)?
        .finish()
        .map_err(error)?;
    assert!(unpack_entry(&archive, &output, "package/bin/agent-browser").is_err());
    assert!(!output.exists());
    assert!(verify_hash(&archive, PluginId::AgentBrowser.latest().entry_sha).is_err());
    Ok(())
}

#[test]
fn verified_windows_cua_catalog_preserves_official_binaries_and_exact_mirror() {
    let r = WINDOWS_CUA_RELEASES[0];
    assert_eq!(r.entry, windows_cua::ENTRY);
    assert_ne!(r.github_sha, r.entry_sha);
    assert_eq!(r.version, "0.87.0");
    assert_eq!(
        r.mirror.map(|m| (m.sha, m.npm_entry)),
        Some((r.github_sha, None))
    );
    assert_ne!(r.entry, windows_browser_package::ENTRY);
    assert_eq!(r.platform, "windows-x86_64");
    assert!(r.github_url.ends_with("windows-x86_64-cli.zip"));
}
#[test]
fn windows_browser_catalog_records_only_the_known_unsigned_package() {
    let release = WINDOWS_BROWSER_RELEASES[0];
    assert_eq!(release.platform, "windows-x86_64");
    assert_eq!(release.entry, windows_browser_package::ENTRY);
    assert_eq!(release.github_sha, release.entry_sha);
    assert_eq!(
        release.mirror.map(|m| m.npm_entry),
        Some(Some("package/bin/agent-browser.exe"))
    );
}

#[tokio::test]
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
#[ignore = "Explicit local confirmation for the official unsigned executable; isolated real GitHub download and version-only probe"]
async fn native_windows_browser_private_install_and_probe() -> Result<()> {
    let temp = tempfile::tempdir().map_err(error)?;
    let data =
        agentlink_storage::ensure_private_directory(&temp.path().join("desktop")).map_err(error)?;
    let core = DesktopAppCore::with_store_and_dir(
        crate::ipc::SameUserIpcGuard::with_owner("plugin-fixture"),
        data,
        &agentlink_identity::MemoryCredentialStore::new(),
    )
    .map_err(error)?;
    let id = PluginId::AgentBrowser;
    assert!(id.unsigned_windows_browser());
    assert!(!core.plugins.root()?.exists());
    core.update_network_policy("plugin-fixture", NetworkPolicy::Auto)
        .map_err(error)?;
    let row = apply(&core, id, Operation::Install, Some(Source::Github)).await?;
    assert_eq!(row.current_version.as_deref(), Some(id.latest().version));
    assert_eq!(row.last_received, Some(windows_browser_package::SIZE));
    assert!(!row.enabled);
    assert!(row.unsigned_package_confirmation);
    assert!(row.enable_unavailable_reason.is_none());
    assert!(row.health_error.is_none());
    let dir = core.plugins.root()?.join(id.key());
    let path = checked_entry(&dir, id.latest())?;
    verify_platform(&path, id.latest())?;
    assert!(core.plugins.enabled_browser()?.is_none());
    if managed_browser_available() {
        let enabled = apply(&core, id, Operation::Enable, None).await?;
        assert!(enabled.enabled);
        assert!(enabled.enable_unavailable_reason.is_none());
        assert!(core.plugins.enabled_browser()?.is_some());
        assert!(apply(&core, id, Operation::Uninstall, None).await.is_err());
        let disabled = apply(&core, id, Operation::Disable, None).await?;
        assert!(!disabled.enabled);
        assert!(core.plugins.enabled_browser()?.is_none());
    }
    let removed = apply(&core, id, Operation::Uninstall, None).await?;
    assert!(removed.current_version.is_none());
    assert!(!path.exists());
    Ok(())
}

#[tokio::test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
async fn cancelled_install_preserves_uninstalled_state() -> Result<()> {
    let temp = tempfile::tempdir().map_err(error)?;
    let core = DesktopAppCore::with_store_and_dir(
        crate::ipc::SameUserIpcGuard::with_owner("fixture"),
        temp.path().join("desktop"),
        &agentlink_identity::MemoryCredentialStore::new(),
    )
    .map_err(error)?;
    let id = PluginId::AgentBrowser;
    let dir = core.plugins.root()?.join(id.key());
    ensure_layout(&dir)?;
    let (_guard, mut rx) = core.plugins.admit(id)?;
    assert!(core.plugins.admit(id).is_err());
    core.plugins.cancel(id)?;
    assert!(install(
        &core,
        &dir,
        id,
        Source::Github,
        &mut rx,
        &Installed::default()
    )
    .await
    .is_err());
    assert!(read_state(&dir, id)?.current_version.is_none());
    assert!(!fs::read_dir(&dir)
        .map_err(error)?
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.file_name().to_string_lossy().starts_with("staging-")));
    Ok(())
}
#[tokio::test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
async fn interrupted_cua_preflight_blocks_replacement_and_uninstall() -> Result<()> {
    let temp = tempfile::tempdir().map_err(error)?;
    let core = DesktopAppCore::with_store_and_dir(
        crate::ipc::SameUserIpcGuard::with_owner("fixture"),
        temp.path().join("desktop"),
        &agentlink_identity::MemoryCredentialStore::new(),
    )
    .map_err(error)?;
    let id = PluginId::CuaDriver;
    let dir = core.plugins.root()?.join(id.key());
    ensure_layout(&dir)?;
    save_state(
        &dir,
        &Installed {
            current_version: Some(id.latest().version.into()),
            preflight_pending: true,
            ..Installed::default()
        },
    )?;
    assert!(core.plugins.row(id)?.management_blocked);
    assert!(apply(&core, id, Operation::Uninstall, None).await.is_err());
    assert!(apply(&core, id, Operation::Update, Some(Source::Github))
        .await
        .is_err());
    assert!(read_state(&dir, id)?.preflight_pending);
    Ok(())
}
#[tokio::test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[ignore = "Explicit real public pinned plugin sources; isolated temporary fixture"]
async fn native_private_install_both_sources_and_cua() -> Result<()> {
    let temp = tempfile::tempdir().map_err(error)?;
    let core = DesktopAppCore::with_store_and_dir(
        crate::ipc::SameUserIpcGuard::with_owner("plugin-fixture"),
        temp.path().join("desktop"),
        &agentlink_identity::MemoryCredentialStore::new(),
    )
    .map_err(error)?;
    let id = PluginId::AgentBrowser;
    assert!(core.plugins.row(id)?.current_version.is_none());
    assert!(!core.plugins.root()?.exists());
    core.update_network_policy("plugin-fixture", NetworkPolicy::Offline)
        .map_err(error)?;
    assert!(apply(&core, id, Operation::Install, Some(Source::Github))
        .await
        .is_err());
    assert!(core.plugins.row(id)?.current_version.is_none());
    core.update_network_policy("plugin-fixture", NetworkPolicy::Auto)
        .map_err(error)?;
    for source in [Source::Github, Source::Mirror] {
        let row = apply(&core, id, Operation::Install, Some(source)).await?;
        assert_eq!(
            row.current_version.as_deref(),
            Some(PluginId::AgentBrowser.latest().version)
        );
        assert!(!row.enabled);
        assert!(row.last_received.is_some_and(|n| n > 0));
        assert!(core.plugins.enabled_browser()?.is_none());
        let enabled = apply(&core, id, Operation::Enable, None).await?;
        assert!(enabled.enabled);
        assert!(core.plugins.enabled_browser()?.is_some());
        assert!(apply(&core, id, Operation::Uninstall, None).await.is_err());
        let disabled = apply(&core, id, Operation::Disable, None).await?;
        assert!(!disabled.enabled);
        assert!(core.plugins.enabled_browser()?.is_none());
        assert!(apply(&core, id, Operation::Uninstall, None)
            .await?
            .current_version
            .is_none());
    }
    let cua = PluginId::CuaDriver;
    let installed = apply(&core, cua, Operation::Install, Some(Source::Github)).await?;
    assert_eq!(
        installed.current_version.as_deref(),
        Some(PluginId::CuaDriver.latest().version)
    );
    assert!(!installed.enabled);
    assert!(apply(&core, cua, Operation::Enable, None).await.is_err());
    assert!(apply(&core, cua, Operation::Uninstall, None)
        .await?
        .current_version
        .is_none());
    Ok(())
}

#[test]
fn approval_plugins_fail_closed_for_missing_installation() -> Result<()> {
    use agentlink_domain::Capability;
    use std::collections::BTreeSet;
    let temp = tempfile::tempdir().map_err(error)?;
    let manager = PluginManager::new(Some(temp.path().join("plugins")));
    let requested = BTreeSet::from([
        Capability::Browser,
        Capability::Computer,
        Capability::FileRead,
    ]);
    let blocks = manager.approval_blocks(&requested);
    assert_eq!(blocks.len(), 2);
    assert_eq!(
        blocks.get(&Capability::Browser).map(String::as_str),
        Some("not_installed")
    );
    assert_eq!(
        blocks.get(&Capability::Computer).map(String::as_str),
        Some("not_installed")
    );
    assert!(!blocks.contains_key(&Capability::FileRead));
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn approval_browser_requires_enabled_and_healthy_installation() -> Result<()> {
    use agentlink_domain::Capability;
    use std::collections::BTreeSet;
    let temp = tempfile::tempdir().map_err(error)?;
    let manager = PluginManager::new(Some(temp.path().join("plugins")));
    let id = PluginId::AgentBrowser;
    let dir = manager.root()?.join(id.key());
    ensure_layout(&dir)?;
    let request = BTreeSet::from([Capability::Browser]);
    let release = id.latest();
    let state = Installed {
        current_version: Some(release.version.into()),
        enabled: false,
        ..Installed::default()
    };
    save_state(&dir, &state)?;
    assert_eq!(
        manager
            .approval_blocks(&request)
            .get(&Capability::Browser)
            .map(String::as_str),
        Some("unavailable")
    );
    // A synthetic private entry verifies the installed-but-disabled inventory
    // state only. It is never executed, nor used as a verified runtime driver.
    let versions = dir.join("versions");
    private_dir(&versions, true)?;
    private_dir(&versions.join(release.version), true)?;
    let entry_dir = super::state::version_path(&dir, release);
    private_dir(&entry_dir, true)?;
    let entry = entry_dir.join(release.entry);
    fs::write(&entry, b"test inventory only").map_err(error)?;
    assert_eq!(
        manager
            .approval_blocks(&request)
            .get(&Capability::Browser)
            .map(String::as_str),
        Some("not_enabled")
    );
    fs::remove_file(&entry).map_err(error)?;
    assert_eq!(
        manager
            .approval_blocks(&request)
            .get(&Capability::Browser)
            .map(String::as_str),
        Some("unavailable")
    );
    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn approval_cua_requires_the_existing_scoped_enable_switch() -> Result<()> {
    use agentlink_domain::Capability;
    use std::collections::BTreeSet;
    let temp = tempfile::tempdir().map_err(error)?;
    let manager = PluginManager::new(Some(temp.path().join("plugins")));
    let id = PluginId::CuaDriver;
    let dir = manager.root()?.join(id.key());
    ensure_layout(&dir)?;
    let release = id.latest();
    save_state(
        &dir,
        &Installed {
            current_version: Some(release.version.into()),
            ..Installed::default()
        },
    )?;
    let versions = dir.join("versions");
    private_dir(&versions, true)?;
    private_dir(&versions.join(release.version), true)?;
    let entry_dir = super::state::version_path(&dir, release);
    private_dir(&entry_dir, true)?;
    let entry = entry_dir.join(release.entry);
    let mut parent = entry_dir;
    for component in Path::new(release.entry)
        .parent()
        .ok_or("missing entry parent")?
        .components()
    {
        parent.push(component);
        private_dir(&parent, true)?;
    }
    // Inventory metadata only. Never start this synthetic file.
    fs::write(entry, b"inventory fixture").map_err(error)?;
    let requested = BTreeSet::from([Capability::Computer]);
    assert_eq!(
        manager
            .approval_blocks(&requested)
            .get(&Capability::Computer)
            .map(String::as_str),
        Some("window_not_selected")
    );
    Ok(())
}
