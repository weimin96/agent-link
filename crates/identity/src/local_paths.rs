//! One owner-local path policy for desktop, CLI, MCP and local daemon.
//! Brand changes do not rotate device identity or relocate existing data.
//! Discovery is read-only; only an explicit production initialization creates
//! a known, owner-private new layout. Unidentified directories are not adopted.
use crate::sqlite_vault::{init_dir, open_private, safe_metadata};
use agentlink_domain::{DomainError, ErrorCode};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const PROFILE_LOCK: &str = ".agentlink-profile-init-v1.lock";
const LEGACY_VAULT_SEEN: &str = ".agentlink-legacy-vault-v1";
// Stable markers from the published encrypted-vault layout, including fresh
// AgentLink profiles; exact byte matching protects against identity reset.
const LEGACY_VAULT_BYTES: &[u8] = b"DevBridge legacy encrypted vault observed v1\n";
const ISOLATED_LEGACY: &str = ".devbridge-keychain-era-isolated-v1";
const ISOLATED_BYTES: &[u8] = b"AgentLink independent profile; old DevBridge data retained v1\n";
const LEGACY_CONFIRMATION_REQUIRED: &str =
    "旧 DevBridge 本机记录存在，但无法区分旧凭据格式；可保留旧数据并明确创建独立新身份";
const MARKER: &str = ".devbridge-profile-v1";
const VAULT_MARKER: &str = ".devbridge-vault-initialized-v1";
const VAULT_BYTES: &[u8] = b"DevBridge encrypted identity vault initialized v1\n";
const MARKER_BYTES: &[u8] = b"DevBridge owner-local data layout v1 (AgentLink)\n";

#[derive(Clone, Debug)]
pub struct LocalPaths {
    pub app_root: PathBuf,
    pub desktop_dir: PathBuf,
    pub plugin_dir: PathBuf,
    pub workspace: PathBuf,
    pub credential_root: PathBuf,
    pub socket_path: PathBuf,
    pub protected: Vec<PathBuf>,
    pub legacy: bool,
    roots: Vec<PathBuf>,
    isolated_legacy: bool,
}
fn conflict(message: &'static str) -> DomainError {
    DomainError::new(ErrorCode::PermissionDenied, message)
}
fn unknown() -> DomainError {
    conflict("无法核实 AgentLink / DevBridge 本机数据目录归属；未修改任何数据")
}
fn overlaps() -> DomainError {
    conflict("检测到 AgentLink 与 DevBridge 两套本机数据目录；请先核实归属，未覆盖或重置设备身份")
}
fn metadata(path: &Path) -> Result<Option<fs::Metadata>, DomainError> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(unknown()),
    }
}
fn checked_directory(path: &Path) -> Result<bool, DomainError> {
    let Some(m) = metadata(path)? else {
        return Ok(false);
    };
    if !m.is_dir() || m.file_type().is_symlink() {
        return Err(unknown());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.uid() != nix::unistd::geteuid().as_raw() || m.mode() & 0o022 != 0 {
            return Err(unknown());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err(unknown());
        }
    }
    Ok(true)
}
/// Check an existing legacy owner-controlled child without changing permissions.
pub fn verify_owner_directory(path: &Path) -> Result<(), DomainError> {
    if checked_directory(path)? {
        Ok(())
    } else {
        Err(unknown())
    }
}
fn base(name: &str) -> Result<PathBuf, DomainError> {
    let p = std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(unknown)?;
    if !checked_directory(&p)? {
        return Err(unknown());
    }
    p.canonicalize().map_err(|_| unknown())
}

fn profile_lock_path() -> Result<PathBuf, DomainError> {
    #[cfg(unix)]
    let owner = base("HOME")?;
    #[cfg(windows)]
    let owner = base("LOCALAPPDATA")?;
    Ok(owner.join(PROFILE_LOCK))
}

/// The lock lives outside both branded cohorts so simultaneous first starts
/// cannot each choose or partially initialize a different layout. Never unlink
/// this inode as a surviving process may already have the file open. No keys,
/// identifiers, or other data are written to it.
fn profile_lock(path: &Path, create: bool) -> Result<Option<File>, DomainError> {
    let file = if metadata(path)?.is_some() {
        open_private(path, false)?
    } else if create {
        match open_private(path, true) {
            Ok(file) => file,
            Err(_) if metadata(path)?.is_some() => open_private(path, false)?,
            Err(e) => return Err(e),
        }
    } else {
        return Ok(None);
    };
    if file.metadata().map_err(|_| unknown())?.len() != 0 {
        return Err(unknown());
    }
    #[cfg(windows)]
    crate::sqlite_vault::windows_acl(path, false)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(conflict("本机数据正在初始化，请稍后重试"));
            }
            Err(_) => return Err(unknown()),
        }
    }
}

fn empty(path: &Path) -> Result<bool, DomainError> {
    Ok(fs::read_dir(path)
        .map_err(|_| unknown())?
        .next()
        .transpose()
        .map_err(|_| unknown())?
        .is_none())
}
fn marker_valid(path: &Path) -> Result<bool, DomainError> {
    fixed_marker_valid(path, MARKER, MARKER_BYTES)
}
fn fixed_marker_valid(path: &Path, name: &str, expected: &[u8]) -> Result<bool, DomainError> {
    let marker = path.join(name);
    if metadata(&marker)?.is_none() {
        return Ok(false);
    }
    safe_metadata(path, true)?;
    #[cfg(windows)]
    crate::sqlite_vault::windows_acl(path, false)?;
    marker_file_valid(&marker, expected)
}

