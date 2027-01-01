//! Owner-local link to the real bundled skill. The WebView never supplies a
//! path, and no agent configuration is edited by this operation.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{Manager, WebviewWindow};

const CONTENT: &[u8] = include_bytes!("../resources/skills/agentlink/SKILL.md");
const LINK: &str = "agentlink";
const RECEIPT: &str = ".agentlink-skill-link.json";
#[derive(Clone, Copy)]
struct LinkSpec {
    name: &'static str,
    receipt: &'static str,
    marker: &'static str,
}
const CURRENT: LinkSpec = LinkSpec {
    name: LINK,
    receipt: RECEIPT,
    marker: "agentlink-bundled-skill-link-v1",
};
const LEGACY: LinkSpec = LinkSpec {
    name: "devbridge",
    receipt: ".devbridge-skill-link.json",
    marker: "devbridge-bundled-skill-link-v1",
};
const MAX_RECEIPT: u64 = 8192;
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkStatus {
    Unlinked,
    Linked,
    Conflict,
    RelinkRequired,
    Unavailable,
    LinkUnsupported,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SkillLinkReceipt {
    pub status: LinkStatus,
    pub managed: bool,
}
impl SkillLinkReceipt {
    fn new(status: LinkStatus, managed: bool) -> Self {
        Self { status, managed }
    }
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillLinkAction {
    Status,
    Link,
    Unlink,
}
#[derive(Clone, Copy)]
enum Action {
    Status,
    Link,
    Unlink,
    Uninstall,
    Reconcile,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    kind: String,
    target: PathBuf,
}
type Result<T> = std::result::Result<T, LinkStatus>;

fn reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}
fn real_dir(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|_| LinkStatus::Unavailable)?;
    if !meta.is_dir() || reparse(&meta) {
        return Err(LinkStatus::Conflict);
    }
    Ok(())
}
fn resource(root: &Path) -> Result<PathBuf> {
    real_dir(root)?;
    let root = root.canonicalize().map_err(|_| LinkStatus::Unavailable)?;
    let skills = root.join("skills");
    let dir = skills.join(LINK);
    real_dir(&skills)?;
    real_dir(&dir)?;
    if dir.canonicalize().map_err(|_| LinkStatus::Unavailable)? != dir {
        return Err(LinkStatus::Conflict);
    }
    let path = dir.join("SKILL.md");
    let meta = fs::symlink_metadata(&path).map_err(|_| LinkStatus::Unavailable)?;
    if !meta.is_file() || reparse(&meta) || meta.len() != CONTENT.len() as u64 {
        return Err(LinkStatus::Unavailable);
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .map_err(|_| LinkStatus::Unavailable)?
        .take(CONTENT.len() as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LinkStatus::Unavailable)?;
    if bytes != CONTENT || dir.to_str().is_none() {
        return Err(LinkStatus::Unavailable);
    }
    Ok(dir)
}
fn decode(bytes: &[u8], spec: LinkSpec) -> Result<PathBuf> {
    if bytes.len() as u64 > MAX_RECEIPT {
        return Err(LinkStatus::Conflict);
    }
    let record: Record = serde_json::from_slice(bytes).map_err(|_| LinkStatus::Conflict)?;
    if record.kind != spec.marker
        || !record.target.is_absolute()
        || !record.target.ends_with(Path::new("skills").join(spec.name))
    {
        return Err(LinkStatus::Conflict);
    }
    Ok(record.target)
}
fn encode(path: &Path, spec: LinkSpec) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&Record {
        kind: spec.marker.into(),
        target: path.into(),
    })
    .map_err(|_| LinkStatus::Unavailable)?;
    if bytes.len() as u64 > MAX_RECEIPT {
        return Err(LinkStatus::Unavailable);
    }
    Ok(bytes)
}

/// The legacy receipt and the actual owner-controlled directory link must
/// agree. Missing, corrupt or unrecognized legacy entries are never touched.
fn legacy_owned(dir: &platform::Directory) -> Option<PathBuf> {
    let marker = dir.marker(LEGACY).ok().flatten()?;
    let actual = dir.link_target(LEGACY.name).ok().flatten()?;
    (marker == actual).then_some(marker)
}
fn remove_legacy(dir: &platform::Directory) -> Result<()> {
    if let Some(old) = legacy_owned(dir) {
        // Re-check both the private receipt and exact symlink immediately
        // before unlinking. The legacy resource may already be absent after
        // an in-place app upgrade; a broken but proven link is still safe.
        if dir.marker(LEGACY)?.as_deref() != Some(old.as_path()) {
            return Err(LinkStatus::Conflict);
        }
        dir.remove_link(LEGACY.name, &old)?;
        dir.remove_marker(LEGACY, &old)?;
    }
    Ok(())
}

