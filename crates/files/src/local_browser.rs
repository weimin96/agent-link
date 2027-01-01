//! Desktop-only local folder capability. No directory handles or listings go on the wire.
use crate::{
    scope::validate_segment,
    sensitive_path::is_sensitive_name,
    transfer_fs::{RootDir, SafeDir},
};
use agentlink_domain::{DomainError, ErrorCode};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const LIMIT: usize = 1024;
const PATH_LIMIT: usize = 2048;
fn denied() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "selected folder or file is no longer available",
    )
}
fn safe_name(s: &str) -> bool {
    !s.starts_with('.')
        && !s.is_empty()
        && s.len() <= 255
        && !s.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !s
            .chars()
            .any(|c| matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        && validate_segment(s).is_ok()
        && !is_sensitive_name(s)
        && !matches!(
            s.split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase()
                .as_str(),
            "CONIN$"
                | "CONOUT$"
                | "CLOCK$"
                | "COM0"
                | "LPT0"
                | "COM¹"
                | "COM²"
                | "COM³"
                | "LPT¹"
                | "LPT²"
                | "LPT³"
        )
}
#[derive(Serialize)]
pub struct LocalEntry {
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_ms: Option<u64>,
}
#[derive(Serialize)]
pub struct LocalPage {
    pub entries: Vec<LocalEntry>,
    pub partial: bool,
}

pub struct TransferFolder {
    path: PathBuf,
    root: RootDir,
}
impl TransferFolder {
    pub fn selected(path: &Path) -> Result<Self, DomainError> {
        if !path.is_absolute() {
            return Err(denied());
        }
        let (filesystem, path) = crate::local_io::local_anchor(path)?;
        let root = filesystem.capture_directory(&path)?;
        Ok(Self { path, root })
    }
    fn relative(&self, rel: &str) -> Result<PathBuf, DomainError> {
        if rel.is_empty() {
            return Ok(self.path.clone());
        }
        if rel.len() > PATH_LIMIT || rel.split('/').any(|s| !safe_name(s)) {
            return Err(denied());
        }
        let path = self.path.join(rel);
        crate::sensitive_path::ensure_shareable_path(&path)?;
        Ok(path)
    }
    fn parent(&self, rel: &str) -> Result<(PathBuf, SafeDir), DomainError> {
        let path = self.relative(rel)?;
        let dir = self.root.parent(&path.join("entry"))?;
        Ok((path, dir))
    }
    pub fn list(&self, rel: &str) -> Result<LocalPage, DomainError> {
        let (parent, dir) = self.parent(rel)?;
        let mut entries = Vec::new();
        let mut partial = false;
        for (i, entry) in dir.entries()?.enumerate() {
            if i >= 4096 || entries.len() >= LIMIT {
                partial = true;
                break;
            }
            let Ok(entry) = entry else {
                partial = true;
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !safe_name(&name)
                || crate::sensitive_path::ensure_shareable_path(&parent.join(&name)).is_err()
            {
                continue;
            }
            let Ok(ty) = entry.file_type() else {
                partial = true;
                continue;
            };
            if !(ty.is_dir() || ty.is_file()) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                partial = true;
                continue;
            };
            if !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            #[cfg(unix)]
            {
                use cap_primitives::fs::MetadataExt;
                if meta.is_file() && meta.nlink() != 1 {
                    continue;
                }
            }
            #[cfg(windows)]
            {
                use cap_primitives::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    continue;
                }
            }
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|v| v.into_std().duration_since(UNIX_EPOCH).ok())
                .and_then(|v| u64::try_from(v.as_millis()).ok());
            entries.push(LocalEntry {
                name,
                is_dir: meta.is_dir(),
                size_bytes: if meta.is_dir() { 0 } else { meta.len() },
                modified_ms,
            });
        }
        entries.sort_unstable_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        Ok(LocalPage { entries, partial })
    }
    /// Resolve one selected directory or its absent peer destination without
    /// granting traversal of any other root.
    pub fn directory_selection(
        &self,
        rel: &str,
        new_directory: bool,
    ) -> Result<PathBuf, DomainError> {
        let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        if !safe_name(name) || rel.len() > PATH_LIMIT {
            return Err(denied());
        }
        let (path, dir) = self.parent(parent)?;
        let selected = path.join(name);
        crate::sensitive_path::ensure_shareable_path(&selected)?;
        if new_directory {
            dir.directory_entry_absent(name.as_ref())?;
        } else {
            dir.child_directory(name.as_ref())?;
        }
        Ok(selected)
    }
    pub fn selection(&self, rel: &str, new_file: bool) -> Result<PathBuf, DomainError> {
        let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        if !safe_name(name) || rel.len() > PATH_LIMIT {
            return Err(denied());
        }
        let (path, dir) = self.parent(parent)?;
        crate::sensitive_path::ensure_shareable_path(&path.join(name))?;
        let file = dir.open_existing(name.as_ref(), false)?;
        match (new_file, file) {
            (true, None) | (false, Some(_)) => Ok(path.join(name)),
            (true, Some(_)) => Err(DomainError::new(
                ErrorCode::RequestConflict,
                "local destination already exists",
            )),
            _ => Err(denied()),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chooser_is_metadata_only_scoped_and_no_overwrite() -> Result<(), Box<dyn std::error::Error>>
    {
        let d = tempfile::tempdir()?;
        let root = d.path().join("chosen");
        std::fs::create_dir(&root)?;
        std::fs::write(root.join("doc.txt"), b"abc")?;
        std::fs::write(root.join(".env"), b"test")?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.path(), root.join("link"))?;
        }
        let f = TransferFolder::selected(&root)?;
        let listing = f.list("")?;
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].size_bytes, 3);
        assert!(f.selection("doc.txt", true).is_err());
        assert!(f.selection("doc.txt", false).is_ok());
        assert!(f.selection("new.txt", true).is_ok());
        assert!(!root.join("new.txt").exists());
        for bad in [
            "../x",
            "/etc/passwd",
            "C:\\test",
            "a/../b",
            "link/missing",
            "x:y",
            "COM1.txt",
            ".env",
            "NUL.",
            "COM¹.zip",
        ] {
            assert!(f.selection(bad, true).is_err());
        }
        #[cfg(unix)]
        {
            std::fs::rename(&root, d.path().join("old"))?;
            std::fs::create_dir(&root)?;
            assert!(f.list("").is_err());
        }
        Ok(())
    }
}