fn marker_file_valid(marker: &Path, expected: &[u8]) -> Result<bool, DomainError> {
    if metadata(marker)?.is_none() {
        return Ok(false);
    }
    #[cfg(windows)]
    crate::sqlite_vault::windows_acl(marker, false)?;
    let file = open_private(marker, false)?;
    if file.metadata().map_err(|_| unknown())?.len() != expected.len() as u64 {
        return Err(unknown());
    }
    let mut bytes = Vec::new();
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unknown())?;
    if bytes != expected {
        return Err(unknown());
    }
    Ok(true)
}
fn mark(path: &Path) -> Result<(), DomainError> {
    if checked_directory(path)? {
        if marker_valid(path)? {
            return Ok(());
        }
        if !empty(path)? {
            return Err(unknown());
        }
    }
    // This enforces private mode/ACL even for an existing empty directory.
    init_dir(path)?;
    if marker_valid(path)? {
        return Ok(());
    }
    if !empty(path)? {
        return Err(unknown());
    }
    write_fixed_marker(path, MARKER, MARKER_BYTES)
}
fn write_fixed_marker(path: &Path, name: &str, bytes: &[u8]) -> Result<(), DomainError> {
    if fixed_marker_valid(path, name, bytes)? {
        return Ok(());
    }
    let marker = path.join(name);
    let mut f = match open_private(&marker, true) {
        Ok(f) => f,
        Err(_) if fixed_marker_valid(path, name, bytes)? => return Ok(()),
        Err(e) => return Err(e),
    };
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(|_| unknown())?;
    #[cfg(unix)]
    fs::File::open(path)
        .and_then(|d| d.sync_all())
        .map_err(|_| unknown())?;
    Ok(())
}

// The original published 0.1.9 uses a non-secret desktop-config.json
// with exactly six serialized fields and the seven-field resource record.
// Later encrypted-SQLite desktop builds serialize STUN and TURN fields.
fn owner_file(path: &Path, max: u64) -> Result<Option<Vec<u8>>, DomainError> {
    let Some(before) = metadata(path)? else {
        return Ok(None);
    };
    if !before.is_file() || before.file_type().is_symlink() || before.len() > max {
        return Err(unknown());
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if before.uid() != nix::unistd::geteuid().as_raw()
            || before.mode() & 0o022 != 0
            || before.nlink() != 1
        {
            return Err(unknown());
        }
        opts.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        if before.file_attributes() & 0x400 != 0 {
            return Err(unknown());
        }
        crate::sqlite_vault::windows_acl(path, false)?;
        opts.custom_flags(0x00200000);
    }
    let f = opts.open(path).map_err(|_| unknown())?;
    let opened = f.metadata().map_err(|_| unknown())?;
    if !opened.is_file() || opened.len() > max {
        return Err(unknown());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.ino() != before.ino()
            || opened.dev() != before.dev()
            || opened.uid() != before.uid()
            || opened.mode() & 0o022 != 0
            || opened.nlink() != 1
        {
            return Err(unknown());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if opened.file_attributes() & 0x400 != 0 {
            return Err(unknown());
        }
    }
    let mut bytes = Vec::new();
    f.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unknown())?;
    if bytes.len() as u64 > max {
        return Err(unknown());
    }
    Ok(Some(bytes))
}

fn published_keychain_config(desktop: &Path) -> Result<bool, DomainError> {
    let Some(raw) = owner_file(&desktop.join("desktop-config.json"), 64 * 1024)? else {
        return Ok(false);
    };
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return Ok(false);
    };
    let Some(obj) = doc.as_object() else {
        return Ok(false);
    };
    let valid_text = |key: &str, max: usize| {
        obj.get(key).and_then(|v| v.as_str()).is_some_and(|s| {
            !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
        })
    };
    if obj.len() != 6
        || !valid_text("alias", 512)
        || !valid_text("profile", 256)
        || !valid_text("relay_url", 2048)
        || !obj
            .get("relay_url")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.starts_with("https://") || s.starts_with("http://"))
        || !matches!(
            obj.get("network_policy").and_then(|v| v.as_str()),
            Some("auto" | "lan-direct" | "p2p-direct" | "enterprise" | "relay-only" | "offline")
        )
        || !obj.get("long_invite_device").is_some_and(|v| {
            v.is_null() || v.as_str().is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
        })
    {
        return Ok(false);
    }
    let Some(resources) = obj.get("resources").and_then(|v| v.as_object()) else {
        return Ok(false);
    };
    Ok(resources.len() == 7
        && ["allow_file_write", "allow_full_terminal"]
            .iter()
            .all(|key| resources.get(*key).is_some_and(|v| v.is_boolean()))
        && [
            "project_root",
            "terminal_db",
            "actions_file",
            "task_db",
            "transfer_db",
        ]
        .iter()
        .all(|key| {
            resources.get(*key).is_some_and(|v| {
                v.is_null() || v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 4096)
            })
        }))
}