fn run(home: &Path, source_root: &Path, action: Action) -> Result<SkillLinkReceipt> {
    let _lock = LOCK.lock().map_err(|_| LinkStatus::Unavailable)?;
    let target = resource(source_root)?;
    let create = matches!(action, Action::Link);
    let Some(dir) = platform::Directory::open(home, create)? else {
        return Ok(SkillLinkReceipt::new(LinkStatus::Unlinked, false));
    };
    if matches!(action, Action::Uninstall) {
        // Uninstall never adopts a link. A proven old link can be removed
        // independently of a custom/conflicting AgentLink directory.
        remove_legacy(&dir)?;
    }
    let previous = dir.marker(CURRENT)?;
    let current = dir.link_target(CURRENT.name)?;
    let managed = current.is_some() && current == previous;
    let status = match &current {
        None => LinkStatus::Unlinked,
        Some(path) if path == &target => LinkStatus::Linked,
        Some(_) if managed => LinkStatus::RelinkRequired,
        Some(_) => LinkStatus::Conflict,
    };
    match action {
        Action::Status => {
            if status == LinkStatus::Unlinked && legacy_owned(&dir).is_some() {
                return Ok(SkillLinkReceipt::new(LinkStatus::RelinkRequired, true));
            }
            return Ok(SkillLinkReceipt::new(status, managed));
        }
        Action::Link | Action::Reconcile
            if status == LinkStatus::Unlinked
                && (matches!(action, Action::Link) || legacy_owned(&dir).is_some()) =>
        {
            // New link creation is exclusive. Retain the exact legacy witness
            // until the new link AND independent receipt have been verified.
            // If interrupted before recording the new link, it stays unmanaged;
            // only an explicit owner install can adopt that identical link.
            dir.make_link(CURRENT.name, &target)?;
            dir.write_marker(CURRENT, previous.as_deref(), &target)?;
        }
        Action::Link if status == LinkStatus::Linked => {
            // Explicitly adopting an identical link is idempotent.
            dir.write_marker(CURRENT, previous.as_deref(), &target)?;
        }
        Action::Link | Action::Reconcile if status == LinkStatus::RelinkRequired => {
            let old = previous.as_deref().ok_or(LinkStatus::Conflict)?;
            dir.replace_link(old, &target)?;
            dir.write_marker(CURRENT, Some(old), &target)?;
        }
        Action::Unlink | Action::Uninstall if current.is_none() && previous.is_some() => {
            dir.remove_marker(CURRENT, previous.as_deref().ok_or(LinkStatus::Conflict)?)?;
        }
        Action::Unlink | Action::Uninstall if managed => {
            dir.remove_link(
                CURRENT.name,
                previous.as_deref().ok_or(LinkStatus::Conflict)?,
            )?;
            dir.remove_marker(CURRENT, previous.as_deref().ok_or(LinkStatus::Conflict)?)?;
        }
        Action::Unlink | Action::Uninstall if current.is_none() => (),
        Action::Reconcile if managed && status == LinkStatus::Linked => (),
        // An identical but unowned symlink is never removed, even by cleanup.
        _ => return Ok(SkillLinkReceipt::new(status, managed)),
    }
    let actual = dir.link_target(CURRENT.name)?;
    let marker = dir.marker(CURRENT)?;
    if actual.as_deref() == Some(target.as_path()) {
        if marker == actual {
            remove_legacy(&dir)?;
        }
        Ok(SkillLinkReceipt::new(LinkStatus::Linked, marker == actual))
    } else if actual.is_none() {
        if matches!(action, Action::Unlink | Action::Uninstall) {
            remove_legacy(&dir)?;
        }
        Ok(SkillLinkReceipt::new(LinkStatus::Unlinked, false))
    } else {
        Err(LinkStatus::Conflict)
    }
}

