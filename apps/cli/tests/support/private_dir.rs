//! Shared fixtures for CLI integration tests.
use std::path::{Path, PathBuf};

/// Temporary root that also owns a dedicated, owner-private directory created
/// through the same product rule production uses. Task stores opened with
/// `open_for_execution` require this on every platform; a raw temporary
/// directory is not private on Windows.
pub struct PrivateDir {
    _root: tempfile::TempDir,
    path: PathBuf,
}

impl PrivateDir {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = agentlink_storage::ensure_private_directory(&root.path().join("private"))?;
        Ok(Self { _root: root, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
