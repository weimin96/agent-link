//! Shared fixtures for storage integration tests.
use std::path::{Path, PathBuf};

/// Temporary root that also owns a dedicated, owner-private directory created
/// through the same product rule production uses. Task stores opened with
/// `open_for_execution` require this on every platform (Unix private mode,
/// Windows protected DACL); plain temporary directories are not private on
/// Windows.
pub struct PrivateDir {
    _root: tempfile::TempDir,
    path: PathBuf,
}

impl PrivateDir {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = devbridge_storage::ensure_private_directory(&root.path().join("private"))?;
        Ok(Self { _root: root, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