// A valid desktop.start receipt proves a DevBridge installation but does not
// distinguish the old credential mechanism. Only an explicit owner decision
// may start an independent profile if the original config was never saved.
fn legacy_start_receipt(desktop: &Path) -> Result<bool, DomainError> {
    let Some(raw) = owner_file(&desktop.join("audit.jsonl"), 8 * 1024 * 1024)? else {
        return Ok(false);
    };
    Ok(raw
        .split(|b| *b == b'\n')
        .filter(|line| line.len() < 4096)
        .any(|line| {
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
                return false;
            };
            v.get("actor").and_then(|v| v.as_str()) == Some("local-owner")
                && v.get("action").and_then(|v| v.as_str()) == Some("desktop.start")
                && v.get("decision").and_then(|v| v.as_str()) == Some("ready")
                && v.get("result").and_then(|v| v.as_str()) == Some("ok")
                && v.get("event_id")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
                && v.get("at")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
        }))
}

fn record_legacy_vault_seen() -> Result<(), DomainError> {
    let path = profile_lock_path()?.with_file_name(LEGACY_VAULT_SEEN);
    if marker_file_valid(&path, LEGACY_VAULT_BYTES)? {
        return Ok(());
    }
    let mut f = open_private(&path, true)?;
    f.write_all(LEGACY_VAULT_BYTES)
        .and_then(|_| f.sync_all())
        .map_err(|_| unknown())?;
    #[cfg(unix)]
    File::open(path.parent().ok_or_else(unknown)?)
        .and_then(|d| d.sync_all())
        .map_err(|_| unknown())?;
    Ok(())
}

fn sql_readonly(path: &Path) -> Result<Connection, DomainError> {
    safe_metadata(path, false)?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| unknown())?;
    db.busy_timeout(std::time::Duration::from_secs(1))
        .map_err(|_| unknown())?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
        .map_err(|_| unknown())?;
    Ok(db)
}
/// Check the private old vault format without looking at credential records or
/// key bytes; the normal vault open later authenticates its encrypted marker.
fn vault_exists(path: &Path, legacy: bool) -> Result<bool, DomainError> {
    if !checked_directory(path)? {
        return Ok(false);
    }
    safe_metadata(path, true)?;
    #[cfg(windows)]
    crate::sqlite_vault::windows_acl(path, false)?;
    let key = path.join("master.key");
    let db = path.join("credentials.sqlite3");
    let key_m = metadata(&key)?;
    let db_m = metadata(&db)?;
    if key_m.is_none() && db_m.is_none() {
        // A lock with no key/DB could indicate lost identity, not a new install.
        if legacy || metadata(&path.join("initialize.lock"))?.is_some() {
            return Err(unknown());
        }
        return Ok(false);
    }
    let Some(key_m) = key_m else {
        return Err(unknown());
    };
    if db_m.is_none() || key_m.len() != 32 {
        return Err(unknown());
    }
    safe_metadata(&key, false)?;
    let db = sql_readonly(&db)?;
    let version: i64 = db
        .query_row("SELECT version FROM vault_meta WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(|_| unknown())?;
    let table: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='credentials')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| unknown())?;
    if version != 1 || !table {
        return Err(unknown());
    }
    Ok(true)
}
fn ipc_history(path: &Path) -> Result<Option<bool>, DomainError> {
    let p = path.with_file_name("core.sock.history.sqlite");
    if metadata(&p)?.is_none() {
        return Ok(None);
    }
    let db = sql_readonly(&p)?;
    // An old daemon started before the first connection may have only an
    // empty recognizable history, whereas connected history requires its vault.
    let schema: u64=db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('history_events','history_latest','history_forgotten','pending_actions')",[],|r|r.get(0)).map_err(|_|unknown())?;
    if schema != 4 {
        return Err(unknown());
    }
    let events: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM history_events)", [], |r| {
            r.get(0)
        })
        .map_err(|_| unknown())?;
    Ok(Some(events))
}

fn layout(
    app_root: PathBuf,
    desktop_root: PathBuf,
    home_data: PathBuf,
    credential_root: PathBuf,
    ipc: PathBuf,
    legacy: bool,
) -> LocalPaths {
    let desktop_dir = desktop_root.join("desktop");
    let workspace = home_data.join("workspace");
    let plugin_dir = app_root.join("plugins");
    let socket_path = ipc.join("core.sock");
    let mut roots = vec![
        app_root.clone(),
        desktop_root,
        home_data,
        credential_root.clone(),
        ipc,
    ];
    roots.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| a.cmp(b))
    });
    roots.dedup();
    LocalPaths {
        app_root,
        desktop_dir,
        plugin_dir,
        workspace,
        credential_root,
        socket_path,
        protected: Vec::new(),
        legacy,
        roots,
        isolated_legacy: false,
    }
}
// Windows NSIS current-user defaults put installed files under LocalAppData\AgentLink
// (older versions: LocalAppData\DevBridge). Executable installation is not evidence
// of a device identity. Never store *new* runtime state in this uninstallable tree.
#[cfg(any(windows, test))]
const WINDOWS_RUNTIME_DIR: &str = "AgentLink-data";