fn app_paths(window: &WebviewWindow) -> Result<(PathBuf, PathBuf)> {
    if window.label() != "main" {
        return Err(LinkStatus::Conflict);
    }
    let app = window.app_handle();
    let home = app.path().home_dir().map_err(|_| LinkStatus::Unavailable)?;
    let resources = app
        .path()
        .resource_dir()
        .map_err(|_| LinkStatus::Unavailable)?;
    Ok((home, resources))
}
#[tauri::command]
pub(crate) async fn manage_skill_link(
    window: WebviewWindow,
    action: SkillLinkAction,
) -> SkillLinkReceipt {
    let Ok((home, root)) = app_paths(&window) else {
        return SkillLinkReceipt::new(LinkStatus::Unavailable, false);
    };
    let action = match action {
        SkillLinkAction::Status => Action::Status,
        SkillLinkAction::Link => Action::Link,
        SkillLinkAction::Unlink => Action::Unlink,
    };
    match tokio::task::spawn_blocking(move || run(&home, &root, action)).await {
        Ok(Ok(receipt)) => receipt,
        Ok(Err(status)) => SkillLinkReceipt::new(status, false),
        Err(_) => SkillLinkReceipt::new(LinkStatus::Unavailable, false),
    }
}
/// Startup creates the renamed link only for a proven, owner-created legacy
/// receipt plus exact legacy symlink. Otherwise it only reconciles a moved app.
pub(crate) fn reconcile_on_start(app: &tauri::AppHandle) {
    if let (Ok(home), Ok(root)) = (app.path().home_dir(), app.path().resource_dir()) {
        tauri::async_runtime::spawn_blocking(move || {
            let _ = run(&home, &root, Action::Reconcile);
        });
    }
}
/// Runs only in the current account before app resources are removed. A
/// customized/unknown link is left untouched. No device core is launched.
pub fn uninstall_managed_skill() -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) else {
        return false;
    };
    let Some(bin) = exe.parent() else {
        return false;
    };
    #[cfg(target_os = "macos")]
    let root = match bin
        .parent()
        .filter(|p| bin.ends_with("MacOS") && p.ends_with("Contents"))
    {
        Some(contents) => contents.join("Resources"),
        None => return false,
    };
    #[cfg(not(target_os = "macos"))]
    let root = bin.to_owned();
    matches!(
        run(&home, &root, Action::Uninstall),
        Ok(SkillLinkReceipt {
            status: LinkStatus::Unlinked,
            ..
        })
    )
}

#[cfg(unix)]
mod platform {
    use super::*;
    use rustix::{
        fs::{self as r, AtFlags, FileType, Mode, OFlags},
        io::Errno,
    };
    use std::{
        fs::File,
        io::Write,
        os::unix::{ffi::OsStrExt, fs::MetadataExt},
        path::Component,
    };

