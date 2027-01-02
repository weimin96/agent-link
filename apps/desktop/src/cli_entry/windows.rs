use super::path_list;
use std::{
    env, fs, io,
    path::{Component, Path, Prefix},
};
use winreg::{enums::*, RegKey, RegValue};

const RECEIPT: &str = r"Software\AgentLink\CliEntry";
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unsupported or changed user PATH",
    )
}
fn installed_dir() -> io::Result<String> {
    let path = env::current_exe()?.canonicalize()?;
    if !path
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("agentlink-desktop.exe"))
    {
        return Err(invalid());
    }
    let dir = path.parent().ok_or_else(invalid)?;
    if !matches!(dir.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_)))
    {
        return Err(invalid());
    }
    for file in ["agentlink.exe", "agentlink-mcp.exe"] {
        if !fs::symlink_metadata(dir.join(file))?.file_type().is_file() {
            return Err(invalid());
        }
    }
    let name = dir
        .to_str()
        .ok_or_else(invalid)?
        .trim_start_matches(r"\\?\");
    if name.contains([';', '"', '%', '\r', '\n']) || !Path::new(name).is_absolute() {
        return Err(invalid());
    }
    Ok(name.into())
}
fn raw_path(key: &RegKey) -> io::Result<Option<RegValue<'static>>> {
    match key.get_raw_value("Path") {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn decode(v: &RegValue) -> io::Result<String> {
    if !matches!(v.vtype, REG_SZ | REG_EXPAND_SZ) || v.bytes.len() % 2 != 0 || v.bytes.len() > 65534
    {
        return Err(invalid());
    }
    let mut u: Vec<u16> = v
        .bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    if u.last() == Some(&0) {
        u.pop();
    }
    if u.contains(&0) {
        return Err(invalid());
    }
    String::from_utf16(&u).map_err(|_| invalid())
}
fn set(key: &RegKey, before: &Option<RegValue>, new: Option<&str>) -> io::Result<()> {
    let now = raw_path(key)?;
    if now.as_ref() != before.as_ref() {
        return Err(invalid());
    }
    if let Some(s) = new {
        let bytes: Vec<_> = s
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        if bytes.len() > 65534 {
            return Err(invalid());
        }
        key.set_raw_value(
            "Path",
            &RegValue {
                vtype: before.as_ref().map_or(REG_EXPAND_SZ, |v| v.vtype.clone()),
                bytes: bytes.into(),
            },
        )
    } else {
        key.delete_value("Path")
    }
}
pub fn configure(install: bool) -> io::Result<()> {
    let dir = installed_dir()?;
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let (env, _) = user.create_subkey("Environment")?;
    let old = raw_path(&env)?;
    let path = old.as_ref().map(decode).transpose()?.unwrap_or_default();
    if install {
        let (rec, _) = user.create_subkey(RECEIPT)?;
        rec.set_value("InstallLocation", &dir)?;
        if let Some(new) = path_list::append(&path, &dir) {
            // If interrupted during registration, leave the entry unmanaged rather
            // than claiming an entry we did not add on the subsequent install.
            let _ = rec.delete_value("ManagedPath");
            set(&env, &old, Some(&new))?;
            rec.set_value("OriginallyAbsent", &u32::from(old.is_none()))?;
            rec.set_value("ManagedPath", &dir)?;
        }
    } else if let Ok(rec) = user.open_subkey_with_flags(RECEIPT, KEY_READ | KEY_WRITE) {
        if rec
            .get_value::<String, _>("InstallLocation")
            .ok()
            .as_deref()
            != Some(dir.as_str())
        {
            return Ok(());
        }
        if rec.get_value::<String, _>("ManagedPath").ok().as_deref() == Some(dir.as_str()) {
            if let Some(new) = path_list::remove(&path, &dir) {
                let absent = rec.get_value::<u32, _>("OriginallyAbsent").unwrap_or(0) == 1;
                set(
                    &env,
                    &old,
                    if new.is_empty() && absent {
                        None
                    } else {
                        Some(&new)
                    },
                )?;
            }
        }
        for field in ["InstallLocation", "ManagedPath", "OriginallyAbsent"] {
            let _ = rec.delete_value(field);
        }
    }
    Ok(())
}