#[cfg(any(windows, test))]
fn regular_install_file(path: &Path) -> Result<bool, DomainError> {
    let Some(meta) = metadata(path)? else {
        return Ok(false);
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

// Accept exactly the shipped NSIS payload layout. No recursion outside this
// fixed tree, no content reads, and no ignoring unknown entries (even if an
// executable/uninstaller is also present). Both generations are supported.
#[cfg(any(windows, test))]
fn installation_only(root: &Path) -> Result<bool, DomainError> {
    if !checked_directory(root)? {
        return Ok(false);
    }
    let mut main = false;
    let mut uninstall = false;
    for entry in fs::read_dir(root).map_err(|_| unknown())? {
        let entry = entry.map_err(|_| unknown())?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        match name.as_str() {
            "agentlink-desktop.exe" | "devbridge-desktop.exe" => {
                if !regular_install_file(&entry.path())? {
                    return Ok(false);
                }
                main = true;
            }
            "uninstall.exe" => {
                if !regular_install_file(&entry.path())? {
                    return Ok(false);
                }
                uninstall = true;
            }
            "agentlink.exe" | "agentlink-mcp.exe" | "devbridge.exe" | "devbridge-mcp.exe" => {
                if !regular_install_file(&entry.path())? {
                    return Ok(false);
                }
            }
            "skills" => {
                if !checked_directory(&entry.path())? {
                    return Ok(false);
                }
                for skill in fs::read_dir(entry.path()).map_err(|_| unknown())? {
                    let skill = skill.map_err(|_| unknown())?;
                    if !matches!(
                        skill
                            .file_name()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .as_str(),
                        "agentlink" | "devbridge"
                    ) || !checked_directory(&skill.path())?
                    {
                        return Ok(false);
                    }
                    for file in fs::read_dir(skill.path()).map_err(|_| unknown())? {
                        let file = file.map_err(|_| unknown())?;
                        if !file
                            .file_name()
                            .to_string_lossy()
                            .eq_ignore_ascii_case("SKILL.md")
                            || !regular_install_file(&file.path())?
                        {
                            return Ok(false);
                        }
                    }
                }
            }
            _ => return Ok(false),
        }
    }
    Ok(main && uninstall)
}

#[cfg(any(windows, test))]
fn windows_layouts(
    home: PathBuf,
    roaming: PathBuf,
    local: PathBuf,
    legacy_home: Option<PathBuf>,
) -> Result<(LocalPaths, LocalPaths), DomainError> {
    let old_install = local.join("DevBridge");
    let previous = local.join("AgentLink");
    let separate = local.join(WINDOWS_RUNTIME_DIR);
    // A legitimate profile created by an earlier release keeps its exact
    // runtime path. Unknown non-install contents are never adopted or hidden.
    let previous_data =
        checked_directory(&previous)? && !empty(&previous)? && !installation_only(&previous)?;
    let new_app = if previous_data {
        if !marker_valid(&previous)? {
            return Err(conflict(
                "旧 AgentLink 本地目录存在未识别资料，未采用或覆盖",
            ));
        }
        if checked_directory(&separate)? && !empty(&separate)? {
            return Err(conflict(
                "检测到两套 AgentLink 本地运行目录，未转移或覆盖设备身份",
            ));
        }
        previous.clone()
    } else {
        separate.clone()
    };
    let mut legacy_desktops = vec![roaming.join("DevBridge"), home.join(".devbridge")];
    if let Some(path) = &legacy_home {
        legacy_desktops.push(path.join(".devbridge"));
    }
    legacy_desktops.sort();
    legacy_desktops.dedup();
    let mut found = None;
    for root in &legacy_desktops {
        if checked_directory(&root.join("desktop"))? && !empty(&root.join("desktop"))? {
            if found.is_some() {
                return Err(overlaps());
            }
            found = Some(root.clone());
        }
    }
    let old_desktop = found.unwrap_or_else(|| {
        legacy_home
            .map(|p| p.join(".devbridge"))
            .unwrap_or_else(|| roaming.join("DevBridge"))
    });
    let mut old = layout(
        old_install.clone(),
        old_desktop,
        home.join(".devbridge"),
        local.join("DevBridge-credentials-v2"),
        old_install.join("ipc"),
        true,
    );
    old.roots.extend(legacy_desktops);
    // Only an absent/empty old install directory or an exact recognized
    // installer payload is not old profile evidence. Other legacy roots,
    // including an empty missing-vault directory, keep fail-closed semantics.
    if !checked_directory(&old_install)? || empty(&old_install)? || installation_only(&old_install)?
    {
        old.roots.retain(|root| root != &old_install);
    }
    let roaming_new = roaming.join("AgentLink");
    // Some test/redirected environments use the same local and roaming root.
    // Keep existing desktop data there, otherwise separate it from binaries too.
    let desktop_root = if roaming_new == previous && !previous_data {
        new_app.clone()
    } else {
        roaming_new
    };
    let mut new = layout(
        new_app.clone(),
        desktop_root,
        home.join(".agentlink"),
        local.join("AgentLink-credentials-v2"),
        new_app.join("ipc"),
        false,
    );
    // Runtime selection does not make any installation or alternate runtime
    // path less sensitive to remote file traversal.
    old.protected.push(old_install);
    new.protected.extend([previous, separate]);
    Ok((old, new))
}

fn layouts() -> Result<(LocalPaths, LocalPaths), DomainError> {
    #[cfg(unix)]
    {
        let home = base("HOME")?;
        let old = home.join(".devbridge");
        let new = home.join(".agentlink");
        Ok((
            layout(
                old.clone(),
                old.clone(),
                old,
                home.join(".devbridge-credentials-v2"),
                home.join(".devbridge-ipc"),
                true,
            ),
            layout(
                new.clone(),
                new.clone(),
                new,
                home.join(".agentlink-credentials-v2"),
                home.join(".agentlink-ipc"),
                false,
            ),
        ))
    }
    #[cfg(windows)]
    {
        let home = base("USERPROFILE")?;
        let roaming = base("APPDATA")?;
        let local = base("LOCALAPPDATA")?;
        // Canonicalize the optional older HOME candidate so the usual
        // HOME==USERPROFILE case cannot be counted as two different desktops
        // merely because one path carries Windows' extended-length prefix.
        let legacy_home = match std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            Some(path) if checked_directory(&path)? => {
                Some(path.canonicalize().map_err(|_| unknown())?)
            }
            _ => None,
        };
        windows_layouts(home, roaming, local, legacy_home)
    }
}
/// Determine the profile by ownership evidence, not by presence of an arbitrary
/// directory named AgentLink. Do not read file contents other than markers and
/// the minimal known SQLite schema/receipt existence.
pub fn discover() -> Result<LocalPaths, DomainError> {
    let lock_path = profile_lock_path()?;
    if let Some(_guard) = profile_lock(&lock_path, false)? {
        return discover_locked(&lock_path);
    }
    // Read-only discovery on an untouched home creates nothing. If a separate
    // process began initialization during this scan, its lock must already
    // exist before any layout writes. Re-scan under the lock, even on success.
    let candidate = discover_locked(&lock_path);
    if let Some(_guard) = profile_lock(&lock_path, false)? {
        return discover_locked(&lock_path);
    }
    candidate
}

fn discover_locked(lock_path: &Path) -> Result<LocalPaths, DomainError> {
    discover_locked_with(lock_path, false)
}

fn discover_locked_with(
    lock_path: &Path,
    accept_ambiguous: bool,
) -> Result<LocalPaths, DomainError> {
    discover_layouts(layouts()?, lock_path, accept_ambiguous)
}

fn discover_layouts(
    (mut old, mut new): (LocalPaths, LocalPaths),
    lock_path: &Path,
    accept_ambiguous: bool,
) -> Result<LocalPaths, DomainError> {
    old.roots.sort();
    old.roots.dedup();
    new.roots.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| a.cmp(b))
    });
    let mut old_present = false;
    for root in &old.roots {
        old_present |= checked_directory(root)?;
    }
    let mut new_owned = false;
    for root in &new.roots {
        if checked_directory(root)? {
            if marker_valid(root)? {
                new_owned = true;
            } else if !empty(root)? {
                return Err(conflict(
                    "新 AgentLink 数据目录已存在其他内容，未采用或覆盖",
                ));
            }
        }
    }
    let legacy_seen_path = lock_path.with_file_name(LEGACY_VAULT_SEEN);
    let legacy_seen = marker_file_valid(&legacy_seen_path, LEGACY_VAULT_BYTES)?;
    let protected = old
        .roots
        .iter()
        .chain(new.roots.iter())
        .chain(old.protected.iter())
        .chain(new.protected.iter())
        .cloned()
        .chain([lock_path.to_path_buf(), legacy_seen_path])
        .collect::<Vec<_>>();
    if old_present || legacy_seen {
        let vault = vault_exists(&old.credential_root, true)?;
        if vault {
            if new_owned {
                return Err(overlaps());
            }
            old.protected = protected;
            return Ok(old);
        }
        // Any initialized-vault evidence defeats even an exact older config.
        // A whole missing vault cannot be replaced simply by selecting another brand.
        let mut vault_evidence = legacy_seen;
        for root in &old.roots {
            for name in [MARKER, VAULT_MARKER] {
                vault_evidence |= metadata(&root.join(name))?.is_some();
            }
        }
        if vault_evidence {
            return Err(conflict(
                "旧 DevBridge 设备凭据缺失；不会创建新身份或移动旧数据",
            ));
        }
        let desktop_present = checked_directory(&old.desktop_dir)? && !empty(&old.desktop_dir)?;
        let isolated =
            new_owned && fixed_marker_valid(&new.app_root, ISOLATED_LEGACY, ISOLATED_BYTES)?;
        if isolated || (desktop_present && published_keychain_config(&old.desktop_dir)?) {
            // Owner previously chose not to migrate platform credentials. Keep
            // the complete old cohort untouched, with no old grants or data loaded.
            new.isolated_legacy = true;
        } else if desktop_present
            && metadata(&old.desktop_dir.join("desktop-config.json"))?.is_none()
            && legacy_start_receipt(&old.desktop_dir)?
        {
            if !accept_ambiguous {
                return Err(conflict(LEGACY_CONFIRMATION_REQUIRED));
            }
            new.isolated_legacy = true;
        } else {
            let history = ipc_history(&old.socket_path)?;
            if desktop_present || history == Some(true) {
                return Err(conflict(
                    "旧 DevBridge 设备凭据缺失；不会创建新身份或移动旧数据",
                ));
            }
            if history.is_none() {
                return Err(conflict(
                    "旧 DevBridge 目录或 legacy default daemon 归属待核实；未创建新配置",
                ));
            }
            if new_owned {
                return Err(overlaps());
            }
            old.protected = protected;
            return Ok(old);
        }
    }
    if new_owned {
        let vault = vault_exists(&new.credential_root, false)?;
        let desktop_present = checked_directory(&new.desktop_dir)? && !empty(&new.desktop_dir)?;
        if !vault
            && (desktop_present
                || fixed_marker_valid(&new.app_root, VAULT_MARKER, VAULT_BYTES)?
                || ipc_history(&new.socket_path)? == Some(true))
        {
            return Err(conflict("AgentLink 设备凭据缺失；不会创建新身份"));
        }
    }
    new.protected = protected;
    Ok(new)
}
/// Explain recognized profile conflicts without exposing filenames, keys, or
/// other raw diagnostic details. No recovery action mutates the user's data.
pub fn startup_profile_hint(error: &DomainError) -> Option<&'static str> {
    if error.code() != ErrorCode::PermissionDenied {
        return None;
    }
    match error.message() {
        "检测到 AgentLink 与 DevBridge 两套本机数据目录；请先核实归属，未覆盖或重置设备身份"
        | "检测到两套 AgentLink 本地运行目录，未转移或覆盖设备身份" => {
            Some("检测到两套设备数据。请先核实要使用哪套完整配置；不会自动合并或覆盖身份。")
        }
        "旧 DevBridge 设备凭据缺失；不会创建新身份或移动旧数据"
        | "AgentLink 设备凭据缺失；不会创建新身份" => {
            Some("现有设备凭据不完整。请恢复原来的完整加密数据库及密钥，不会自动创建新身份。")
        }
        "旧 AgentLink 本地目录存在未识别资料，未采用或覆盖"
        | "新 AgentLink 数据目录已存在其他内容，未采用或覆盖" => {
            Some("数据目录存在未识别内容。请保留这些资料并核实目录归属；不会自动删除、移动或覆盖。")
        }
        "本机数据正在初始化，请稍后重试" => Some("本机数据正在初始化，请稍后重试。"),
        _ => None,
    }
}

