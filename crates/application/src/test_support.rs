//! Test-only fixtures shared by application unit tests.
use std::path::{Path, PathBuf};

/// Temporary root that also owns a dedicated, owner-private directory created
/// through the same product rule production uses. Task stores opened with
/// `open_for_execution` and private baseline/support directories require this
/// on every platform; a raw temporary directory is not private on Windows.
pub(crate) struct PrivateTempDir {
    _root: tempfile::TempDir,
    path: PathBuf,
}

impl PrivateTempDir {
    pub(crate) fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = agentlink_storage::ensure_private_directory(&root.path().join("private"))?;
        Ok(Self { _root: root, path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}
