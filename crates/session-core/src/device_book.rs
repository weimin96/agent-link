//! Owner-local recent verified identities and explicitly persisted pins.
//! No invite, secret, remote authorization, or downstream data is stored here.
use agentlink_domain::{DeviceId, DomainError, ErrorCode, SessionId};
use agentlink_identity::{public_key_fingerprint, PeerRegistry};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
const MAX_RECORDS: usize = 128;
const MAX_FILE_BYTES: u64 = 256 * 1024;
fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::StateUnknown, "local device book unavailable")
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "device book capacity or identity conflict",
    )
}
fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}
fn valid_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeviceRecord {
    device_id: DeviceId,
    fingerprint: String,
    label: Option<String>,
    remote_alias: Option<String>,
    os: Option<String>,
    arch: Option<String>,
    last_seen_ms: u64,
    // Only a successfully authorized, published controller session sets this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_connected_at_ms: Option<u64>,
    // Retained only for an explicitly bound device; never serialized to GUI.
    bound_key: Option<[u8; 32]>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Book {
    version: u32,
    devices: Vec<DeviceRecord>,
}
impl Default for Book {
    fn default() -> Self {
        Self {
            version: 1,
            devices: vec![],
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceDirectoryRow {
    pub device_id: DeviceId,
    pub fingerprint: String,
    pub label: Option<String>,
    pub remote_alias: Option<String>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub last_seen_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at_ms: Option<u64>,
    pub bound: bool,
    pub active_sessions: Vec<SessionId>,
}
pub(crate) struct DeviceBook {
    path: PathBuf,
    state: Mutex<Book>,
}
fn private_regular(meta: &fs::Metadata) -> bool {
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == nix::unistd::geteuid().as_raw() && meta.mode() & 0o077 == 0
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 == 0
    }
}
fn read_book(path: &Path) -> Result<Book, DomainError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Book::default()),
        Err(_) => return Err(unavailable()),
    };
    if !private_regular(&meta) || meta.len() > MAX_FILE_BYTES {
        return Err(unavailable());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).map_err(|_| unavailable())?;
    let opened = file.metadata().map_err(|_| unavailable())?;
    if !private_regular(&opened) || opened.len() > MAX_FILE_BYTES {
        return Err(unavailable());
    }
    let mut text = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut text)
        .map_err(|_| unavailable())?;
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(unavailable());
    }
    let book: Book = serde_json::from_slice(&text).map_err(|_| unavailable())?;
    let mut ids = std::collections::HashSet::new();
    if book.version != 1
        || book.devices.len() > MAX_RECORDS
        || book.devices.iter().any(|r| {
            !ids.insert(r.device_id)
                || !valid_text(&r.fingerprint, 128)
                || r.label.as_ref().is_some_and(|s| !valid_text(s, 160))
                || r.remote_alias.as_ref().is_some_and(|s| !valid_text(s, 256))
                || r.os.as_ref().is_some_and(|s| !valid_text(s, 64))
                || r.arch.as_ref().is_some_and(|s| !valid_text(s, 64))
                || r.bound_key
                    .is_some_and(|key| public_key_fingerprint(&key) != r.fingerprint)
        })
    {
        return Err(unavailable());
    }
    Ok(book)
}
pub(crate) fn storage_path(socket_path: &Path) -> Result<Option<PathBuf>, DomainError> {
    let parent = socket_path.parent().ok_or_else(unavailable)?;
    let meta = match fs::symlink_metadata(parent) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unavailable()),
    };
    if !meta.is_dir() {
        return Err(unavailable());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(unavailable());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(unavailable());
        }
        let paths = agentlink_identity::local_paths::discover()?;
        let allowed = paths
            .socket_path
            .parent()
            .ok_or_else(unavailable)?
            .canonicalize()
            .map_err(|_| unavailable())?;
        if parent.canonicalize().map_err(|_| unavailable())? != allowed {
            return Err(unavailable());
        }
    }
    let mut name = socket_path
        .file_name()
        .ok_or_else(unavailable)?
        .to_os_string();
    name.push(".devices.json");
    Ok(Some(
        parent.canonicalize().map_err(|_| unavailable())?.join(name),
    ))
}
impl DeviceBook {
    pub fn inspect(socket_path: &Path) -> Result<Vec<DeviceDirectoryRow>, DomainError> {
        let Some(path) = storage_path(socket_path)? else {
            return Ok(vec![]);
        };
        let state = Mutex::new(read_book(&path)?);
        Self { path, state }.list(&[])
    }
    pub fn open(socket_path: &Path, pins: &PeerRegistry) -> Result<Self, DomainError> {
        let path = storage_path(socket_path)?.ok_or_else(unavailable)?;
        Self::open_path(path, pins)
    }
    fn open_path(path: PathBuf, pins: &PeerRegistry) -> Result<Self, DomainError> {
        let book = read_book(&path)?;
        for row in &book.devices {
            if let Some(key) = row.bound_key {
                pins.pin_verified_peer(row.device_id, key)?;
            }
        }
        Ok(Self {
            path,
            state: Mutex::new(book),
        })
    }
    fn save(&self, book: &Book) -> Result<(), DomainError> {
        // NamedTempFile creates an owner-private random file and atomically
        // replaces only the destination entry, not a symlink's target.
        match fs::symlink_metadata(&self.path) {
            Ok(meta) if private_regular(&meta) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(unavailable()),
        }
        let parent = self.path.parent().ok_or_else(unavailable)?;
        let bytes = serde_json::to_vec(book).map_err(|_| unavailable())?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(conflict());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| unavailable())?;
        tmp.write_all(&bytes).map_err(|_| unavailable())?;
        tmp.as_file().sync_all().map_err(|_| unavailable())?;
        tmp.persist(&self.path).map_err(|_| unavailable())?;
        #[cfg(unix)]
        fs::File::open(parent)
            .and_then(|file| file.sync_all())
            .map_err(|_| unavailable())?;
        Ok(())
    }
    fn change<T>(
        &self,
        mutate: impl FnOnce(&mut Book) -> Result<T, DomainError>,
    ) -> Result<T, DomainError> {
        let mut state = self.state.lock().map_err(|_| unavailable())?;
        let mut next = state.clone();
        let result = mutate(&mut next)?;
        if let Err(error) = self.save(&next) {
            // A directory sync after rename can be ambiguous; reload the
            // actual file rather than retaining an obsolete in-memory pin.
            if let Ok(actual) = read_book(&self.path) {
                *state = actual;
            }
            return Err(error);
        }
        *state = next;
        Ok(result)
    }
    fn upsert(
        book: &mut Book,
        device_id: DeviceId,
        key: [u8; 32],
    ) -> Result<&mut DeviceRecord, DomainError> {
        let fingerprint = public_key_fingerprint(&key);
        if let Some(index) = book.devices.iter().position(|r| r.device_id == device_id) {
            let r = &mut book.devices[index];
            if r.bound_key.is_some_and(|existing| existing != key) {
                return Err(DomainError::new(
                    ErrorCode::IdentityChanged,
                    "bound peer identity changed",
                ));
            }
            if r.fingerprint != fingerprint {
                // A new unbound identity gets fresh metadata, never the older label.
                r.fingerprint = fingerprint;
                r.label = None;
                r.remote_alias = None;
                r.os = None;
                r.arch = None;
                r.last_connected_at_ms = None;
            }
            r.last_seen_ms = now_ms();
            return Ok(r);
        }
        if book.devices.len() >= MAX_RECORDS {
            let pos = book
                .devices
                .iter()
                .enumerate()
                .filter(|(_, r)| r.bound_key.is_none())
                .min_by_key(|(_, r)| r.last_seen_ms)
                .map(|(i, _)| i)
                .ok_or_else(conflict)?;
            book.devices.remove(pos);
        }
        book.devices.push(DeviceRecord {
            device_id,
            fingerprint,
            label: None,
            remote_alias: None,
            os: None,
            arch: None,
            last_seen_ms: now_ms(),
            last_connected_at_ms: None,
            bound_key: None,
        });
        book.devices.last_mut().ok_or_else(unavailable)
    }
    pub fn record_connected(
        &self,
        id: DeviceId,
        key: [u8; 32],
        alias: Option<String>,
        connected_at_ms: u64,
    ) -> Result<(), DomainError> {
        self.change(|book| {
            let row = Self::upsert(book, id, key)?;
            if connected_at_ms > 0 {
                row.last_connected_at_ms = Some(
                    row.last_connected_at_ms
                        .map_or(connected_at_ms, |previous| previous.max(connected_at_ms)),
                );
            }
            if let Some(value) = alias {
                row.remote_alias = agentlink_domain::device_name(&value).ok();
            }
            Ok(())
        })
    }
    pub fn bind(
        &self,
        id: DeviceId,
        key: [u8; 32],
        label: Option<String>,
    ) -> Result<(), DomainError> {
        let label = label.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        if label.as_ref().is_some_and(|s| !valid_text(s, 160)) {
            return Err(DomainError::invalid_argument("invalid device label"));
        }
        self.change(|book| {
            let r = Self::upsert(book, id, key)?;
            r.bound_key = Some(key);
            r.label = label;
            Ok(())
        })
    }
    pub fn update_info(
        &self,
        id: DeviceId,
        key: [u8; 32],
        info: &agentlink_protocol::InfoResponseBody,
    ) -> Result<(), DomainError> {
        if info.device_id != id {
            return Err(DomainError::new(
                ErrorCode::ProtocolViolation,
                "device info identity mismatch",
            ));
        }
        self.change(|book| {
            let r = Self::upsert(book, id, key)?;
            r.remote_alias = valid_text(&info.device_alias, 256).then(|| info.device_alias.clone());
            r.os = valid_text(&info.os, 64).then(|| info.os.clone());
            r.arch = valid_text(&info.arch, 64).then(|| info.arch.clone());
            Ok(())
        })
    }
    pub fn unbind(&self, id: DeviceId) -> Result<(), DomainError> {
        self.change(|book| {
            let r = book
                .devices
                .iter_mut()
                .find(|r| r.device_id == id && r.bound_key.is_some())
                .ok_or_else(conflict)?;
            r.bound_key = None;
            r.label = None;
            Ok(())
        })
    }
    pub fn list(
        &self,
        active: &[(DeviceId, SessionId)],
    ) -> Result<Vec<DeviceDirectoryRow>, DomainError> {
        let state = self.state.lock().map_err(|_| unavailable())?;
        let mut result = state
            .devices
            .iter()
            .map(|row| DeviceDirectoryRow {
                device_id: row.device_id,
                fingerprint: row.fingerprint.clone(),
                label: row.label.clone(),
                remote_alias: row.remote_alias.clone(),
                os: row.os.clone(),
                arch: row.arch.clone(),
                last_seen_ms: row.last_seen_ms,
                last_connected_at_ms: row.last_connected_at_ms,
                bound: row.bound_key.is_some(),
                active_sessions: active
                    .iter()
                    .filter(|(id, _)| *id == row.device_id)
                    .map(|(_, id)| *id)
                    .collect(),
            })
            .collect::<Vec<_>>();
        result.sort_by_key(|r| std::cmp::Reverse(r.last_seen_ms));
        Ok(result)
    }
}
/// The desktop host remembers verified incoming identities separately from
/// outgoing favorites. Never persist a display fingerprint as a trust anchor.
pub struct IncomingPeerBook(DeviceBook);
impl IncomingPeerBook {
    pub fn open(owner_dir: &Path, local_id: DeviceId) -> Result<Self, DomainError> {
        let meta = fs::symlink_metadata(owner_dir).map_err(|_| unavailable())?;
        if !meta.is_dir() {
            return Err(unavailable());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
                return Err(unavailable());
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(unavailable());
            }
        }
        Ok(Self(DeviceBook::open_path(
            owner_dir.join(format!("incoming-{local_id}.json")),
            &PeerRegistry::new(),
        )?))
    }
    pub fn check(&self, id: DeviceId, actual: [u8; 32]) -> Result<bool, DomainError> {
        let state = self.0.state.lock().map_err(|_| unavailable())?;
        match state
            .devices
            .iter()
            .find(|r| r.device_id == id)
            .and_then(|r| r.bound_key)
        {
            Some(pin) if pin == actual => Ok(true),
            Some(_) => Err(DomainError::new(
                ErrorCode::IdentityChanged,
                "设备身份已变化，已阻止连接。请先向对方核实，再在我的设备中移除旧身份并重新配对。",
            )),
            None => Ok(false),
        }
    }
    pub fn remember(&self, id: DeviceId, key: [u8; 32], alias: &str) -> Result<(), DomainError> {
        let label = valid_text(alias, 160).then(|| alias.to_owned());
        self.0.bind(id, key, label)
    }
    pub fn list(&self) -> Result<Vec<DeviceDirectoryRow>, DomainError> {
        Ok(self.0.list(&[])?.into_iter().filter(|r| r.bound).collect())
    }
    pub fn forget(&self, id: DeviceId) -> Result<(), DomainError> {
        self.0.unbind(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recent_is_not_pin_explicit_binding_persists_and_unbind_removes(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("test-devices.json");
        let id = DeviceId::new();
        let key = [7; 32];
        let other = [8; 32];
        let book = DeviceBook::open_path(path.clone(), &PeerRegistry::new())?;
        book.record_connected(id, key, None, 1_800_000_000_000)?;
        assert!(!book.list(&[])?[0].bound);
        let recent = PeerRegistry::new();
        DeviceBook::open_path(path.clone(), &recent)?;
        assert!(!recent.verify_peer_key(id, &other)?);
        book.bind(id, key, Some("工作站".into()))?;
        let pins = PeerRegistry::new();
        let restored = DeviceBook::open_path(path.clone(), &pins)?;
        assert!(pins.verify_peer_key(id, &key)?);
        assert!(pins.verify_peer_key(id, &other).is_err());
        assert!(restored
            .record_connected(id, other, None, 1_800_000_001_000)
            .is_err());
        let rows = restored.list(&[(id, SessionId::new())])?;
        assert!(rows[0].bound);
        assert_eq!(rows[0].active_sessions.len(), 1);
        assert!(!serde_json::to_string(&rows)?.contains("bound_key"));
        restored.unbind(id)?;
        let pins = PeerRegistry::new();
        let reopened = DeviceBook::open_path(path.clone(), &pins)?;
        assert!(!pins.verify_peer_key(id, &other)?);
        assert!(!reopened.list(&[])?[0].bound);
        Ok(())
    }
    #[test]
    fn successful_connection_time_is_durable_and_never_inferred_from_metadata(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("test-devices.json");
        let id = DeviceId::new();
        let old_key = [7; 32];
        let new_key = [8; 32];
        let book = DeviceBook::open_path(path.clone(), &PeerRegistry::new())?;
        // A legacy record may have a last_seen, but no successful connection.
        book.bind(id, old_key, Some("旧设备".into()))?;
        assert_eq!(book.list(&[])?[0].last_connected_at_ms, None);
        let old_bytes = fs::read(&path)?;
        assert!(!String::from_utf8_lossy(&old_bytes).contains("last_connected_at_ms"));
        drop(book);
        let book = DeviceBook::open_path(path.clone(), &PeerRegistry::new())?;
        assert_eq!(fs::read(&path)?, old_bytes);
        assert_eq!(book.list(&[])?[0].last_connected_at_ms, None);
        let approved = 1_800_000_000_123;
        book.record_connected(id, old_key, Some("已连接".into()), approved)?;
        let info = agentlink_protocol::InfoResponseBody {
            target_paused: None,
            baseline_approval: None,
            device_id: id,
            device_alias: "查询环境".into(),
            os: "macos".into(),
            arch: "aarch64".into(),
            app_version: "test".into(),
            uptime_seconds: 42,
            environment: None,
            workflow_review: None,
        };
        book.update_info(id, old_key, &info)?;
        book.bind(id, old_key, Some("仅改名".into()))?;
        assert_eq!(book.list(&[])?[0].last_connected_at_ms, Some(approved));
        book.record_connected(id, old_key, None, approved - 1)?;
        assert_eq!(book.list(&[])?[0].last_connected_at_ms, Some(approved));
        assert!(book
            .record_connected(id, new_key, None, approved + 1)
            .is_err());
        drop(book);
        let book = DeviceBook::open_path(path.clone(), &PeerRegistry::new())?;
        assert_eq!(book.list(&[])?[0].last_connected_at_ms, Some(approved));
        // An unbound identity observation can change identity, but must not
        // inherit the previous key's actual connection timestamp.
        book.unbind(id)?;
        book.update_info(id, new_key, &info)?;
        assert_eq!(book.list(&[])?[0].last_connected_at_ms, None);
        book.record_connected(id, new_key, None, approved + 10)?;
        assert_eq!(book.list(&[])?[0].last_connected_at_ms, Some(approved + 10));
        Ok(())
    }
    #[test]
    fn incoming_key_is_local_identity_scoped_revocable_and_never_matches_a_changed_key(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let local = DeviceId::new();
        let peer = DeviceId::new();
        let trusted = IncomingPeerBook::open(dir.path(), local)?;
        assert!(!trusted.check(peer, [3; 32])?);
        trusted.remember(peer, [3; 32], "真实已验控制端")?;
        drop(trusted);
        let restored = IncomingPeerBook::open(dir.path(), local)?;
        assert!(restored.check(peer, [3; 32])?);
        assert!(restored.check(peer, [4; 32]).is_err());
        assert!(restored.remember(peer, [4; 32], "同名设备").is_err());
        assert!(!IncomingPeerBook::open(dir.path(), DeviceId::new())?.check(peer, [3; 32])?);
        restored.forget(peer)?;
        assert!(!restored.check(peer, [4; 32])?);
        Ok(())
    }
    #[test]
    fn corrupted_bound_book_fails_closed() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("book.json");
        let id = DeviceId::new();
        let book = DeviceBook::open_path(path.clone(), &PeerRegistry::new())?;
        book.bind(id, [7; 32], None)?;
        let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        raw["devices"][0]["bound_key"] = serde_json::json!(vec![8u8; 32]);
        fs::write(&path, serde_json::to_vec(&raw)?)?;
        assert!(DeviceBook::open_path(path, &PeerRegistry::new()).is_err());
        Ok(())
    }
}