/// Only the owner-facing native startup dialog may invoke this after an
/// explicit choice to leave all old data and start a separate new identity.
pub fn needs_independent_profile_confirmation(error: &DomainError) -> bool {
    error.code() == ErrorCode::PermissionDenied && error.message() == LEGACY_CONFIRMATION_REQUIRED
}

pub fn prepare_independent_profile_after_confirmation() -> Result<(), DomainError> {
    let lock_path = profile_lock_path()?;
    let _guard = profile_lock(&lock_path, true)?.ok_or_else(unknown)?;
    let paths = discover_locked_with(&lock_path, true)?;
    if paths.legacy || !paths.isolated_legacy {
        return Err(overlaps());
    }
    paths.prepare_locked()?;
    Ok(())
}

/// Keep the profile lock until the actual encrypted vault is authenticated
/// and its initialized marker durably written. The vault's own initialization
/// lock remains necessary for legacy stores and separately injected fixtures.
pub(crate) fn with_prepared_profile<T>(
    operation: impl FnOnce(LocalPaths) -> Result<T, DomainError>,
) -> Result<T, DomainError> {
    // Do not even create the coordination file for an already unrecognized
    // profile; re-check under the lock before mutating the selected cohort.
    discover()?;
    let lock_path = profile_lock_path()?;
    let _guard = profile_lock(&lock_path, true)?.ok_or_else(unknown)?;
    let paths = discover_locked(&lock_path)?.prepare_locked()?;
    operation(paths)
}

