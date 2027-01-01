//! Scoped staging directory operations. Unix uses anchored descriptor-relative
//! operations with no symlink following. Windows uses regular-file/reparse
//! checks and handle-anchored directory operations. Windows process-restart
//! identity is restricted to verified local NTFS volumes.
use agentlink_domain::{DomainError, ErrorCode};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::File,
    path::{Component, Path, PathBuf},
};

pub(crate) fn unsafe_artifact() -> DomainError {
    DomainError::new(
        ErrorCode::PermissionDenied,
        "unsafe or replaced transfer artifact",
    )
}
fn failed() -> DomainError {
    DomainError::new(
        ErrorCode::InternalError,
        "transfer filesystem operation failed",
    )
}
pub(crate) fn same_file(a: &File, b: &File) -> Result<bool, DomainError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a = a.metadata().map_err(|_| failed())?;
        let b = b.metadata().map_err(|_| failed())?;
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(windows)]
    {
        let a = winapi_util::file::information(a).map_err(|_| failed())?;
        let b = winapi_util::file::information(b).map_err(|_| failed())?;
        Ok(a.volume_serial_number() == b.volume_serial_number()
            && a.file_index() == b.file_index()
            && a.creation_time().is_some()
            && a.creation_time() == b.creation_time())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let a = same_file::Handle::from_file(a.try_clone().map_err(|_| failed())?)
            .map_err(|_| failed())?;
        let b = same_file::Handle::from_file(b.try_clone().map_err(|_| failed())?)
            .map_err(|_| failed())?;
        Ok(a == b)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileToken {
    device: u64,
    inode: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows_creation_time: Option<u64>,
}
pub(crate) fn persistent_token(file: &File) -> Result<Option<FileToken>, DomainError> {
    let m = file.metadata().map_err(|_| failed())?;
    check_regular(&m)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some(FileToken {
            device: m.dev(),
            inode: m.ino(),
            windows_creation_time: None,
        }))
    }
    #[cfg(windows)]
    {
        let info = winapi_util::file::information(file).map_err(|_| failed())?;
        if info.number_of_links() != 1 || info.file_index() == 0 || info.volume_serial_number() == 0
        {
            return Err(unsafe_artifact());
        }
        Ok(Some(FileToken {
            device: info.volume_serial_number(),
            inode: info.file_index(),
            windows_creation_time: Some(info.creation_time().ok_or_else(unsafe_artifact)?),
        }))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(None)
    }
}
fn check_regular(meta: &std::fs::Metadata) -> Result<(), DomainError> {
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(unsafe_artifact());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(unsafe_artifact());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(unsafe_artifact());
        }
    }
    Ok(())
}
pub(crate) struct RootDir {
    path: PathBuf,
    #[cfg(any(unix, windows))]
    fd: File,
    #[cfg(windows)]
    _ancestors: Vec<File>,
    #[cfg(windows)]
    drive_root: PathBuf,
}
impl RootDir {
    #[cfg(any(unix, windows))]
    pub(crate) fn handle(&self) -> &File {
        &self.fd
    }

