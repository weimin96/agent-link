// No sudo, system PATH edits, or changes to npm-managed executables.
use std::{
    env, fs,
    io::{self, Read, Seek, Write},
    os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
const TOOLS: [&str; 2] = ["agentlink", "agentlink-mcp"];
const PROFILE_BLOCK: &str = "\n# AgentLink CLI (user-local tools)\ncase \":$PATH:\" in *\":$HOME/.local/bin:\"*) ;; *) export PATH=\"$PATH${PATH:+:}$HOME/.local/bin\" ;; esac\n";
fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "CLI path not owner-controlled",
    )
}
fn directory(p: &Path, create: bool) -> io::Result<()> {
    if create {
        match fs::DirBuilder::new().mode(0o700).create(p) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => (),
        }
    }
    let m = fs::symlink_metadata(p)?;
    if !m.is_dir() || m.uid() != rustix::process::getuid().as_raw() || m.mode() & 0o022 != 0 {
        return Err(denied());
    }
    Ok(())
}
fn profile(home: &Path, shell: &Path, zdotdir: Option<&Path>) -> Option<PathBuf> {
    match shell.file_name()?.to_str()? {
        "zsh" if zdotdir.is_none_or(|d| d == home) => Some(home.join(".zprofile")),
        "bash" => Some(
            [".bash_profile", ".bash_login", ".profile"]
                .into_iter()
                .map(|s| home.join(s))
                .find(|p| fs::symlink_metadata(p).is_ok())
                .unwrap_or_else(|| home.join(".profile")),
        ),
        "sh" => Some(home.join(".profile")),
        _ => None,
    }
}
fn ensure_profile(p: &Path) -> io::Result<()> {
    let create = fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    // Never append to a link, device, shared file or non-regular shell startup file.
    if !create && !fs::symlink_metadata(p)?.is_file() {
        return Err(denied());
    }
    let mut f = fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create_new(create)
        .mode(0o600)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(p)?;
    let m = f.metadata()?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != rustix::process::getuid().as_raw()
        || m.mode() & 0o022 != 0
        || m.len() > 1024 * 1024
    {
        return Err(denied());
    }
    rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
    let mut bytes = Vec::new();
    f.rewind()?;
    (&f).take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(denied());
    }
    if !bytes
        .windows(PROFILE_BLOCK.len())
        .any(|b| b == PROFILE_BLOCK.as_bytes())
    {
        f.write_all(PROFILE_BLOCK.as_bytes())?;
    }
    Ok(())
}
pub fn register_installed() -> io::Result<()> {
    let home = dirs::home_dir().ok_or_else(denied)?;
    let exe = env::current_exe()?.canonicalize()?;
    // App Translocation, mounted DMGs, development builds and copies in
    // Downloads must never register a transient executable.
    let rel = Path::new("AgentLink.app/Contents/MacOS/agentlink-desktop");
    if exe != Path::new("/Applications").join(rel) && exe != home.join("Applications").join(rel) {
        return Ok(());
    }
    let bin = exe.parent().ok_or_else(denied)?;
    let search = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    let shell = env::var_os("SHELL")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/bin/zsh".into());
    register(
        &home,
        bin,
        &search,
        &shell,
        env::var_os("ZDOTDIR").as_deref().map(Path::new),
    )
}
fn register(
    home: &Path,
    bundle_bin: &Path,
    search: &[PathBuf],
    shell: &Path,
    zdotdir: Option<&Path>,
) -> io::Result<()> {
    for name in TOOLS {
        let m = fs::symlink_metadata(bundle_bin.join(name))?;
        if !m.is_file() || m.mode() & 0o111 == 0 {
            return Err(denied());
        }
    }
    directory(home, false)?;
    let local = home.join(".local");
    let local_bin = local.join("bin");
    let home_bin = home.join("bin");
    let bin = if search.contains(&home_bin) && directory(&home_bin, false).is_ok() {
        home_bin
    } else {
        directory(&local, true)?;
        directory(&local_bin, true)?;
        local_bin
    };
    let mut managed = false;
    for name in TOOLS {
        let target = bundle_bin.join(name);
        let link = bin.join(name);
        // An npm/global executable already discoverable in another PATH directory
        // keeps ownership and priority. Do not place a new shim ahead of it.
        if search.iter().any(|p| {
            p.is_absolute()
                && p != &bin
                && fs::metadata(p.join(name)).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        }) {
            continue;
        }
        match symlink(&target, &link) {
            Ok(()) => managed = true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                managed |= fs::read_link(&link).is_ok_and(|p| p == target);
            }
            Err(e) => return Err(e),
        }
    }
    if managed && !search.contains(&bin) {
        if let Some(p) = profile(home, shell, zdotdir) {
            ensure_profile(&p)?;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_shims_and_appends_one_profile_block() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let tools = home.join("bundle");
        fs::create_dir(&tools).unwrap();
        for n in TOOLS {
            fs::copy("/bin/echo", tools.join(n)).unwrap();
        }
        let dir = home.join(".local/bin");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("agentlink"), "npm shim").unwrap();
        let p = home.join(".zprofile");
        fs::write(&p, "export MY_SETTING=yes\n").unwrap();
        for _ in 0..2 {
            register(home, &tools, &[], Path::new("/bin/zsh"), None).unwrap();
        }
        assert_eq!(
            fs::read_to_string(p).unwrap(),
            format!("export MY_SETTING=yes\n{PROFILE_BLOCK}")
        );
        assert_eq!(
            fs::read_to_string(dir.join("agentlink")).unwrap(),
            "npm shim"
        );
        assert_eq!(
            fs::read_link(dir.join("agentlink-mcp")).unwrap(),
            tools.join("agentlink-mcp")
        );
    }
    #[test]
    fn already_discoverable_commands_are_never_shadowed() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let native = home.join("native");
        let npm = home.join("npm");
        fs::create_dir(&native).unwrap();
        fs::create_dir(&npm).unwrap();
        for name in TOOLS {
            fs::copy("/bin/echo", native.join(name)).unwrap();
            fs::copy("/bin/echo", npm.join(name)).unwrap();
        }
        register(home, &native, &[npm], Path::new("/bin/zsh"), None).unwrap();
        assert!(!home.join(".zprofile").exists());
        assert!(!home.join(".local/bin/agentlink").exists());
    }
    #[test]
    fn never_follows_a_linked_startup_file() {
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join("unrelated");
        fs::write(&out, b"keep").unwrap();
        let link = temp.path().join(".zprofile");
        symlink(&out, &link).unwrap();
        assert!(ensure_profile(&link).is_err());
        assert_eq!(fs::read(out).unwrap(), b"keep");
    }
}
