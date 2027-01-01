//! Target-local recovery. Never kill a process or infer absence from a stale PID.
#[cfg(any(test, target_os = "macos"))]
use super::error;
use super::state::{checked_entry, private_dir, save_state, Installed};
use super::{verify_platform, PluginId, Result};
use std::{fs, path::Path};
use tempfile::TempDir;
use uuid::Uuid;

const UNKNOWN: &str = "无法核实驱动进程或资源。请关闭本机 CUA 驱动后重试。";
#[cfg(target_os = "macos")]
const BUSY: &str = "受管驱动仍在运行。请先结束本机窗口操作，再重试。";

fn scratch_parent(plugin_dir: &Path) -> &Path {
    if cfg!(target_os = "macos") {
        Path::new("/tmp")
    } else {
        plugin_dir
    }
}
fn scratch_name(id: Uuid) -> String {
    format!("db-cua-r-{}", id.simple())
}

pub(super) fn prepare(dir: &Path) -> Result<(Uuid, TempDir)> {
    let id = Uuid::new_v4();
    let name = scratch_name(id);
    let mut b = tempfile::Builder::new();
    b.prefix(&name).rand_bytes(0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(fs::Permissions::from_mode(0o700));
    }
    let scratch = b
        .tempdir_in(scratch_parent(dir))
        .map_err(|_| "无法创建驱动私有目录")?;
    private_dir(scratch.path(), false)?;
    Ok((id, scratch))
}
pub(super) fn arm(
    dir: &Path,
    state: &mut Installed,
    id: Uuid,
    scratch: &mut TempDir,
) -> Result<()> {
    if state.preflight_pending
        || state.preflight_scratch.is_some()
        || scratch.path() != scratch_parent(dir).join(scratch_name(id))
    {
        return Err(UNKNOWN.into());
    }
    state.preflight_pending = true;
    state.preflight_scratch = Some(id);
    save_state(dir, state)?;
    // If this future is cancelled, leave the exact journaled directory for
    // local recovery. Ordinary success explicitly reaps and closes it first.
    scratch.disable_cleanup(true);
    Ok(())
}
pub(super) fn finish(dir: &Path, state: &mut Installed, scratch: TempDir) -> Result<()> {
    scratch
        .close()
        .map_err(|_| "驱动私有目录尚未清理，请在插件中心核实并恢复")?;
    clear(dir, state)
}
fn clear(dir: &Path, state: &mut Installed) -> Result<()> {
    state.preflight_pending = false;
    state.preflight_scratch = None;
    save_state(dir, state)
}