impl LocalPaths {
    pub(crate) fn record_vault_initialized(&self) -> Result<(), DomainError> {
        if self.legacy {
            record_legacy_vault_seen()?;
        } else {
            write_fixed_marker(&self.app_root, VAULT_MARKER, VAULT_BYTES)?;
        }
        Ok(())
    }
    /// Only actual owner application/daemon/vault initialization calls this.
    /// Leave existing DevBridge directories exactly as they were.
    pub fn prepare(self) -> Result<Self, DomainError> {
        let lock_path = profile_lock_path()?;
        let _guard = profile_lock(&lock_path, true)?.ok_or_else(unknown)?;
        // Re-evaluate the selected cohort under the same cross-process lock.
        let actual = discover_locked(&lock_path)?;
        if actual.legacy != self.legacy
            || actual.app_root != self.app_root
            || actual.desktop_dir != self.desktop_dir
            || actual.credential_root != self.credential_root
            || actual.socket_path != self.socket_path
        {
            return Err(overlaps());
        }
        actual.prepare_locked()
    }

    fn prepare_locked(self) -> Result<Self, DomainError> {
        if self.legacy {
            if vault_exists(&self.credential_root, true)? {
                record_legacy_vault_seen()?;
            }
        } else {
            let mut roots = self.roots.clone();
            roots.sort_by(|a, b| {
                a.components()
                    .count()
                    .cmp(&b.components().count())
                    .then_with(|| a.cmp(b))
            });
            roots.dedup();
            for root in &roots {
                mark(root)?;
            }
            if self.isolated_legacy {
                write_fixed_marker(&self.app_root, ISOLATED_LEGACY, ISOLATED_BYTES)?;
            }
        }
        Ok(self)
    }
}
/// Compare explicit endpoint against the two defaults, without inspecting data
/// under an unrelated fixture or user-selected socket.
pub fn is_default_socket_candidate(path: &Path) -> bool {
    #[cfg(unix)]
    let candidates = std::env::var_os("HOME")
        .map(PathBuf::from)
        .into_iter()
        .flat_map(|h| {
            [
                h.join(".devbridge-ipc/core.sock"),
                h.join(".agentlink-ipc/core.sock"),
            ]
        })
        .collect::<Vec<_>>();
    #[cfg(windows)]
    let candidates = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .into_iter()
        .flat_map(|h| {
            [
                h.join("DevBridge/ipc/core.sock"),
                h.join("AgentLink/ipc/core.sock"),
                h.join(WINDOWS_RUNTIME_DIR).join("ipc/core.sock"),
            ]
        })
        .collect::<Vec<_>>();
    candidates.iter().any(|p| {
        p.parent().zip(path.parent()).is_some_and(|(a, b)| {
            a == b
                || a.canonicalize()
                    .ok()
                    .zip(b.canonicalize().ok())
                    .is_some_and(|(a, b)| a == b)
        })
    })
}