    pub(crate) fn stable_directory_id(&self) -> Result<(u64, u64, u128), DomainError> {
        #[cfg(any(unix, windows))]
        {
            if !self.durable_resume() {
                return Err(unsafe_artifact());
            }
            let meta = self.fd.metadata().map_err(|_| unsafe_artifact())?;
            let created = meta
                .created()
                .map_err(|_| unsafe_artifact())?
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| unsafe_artifact())?
                .as_nanos();
            #[cfg(unix)]
            let (dev, ino) = {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino())
            };
            #[cfg(windows)]
            let (dev, ino) = {
                let info =
                    winapi_util::file::information(&self.fd).map_err(|_| unsafe_artifact())?;
                (info.volume_serial_number(), info.file_index())
            };
            if !meta.is_dir() || created == 0 || ino == 0 || dev == 0 {
                return Err(unsafe_artifact());
            }
            Ok((dev, ino, created))
        }
        #[cfg(not(any(unix, windows)))]
        Err(unsafe_artifact())
    }

    pub(crate) fn open(path: &Path) -> Result<Self, DomainError> {
        #[cfg(unix)]
        {
            use rustix::fs::{open, Mode, OFlags};
            let fd = File::from(
                open(
                    path,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|_| unsafe_artifact())?,
            );
            Ok(Self {
                path: path.to_owned(),
                fd,
            })
        }
        #[cfg(windows)]
        {
            let (drive_root, ancestors, fd) = windows_root(path)?;
            Ok(Self {
                path: path.to_owned(),
                fd,
                _ancestors: ancestors,
                drive_root,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let meta = std::fs::symlink_metadata(path).map_err(|_| unsafe_artifact())?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(unsafe_artifact());
            }
            Ok(Self {
                path: path.to_owned(),
            })
        }
    }
    /// Pin the chosen directory by walking from an already anchored filesystem root.
    /// No intermediate symlink/reparse point becomes an authorized root.
    pub(crate) fn capture_directory(&self, path: &Path) -> Result<Self, DomainError> {
        let dir = self.parent(&path.join("entry"))?;
        Ok(Self {
            path: path.to_owned(),
            #[cfg(any(unix, windows))]
            fd: dir.fd,
            #[cfg(windows)]
            _ancestors: dir._ancestors,
            #[cfg(windows)]
            drive_root: self.drive_root.clone(),
        })
    }
    pub(crate) fn parent(&self, path: &Path) -> Result<SafeDir, DomainError> {
        let parent = path.parent().ok_or_else(unsafe_artifact)?;
        let rel = parent
            .strip_prefix(&self.path)
            .map_err(|_| unsafe_artifact())?;
        #[cfg(unix)]
        {
            use rustix::fs::{open, openat, Mode, OFlags};
            let current = File::from(
                open(
                    &self.path,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|_| unsafe_artifact())?,
            );
            if !same_file(&self.fd, &current)? {
                return Err(unsafe_artifact());
            }
            let mut fd = self.fd.try_clone().map_err(|_| failed())?;
            for cmp in rel.components() {
                match cmp {
                    Component::Normal(name) => {
                        fd = File::from(
                            openat(
                                &fd,
                                name,
                                OFlags::RDONLY
                                    | OFlags::DIRECTORY
                                    | OFlags::NOFOLLOW
                                    | OFlags::CLOEXEC,
                                Mode::empty(),
                            )
                            .map_err(|_| unsafe_artifact())?,
                        );
                    }
                    _ => return Err(unsafe_artifact()),
                }
            }
            Ok(SafeDir { fd })
        }
        #[cfg(windows)]
        {
            let mut fd = self.fd.try_clone().map_err(|_| failed())?;
            let mut ancestors = Vec::new();
            for cmp in rel.components() {
                let Component::Normal(name) = cmp else {
                    return Err(unsafe_artifact());
                };
                let next = windows_dir_child(&fd, name)?;
                ancestors.push(fd);
                fd = next;
            }
            Ok(SafeDir {
                fd,
                _ancestors: ancestors,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let mut current = self.path.clone();
            for cmp in rel.components() {
                match cmp {
                    Component::Normal(name) => current.push(name),
                    _ => return Err(unsafe_artifact()),
                }
                let meta = std::fs::symlink_metadata(&current).map_err(|_| unsafe_artifact())?;
                if !meta.is_dir() || meta.file_type().is_symlink() {
                    return Err(unsafe_artifact());
                }
            }
            Ok(SafeDir { path: current })
        }
    }
    /// A 64-bit Windows file index is only sufficient for local NTFS. Do not
    /// offer restart recovery on ReFS, network or unknown volumes.
    pub(crate) fn durable_resume(&self) -> bool {
        #[cfg(unix)]
        {
            true
        }
        #[cfg(windows)]
        {
            let Ok(info) = winapi_util::file::information(&self.fd) else {
                return false;
            };
            let Ok(disks) = sysinfo::Disks::new_with_refreshed_list_specifics(
                sysinfo::DiskRefreshKind::nothing(),
            ) else {
                return false;
            };
            disks.iter().any(|disk| {
                disk.id() == Some(info.volume_serial_number())
                    && info.volume_serial_number() != 0
                    && !disk.is_removable()
                    && !disk.is_read_only()
                    && disk.file_system().eq_ignore_ascii_case("NTFS")
                    && disk
                        .mount_point()
                        .as_os_str()
                        .eq_ignore_ascii_case(self.drive_root.as_os_str())
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    }
}
#[cfg(windows)]
fn windows_check_dir(file: &File) -> Result<(), DomainError> {
    use std::os::windows::fs::MetadataExt;
    let meta = file.metadata().map_err(|_| unsafe_artifact())?;
    if !meta.is_dir() || meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0 {
        return Err(unsafe_artifact());
    }
    Ok(())
}
#[cfg(windows)]
fn windows_dir_child(parent: &File, name: &OsStr) -> Result<File, DomainError> {
    let file = cap_primitives::fs::open_dir_nofollow(parent, Path::new(name))
        .map_err(|_| unsafe_artifact())?;
    windows_check_dir(&file)?;
    let a = winapi_util::file::information(parent).map_err(|_| unsafe_artifact())?;
    let b = winapi_util::file::information(&file).map_err(|_| unsafe_artifact())?;
    if a.volume_serial_number() != b.volume_serial_number() {
        return Err(unsafe_artifact());
    }
    Ok(file)
}
#[cfg(windows)]
fn windows_root(path: &Path) -> Result<(PathBuf, Vec<File>, File), DomainError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Prefix;
    let mut components = path.components();
    let letter = match components.next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
            _ => return Err(unsafe_artifact()),
        },
        _ => return Err(unsafe_artifact()),
    };
    if components.next() != Some(Component::RootDir) {
        return Err(unsafe_artifact());
    }
    let drive_root = PathBuf::from(format!("{}:\\", char::from(letter)));
    // No FILE_SHARE_DELETE: each directory stays at its approved location.
    let mut fd = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(&drive_root)
        .map_err(|_| unsafe_artifact())?;
    windows_check_dir(&fd)?;
    let mut ancestors = Vec::new();
    for cmp in components {
        let Component::Normal(name) = cmp else {
            return Err(unsafe_artifact());
        };
        let next = windows_dir_child(&fd, name)?;
        ancestors.push(fd);
        fd = next;
    }
    Ok((drive_root, ancestors, fd))
}
#[cfg(windows)]
fn windows_links(file: &File, links: u64) -> Result<(), DomainError> {
    let info = winapi_util::file::information(file).map_err(|_| unsafe_artifact())?;
    if info.number_of_links() != links
        || !winapi_util::file::typ(file)
            .map_err(|_| unsafe_artifact())?
            .is_disk()
    {
        return Err(unsafe_artifact());
    }
    Ok(())
}
pub(crate) struct SafeDir {
    #[cfg(any(unix, windows))]
    fd: File,
    #[cfg(windows)]
    _ancestors: Vec<File>,
    #[cfg(not(any(unix, windows)))]
    path: PathBuf,
}
impl SafeDir {
    // Directory operations are intentionally anchored to a checked parent. They
    // never accept multi-component names or follow a link/reparse point.
    pub(crate) fn directory_identity(&self) -> Result<(u64, u64, Option<u64>), DomainError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = self.fd.metadata().map_err(|_| unsafe_artifact())?;
            if !m.is_dir() {
                return Err(unsafe_artifact());
            }
            Ok((m.dev(), m.ino(), None))
        }
        #[cfg(windows)]
        {
            windows_check_dir(&self.fd)?;
            let info = winapi_util::file::information(&self.fd).map_err(|_| unsafe_artifact())?;
            Ok((
                info.volume_serial_number(),
                info.file_index(),
                Some(info.creation_time().ok_or_else(unsafe_artifact)?),
            ))
        }
        #[cfg(not(any(unix, windows)))]
        Err(unsafe_artifact())
    }
    pub(crate) fn verify_spool_parent(&self) -> Result<(), DomainError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = self.fd.metadata().map_err(|_| unsafe_artifact())?;
            if !m.is_dir()
                || m.uid() != rustix::process::geteuid().as_raw()
                || m.mode() & 0o022 != 0
            {
                return Err(unsafe_artifact());
            }
            Ok(())
        }
        #[cfg(windows)]
        return self.verify_private_directory();
        #[cfg(not(any(unix, windows)))]
        Err(unsafe_artifact())
    }
    pub(crate) fn verify_private_directory(&self) -> Result<(), DomainError> {
        #[cfg(any(unix, windows))]
        return crate::private_staging::verify_directory_handle(&self.fd);
        #[cfg(not(any(unix, windows)))]
        Err(unsafe_artifact())
    }
    fn one_name(name: &OsStr) -> Result<(), DomainError> {
        let mut parts = Path::new(name).components();
        if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
            return Err(unsafe_artifact());
        }
        Ok(())
    }
    pub(crate) fn child_directory(&self, name: &OsStr) -> Result<Self, DomainError> {
        Self::one_name(name)?;
        #[cfg(any(unix, windows))]
        {
            #[cfg(unix)]
            let fd = cap_primitives::fs::open_dir_nofollow(&self.fd, Path::new(name))
                .map_err(|_| unsafe_artifact())?;
            #[cfg(windows)]
            let fd = windows_dir_child(&self.fd, name)?;
            let child = Self {
                fd,
                #[cfg(windows)]
                _ancestors: vec![self.fd.try_clone().map_err(|_| unsafe_artifact())?],
            };
            // Traversing mounted filesystems/volumes is not a folder copy.
            if self.directory_identity()?.0 != child.directory_identity()?.0 {
                return Err(unsafe_artifact());
            }
            Ok(child)
        }
        #[cfg(not(any(unix, windows)))]
        Err(unsafe_artifact())
    }
    pub(crate) fn directory_entry_absent(&self, name: &OsStr) -> Result<(), DomainError> {
        Self::one_name(name)?;
        #[cfg(any(unix, windows))]
        {
            match cap_primitives::fs::stat(
                &self.fd,
                Path::new(name),
                cap_primitives::fs::FollowSymlinks::No,
            ) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Ok(_) => Err(DomainError::new(
                    ErrorCode::RequestConflict,
                    "directory destination already exists",
                )),
                Err(_) => Err(unsafe_artifact()),
            }
        }
        #[cfg(not(any(unix, windows)))]
        Err(unsafe_artifact())
    }
    pub(crate) fn create_directory(&self, name: &OsStr) -> Result<Self, DomainError> {
        Self::one_name(name)?;
        #[cfg(any(unix, windows))]
        {
            #[cfg(unix)]
            {
                rustix::fs::mkdirat(&self.fd, name, rustix::fs::Mode::from_raw_mode(0o700))
                    .map_err(|_| {
                        DomainError::new(
                            ErrorCode::RequestConflict,
                            "cannot exclusively create directory",
                        )
                    })?;
            }
            #[cfg(windows)]
            {
                cap_primitives::fs::create_dir(
                    &self.fd,
                    Path::new(name),
                    &cap_primitives::fs::DirOptions::new(),
                )
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::RequestConflict,
                        "cannot exclusively create directory",
                    )
                })?;
            }
            self.child_directory(name)
        }
        #[cfg(not(any(unix, windows)))]
        Err(unsafe_artifact())
    }
    pub(crate) fn remove_empty_directory(
        &self,
        name: &OsStr,
        identity: (u64, u64, Option<u64>),
    ) -> Result<(), DomainError> {
        if self.child_directory(name)?.directory_identity()? != identity {
            return Err(unsafe_artifact());
        }
        // The child handle is dropped above before removal on Windows.
        #[cfg(any(unix, windows))]
        return cap_primitives::fs::remove_dir(&self.fd, Path::new(name))
            .map_err(|_| unsafe_artifact());
        #[cfg(not(any(unix, windows)))]
        Err(unsafe_artifact())
    }
    pub(crate) fn entries(&self) -> Result<cap_primitives::fs::ReadDir, DomainError> {
        #[cfg(any(unix, windows))]
        {
            cap_primitives::fs::read_base_dir(&self.fd).map_err(|_| {
                DomainError::new(ErrorCode::PermissionDenied, "failed reading directory")
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(unsafe_artifact())
        }
    }
    /// Enumerate names relative to the verified open directory, never by reopening its path.
    pub(crate) fn names(&self, remaining: &mut usize) -> Result<(Vec<String>, bool), DomainError> {
        #[cfg(any(unix, windows))]
        {
            let entries = self.entries()?;
            let mut names = Vec::new();
            for entry in entries {
                if *remaining == 0 {
                    return Ok((names, true));
                }
                *remaining -= 1;
                let entry = entry.map_err(|_| failed())?;
                if let Ok(name) = entry.file_name().into_string() {
                    names.push(name);
                }
            }
            Ok((names, false))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = remaining;
            Err(unsafe_artifact())
        }
    }

    #[cfg(windows)]
    fn windows_open(
        &self,
        name: &OsStr,
        write: bool,
        links: u64,
    ) -> Result<Option<File>, DomainError> {
        use cap_fs_ext::OpenOptionsFollowExt;
        use cap_primitives::fs::{FollowSymlinks, OpenOptions};
        use std::io::ErrorKind;
        let mut opts = OpenOptions::new();
        opts.read(true).write(write).follow(FollowSymlinks::No);
        let file = match cap_primitives::fs::open(&self.fd, Path::new(name), &opts) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(unsafe_artifact()),
        };
        check_regular(&file.metadata().map_err(|_| unsafe_artifact())?)?;
        windows_links(&file, links)?;
        Ok(Some(file))
    }
    pub(crate) fn open_existing(
        &self,
        name: &OsStr,
        write: bool,
    ) -> Result<Option<File>, DomainError> {
        #[cfg(unix)]
        {
            use rustix::fs::{openat, Mode, OFlags};
            use rustix::io::Errno;
            let flags = if write { OFlags::RDWR } else { OFlags::RDONLY };
            let f = match openat(
                &self.fd,
                name,
                flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => File::from(fd),
                Err(Errno::NOENT) => return Ok(None),
                Err(_) => return Err(unsafe_artifact()),
            };
            check_regular(&f.metadata().map_err(|_| failed())?)?;
            Ok(Some(f))
        }
        #[cfg(windows)]
        {
            self.windows_open(name, write, 1)
        }
        #[cfg(not(any(unix, windows)))]
        {
            use std::io::ErrorKind;
            let path = self.path.join(name);
            match std::fs::symlink_metadata(&path) {
                Ok(m) => check_regular(&m)?,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(unsafe_artifact()),
            }
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).write(write);
            let f = opts.open(path).map_err(|_| unsafe_artifact())?;
            check_regular(&f.metadata().map_err(|_| failed())?)?;
            Ok(Some(f))
        }
    }
    pub(crate) fn create(&self, name: &OsStr) -> Result<File, DomainError> {
        #[cfg(unix)]
        {
            use rustix::fs::{openat, Mode, OFlags};
            let f = File::from(
                openat(
                    &self.fd,
                    name,
                    OFlags::RDWR
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::RUSR | Mode::WUSR,
                )
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::RequestConflict,
                        "transfer artifact already exists or cannot be created",
                    )
                })?,
            );
            check_regular(&f.metadata().map_err(|_| failed())?)?;
            Ok(f)
        }
        #[cfg(windows)]
        {
            use cap_fs_ext::OpenOptionsFollowExt;
            use cap_primitives::fs::{FollowSymlinks, OpenOptions};
            let mut opts = OpenOptions::new();
            opts.read(true)
                .write(true)
                .create_new(true)
                .follow(FollowSymlinks::No);
            let f = cap_primitives::fs::open(&self.fd, Path::new(name), &opts).map_err(|_| {
                DomainError::new(
                    ErrorCode::RequestConflict,
                    "transfer artifact already exists or cannot be created",
                )
            })?;
            check_regular(&f.metadata().map_err(|_| failed())?)?;
            windows_links(&f, 1)?;
            Ok(f)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(self.path.join(name))
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::RequestConflict,
                        "transfer artifact already exists or cannot be created",
                    )
                })?;
            check_regular(&f.metadata().map_err(|_| failed())?)?;
            Ok(f)
        }
    }
    pub(crate) fn ensure(&self, name: &OsStr, original: &File) -> Result<(), DomainError> {
        let found = self
            .open_existing(name, false)?
            .ok_or_else(unsafe_artifact)?;
        if !same_file(&found, original)? {
            return Err(unsafe_artifact());
        }
        Ok(())
    }
    pub(crate) fn remove_owned(&self, name: &OsStr, original: &File) -> Result<(), DomainError> {
        self.ensure(name, original)?;
        self.unlink_name(name)
    }
    fn unlink_name(&self, name: &OsStr) -> Result<(), DomainError> {
        #[cfg(unix)]
        {
            rustix::fs::unlinkat(&self.fd, name, rustix::fs::AtFlags::empty()).map_err(|_| failed())
        }
        #[cfg(windows)]
        {
            cap_primitives::fs::remove_file(&self.fd, Path::new(name)).map_err(|_| failed())
        }
        #[cfg(not(any(unix, windows)))]
        {
            std::fs::remove_file(self.path.join(name)).map_err(|_| failed())
        }
    }
    pub(crate) fn replace(
        &self,
        from: &OsStr,
        to: &OsStr,
        original: &File,
    ) -> Result<(), DomainError> {
        self.ensure(from, original)?;
        #[cfg(unix)]
        rustix::fs::renameat(&self.fd, from, &self.fd, to).map_err(|_| failed())?;
        #[cfg(windows)]
        cap_primitives::fs::rename(&self.fd, Path::new(from), &self.fd, Path::new(to))
            .map_err(|_| failed())?;
        #[cfg(not(any(unix, windows)))]
        std::fs::rename(self.path.join(from), self.path.join(to)).map_err(|_| failed())?;
        self.ensure(to, original).map_err(|_| {
            DomainError::new(ErrorCode::StateUnknown, "replacement identity unconfirmed")
        })
    }
    pub(crate) fn commit_new(
        &self,
        from: &OsStr,
        to: &OsStr,
        original: &File,
    ) -> Result<(), DomainError> {
        self.ensure(from, original)?;
        self.move_exclusive(from, to)?;
        self.ensure(to, original).map_err(|_| {
            DomainError::new(
                ErrorCode::StateUnknown,
                "destination installation identity unconfirmed",
            )
        })
    }

    /// Move exactly one directory entry without ever replacing `to`. No copy/unlink fallback:
    /// on an unsupported filesystem the original stays in place.
    pub(crate) fn move_exclusive(&self, from: &OsStr, to: &OsStr) -> Result<(), DomainError> {
        #[cfg(any(
            target_vendor = "apple",
            target_os = "linux",
            target_os = "android",
            target_os = "redox"
        ))]
        let moved = rustix::fs::renameat_with(
            &self.fd,
            from,
            &self.fd,
            to,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(std::io::Error::from);
        #[cfg(windows)]
        let moved = {
            let parent = winx::file::get_file_path(&self.fd).map_err(|_| unsafe_artifact())?;
            for name in [from, to] {
                let mut parts = Path::new(name).components();
                if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
                    return Err(unsafe_artifact());
                }
            }
            renamest::rename_exclusive(parent.join(from), parent.join(to))
        };
        #[cfg(not(any(
            target_vendor = "apple",
            target_os = "linux",
            target_os = "android",
            target_os = "redox",
            windows
        )))]
        let moved = {
            let _ = (from, to);
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        };
        moved.map_err(|err| match err.kind() {
            std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound => DomainError::new(
                ErrorCode::RequestConflict,
                "exclusive move conflicts with current directory entries",
            ),
            std::io::ErrorKind::Unsupported => DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "exclusive move is unavailable",
            ),
            _ => failed(),
        })
    }
    pub(crate) fn sync(&self) -> Result<(), DomainError> {
        #[cfg(unix)]
        {
            rustix::fs::fsync(&self.fd).map_err(|_| failed())
        }
        #[cfg(not(unix))]
        {
            // Windows does not expose POSIX directory fsync here. The staged
            // files and receipts are individually flushed and reverified after
            // process restart; power-loss durability is not asserted.
            Ok(())
        }
    }
}