#[cfg(target_os = "macos")]
async fn no_driver(entry: &Path, _dir: &Path, scratch: Option<&Path>) -> Result<()> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    // Query only the fixed native images and journaled workspace, not global command lines.
    // Our own executable is a positive control: an empty/incomplete/failed
    // lsof query is never proof that the orphan is gone.
    let own = fs::canonicalize(std::env::current_exe().map_err(error)?).map_err(error)?;
    let driver = fs::canonicalize(entry).map_err(error)?;
    if own == driver {
        return Err(UNKNOWN.into());
    }
    let helper = if entry.ends_with(super::CUA_ENTRY) {
        let bundle = entry.ancestors().nth(3).ok_or(UNKNOWN)?;
        let helper = bundle.join("Contents/Helpers/cua-launch-helper");
        if helper
            .ancestors()
            .take(3)
            .any(|p| fs::symlink_metadata(p).map_or(true, |m| m.file_type().is_symlink()))
        {
            return Err(UNKNOWN.into());
        }
        let mut check = tokio::process::Command::new("/usr/bin/codesign");
        check.args(["--verify","--strict","--deep","-R=identifier \"com.trycua.driver\" and anchor apple generic and certificate leaf[subject.OU] = \"YCK386LBJ7\""])
            .arg(bundle).env_clear().env("PATH","/usr/bin:/bin")
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        if !tokio::time::timeout(std::time::Duration::from_secs(6), check.status())
            .await
            .map_err(|_| UNKNOWN)?
            .map_err(|_| UNKNOWN)?
            .success()
        {
            return Err("受管驱动签名未通过，未恢复。".into());
        }
        Some(fs::canonicalize(helper).map_err(|_| UNKNOWN)?)
    } else {
        None
    };
    let mut cmd = tokio::process::Command::new("/usr/sbin/lsof");
    cmd.args(["-nP", "-F0pfn"]);
    let scratch = scratch
        .map(fs::canonicalize)
        .transpose()
        .map_err(|_| UNKNOWN)?;
    if let Some(p) = &scratch {
        // Also inspect open files and working directories in this *one*
        // private workspace: a surviving verifier may not be the driver.
        cmd.arg("+D").arg(p);
    }
    cmd.arg("--");
    if let Some(p) = &scratch {
        cmd.arg(p);
    }
    if let Some(p) = &helper {
        cmd.arg(p);
    }
    let mut child = cmd
        .arg(&own)
        .arg(&driver)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| UNKNOWN)?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut sout = child.stdout.take().ok_or(UNKNOWN)?.take(65537);
    let mut serr = child.stderr.take().ok_or(UNKNOWN)?.take(1025);
    let (status, _, _) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::try_join!(
            child.wait(),
            sout.read_to_end(&mut out),
            serr.read_to_end(&mut err)
        )
    })
    .await
    .map_err(|_| UNKNOWN)?
    .map_err(|_| UNKNOWN)?;
    // Darwin lsof 4.91 returns 1 when *one* requested file is unused
    // (even if the other matched). Accept that only with positive host proof.
    if !matches!(status.code(), Some(0 | 1)) || !err.is_empty() || out.len() > 65536 {
        return Err(UNKNOWN.into());
    }
    use std::os::unix::ffi::OsStrExt;
    let mut pid = None;
    let mut sentinel = false;
    let mut mapped = false;
    for raw in out.split(|b| *b == 0) {
        let field = raw.strip_prefix(b"\n").unwrap_or(raw);
        if let Some(value) = field.strip_prefix(b"p") {
            mapped = false;
            pid = Some(
                std::str::from_utf8(value)
                    .ok()
                    .and_then(|v| v.parse::<u32>().ok())
                    .filter(|id| *id > 0)
                    .ok_or(UNKNOWN)?,
            );
        } else if let Some(fd) = field.strip_prefix(b"f") {
            if fd.is_empty() || fd.len() > 16 {
                return Err(UNKNOWN.into());
            }
            mapped = fd == b"txt";
        } else if let Some(value) = field.strip_prefix(b"n") {
            let p = fs::canonicalize(Path::new(std::ffi::OsStr::from_bytes(value)))
                .map_err(|_| UNKNOWN)?;
            if p == driver
                || helper.as_ref() == Some(&p)
                || scratch.as_ref().is_some_and(|root| p.starts_with(root))
            {
                return Err(BUSY.into());
            }
            if p != own || pid.is_none() {
                return Err(UNKNOWN.into());
            }
            sentinel |= mapped && pid == Some(std::process::id());
        } else if !field.is_empty() {
            return Err(UNKNOWN.into());
        }
    }
    sentinel.then_some(()).ok_or_else(|| UNKNOWN.into())
}

#[cfg(windows)]
async fn no_driver(entry: &Path, dir: &Path, _scratch: Option<&Path>) -> Result<()> {
    super::windows_cua::no_managed_process(entry, dir).await
}
#[cfg(not(any(target_os = "macos", windows)))]
async fn no_driver(_: &Path, _: &Path, _: Option<&Path>) -> Result<()> {
    Err(UNKNOWN.into())
}