/// A process-pinned vault must still belong to the same OS owner home.
pub(crate) fn is_credential_candidate(path: &Path) -> bool {
    #[cfg(unix)]
    let candidate = base("HOME").ok().map(|p| {
        [
            p.join(".devbridge-credentials-v2"),
            p.join(".agentlink-credentials-v2"),
        ]
    });
    #[cfg(windows)]
    let candidate = base("LOCALAPPDATA").ok().map(|p| {
        [
            p.join("DevBridge-credentials-v2"),
            p.join("AgentLink-credentials-v2"),
        ]
    });
    candidate.is_some_and(|paths| paths.iter().any(|p| p == path))
}

#[cfg(test)]
mod windows_layout_tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Fixture {
        _root: tempfile::TempDir,
        home: PathBuf,
        roaming: PathBuf,
        local: PathBuf,
    }

    impl Fixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let root = tempfile::tempdir()?;
            let home = root.path().canonicalize()?.join("home");
            let roaming = home.join("Roaming");
            let local = home.join("Local");
            for p in [&home, &roaming, &local] {
                init_dir(p)?;
            }
            Ok(Self {
                _root: root,
                home,
                roaming,
                local,
            })
        }
        fn paths(&self) -> Result<LocalPaths, DomainError> {
            discover_layouts(
                windows_layouts(
                    self.home.clone(),
                    self.roaming.clone(),
                    self.local.clone(),
                    Some(self.home.clone()),
                )?,
                &self.local.join(PROFILE_LOCK),
                false,
            )
        }
        fn installer(&self, name: &str) -> TestResult {
            let install = self.local.join(name);
            fs::create_dir_all(install.join("skills/agentlink"))?;
            for file in [
                "devbridge-desktop.exe",
                "uninstall.exe",
                "agentlink.exe",
                "agentlink-mcp.exe",
                "devbridge.exe",
                "devbridge-mcp.exe",
                "skills/agentlink/SKILL.md",
            ] {
                fs::write(install.join(file), b"synthetic installer payload")?;
            }
            Ok(())
        }
        // Minimal synthetic on-disk shape read by the resolver. These fixture
        // bytes are not a valid encrypted identity, and no test authenticates
        // them as one. Separate installed-binary acceptance covers real vaults.
        fn vault_shape(&self, folder: &str) -> TestResult {
            let vault = self.local.join(folder);
            mark(&vault)?;
            let key = vault.join("master.key");
            open_private(&key, true)?.write_all(&[0_u8; 32])?;
            let db_file = vault.join("credentials.sqlite3");
            drop(open_private(&db_file, true)?);
            let db = Connection::open(&db_file)?;
            db.execute_batch("CREATE TABLE vault_meta(id INTEGER, version INTEGER); INSERT INTO vault_meta VALUES(1,1); CREATE TABLE credentials(index_id BLOB);")?;
            Ok(())
        }
    }

    #[test]
    fn default_nsis_install_and_old_installer_only_do_not_count_as_profile_data() -> TestResult {
        let f = Fixture::new()?;
        f.installer("AgentLink")?;
        f.installer("DevBridge")?;
        let paths = f.paths()?;
        assert!(!paths.legacy);
        assert_eq!(paths.app_root, f.local.join(WINDOWS_RUNTIME_DIR));
        assert_eq!(paths.desktop_dir, f.roaming.join("AgentLink/desktop"));
        assert_eq!(paths.workspace, f.home.join(".agentlink/workspace"));
        assert_eq!(
            paths.socket_path,
            f.local.join(WINDOWS_RUNTIME_DIR).join("ipc/core.sock")
        );
        assert!(paths.protected.contains(&f.local.join("AgentLink")));
        assert!(paths.protected.contains(&f.local.join("DevBridge")));
        assert!(!paths.app_root.exists(), "discovery created a profile");
        assert!(!f.local.join("AgentLink").join(MARKER).exists());
        assert_eq!(
            fs::read(f.local.join("AgentLink/agentlink.exe"))?,
            b"synthetic installer payload"
        );
        // Separate root remains selected after uninstall/reinstall of the app.
        paths.clone().prepare_locked()?;
        f.vault_shape("AgentLink-credentials-v2")?;
        fs::rename(
            f.local.join("AgentLink"),
            f.local.join("uninstalled-fixture"),
        )?;
        assert_eq!(f.paths()?.app_root, paths.app_root);
        f.installer("AgentLink")?;
        assert_eq!(f.paths()?.app_root, paths.app_root);
        Ok(())
    }

    #[test]
    fn recognized_previous_windows_profile_keeps_runtime_vault_and_workspace() -> TestResult {
        let f = Fixture::new()?;
        let prior = f.local.join("AgentLink");
        mark(&prior)?;
        f.vault_shape("AgentLink-credentials-v2")?;
        let workspace = f.home.join(".agentlink");
        mark(&workspace)?;
        fs::create_dir(workspace.join("workspace"))?;
        fs::write(workspace.join("workspace/keep.txt"), b"existing project")?;
        let paths = f.paths()?;
        assert_eq!(paths.app_root, prior);
        assert_eq!(
            paths.credential_root,
            f.local.join("AgentLink-credentials-v2")
        );
        assert_eq!(paths.socket_path, prior.join("ipc/core.sock"));
        assert_eq!(
            fs::read(paths.workspace.join("keep.txt"))?,
            b"existing project"
        );
        assert!(!f.local.join(WINDOWS_RUNTIME_DIR).exists());
        // A second, nonempty runtime directory is not silently selected.
        mark(&f.local.join(WINDOWS_RUNTIME_DIR))?;
        assert!(f.paths().is_err());
        assert_eq!(
            fs::read(paths.workspace.join("keep.txt"))?,
            b"existing project"
        );
        Ok(())
    }

    #[test]
    fn previous_devbridge_encrypted_layout_is_not_replaced_by_a_new_install() -> TestResult {
        let f = Fixture::new()?;
        f.installer("AgentLink")?;
        f.installer("DevBridge")?;
        f.vault_shape("DevBridge-credentials-v2")?;
        let old_desktop = f.home.join(".devbridge/desktop");
        fs::create_dir_all(&old_desktop)?;
        fs::write(
            old_desktop.join("desktop-config.json"),
            b"preserved legacy fixture",
        )?;
        let paths = f.paths()?;
        assert_eq!(paths.desktop_dir, old_desktop);
        assert!(paths.legacy);
        assert_eq!(
            paths.credential_root,
            f.local.join("DevBridge-credentials-v2")
        );
        assert_eq!(paths.socket_path, f.local.join("DevBridge/ipc/core.sock"));
        assert_eq!(paths.workspace, f.home.join(".devbridge/workspace"));
        assert!(!f.local.join("AgentLink-credentials-v2").exists());
        // Never reinterpret missing existing credentials as installation-only.
        fs::rename(
            paths.credential_root.join("credentials.sqlite3"),
            f.local.join("preserved-db"),
        )?;
        assert!(f.paths().is_err());
        assert!(!f.local.join("AgentLink-credentials-v2").exists());
        Ok(())
    }

    #[test]
    fn unknown_installer_contents_and_missing_new_vault_fail_closed() -> TestResult {
        let f = Fixture::new()?;
        f.installer("AgentLink")?;
        let unexpected = f.local.join("AgentLink/skills/agentlink/unknown.bin");
        fs::write(&unexpected, b"unidentified user data")?;
        assert!(f.paths().is_err());
        assert_eq!(fs::read(&unexpected)?, b"unidentified user data");
        assert!(!f.local.join(WINDOWS_RUNTIME_DIR).exists());

        let f = Fixture::new()?;
        f.installer("AgentLink")?;
        mark(&f.local.join(WINDOWS_RUNTIME_DIR))?;
        write_fixed_marker(
            &f.local.join(WINDOWS_RUNTIME_DIR),
            VAULT_MARKER,
            VAULT_BYTES,
        )?;
        assert!(f.paths().is_err());
        assert!(!f.local.join("AgentLink-credentials-v2").exists());

        let f = Fixture::new()?;
        f.installer("AgentLink")?;
        f.vault_shape("DevBridge-credentials-v2")?;
        f.vault_shape("AgentLink-credentials-v2")?;
        assert!(f.paths().is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_installer_content_cannot_be_used_as_an_installation_only_exception() -> TestResult {
        let f = Fixture::new()?;
        f.installer("AgentLink")?;
        let install = f.local.join("AgentLink");
        fs::rename(install.join("uninstall.exe"), f.local.join("sentinel"))?;
        std::os::unix::fs::symlink(f.local.join("sentinel"), install.join("uninstall.exe"))?;
        assert!(f.paths().is_err());
        assert_eq!(
            fs::read(f.local.join("sentinel"))?,
            b"synthetic installer payload"
        );
        Ok(())
    }
}