    pub(super) struct Directory(File);
    const DIR_FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    fn owner_dir(file: &File) -> Result<()> {
        let m = file.metadata().map_err(|_| LinkStatus::Conflict)?;
        if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o022 != 0 {
            return Err(LinkStatus::Conflict);
        }
        Ok(())
    }
    impl Directory {
        pub(super) fn open(home: &Path, create: bool) -> Result<Option<Self>> {
            // Descriptor-relative walk even for the home, refusing any symlink.
            let mut parts = home.components();
            if parts.next() != Some(Component::RootDir) {
                return Err(LinkStatus::Conflict);
            }
            let mut fd = File::from(
                r::open("/", DIR_FLAGS, Mode::empty()).map_err(|_| LinkStatus::Conflict)?,
            );
            for part in parts {
                let Component::Normal(name) = part else {
                    return Err(LinkStatus::Conflict);
                };
                fd = File::from(
                    r::openat(&fd, name, DIR_FLAGS, Mode::empty())
                        .map_err(|_| LinkStatus::Conflict)?,
                );
            }
            owner_dir(&fd)?;
            for name in [".agent", "skills"] {
                match r::openat(&fd, name, DIR_FLAGS, Mode::empty()) {
                    Ok(next) => fd = File::from(next),
                    Err(Errno::NOENT) if !create => return Ok(None),
                    Err(Errno::NOENT) => {
                        match r::mkdirat(&fd, name, Mode::from_raw_mode(0o700)) {
                            Ok(()) | Err(Errno::EXIST) => (),
                            Err(_) => return Err(LinkStatus::Conflict),
                        }
                        fd = File::from(
                            r::openat(&fd, name, DIR_FLAGS, Mode::empty())
                                .map_err(|_| LinkStatus::Conflict)?,
                        );
                    }
                    Err(_) => return Err(LinkStatus::Conflict),
                }
                owner_dir(&fd)?;
            }
            Ok(Some(Self(fd)))
        }
        pub(super) fn link_target(&self, name: &str) -> Result<Option<PathBuf>> {
            let stat = match r::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(Errno::NOENT) => return Ok(None),
                Err(_) => return Err(LinkStatus::Conflict),
            };
            if !FileType::from_raw_mode(stat.st_mode).is_symlink()
                || stat.st_uid != rustix::process::geteuid().as_raw()
            {
                return Err(LinkStatus::Conflict);
            }
            let dest =
                r::readlinkat(&self.0, name, Vec::new()).map_err(|_| LinkStatus::Conflict)?;
            Ok(Some(PathBuf::from(std::ffi::OsStr::from_bytes(
                dest.as_bytes(),
            ))))
        }
        pub(super) fn make_link(&self, name: &str, target: &Path) -> Result<()> {
            r::symlinkat(target, &self.0, name).map_err(|e| {
                if e == Errno::EXIST {
                    LinkStatus::Conflict
                } else {
                    LinkStatus::LinkUnsupported
                }
            })
        }
        pub(super) fn remove_link(&self, name: &str, expected: &Path) -> Result<()> {
            if self.link_target(name)?.as_deref() != Some(expected) {
                return Err(LinkStatus::Conflict);
            }
            r::unlinkat(&self.0, name, AtFlags::empty()).map_err(|_| LinkStatus::Conflict)
        }
        pub(super) fn replace_link(&self, expected: &Path, target: &Path) -> Result<()> {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            {
                let tmp = format!(".devbridge-skill-link-{}", uuid::Uuid::new_v4());
                if self.link_target(LINK)?.as_deref() != Some(expected) {
                    return Err(LinkStatus::Conflict);
                }
                self.make_link(&tmp, target)?;
                // Exchange rather than overwriting: in an unexpected race the
                // displaced entry is preserved and never recursively deleted.
                if r::renameat_with(&self.0, &tmp, &self.0, LINK, r::RenameFlags::EXCHANGE).is_err()
                {
                    self.remove_link(&tmp, target)?;
                    return Err(LinkStatus::RelinkRequired);
                }
                if self.link_target(&tmp).ok().flatten().as_deref() != Some(expected) {
                    if self.link_target(LINK).ok().flatten().as_deref() == Some(target)
                        && r::renameat_with(&self.0, &tmp, &self.0, LINK, r::RenameFlags::EXCHANGE)
                            .is_ok()
                    {
                        let _ = self.remove_link(&tmp, target);
                    }
                    return Err(LinkStatus::Conflict);
                }
                self.remove_link(&tmp, expected)
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            {
                let _ = (expected, target);
                Err(LinkStatus::RelinkRequired)
            }
        }
        pub(super) fn marker(&self, spec: LinkSpec) -> Result<Option<PathBuf>> {
            let f = match r::openat(
                &self.0,
                spec.receipt,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(f) => File::from(f),
                Err(Errno::NOENT) => return Ok(None),
                Err(_) => return Err(LinkStatus::Conflict),
            };
            devbridge_storage::verify_private_file(&f).map_err(|_| LinkStatus::Conflict)?;
            let mut bytes = Vec::new();
            f.take(MAX_RECEIPT + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| LinkStatus::Conflict)?;
            decode(&bytes, spec).map(Some)
        }
        pub(super) fn write_marker(
            &self,
            spec: LinkSpec,
            previous: Option<&Path>,
            target: &Path,
        ) -> Result<()> {
            if self.marker(spec)?.as_deref() != previous {
                return Err(LinkStatus::Conflict);
            }
            if previous == Some(target) {
                return Ok(());
            }
            let tmp = format!(".devbridge-receipt-{}", uuid::Uuid::new_v4());
            let bytes = encode(target, spec)?;
            let mut f = File::from(
                r::openat(
                    &self.0,
                    &tmp,
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o600),
                )
                .map_err(|_| LinkStatus::Unavailable)?,
            );
            let result = (|| {
                f.write_all(&bytes)
                    .and_then(|_| f.sync_all())
                    .map_err(|_| LinkStatus::Unavailable)?;
                if self.marker(spec)?.as_deref() != previous {
                    return Err(LinkStatus::Conflict);
                }
                if previous.is_none() {
                    r::linkat(&self.0, &tmp, &self.0, spec.receipt, AtFlags::empty())
                        .map_err(|_| LinkStatus::Conflict)
                } else {
                    r::renameat(&self.0, &tmp, &self.0, spec.receipt)
                        .map_err(|_| LinkStatus::Conflict)
                }
            })();
            // This unique name was exclusively created by this operation.
            let _ = r::unlinkat(&self.0, &tmp, AtFlags::empty());
            result?;
            self.0.sync_all().map_err(|_| LinkStatus::Unavailable)?;
            Ok(())
        }
        pub(super) fn remove_marker(&self, spec: LinkSpec, expected: &Path) -> Result<()> {
            if self.marker(spec)?.as_deref() != Some(expected) {
                return Err(LinkStatus::Conflict);
            }
            r::unlinkat(&self.0, spec.receipt, AtFlags::empty()).map_err(|_| LinkStatus::Conflict)
        }
    }
}
#[cfg(windows)]
mod platform {
    use super::*;
    use std::{
        fs::{File, OpenOptions},
        io::{ErrorKind, Write},
        os::windows::fs::OpenOptionsExt,
    };
    use windows_permissions::{
        constants::{SeObjectType, SecurityInformation},
        utilities::current_process_sid,
        wrappers::{ConvertStringSidToSid, GetSecurityInfo},
    };
    pub(super) struct Directory {
        path: PathBuf,
        _anchors: Vec<File>,
    }
    fn normalize_target(path: &Path) -> Result<PathBuf> {
        use std::path::{Component, Prefix};
        let mut parts = path.components();
        let drive = match parts.next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
                _ => return Err(LinkStatus::Conflict),
            },
            _ => return Err(LinkStatus::Conflict),
        };
        if parts.next() != Some(Component::RootDir) {
            return Err(LinkStatus::Conflict);
        }
        let mut normalized = PathBuf::from(format!(r"\\?\{}:\", char::from(drive)));
        for part in parts {
            match part {
                Component::Normal(name) => normalized.push(name),
                _ => return Err(LinkStatus::Conflict),
            }
        }
        Ok(normalized)
    }
    fn open_dir(path: &Path) -> Result<File> {
        let f = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(0x0200_0000 | 0x0020_0000)
            .open(path)
            .map_err(|_| LinkStatus::Conflict)?;
        let m = f.metadata().map_err(|_| LinkStatus::Conflict)?;
        if !m.is_dir() || reparse(&m) {
            return Err(LinkStatus::Conflict);
        }
        Ok(f)
    }
    impl Directory {
        pub(super) fn open(home: &Path, create: bool) -> Result<Option<Self>> {
            if !home.is_absolute() {
                return Err(LinkStatus::Conflict);
            }
            // The actual profile root must belong to the current account, not
            // SYSTEM/another administrative user's profile.
            let owner = current_process_sid().map_err(|_| LinkStatus::Conflict)?;
            for service in ["S-1-5-18", "S-1-5-19", "S-1-5-20"] {
                if owner == ConvertStringSidToSid(service).map_err(|_| LinkStatus::Conflict)? {
                    return Err(LinkStatus::Conflict);
                }
            }
            let home_file = open_dir(home)?;
            let sd = GetSecurityInfo(
                &home_file,
                SeObjectType::SE_FILE_OBJECT,
                SecurityInformation::Owner,
            )
            .map_err(|_| LinkStatus::Conflict)?;
            if sd.owner() != Some(&*owner) {
                return Err(LinkStatus::Conflict);
            }
            devbridge_storage::verify_private_directory(home).map_err(|_| LinkStatus::Conflict)?;
            let mut path = home.canonicalize().map_err(|_| LinkStatus::Conflict)?;
            let mut anchors = vec![home_file];
            for component in [".agent", "skills"] {
                path.push(component);
                match fs::symlink_metadata(&path) {
                    Ok(_) => (),
                    Err(e) if e.kind() == ErrorKind::NotFound && !create => return Ok(None),
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        devbridge_storage::ensure_private_directory(&path)
                            .map_err(|_| LinkStatus::Conflict)?;
                    }
                    Err(_) => return Err(LinkStatus::Conflict),
                }
                anchors.push(open_dir(&path)?);
                devbridge_storage::verify_private_directory(&path)
                    .map_err(|_| LinkStatus::Conflict)?;
            }
            Ok(Some(Self {
                path,
                _anchors: anchors,
            }))
        }
        pub(super) fn link_target(&self, name: &str) -> Result<Option<PathBuf>> {
            let p = self.path.join(name);
            match fs::symlink_metadata(&p) {
                Ok(m) if m.file_type().is_symlink() => {
                    normalize_target(&fs::read_link(&p).map_err(|_| LinkStatus::Conflict)?)
                        .map(Some)
                }
                Ok(_) => Err(LinkStatus::Conflict),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(_) => Err(LinkStatus::Conflict),
            }
        }
        pub(super) fn make_link(&self, name: &str, target: &Path) -> Result<()> {
            std::os::windows::fs::symlink_dir(target, self.path.join(name)).map_err(|e| {
                if e.kind() == ErrorKind::AlreadyExists {
                    LinkStatus::Conflict
                } else {
                    LinkStatus::LinkUnsupported
                }
            })
        }
        pub(super) fn remove_link(&self, name: &str, expected: &Path) -> Result<()> {
            if self.link_target(name)?.as_deref() != Some(expected) {
                return Err(LinkStatus::Conflict);
            }
            // Windows removes a directory symlink itself; no recursive remove.
            fs::remove_dir(self.path.join(name)).map_err(|_| LinkStatus::Conflict)
        }
        pub(super) fn replace_link(&self, _expected: &Path, _target: &Path) -> Result<()> {
            // No atomic, verified link exchange available here. In-place
            // updates keep the real link; for a changed location owner must
            // explicitly remove the proven old link and install again.
            Err(LinkStatus::RelinkRequired)
        }
        pub(super) fn marker(&self, spec: LinkSpec) -> Result<Option<PathBuf>> {
            let f = match OpenOptions::new()
                .read(true)
                .share_mode(3)
                .custom_flags(0x0020_0000)
                .open(self.path.join(spec.receipt))
            {
                Ok(f) => f,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(LinkStatus::Conflict),
            };
            devbridge_storage::verify_private_file(&f).map_err(|_| LinkStatus::Conflict)?;
            let mut bytes = Vec::new();
            f.take(MAX_RECEIPT + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| LinkStatus::Conflict)?;
            decode(&bytes, spec).map(Some)
        }
        pub(super) fn write_marker(
            &self,
            spec: LinkSpec,
            previous: Option<&Path>,
            target: &Path,
        ) -> Result<()> {
            if self.marker(spec)?.as_deref() != previous {
                return Err(LinkStatus::Conflict);
            }
            if previous == Some(target) {
                return Ok(());
            }
            let mut file =
                tempfile::NamedTempFile::new_in(&self.path).map_err(|_| LinkStatus::Unavailable)?;
            devbridge_storage::verify_private_file(file.as_file())
                .map_err(|_| LinkStatus::Conflict)?;
            file.write_all(&encode(target, spec)?)
                .and_then(|_| file.as_file().sync_all())
                .map_err(|_| LinkStatus::Unavailable)?;
            if self.marker(spec)?.as_deref() != previous {
                return Err(LinkStatus::Conflict);
            }
            if previous.is_none() {
                file.persist_noclobber(self.path.join(spec.receipt))
                    .map_err(|_| LinkStatus::Conflict)?;
            } else {
                file.persist(self.path.join(spec.receipt))
                    .map_err(|_| LinkStatus::Conflict)?;
            }
            Ok(())
        }
        pub(super) fn remove_marker(&self, spec: LinkSpec, expected: &Path) -> Result<()> {
            if self.marker(spec)?.as_deref() != Some(expected) {
                return Err(LinkStatus::Conflict);
            }
            fs::remove_file(self.path.join(spec.receipt)).map_err(|_| LinkStatus::Conflict)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(
    ) -> std::result::Result<(tempfile::TempDir, PathBuf, PathBuf), Box<dyn std::error::Error>>
    {
        let tmp = tempfile::tempdir()?;
        let base = tmp.path().canonicalize()?;
        let home = base.join("home");
        fs::create_dir(&home)?;
        let resources = base.join("resources");
        fs::create_dir_all(resources.join("skills/agentlink"))?;
        fs::write(resources.join("skills/agentlink/SKILL.md"), CONTENT)?;
        Ok((tmp, home, resources))
    }
    #[test]
    fn actual_tauri_build_resource_is_available(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let exe = std::env::current_exe()?;
        let bin_dir = exe
            .parent()
            .and_then(Path::parent)
            .ok_or("missing build output")?;
        assert_eq!(
            resource(bin_dir)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?,
            bin_dir.canonicalize()?.join("skills/agentlink")
        );
        Ok(())
    }
    #[cfg(windows)]
    #[test]
    fn windows_link_or_explicit_unsupported_never_copies(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (_tmp, home, resources) = fixture()?;
        let link = home.join(".agent/skills/agentlink");
        match run(&home, &resources, Action::Link) {
            Ok(receipt) => {
                assert_eq!(receipt, SkillLinkReceipt::new(LinkStatus::Linked, true));
                assert_eq!(fs::read(link.join("SKILL.md"))?, CONTENT);
                assert_eq!(
                    run(&home, &resources, Action::Uninstall)
                        .map_err(|status| format!("unexpected skill link status: {status:?}"))?
                        .status,
                    LinkStatus::Unlinked
                );
            }
            Err(LinkStatus::LinkUnsupported) => assert!(!link.exists()),
            result => return Err(format!("unexpected native link result {result:?}").into()),
        }
        assert_eq!(
            fs::read(resources.join("skills/agentlink/SKILL.md"))?,
            CONTENT
        );
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn linked_idempotent_update_move_and_remove(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (_tmp, home, resources) = fixture()?;
        assert_eq!(
            run(&home, &resources, Action::Reconcile)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?
                .status,
            LinkStatus::Unlinked
        );
        assert!(!home.join(".agent").exists());
        let link = home.join(".agent/skills/agentlink");
        assert_eq!(
            run(&home, &resources, Action::Link)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?,
            SkillLinkReceipt::new(LinkStatus::Linked, true)
        );
        assert_eq!(fs::read(link.join("SKILL.md"))?, CONTENT);
        assert_eq!(
            run(&home, &resources, Action::Link)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?,
            SkillLinkReceipt::new(LinkStatus::Linked, true)
        );
        // Replacing the bundled bytes in place updates the linked view without
        // re-installing or touching the user's agent directory.
        fs::write(
            resources.join("skills/agentlink/SKILL.md"),
            b"upgrade fixture",
        )?;
        assert_eq!(fs::read(link.join("SKILL.md"))?, b"upgrade fixture");
        fs::write(resources.join("skills/agentlink/SKILL.md"), CONTENT)?;
        let moved = resources.with_file_name("new-resources");
        fs::rename(&resources, &moved)?;
        assert_eq!(
            run(&home, &moved, Action::Reconcile)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?,
            SkillLinkReceipt::new(LinkStatus::Linked, true)
        );
        assert_eq!(fs::read_link(&link)?, moved.join("skills/agentlink"));
        assert_eq!(
            run(&home, &moved, Action::Uninstall)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?
                .status,
            LinkStatus::Unlinked
        );
        assert!(!link.exists());
        assert!(!home.join(".agent/skills").join(RECEIPT).exists());
        assert_eq!(fs::read(moved.join("skills/agentlink/SKILL.md"))?, CONTENT);
        assert_eq!(
            run(&home, &moved, Action::Reconcile)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?
                .status,
            LinkStatus::Unlinked
        );
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn managed_legacy_link_migrates_after_verified_new_receipt_even_if_old_bundle_is_gone(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (_tmp, home, resources) = fixture()?;
        {
            let dir = platform::Directory::open(&home, true)
                .map_err(|e| format!("{e:?}"))?
                .ok_or("missing skills directory")?;
            let old = resources.join("skills/devbridge"); // intentionally dangling
            dir.make_link(LEGACY.name, &old)
                .map_err(|e| format!("{e:?}"))?;
            dir.write_marker(LEGACY, None, &old)
                .map_err(|e| format!("{e:?}"))?;
        }
        let skills = home.join(".agent/skills");
        assert_eq!(
            run(&home, &resources, Action::Status),
            Ok(SkillLinkReceipt::new(LinkStatus::RelinkRequired, true))
        );
        assert!(!skills.join(LINK).exists());
        assert_eq!(
            run(&home, &resources, Action::Reconcile),
            Ok(SkillLinkReceipt::new(LinkStatus::Linked, true))
        );
        assert_eq!(fs::read(skills.join(LINK).join("SKILL.md"))?, CONTENT);
        assert!(fs::symlink_metadata(skills.join(LEGACY.name)).is_err());
        assert!(!skills.join(LEGACY.receipt).exists());
        assert!(skills.join(CURRENT.receipt).is_file());
        assert_eq!(
            run(&home, &resources, Action::Uninstall),
            Ok(SkillLinkReceipt::new(LinkStatus::Unlinked, false))
        );
        assert!(fs::symlink_metadata(skills.join(LINK)).is_err());
        assert!(!skills.join(CURRENT.receipt).exists());
        assert_eq!(
            fs::read(resources.join("skills/agentlink/SKILL.md"))?,
            CONTENT
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn migration_never_overwrites_a_custom_new_entry_and_uninstall_only_removes_proven_old_link(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (_tmp, home, resources) = fixture()?;
        {
            let dir = platform::Directory::open(&home, true)
                .map_err(|e| format!("{e:?}"))?
                .ok_or("missing skills directory")?;
            let old = resources.join("skills/devbridge");
            dir.make_link(LEGACY.name, &old)
                .map_err(|e| format!("{e:?}"))?;
            dir.write_marker(LEGACY, None, &old)
                .map_err(|e| format!("{e:?}"))?;
        }
        let skills = home.join(".agent/skills");
        let custom = skills.join(LINK);
        fs::create_dir(&custom)?;
        fs::write(custom.join("SKILL.md"), b"owner custom skill")?;
        assert_eq!(
            run(&home, &resources, Action::Reconcile),
            Err(LinkStatus::Conflict)
        );
        assert!(fs::symlink_metadata(skills.join(LEGACY.name)).is_ok());
        assert!(skills.join(LEGACY.receipt).is_file());
        assert_eq!(
            run(&home, &resources, Action::Uninstall),
            Err(LinkStatus::Conflict)
        );
        assert_eq!(fs::read(custom.join("SKILL.md"))?, b"owner custom skill");
        assert!(fs::symlink_metadata(skills.join(LEGACY.name)).is_err());
        assert!(!skills.join(LEGACY.receipt).exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unknown_legacy_link_and_exact_unmanaged_new_link_are_not_deleted_or_adopted(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (_tmp, home, resources) = fixture()?;
        let skills = home.join(".agent/skills");
        fs::create_dir_all(&skills)?;
        let old = resources.join("skills/devbridge");
        std::os::unix::fs::symlink(&old, skills.join(LEGACY.name))?;
        let target = resources.join("skills/agentlink");
        assert_eq!(
            run(&home, &resources, Action::Reconcile),
            Ok(SkillLinkReceipt::new(LinkStatus::Unlinked, false))
        );
        std::os::unix::fs::symlink(&target, skills.join(LINK))?;
        for action in [Action::Reconcile, Action::Unlink, Action::Uninstall] {
            assert_eq!(
                run(&home, &resources, action),
                Ok(SkillLinkReceipt::new(LinkStatus::Linked, false))
            );
            assert_eq!(fs::read_link(skills.join(LINK))?, target);
            assert_eq!(fs::read_link(skills.join(LEGACY.name))?, old);
        }
        // Explicit adoption may claim only the identical current link; the
        // unrecorded old symlink stays untouched even on final uninstall.
        assert_eq!(
            run(&home, &resources, Action::Link),
            Ok(SkillLinkReceipt::new(LinkStatus::Linked, true))
        );
        assert_eq!(
            run(&home, &resources, Action::Uninstall),
            Ok(SkillLinkReceipt::new(LinkStatus::Unlinked, false))
        );
        assert_eq!(fs::read_link(skills.join(LEGACY.name))?, old);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn custom_entries_and_unmanaged_broken_links_are_preserved(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (_tmp, home, resources) = fixture()?;
        let skills = home.join(".agent/skills");
        fs::create_dir_all(&skills)?;
        let link = skills.join(LINK);
        fs::create_dir(&link)?;
        fs::write(link.join("SKILL.md"), b"my skill")?;
        for action in [
            Action::Link,
            Action::Unlink,
            Action::Uninstall,
            Action::Reconcile,
        ] {
            assert_eq!(run(&home, &resources, action), Err(LinkStatus::Conflict));
        }
        assert_eq!(fs::read(link.join("SKILL.md"))?, b"my skill");
        fs::remove_file(link.join("SKILL.md"))?;
        fs::remove_dir(&link)?;
        let old = resources
            .with_file_name("unknown-old")
            .join("skills/agentlink");
        std::os::unix::fs::symlink(&old, &link)?;
        assert_eq!(
            run(&home, &resources, Action::Reconcile)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?
                .status,
            LinkStatus::Conflict
        );
        assert_eq!(
            run(&home, &resources, Action::Uninstall)
                .map_err(|status| format!("unexpected skill link status: {status:?}"))?
                .status,
            LinkStatus::Conflict
        );
        assert_eq!(fs::read_link(&link)?, old);
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn symlinked_parent_and_corrupt_resource_or_receipt_fail_closed(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (_tmp, home, resources) = fixture()?;
        let outside = resources.with_file_name("outside");
        fs::create_dir(&outside)?;
        std::os::unix::fs::symlink(&outside, home.join(".agent"))?;
        assert_eq!(
            run(&home, &resources, Action::Link),
            Err(LinkStatus::Conflict)
        );
        assert_eq!(fs::read_dir(&outside)?.count(), 0);
        fs::remove_file(home.join(".agent"))?;
        fs::write(
            resources.join("skills/agentlink/SKILL.md"),
            b"changed outside bundle",
        )?;
        assert_eq!(
            run(&home, &resources, Action::Link),
            Err(LinkStatus::Unavailable)
        );
        assert!(!home.join(".agent").exists());
        fs::write(resources.join("skills/agentlink/SKILL.md"), CONTENT)?;
        run(&home, &resources, Action::Link)
            .map_err(|status| format!("unexpected skill link status: {status:?}"))?;
        fs::write(home.join(".agent/skills").join(RECEIPT), b"untrusted")?;
        assert_eq!(
            run(&home, &resources, Action::Uninstall),
            Err(LinkStatus::Conflict)
        );
        assert_eq!(
            fs::read(home.join(".agent/skills/agentlink/SKILL.md"))?,
            CONTENT
        );
        Ok(())
    }
}