/// Older hosts did not bind temporary paths to the pending state. Never adopt
/// or delete a directory just because its name resembles an old scratch name.
fn no_unowned_legacy(root: &Path, prefixes: &[&str]) -> Result<()> {
    for row in fs::read_dir(root).map_err(|_| UNKNOWN)? {
        let row = row.map_err(|_| UNKNOWN)?;
        let name = row.file_name();
        let Some(name) = name.to_str() else { continue };
        let recognized = prefixes.iter().any(|p| {
            name.strip_prefix(p)
                .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        });
        if !recognized {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if fs::symlink_metadata(row.path()).map_err(|_| UNKNOWN)?.uid()
                != super::state::effective_uid()?
            {
                continue;
            }
        }
        return Err("旧版驱动目录归属不明。请由本机管理员检查残留目录后重试。".into());
    }
    Ok(())
}
fn verify_tree(root: &Path) -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let dev = fs::symlink_metadata(root).map_err(|_| UNKNOWN)?.dev();
    let mut queue = vec![(root.to_owned(), 0usize)];
    let mut discovered = 1;
    while let Some((p, depth)) = queue.pop() {
        let m = fs::symlink_metadata(&p).map_err(|_| UNKNOWN)?;
        if m.file_type().is_symlink() || depth > 16 {
            return Err(UNKNOWN.into());
        }
        #[cfg(unix)]
        if m.uid() != super::state::effective_uid()? || m.dev() != dev {
            return Err(UNKNOWN.into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            if m.file_attributes() & 0x400 != 0 {
                return Err(UNKNOWN.into());
            }
            // A surviving process which holds any of these files or directories
            // makes an exclusive read fail. Do not mutate or close its handle.
            let _exclusive = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .custom_flags(0x02000000 | 0x00200000)
                .open(&p)
                .map_err(|_| UNKNOWN)?;
        }
        if m.is_dir() {
            for child in fs::read_dir(&p).map_err(|_| UNKNOWN)? {
                discovered += 1;
                if discovered > 4096 {
                    return Err(UNKNOWN.into());
                }
                queue.push((child.map_err(|_| UNKNOWN)?.path(), depth + 1));
            }
        }
    }
    Ok(())
}
/// Expects both in-process admission and the cross-process management lock.
pub(super) async fn recover(dir: &Path, state: &mut Installed) -> Result<()> {
    if !state.preflight_pending || state.cleanup_pending || state.enabled {
        return Err("当前没有可恢复的驱动检查".into());
    }
    let release = PluginId::CuaDriver.release(state.current_version.as_deref().ok_or(UNKNOWN)?)?;
    let entry = checked_entry(dir, release)?;
    let verified = entry.clone();
    tokio::task::spawn_blocking(move || {
        if verified
            .ancestors()
            .take(release.entry.split('/').count())
            .any(|p| fs::symlink_metadata(p).map_or(true, |m| m.file_type().is_symlink()))
        {
            return Err(UNKNOWN.into());
        }
        verify_platform(&verified, release)
    })
    .await
    .map_err(|_| UNKNOWN)??;
    let scratch = if let Some(id) = state.preflight_scratch {
        let p = scratch_parent(dir).join(scratch_name(id));
        match fs::symlink_metadata(&p) {
            Ok(_) => {
                private_dir(&p, false)?;
                // Reject mount/reparse boundaries or additional owners before
                // passing the private tree to OS inspection or recursive removal.
                let checked = p.clone();
                tokio::task::spawn_blocking(move || verify_tree(&checked))
                    .await
                    .map_err(|_| UNKNOWN)??;
                Some(p)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(UNKNOWN.into()),
        }
    } else {
        None
    };
    #[cfg(windows)]
    let _images = {
        use std::os::windows::fs::OpenOptionsExt;
        // No writes: acquire an exclusive handle that Windows will refuse
        // for a loaded image, even through an alternate path or hard link.
        let hold = |path: &Path| {
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .custom_flags(0x00200000)
                .open(path)
                .map_err(|_| UNKNOWN)
        };
        [
            hold(&entry)?,
            hold(&entry.with_file_name("cua-driver-uia.exe"))?,
        ]
    };
    no_driver(&entry, dir, scratch.as_deref()).await?;
    if let Some(root) = scratch {
        tokio::task::spawn_blocking(move || fs::remove_dir_all(root))
            .await
            .map_err(|_| UNKNOWN)?
            .map_err(|_| UNKNOWN)?;
    } else if state.preflight_scratch.is_some() {
        // A previous cleanup may have removed scratch before saving state.
    } else if cfg!(target_os = "macos") {
        no_unowned_legacy(Path::new("/tmp"), &["db-cua-", "db-cua-w-"])?;
    } else {
        no_unowned_legacy(dir, &["cua-check-", "cua-read-"])?;
        let version = super::state::version_path(dir, release);
        no_unowned_legacy(version.parent().ok_or(UNKNOWN)?, &["cua-trust-"])?;
    }
    clear(dir, state)
}

#[cfg(test)]
mod tests {
    use super::super::state::{ensure_layout, read_state};
    use super::*;
    #[test]
    fn abandoned_scratch_is_exact_and_retained_until_confirmed_cleanup() -> Result<()> {
        let tmp = tempfile::tempdir().map_err(error)?;
        let root = tmp.path().join("plugins").join("cua-driver");
        ensure_layout(&root)?;
        let mut state = Installed::default();
        let (id, mut scratch) = prepare(&root)?;
        let (other, wrong) = prepare(&root)?;
        assert!(arm(&root, &mut state, other, &mut scratch).is_err());
        assert!(!root.join("state.json").exists());
        arm(&root, &mut state, id, &mut scratch)?;
        let path = scratch.path().to_owned();
        drop(scratch);
        assert!(path.is_dir());
        let persisted = read_state(&root, PluginId::CuaDriver)?;
        assert!(persisted.preflight_pending);
        assert_eq!(persisted.preflight_scratch, Some(id));
        assert!(wrong.path().is_dir());
        fs::remove_dir(path).map_err(error)?;
        Ok(())
    }
    #[test]
    fn unidentified_legacy_resources_are_never_deleted() -> Result<()> {
        let tmp = tempfile::tempdir().map_err(error)?;
        let unbound = tmp.path().join("db-cua-w-Ab012x");
        fs::create_dir(&unbound).map_err(error)?;
        assert!(no_unowned_legacy(tmp.path(), &["db-cua-", "db-cua-w-"]).is_err());
        assert!(unbound.exists());
        fs::remove_dir(unbound).map_err(error)?;
        no_unowned_legacy(tmp.path(), &["db-cua-", "db-cua-w-"])
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn native_mapped_image_blocks_recovery_without_stopping_it() -> Result<()> {
        use std::process::Stdio;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Positive handshake: the exact fixture process is alive, not merely spawned.
        let cat = Path::new("/bin/cat");
        let mut child = tokio::process::Command::new(cat)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(error)?;
        let mut input = child.stdin.take().ok_or(UNKNOWN)?;
        let mut output = child.stdout.take().ok_or(UNKNOWN)?;
        input.write_all(b"ok").await.map_err(error)?;
        let mut read = [0; 2];
        output.read_exact(&mut read).await.map_err(error)?;
        assert_eq!(&read, b"ok");
        assert!(matches!(no_driver(cat,Path::new("/"),None).await,Err(reason) if reason==BUSY));
        assert!(child.try_wait().map_err(error)?.is_none());
        drop(input);
        assert!(child.wait().await.map_err(error)?.success());
        Ok(())
    }
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(windows, target_arch = "x86_64")
    ))]
    #[test]
    #[ignore = "Invoked only by native_interrupted_operation_recovers_from_exact_installed_release"]
    fn child_exits_with_cleanup_obligation() -> Result<()> {
        let Some(dir) = std::env::var_os("AGENTLINK_R06_PRIVATE_TEST_DIR") else {
            return Ok(());
        };
        let dir = Path::new(&dir);
        let _lock = super::super::lock_dir(dir)?;
        let mut state = super::super::read_state(dir, PluginId::CuaDriver)?;
        let (id, mut scratch) = prepare(dir)?;
        arm(dir, &mut state, id, &mut scratch)?;
        fs::write(scratch.path().join("operation.json"), b"{}").map_err(error)?;
        // Simulate abrupt host exit: OS releases locks, no Rust cleanup runs.
        std::process::exit(86)
    }

    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(windows, target_arch = "x86_64")
    ))]
    #[tokio::test]
    #[ignore = "Explicit locally cached vendor CUA archive; no download or window access"]
    async fn native_interrupted_operation_recovers_from_exact_installed_release() -> Result<()> {
        use super::super::{apply, Operation, Source};
        use super::super::{artifacts::unpack_release, state::version_path};
        use crate::ipc::{DesktopAppCore, SameUserIpcGuard};
        let archive =
            std::env::var_os("AGENTLINK_TEST_CUA_ARCHIVE").ok_or("missing fixture archive")?;
        let temp = tempfile::tempdir().map_err(error)?;
        let core = DesktopAppCore::with_store_and_dir(
            SameUserIpcGuard::with_owner("fixture"),
            temp.path().join("desktop"),
            &agentlink_identity::MemoryCredentialStore::new(),
        )
        .map_err(error)?;
        let id = PluginId::CuaDriver;
        let release = id.latest();
        let dir = core.plugins.root()?.join(id.key());
        ensure_layout(&dir)?;
        private_dir(&dir.join("versions"), true)?;
        private_dir(&dir.join("versions").join(release.version), true)?;
        let dest = version_path(&dir, release);
        private_dir(&dest, true)?;
        unpack_release(Path::new(&archive), &dest, id, release, Source::Github)?;
        let entry = checked_entry(&dir, release)?;
        verify_platform(&entry, release)?;
        save_state(
            &dir,
            &Installed {
                current_version: Some(release.version.into()),
                ..Default::default()
            },
        )?;
        let crashed = std::process::Command::new(std::env::current_exe().map_err(error)?)
            .args([
                "--ignored",
                "--exact",
                "plugins::cua_recovery::tests::child_exits_with_cleanup_obligation",
            ])
            .env("AGENTLINK_R06_PRIVATE_TEST_DIR", &dir)
            .output()
            .map_err(error)?;
        assert_eq!(crashed.status.code(), Some(86));
        let journal = read_state(&dir, id)?.preflight_scratch.ok_or(UNKNOWN)?;
        let owned = scratch_parent(&dir).join(scratch_name(journal));
        let (_other, unrelated) = prepare(&dir)?;
        let lock = super::super::lock_dir(&dir)?;
        assert!(apply(&core, id, Operation::Recover, None).await.is_err());
        assert!(owned.is_dir());
        drop(lock);
        assert!(core.plugins.row(id)?.management_blocked);
        let live_resource = fs::File::open(owned.join("operation.json")).map_err(error)?;
        assert!(apply(&core, id, Operation::Recover, None).await.is_err());
        assert!(core.plugins.row(id)?.management_blocked);
        drop(live_resource);
        #[cfg(unix)]
        {
            let linked = owned.join("unverified");
            std::os::unix::fs::symlink(unrelated.path(), &linked).map_err(error)?;
            assert!(apply(&core, id, Operation::Recover, None).await.is_err());
            assert!(owned.is_dir() && unrelated.path().is_dir());
            fs::remove_file(linked).map_err(error)?;
        }
        let row = apply(&core, id, Operation::Recover, None).await?;
        assert!(!row.management_blocked && !row.enabled);
        assert_eq!(row.current_version.as_deref(), Some(release.version));
        assert!(unrelated.path().is_dir() && !owned.exists());
        assert!(apply(&core, id, Operation::Recover, None).await.is_err());
        Ok(())
    }
}
