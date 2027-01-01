//! Local ends of ordinary transfers: keep the selected source or staging file open.
//! Do not reopen an ambient path after a remote approval or network wait.
use crate::transfer_fs::{RootDir, SafeDir};
use agentlink_domain::{DomainError, ErrorCode};
use std::{
    ffi::OsString,
    fs::File,
    io::Seek,
    path::{Component, Path, PathBuf},
};
fn invalid() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "local file or directory changed; select it again",
    )
}

pub(crate) fn local_anchor(path: &Path) -> Result<(RootDir, PathBuf), DomainError> {
    anchor_path(path, true)
}
/// Internal owner-private spool only. Every consumer additionally verifies the
/// exact private directory and archive name; never used by a user file API.
pub(crate) fn private_spool_anchor(path: &Path) -> Result<(RootDir, PathBuf), DomainError> {
    anchor_path(path, false)
}
fn anchor_path(path: &Path, shareable: bool) -> Result<(RootDir, PathBuf), DomainError> {
    let abs = std::path::absolute(path).map_err(|_| invalid())?;
    if abs
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid());
    }
    if shareable {
        crate::sensitive_path::ensure_shareable_path(&abs)?;
    }
    let base = abs.ancestors().last().ok_or_else(invalid)?;
    let root = RootDir::open(base)?;
    // Native pickers return physical paths. Also accept OS-managed aliases such as
    // macOS's temporary volume, but never follow a link in a user-writable directory.
    #[cfg(unix)]
    let abs = {
        use std::os::unix::fs::MetadataExt;
        let mut current = base.to_path_buf();
        let mut system = true;
        for part in abs.strip_prefix(base).map_err(|_| invalid())?.components() {
            let Component::Normal(part) = part else {
                return Err(invalid());
            };
            if system {
                let md = current.symlink_metadata().map_err(|_| invalid())?;
                system = md.is_dir() && md.uid() == 0 && md.mode() & 0o022 == 0
            }
            current.push(part);
            if system
                && current != abs
                && current
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink() && m.uid() == 0)
            {
                current = std::fs::canonicalize(&current).map_err(|_| invalid())?;
            }
        }
        current
    };
    // Recheck physical paths when a platform-owned alias was expanded.
    #[cfg(unix)]
    if shareable {
        crate::sensitive_path::ensure_shareable_path(&abs)?;
    }
    Ok((root, abs))
}
pub fn open_upload(path: &Path) -> Result<(File, u64, String), DomainError> {
    let (source, size, digest, _) = open_upload_identified(path)?;
    Ok((source, size, digest))
}
/// Keep the pinned file and physical selected path together for exact resume matching.
pub fn open_upload_identified(path: &Path) -> Result<(File, u64, String, PathBuf), DomainError> {
    let (root, path) = local_anchor(path)?;
    let mut file = root
        .parent(&path)?
        .open_existing(path.file_name().ok_or_else(invalid)?, false)?
        .ok_or_else(invalid)?;
    let (size, digest) = crate::scope::sha256_reader(&file)?;
    file.rewind().map_err(|_| invalid())?;
    Ok((file, size, digest, path))
}
/// Validate the selected destination's physical parent without opening or creating the file.
pub fn anchor_download_path(path: &Path) -> Result<PathBuf, DomainError> {
    let (root, path) = local_anchor(path)?;
    root.parent(&path)?;
    Ok(path)
}
pub struct DownloadStage {
    root: RootDir,
    path: PathBuf,
    parent: SafeDir,
    temp: OsString,
    file: File,
    installed: bool,
}
impl DownloadStage {
    pub fn create(path: &Path) -> Result<(File, Self), DomainError> {
        let (root, path) = local_anchor(path)?;
        let parent = root.parent(&path)?;
        let dest = path.file_name().ok_or_else(invalid)?;
        if parent.open_existing(dest, false)?.is_some() {
            return Err(DomainError::new(
                ErrorCode::RequestConflict,
                "local destination already exists",
            ));
        }
        // Same stable prefix used by transfer recovery and protected-path rules.
        let temp = OsString::from(format!(".devbridge-part-{}", uuid::Uuid::new_v4().simple()));
        let file = parent.create(&temp)?;
        let stage = Self {
            root,
            path,
            parent,
            temp,
            file,
            installed: false,
        };
        Ok((stage.file.try_clone().map_err(|_| invalid())?, stage))
    }
    pub fn commit(mut self) -> Result<(), DomainError> {
        let actual = self.root.parent(&self.path)?;
        actual.ensure(&self.temp, &self.file)?;
        let dest = self.path.file_name().ok_or_else(invalid)?;
        self.parent.commit_new(&self.temp, dest, &self.file)?;
        self.installed = true;
        self.root.parent(&self.path)?.ensure(dest, &self.file)?;
        self.parent.sync()
    }
}
impl Drop for DownloadStage {
    fn drop(&mut self) {
        if !self.installed {
            let _ = self.parent.remove_owned(&self.temp, &self.file);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    #[test]
    fn input_pinned_destination_never_overwrites() -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let root = d.path().canonicalize()?;
        let src = root.join("source");
        std::fs::write(&src, b"first")?;
        let (mut input, bytes, _) = open_upload(&src)?;
        assert_eq!(bytes, 5);
        #[cfg(unix)]
        {
            std::fs::rename(&src, root.join("renamed"))?;
            std::fs::write(&src, b"other")?;
        }
        let mut text = String::new();
        input.read_to_string(&mut text)?;
        assert_eq!(text, "first");
        let dest = root.join("new.txt");
        let (mut w, stage) = DownloadStage::create(&dest)?;
        w.write_all(b"transfer")?;
        drop(w);
        std::fs::write(&dest, b"preserve")?;
        assert!(stage.commit().is_err());
        assert_eq!(std::fs::read(&dest)?, b"preserve");
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn changing_parent_to_symlink_cannot_write_outside() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir()?;
        let root = d.path().canonicalize()?;
        let chosen = root.join("chosen");
        let outside = root.join("outside");
        std::fs::create_dir(&chosen)?;
        std::fs::create_dir(&outside)?;
        let (mut w, stage) = DownloadStage::create(&chosen.join("new"))?;
        w.write_all(b"test")?;
        drop(w);
        std::fs::rename(&chosen, root.join("old"))?;
        symlink(&outside, &chosen)?;
        assert!(stage.commit().is_err());
        assert!(!outside.join("new").exists());
        std::fs::write(outside.join("source"), b"private")?;
        assert!(open_upload(&chosen.join("source")).is_err());
        Ok(())
    }
}
